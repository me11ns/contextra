//! Datei-Store des Erasure-Journals: Öffnen/Replay, Append, Compaction und Temp-Rotation.

use super::codec::{
    contains_valid_frame, encode_journal_header_v1, encode_journal_header_v2, journal_v2_aad,
    journal_v2_key_check, FRAME_HEADER_LEN_V1, FRAME_HEADER_LEN_V2, JOURNAL_HEADER_LEN,
    JOURNAL_MAGIC, JOURNAL_VERSION_ENC, JOURNAL_VERSION_PLAIN,
};
use super::JournalRecord;
use crate::io_seam::{write_all_at, StoreIo};
use contextra_crypto::KeyManager;
use contextra_ports::vfs::{VfsFile, VfsOpenOptions};
use contextra_types::ErasureError;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const JOURNAL_FILE_KEY_INFO: &[u8] = b"erasure/journal.log";

/// Dateiname des aktiven Journals im Erasure-Verzeichnis.
pub(crate) const JOURNAL_FILE_NAME: &str = "journal.log";
/// Temporärer Dateiname während der Verdichtung (Rollover).
pub(super) const JOURNAL_NEW_NAME: &str = "journal.new";

/// Geteilter Journal-Datei-Handle (Blocking-I/O über [`run_blocking`]).
type SharedJournalFile = Arc<Mutex<Box<dyn VfsFile>>>;

/// Führt eine synchrone Journal-Operation auf Tokios Blocking-Pool aus.
///
/// Übergangshülle (`D-194` Schritt 1): wird mit dem Rückbau der `async`-API entfernt.
async fn run_blocking<T, E, F>(
    op: F,
    on_join_error: impl FnOnce(tokio::task::JoinError) -> E,
) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + 'static,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    match tokio::task::spawn_blocking(op).await {
        Ok(res) => res,
        Err(e) => Err(on_join_error(e)),
    }
}

/// Ergebnis beim Öffnen des Journals (§5.4).
#[derive(Debug)]
pub(crate) struct JournalOpenResult {
    pub journal: Journal,
    pub records: Vec<JournalRecord>,
    pub torn_tail_truncated: bool,
    pub corrupt: bool,
}

/// Durables Append-Only-Journal mit Pre-Allokation und Vergiftungsschutz (§5.3).
pub(crate) struct Journal {
    io: StoreIo,
    dir: PathBuf,
    path: PathBuf,
    file: Option<Arc<Mutex<Box<dyn VfsFile>>>>,
    offset: u64,
    reserved_len: u64,
    reserve_bytes: u64,
    max_plan_bytes: u32,
    poisoned: Arc<AtomicBool>,
    /// Abgeleiteter Dateischlüssel (`km.derive_file_key(b"erasure/journal.log")`),
    /// `None` im unverschlüsselten Store.
    file_key: Option<Arc<KeyManager>>,
    /// Header-Version der aktuell auf Platte liegenden Datei (`1` oder `2`).
    on_disk_version: u16,
    /// Records aus einem geöffneten v1-Altbestand im verschlüsselten Store, bis `compact`
    /// oder das erste `append_batch` das Journal atomar nach v2 umschreibt.
    legacy_v1_records: Vec<JournalRecord>,
}

impl std::fmt::Debug for Journal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Journal")
            .field("dir", &self.dir)
            .field("path", &self.path)
            .field("offset", &self.offset)
            .field("reserved_len", &self.reserved_len)
            .field("encrypted", &self.file_key.is_some())
            .field("on_disk_version", &self.on_disk_version)
            .field("poisoned", &self.poisoned.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Journal {
    /// Öffnet oder erstellt `<dir>/journal.log` im Klartextmodus (`v1`) und liest alle gültigen Frames (§5.4).
    #[cfg(test)]
    pub(crate) async fn open(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
    ) -> Result<JournalOpenResult, ErasureError> {
        run_blocking(
            move || Self::open_sync(io, dir, reserve_bytes, max_plan_bytes),
            |e| ErasureError::Io(e.to_string()),
        )
        .await
    }

    /// Synchroner Kern zu [`Self::open`].
    #[cfg(test)]
    pub(crate) fn open_sync(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
    ) -> Result<JournalOpenResult, ErasureError> {
        Self::open_with_key_sync(io, dir, reserve_bytes, max_plan_bytes, None)
    }

    /// Öffnet oder erstellt `<dir>/journal.log` optional mit Store-DEK (`v2`, `AP3-6`).
    ///
    /// - Ohne Schlüssel (`None`): verlangt `v1`, lehnt `v2` fail-closed als korrupt ab.
    /// - Mit Schlüssel (`Some`): schreibt immer `v2` (`journal.log` und `journal.new`); ein
    ///   Altbestand im `v1`-Format wird gelesen und beim nächsten `compact` bzw. Schreibzugriff
    ///   atomar nach `v2` umgeschrieben.
    pub(crate) async fn open_with_key(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
        key_manager: Option<Arc<KeyManager>>,
    ) -> Result<JournalOpenResult, ErasureError> {
        Self::open_with_key_options(io, dir, reserve_bytes, max_plan_bytes, key_manager, false)
            .await
    }

    /// Synchroner Kern zu [`Self::open_with_key`].
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "D-194 Schritt 1: Sync-Kern für Schritt 2 (Aufrufer-Migration)"
        )
    )]
    pub(crate) fn open_with_key_sync(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
        key_manager: Option<Arc<KeyManager>>,
    ) -> Result<JournalOpenResult, ErasureError> {
        Self::open_with_key_options_sync(io, dir, reserve_bytes, max_plan_bytes, key_manager, false)
    }

    /// Wie [`Self::open_with_key`], lehnt aber bei `reject_legacy_v1 == true` (und gesetztem
    /// Schlüssel) ein v1-Klartextjournal fail-closed ab (`INCOMPAT_SEALED_SINCE_GENESIS`).
    pub(crate) async fn open_with_key_options(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
        key_manager: Option<Arc<KeyManager>>,
        reject_legacy_v1: bool,
    ) -> Result<JournalOpenResult, ErasureError> {
        run_blocking(
            move || {
                Self::open_with_key_options_sync(
                    io,
                    dir,
                    reserve_bytes,
                    max_plan_bytes,
                    key_manager,
                    reject_legacy_v1,
                )
            },
            |e| ErasureError::Io(e.to_string()),
        )
        .await
    }

    /// Synchroner Kern zu [`Self::open_with_key_options`].
    pub(crate) fn open_with_key_options_sync(
        io: StoreIo,
        dir: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
        key_manager: Option<Arc<KeyManager>>,
        reject_legacy_v1: bool,
    ) -> Result<JournalOpenResult, ErasureError> {
        let file_key = match key_manager {
            Some(km) => Some(Arc::new(
                km.derive_file_key(JOURNAL_FILE_KEY_INFO)
                    .map_err(|e| ErasureError::Io(format!("journal key derivation failed: {e}")))?,
            )),
            None => None,
        };
        let default_version = if file_key.is_some() {
            JOURNAL_VERSION_ENC
        } else {
            JOURNAL_VERSION_PLAIN
        };

        io.create_dir_all_sync(&dir)
            .map_err(|e| ErasureError::Io(e.to_string()))?;

        let path = dir.join(JOURNAL_FILE_NAME);
        let exists = io
            .exists_sync(&path)
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        if !exists {
            return Ok(Self::empty_open_result(
                io,
                dir,
                path,
                reserve_bytes,
                max_plan_bytes,
                file_key,
                default_version,
            ));
        }

        // Bestehende Datei lesen und prüfen.
        let bytes = io
            .read_sync(&path)
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        if bytes.is_empty() {
            // Leere Datei (0 Bytes) -> lazy bei Bedarf initialisieren.
            return Ok(Self::empty_open_result(
                io,
                dir,
                path,
                reserve_bytes,
                max_plan_bytes,
                file_key,
                default_version,
            ));
        }

        let Some(parsed_version) =
            parse_journal_header(&bytes, file_key.as_deref(), reject_legacy_v1)?
        else {
            return Ok(Self::corrupt_open_result(
                io,
                dir,
                path,
                reserve_bytes,
                max_plan_bytes,
            ));
        };

        let frame_overhead = if parsed_version == JOURNAL_VERSION_ENC {
            FRAME_HEADER_LEN_V2
        } else {
            FRAME_HEADER_LEN_V1
        };

        let Some(replay) = replay_journal_frames(
            &bytes,
            parsed_version,
            frame_overhead,
            file_key.as_deref(),
            max_plan_bytes,
        ) else {
            return Ok(Self::corrupt_open_result(
                io,
                dir,
                path,
                reserve_bytes,
                max_plan_bytes,
            ));
        };

        let valid_end = replay.valid_end as u64;
        let (file_arc, reserved_len) = harden_opened_journal_sync(
            &io,
            &path,
            &dir,
            bytes,
            replay.valid_end,
            frame_overhead,
            replay.torn_tail_truncated,
        )?;

        let legacy_v1_records = if file_key.is_some() && parsed_version == JOURNAL_VERSION_PLAIN {
            replay.records.clone()
        } else {
            Vec::new()
        };

        Ok(JournalOpenResult {
            journal: Self {
                io,
                dir,
                path,
                file: Some(file_arc),
                offset: valid_end,
                reserved_len,
                reserve_bytes,
                max_plan_bytes,
                poisoned: Arc::new(AtomicBool::new(false)),
                file_key,
                on_disk_version: parsed_version,
                legacy_v1_records,
            },
            records: replay.records,
            torn_tail_truncated: replay.torn_tail_truncated,
            corrupt: false,
        })
    }

    fn empty_open_result(
        io: StoreIo,
        dir: PathBuf,
        path: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
        file_key: Option<Arc<KeyManager>>,
        default_version: u16,
    ) -> JournalOpenResult {
        JournalOpenResult {
            journal: Self {
                io,
                dir,
                path,
                file: None,
                offset: 0,
                reserved_len: 0,
                reserve_bytes,
                max_plan_bytes,
                poisoned: Arc::new(AtomicBool::new(false)),
                file_key,
                on_disk_version: default_version,
                legacy_v1_records: Vec::new(),
            },
            records: Vec::new(),
            torn_tail_truncated: false,
            corrupt: false,
        }
    }

    fn corrupt_open_result(
        io: StoreIo,
        dir: PathBuf,
        path: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
    ) -> JournalOpenResult {
        JournalOpenResult {
            journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
            records: Vec::new(),
            torn_tail_truncated: false,
            corrupt: true,
        }
    }

    fn corrupt_stub(
        io: StoreIo,
        dir: PathBuf,
        path: PathBuf,
        reserve_bytes: u64,
        max_plan_bytes: u32,
    ) -> Self {
        Self {
            io,
            dir,
            path,
            file: None,
            offset: 0,
            reserved_len: 0,
            reserve_bytes,
            max_plan_bytes,
            poisoned: Arc::new(AtomicBool::new(true)),
            file_key: None,
            on_disk_version: JOURNAL_VERSION_PLAIN,
            legacy_v1_records: Vec::new(),
        }
    }

    /// Schätzt die serialisierte Frame-Größe eines Records (inkl. v1- bzw. v2-Header).
    pub(crate) fn estimate_frame_len(&self, rec: &JournalRecord) -> Result<usize, ErasureError> {
        let body = rec.encode_body(self.max_plan_bytes)?;
        let overhead = if self.file_key.is_some() {
            FRAME_HEADER_LEN_V2
        } else {
            FRAME_HEADER_LEN_V1
        };
        Ok(overhead.saturating_add(body.len()))
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    pub(crate) fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
    }

    /// `true`, wenn ein verschlüsselter Store auf einem v1-Klartextjournal geöffnet wurde.
    #[cfg(test)]
    pub(crate) fn was_legacy_v1(&self) -> bool {
        self.file_key.is_some() && self.on_disk_version == JOURNAL_VERSION_PLAIN
    }

    #[cfg(test)]
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    async fn ensure_initialized(&mut self) -> Result<SharedJournalFile, ErasureError> {
        if let Some(ref f) = self.file {
            return Ok(Arc::clone(f));
        }
        let (hdr, version) = self.encode_header()?;
        let io_c = self.io.clone();
        let dir_c = self.dir.clone();
        let path_c = self.path.clone();
        let target_len = self.reserve_bytes.max(JOURNAL_HEADER_LEN as u64);
        let poisoned = Arc::clone(&self.poisoned);
        let poisoned_join = Arc::clone(&self.poisoned);
        let file_arc = run_blocking(
            move || init_journal_file_sync(&io_c, &dir_c, &path_c, &hdr, target_len, &poisoned),
            |_| {
                poisoned_join.store(true, Ordering::Release);
                ErasureError::JournalPoisoned
            },
        )
        .await?;

        self.apply_initialized(file_arc.clone(), target_len, version);
        Ok(file_arc)
    }

    /// Synchroner Kern zu [`Self::ensure_initialized`].
    pub(crate) fn ensure_initialized_sync(&mut self) -> Result<SharedJournalFile, ErasureError> {
        if let Some(ref f) = self.file {
            return Ok(Arc::clone(f));
        }
        let (hdr, version) = self.encode_header()?;
        let target_len = self.reserve_bytes.max(JOURNAL_HEADER_LEN as u64);
        let file_arc = init_journal_file_sync(
            &self.io,
            &self.dir,
            &self.path,
            &hdr,
            target_len,
            &self.poisoned,
        )?;
        self.apply_initialized(file_arc.clone(), target_len, version);
        Ok(file_arc)
    }

    fn encode_header(&self) -> Result<([u8; JOURNAL_HEADER_LEN], u16), ErasureError> {
        match self.file_key.as_deref() {
            Some(fk) => Ok((encode_journal_header_v2(fk)?, JOURNAL_VERSION_ENC)),
            None => Ok((encode_journal_header_v1(), JOURNAL_VERSION_PLAIN)),
        }
    }

    fn apply_initialized(&mut self, file_arc: SharedJournalFile, target_len: u64, version: u16) {
        self.file = Some(file_arc);
        self.offset = JOURNAL_HEADER_LEN as u64;
        self.reserved_len = target_len;
        self.on_disk_version = version;
    }

    fn encode_append_batch(
        &self,
        records: &[JournalRecord],
    ) -> Result<(Vec<u8>, u64, bool, u64), ErasureError> {
        let mut cur_offset = self.offset;
        let mut buf = Vec::with_capacity(records.len() * 128);
        if let Some(fk) = self.file_key.as_deref() {
            for rec in records {
                let frame = rec.encode_frame_v2(self.max_plan_bytes, cur_offset, fk)?;
                cur_offset = cur_offset
                    .checked_add(frame.len() as u64)
                    .ok_or(ErasureError::JournalPoisoned)?;
                buf.extend_from_slice(&frame);
            }
        } else {
            for rec in records {
                let frame = rec.encode_frame(self.max_plan_bytes)?;
                cur_offset = cur_offset
                    .checked_add(frame.len() as u64)
                    .ok_or(ErasureError::JournalPoisoned)?;
                buf.extend_from_slice(&frame);
            }
        }

        let need_extend = cur_offset > self.reserved_len;
        let new_reserved = if need_extend {
            cur_offset.saturating_add(self.reserve_bytes)
        } else {
            self.reserved_len
        };
        Ok((buf, cur_offset, need_extend, new_reserved))
    }

    /// Schreibt alle Records als einen zusammenhängenden Puffer + `sync_data` (Write-Ahead, I-2).
    ///
    /// Bei jedem I/O- oder `sync_data`-Fehler wird `poisoned = true` gesetzt.
    pub(crate) async fn append_batch(
        &mut self,
        records: &[JournalRecord],
    ) -> Result<(), ErasureError> {
        if self.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }
        // Altbestand v1 im verschlüsselten Store: vor dem ersten neuen Eintrag atomar nach v2
        // umschreiben, damit weder v1/v2 gemischt noch neue Records im Klartext geschrieben werden.
        if self.file_key.is_some() && self.on_disk_version == JOURNAL_VERSION_PLAIN {
            let mut migrated = Vec::with_capacity(self.legacy_v1_records.len() + records.len());
            migrated.extend(self.legacy_v1_records.iter().cloned());
            migrated.extend(records.iter().cloned());
            return self.compact(&migrated).await;
        }
        let f_arc = self.ensure_initialized().await?;
        let write_offset = self.offset;
        let (buf, new_offset, need_extend, new_reserved) = self.encode_append_batch(records)?;
        let poisoned = Arc::clone(&self.poisoned);
        let poisoned_join = Arc::clone(&self.poisoned);

        run_blocking(
            move || {
                write_batch_sync(
                    &f_arc,
                    &buf,
                    write_offset,
                    need_extend,
                    new_reserved,
                    &poisoned,
                )
            },
            |_| {
                poisoned_join.store(true, Ordering::Release);
                ErasureError::JournalPoisoned
            },
        )
        .await?;

        self.offset = new_offset;
        self.reserved_len = new_reserved;
        Ok(())
    }

    /// Synchroner Kern zu [`Self::append_batch`].
    #[expect(
        dead_code,
        reason = "D-194 Schritt 1: Sync-Kern für Schritt 2 (Aufrufer-Migration)"
    )]
    pub(crate) fn append_batch_sync(
        &mut self,
        records: &[JournalRecord],
    ) -> Result<(), ErasureError> {
        if self.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }
        if self.file_key.is_some() && self.on_disk_version == JOURNAL_VERSION_PLAIN {
            let mut migrated = Vec::with_capacity(self.legacy_v1_records.len() + records.len());
            migrated.extend(self.legacy_v1_records.iter().cloned());
            migrated.extend(records.iter().cloned());
            return self.compact_sync(&migrated);
        }
        let f_arc = self.ensure_initialized_sync()?;
        let write_offset = self.offset;
        let (buf, new_offset, need_extend, new_reserved) = self.encode_append_batch(records)?;
        write_batch_sync(
            &f_arc,
            &buf,
            write_offset,
            need_extend,
            new_reserved,
            &self.poisoned,
        )?;
        self.offset = new_offset;
        self.reserved_len = new_reserved;
        Ok(())
    }

    /// Prüft, ob vorab genug Platz (oder Reserve) für einen Eintrag vorhanden ist (§4.2).
    pub(crate) fn has_space_for(&self, estimated_bytes: u64) -> bool {
        if self.offset.saturating_add(estimated_bytes) <= self.reserved_len {
            return true;
        }
        match contextra_sys::available_space(&self.dir) {
            Ok(avail) => avail >= estimated_bytes,
            Err(_) => true,
        }
    }

    fn encode_compact_buf(
        &self,
        records: &[JournalRecord],
    ) -> Result<(Vec<u8>, u16, u64, u64), ErasureError> {
        let mut buf = Vec::with_capacity(JOURNAL_HEADER_LEN + records.len() * 128);
        let target_version = if let Some(fk) = self.file_key.as_deref() {
            buf.extend_from_slice(&encode_journal_header_v2(fk)?);
            for rec in records {
                let frame_offset =
                    u64::try_from(buf.len()).map_err(|_| ErasureError::JournalPoisoned)?;
                let frame = rec.encode_frame_v2(self.max_plan_bytes, frame_offset, fk)?;
                buf.extend_from_slice(&frame);
            }
            JOURNAL_VERSION_ENC
        } else {
            buf.extend_from_slice(&encode_journal_header_v1());
            for rec in records {
                let frame = rec.encode_frame(self.max_plan_bytes)?;
                buf.extend_from_slice(&frame);
            }
            JOURNAL_VERSION_PLAIN
        };

        let valid_end = buf.len() as u64;
        let target_len = valid_end.max(self.reserve_bytes);
        Ok((buf, target_version, valid_end, target_len))
    }

    /// Führt eine atomare Journal-Verdichtung (Rollover) durch (§5.5).
    ///
    /// Schreibt `journal.new` mit den übergebenen Records (bei gesetztem Schlüssel im v2-Format),
    /// ruft `sync_all`, benennt atomar in `journal.log` um und synchronisiert das Verzeichnis.
    pub(crate) async fn compact(&mut self, records: &[JournalRecord]) -> Result<(), ErasureError> {
        if self.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }

        let (buf, target_version, valid_end, target_len) = self.encode_compact_buf(records)?;
        let log_path = self.path.clone();
        let dir_c = self.dir.clone();
        let io_c = self.io.clone();
        let poisoned = Arc::clone(&self.poisoned);
        let poisoned_join = Arc::clone(&self.poisoned);

        let new_file_arc = run_blocking(
            move || write_compact_file_sync(&io_c, &dir_c, &log_path, &buf, target_len, &poisoned),
            |_| {
                poisoned_join.store(true, Ordering::Release);
                ErasureError::JournalPoisoned
            },
        )
        .await?;

        self.file = Some(new_file_arc);
        self.offset = valid_end;
        self.reserved_len = target_len;
        self.on_disk_version = target_version;
        self.legacy_v1_records.clear();
        Ok(())
    }

    /// Synchroner Kern zu [`Self::compact`].
    pub(crate) fn compact_sync(&mut self, records: &[JournalRecord]) -> Result<(), ErasureError> {
        if self.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }
        let (buf, target_version, valid_end, target_len) = self.encode_compact_buf(records)?;
        let new_file_arc = write_compact_file_sync(
            &self.io,
            &self.dir,
            &self.path,
            &buf,
            target_len,
            &self.poisoned,
        )?;
        self.file = Some(new_file_arc);
        self.offset = valid_end;
        self.reserved_len = target_len;
        self.on_disk_version = target_version;
        self.legacy_v1_records.clear();
        Ok(())
    }
}

fn init_journal_file_sync(
    io: &StoreIo,
    dir: &std::path::Path,
    path: &std::path::Path,
    hdr: &[u8],
    target_len: u64,
    poisoned: &AtomicBool,
) -> Result<SharedJournalFile, ErasureError> {
    let poison = || {
        poisoned.store(true, Ordering::Release);
        ErasureError::JournalPoisoned
    };
    io.create_dir_all_sync(dir).map_err(|_| poison())?;
    let opts = VfsOpenOptions {
        read: true,
        write: true,
        create: true,
        ..Default::default()
    };
    let f = io.open(path, &opts).map_err(|_| poison())?;
    write_all_at(&*f, hdr, 0).map_err(|_| poison())?;
    f.set_len(target_len).map_err(|_| poison())?;
    f.sync_all().map_err(|_| poison())?;
    io.vfs().sync_dir(dir).map_err(|_| poison())?;
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() {
            io.vfs().sync_dir(parent).map_err(|_| poison())?;
        }
    }
    Ok(Arc::new(Mutex::new(f)))
}

fn write_batch_sync(
    f_arc: &SharedJournalFile,
    buf: &[u8],
    write_offset: u64,
    need_extend: bool,
    new_reserved: u64,
    poisoned: &AtomicBool,
) -> Result<(), ErasureError> {
    let f = f_arc.lock();
    if let Err(_e) = write_all_at(&**f, buf, write_offset) {
        poisoned.store(true, Ordering::Release);
        return Err(ErasureError::JournalPoisoned);
    }
    if need_extend {
        if let Err(_e) = f.set_len(new_reserved) {
            // Best-effort: wenn set_len fehlschlägt, vergiften wir das Journal fail-closed.
            poisoned.store(true, Ordering::Release);
            return Err(ErasureError::JournalPoisoned);
        }
    }
    if let Err(_e) = f.sync_data() {
        poisoned.store(true, Ordering::Release);
        return Err(ErasureError::JournalPoisoned);
    }
    Ok(())
}

fn write_compact_file_sync(
    io: &StoreIo,
    dir: &std::path::Path,
    log_path: &std::path::Path,
    buf: &[u8],
    target_len: u64,
    poisoned: &AtomicBool,
) -> Result<SharedJournalFile, ErasureError> {
    let poison = || {
        poisoned.store(true, Ordering::Release);
        ErasureError::JournalPoisoned
    };
    let new_path = dir.join(JOURNAL_NEW_NAME);
    let opts_w = VfsOpenOptions {
        read: true,
        write: true,
        create: true,
        truncate: true,
        ..Default::default()
    };
    let nf = io.open(&new_path, &opts_w).map_err(|_| poison())?;
    write_all_at(&*nf, buf, 0).map_err(|_| poison())?;
    nf.set_len(target_len).map_err(|_| poison())?;
    nf.sync_all().map_err(|_| poison())?;
    drop(nf);

    io.vfs().rename(&new_path, log_path).map_err(|_| poison())?;
    io.vfs().sync_dir(dir).map_err(|_| poison())?;

    let opts_rw = VfsOpenOptions {
        read: true,
        write: true,
        ..Default::default()
    };
    let reopened = io.open(log_path, &opts_rw).map_err(|_| poison())?;
    Ok(Arc::new(Mutex::new(reopened)))
}

/// `true`, wenn `<dir>/journal.log` existiert und einen v1-Klartextkopf (`CTXERJ01`, v1) trägt.
///
/// Dient dem Strict-Mode (`INCOMPAT_SEALED_SINCE_GENESIS`): In einem ab Genesis versiegelten
/// Store darf niemals ein v1-Klartextjournal liegen (`AP3-8`).
pub(crate) async fn is_legacy_v1_on_disk(
    io: &StoreIo,
    dir: &std::path::Path,
) -> contextra_types::Result<bool> {
    let io_c = io.clone();
    let dir_c = dir.to_path_buf();
    run_blocking(
        move || is_legacy_v1_on_disk_sync(&io_c, &dir_c),
        |e| {
            contextra_types::ContextraError::Storage(format!("Journal-Versionsprüfung: {e}").into())
        },
    )
    .await
}

/// Synchroner Kern zu [`is_legacy_v1_on_disk`].
pub(crate) fn is_legacy_v1_on_disk_sync(
    io: &StoreIo,
    dir: &std::path::Path,
) -> contextra_types::Result<bool> {
    let path = dir.join(JOURNAL_FILE_NAME);
    if !io.exists_sync(&path)? {
        return Ok(false);
    }
    let file = match io.open(&path, &VfsOpenOptions::read_only()) {
        Ok(file) => file,
        Err(contextra_types::ContextraError::NotFound(_)) => return Ok(false),
        Err(contextra_types::ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    let mut head = [0u8; JOURNAL_HEADER_LEN];
    let mut filled = 0usize;
    while let Some(rest) = head.get_mut(filled..).filter(|rest| !rest.is_empty()) {
        let n = file
            .read_at(rest, filled as u64)
            .map_err(contextra_types::ContextraError::Io)?;
        if n == 0 {
            break;
        }
        filled = filled.saturating_add(n);
    }
    if filled < 10 {
        return Ok(false);
    }
    let magic_ok = head.get(..8) == Some(JOURNAL_MAGIC.as_slice());
    let version = head
        .get(8..10)
        .and_then(|s| s.first_chunk::<2>().copied())
        .map(u16::from_le_bytes);
    Ok(magic_ok && version == Some(JOURNAL_VERSION_PLAIN))
}

/// Ergebnis des Frame-Replays beim Öffnen des Journals.
struct ReplayOutcome {
    records: Vec<JournalRecord>,
    valid_end: usize,
    torn_tail_truncated: bool,
}

/// Ergebnis der Entschlüsselung bzw. CRC-Prüfung eines einzelnen Frame-Payloads.
enum FramePayload<'a> {
    Plain(&'a [u8]),
    Decrypted(Vec<u8>),
    TornTail,
    Corrupt,
}

/// Prüft Header-Magic, Version und ggf. den v2-Schlüsselprüfwert.
/// Liefert `Ok(None)` bei jedem Fail-Closed-Verstoß (zu kurz, falsches Magic, falscher Schlüssel,
/// unbekannte Version, v2 ohne Schlüssel, v1 unter Strict-Mode).
fn parse_journal_header(
    bytes: &[u8],
    file_key: Option<&KeyManager>,
    reject_legacy_v1: bool,
) -> Result<Option<u16>, ErasureError> {
    if bytes.len() < JOURNAL_HEADER_LEN {
        return Ok(None);
    }
    let magic_ok = bytes.get(..8) == Some(JOURNAL_MAGIC.as_slice());
    let file_version = bytes
        .get(8..10)
        .and_then(|s| s.first_chunk::<2>().copied())
        .map(u16::from_le_bytes);
    let expected_v2_check = match file_key {
        Some(fk) => Some(journal_v2_key_check(fk)?),
        None => None,
    };

    match (magic_ok, file_version, expected_v2_check) {
        (true, Some(JOURNAL_VERSION_PLAIN), _) if !(reject_legacy_v1 && file_key.is_some()) => {
            Ok(Some(JOURNAL_VERSION_PLAIN))
        }
        (true, Some(JOURNAL_VERSION_ENC), Some(expected_check))
            if bytes.get(10..16) == Some(expected_check.as_slice()) =>
        {
            Ok(Some(JOURNAL_VERSION_ENC))
        }
        _ => Ok(None),
    }
}

/// Prüft und liest einen v2-AEAD-Frame ab `pos`.
fn decode_v2_frame_body(
    bytes: &[u8],
    pos: usize,
    len_end: usize,
    body_start: usize,
    frame_end: usize,
    payload_len: u32,
    file_key: Option<&KeyManager>,
) -> FramePayload<'static> {
    let Some(fk) = file_key else {
        return FramePayload::Corrupt;
    };
    let Some(nonce_end) = len_end.checked_add(12) else {
        return FramePayload::TornTail;
    };
    let Some(nonce_slice) = bytes.get(len_end..nonce_end) else {
        return FramePayload::TornTail;
    };
    let Some(tag_slice) = bytes.get(nonce_end..body_start) else {
        return FramePayload::TornTail;
    };
    let Some(ct) = bytes.get(body_start..frame_end) else {
        return FramePayload::TornTail;
    };
    let (Ok(nonce), Ok(tag)) = (
        <[u8; 12]>::try_from(nonce_slice),
        <[u8; 16]>::try_from(tag_slice),
    ) else {
        return FramePayload::TornTail;
    };
    let Ok(frame_offset) = u64::try_from(pos) else {
        return FramePayload::Corrupt;
    };
    let aad = journal_v2_aad(frame_offset, payload_len);
    match fk.decrypt_with_nonce_and_aad(&nonce, &aad, ct, &tag) {
        Ok(plain) => FramePayload::Decrypted(plain),
        Err(_) => {
            let tail = bytes.get(frame_end..).unwrap_or(&[]);
            if tail.is_empty() || tail.iter().all(|b| *b == 0) {
                FramePayload::TornTail
            } else {
                FramePayload::Corrupt
            }
        }
    }
}

/// Prüft und liest einen v1-Klartext-Frame (CRC-32).
fn decode_v1_frame_body(
    bytes: &[u8],
    len_end: usize,
    body_start: usize,
    frame_end: usize,
) -> FramePayload<'_> {
    let Some(crc_slice) = bytes.get(len_end..body_start) else {
        return FramePayload::TornTail;
    };
    let Ok(crc_arr) = <[u8; 4]>::try_from(crc_slice) else {
        return FramePayload::TornTail;
    };
    let expected_crc = u32::from_le_bytes(crc_arr);
    let Some(body) = bytes.get(body_start..frame_end) else {
        return FramePayload::TornTail;
    };
    if crc32fast::hash(body) != expected_crc {
        // Falsche CRC: Ist dies der letzte Frame (oder folgt nur vorallokiertes Nullpadding)?
        let tail = bytes.get(frame_end..).unwrap_or(&[]);
        return if tail.is_empty() || tail.iter().all(|b| *b == 0) {
            FramePayload::TornTail
        } else {
            FramePayload::Corrupt
        };
    }
    FramePayload::Plain(body)
}

/// Liest alle gültigen Frames ab `JOURNAL_HEADER_LEN`. Liefert `None` bei Korruption
/// (inkl. beschädigtem Längenfeld vor einem dahinter liegenden gültigen Frame).
fn replay_journal_frames(
    bytes: &[u8],
    parsed_version: u16,
    frame_overhead: usize,
    file_key: Option<&KeyManager>,
    max_plan_bytes: u32,
) -> Option<ReplayOutcome> {
    let mut pos = JOURNAL_HEADER_LEN;
    let mut records = Vec::new();
    let mut torn_tail_truncated = false;

    while pos < bytes.len() {
        // Ein gültiger Frame hat len >= 1; len == 0 beendet den geschriebenen Bereich,
        // sofern der gesamte Rest genullt ist (Pre-Allokation).
        let Some(len_end) = pos.checked_add(4) else {
            torn_tail_truncated = true;
            break;
        };
        let Some(len_arr) = bytes
            .get(pos..len_end)
            .and_then(|s| s.first_chunk::<4>().copied())
        else {
            torn_tail_truncated = true;
            break;
        };
        let payload_len = u32::from_le_bytes(len_arr);
        if payload_len == 0 {
            let rest = bytes.get(pos..).unwrap_or(&[]);
            if rest.iter().all(|b| *b == 0) {
                break;
            }
            return None;
        }

        if payload_len > max_plan_bytes {
            let expected_end = pos
                .saturating_add(frame_overhead)
                .saturating_add(payload_len as usize);
            if expected_end >= bytes.len() {
                torn_tail_truncated = true;
                break;
            }
            return None;
        }

        let Some(body_start) = pos.checked_add(frame_overhead) else {
            torn_tail_truncated = true;
            break;
        };
        let Some(frame_end) = body_start.checked_add(payload_len as usize) else {
            torn_tail_truncated = true;
            break;
        };

        let payload = if parsed_version == JOURNAL_VERSION_ENC {
            decode_v2_frame_body(
                bytes,
                pos,
                len_end,
                body_start,
                frame_end,
                payload_len,
                file_key,
            )
        } else {
            decode_v1_frame_body(bytes, len_end, body_start, frame_end)
        };
        let body_slice = match payload {
            FramePayload::Plain(body) => body,
            FramePayload::Decrypted(ref plain) => plain.as_slice(),
            FramePayload::TornTail => {
                torn_tail_truncated = true;
                break;
            }
            FramePayload::Corrupt => return None,
        };

        match JournalRecord::decode_body(body_slice) {
            Ok(rec) => {
                records.push(rec);
                pos = frame_end;
            }
            Err(_) => return None,
        }
    }

    // Ein beschädigtes Längenfeld sieht aus wie ein abgerissener Tail. Liegt dahinter
    // noch ein gültiger Frame, würde die Kürzung bestätigte Datensätze vernichten.
    if torn_tail_truncated
        && contains_valid_frame(
            bytes.get(pos..).unwrap_or(&[]),
            pos as u64,
            max_plan_bytes,
            parsed_version,
            file_key,
        )
    {
        return None;
    }

    Some(ReplayOutcome {
        records,
        valid_end: pos,
        torn_tail_truncated,
    })
}

/// Kürzt einen erkannten Torn Tail, härtet den gelesenen Stand auf Platte und öffnet
/// das Journal-Handle erneut für spätere Anhänge.
fn harden_opened_journal_sync(
    io: &StoreIo,
    path: &std::path::Path,
    dir: &std::path::Path,
    mut bytes: Vec<u8>,
    valid_end: usize,
    frame_overhead: usize,
    torn_tail_truncated: bool,
) -> Result<(SharedJournalFile, u64), ErasureError> {
    let valid_end_u64 = valid_end as u64;
    let current_len = bytes.len() as u64;
    let tmp = dir.join(JOURNAL_NEW_NAME);
    let io_error = |e: contextra_types::ContextraError| ErasureError::Io(e.to_string());
    let opts = VfsOpenOptions {
        read: true,
        write: true,
        ..Default::default()
    };
    let final_len = if torn_tail_truncated {
        let f = io.open(path, &opts).map_err(io_error)?;
        f.set_len(valid_end_u64)
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        f.sync_all().map_err(|e| ErasureError::Io(e.to_string()))?;
        valid_end_u64
    } else {
        current_len.max(valid_end_u64)
    };
    // Vor jedem Anhängen: Der gelesene Stand kann nach einem gescheiterten
    // `fsync` nur im Page-Cache stehen.
    bytes.truncate(valid_end);
    crate::io_seam::harden_frames(
        io,
        path,
        tmp,
        crate::io_seam::IoWriteCategory::Journal,
        &crate::io_seam::FramedFile {
            bytes: &bytes,
            header_len: JOURNAL_HEADER_LEN,
            frame_overhead,
            min_len: final_len,
        },
    )
    .map_err(io_error)?;
    let f = io.open(path, &opts).map_err(io_error)?;
    Ok((Arc::new(Mutex::new(f)), final_len))
}
