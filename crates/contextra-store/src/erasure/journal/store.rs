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

/// Geteilter Journal-Datei-Handle (Blocking-I/O unter `spawn_blocking`).
type SharedJournalFile = Arc<Mutex<Box<dyn VfsFile>>>;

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
        Self::open_with_key(io, dir, reserve_bytes, max_plan_bytes, None).await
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

        io.create_dir_all(&dir)
            .await
            .map_err(|e| ErasureError::Io(e.to_string()))?;

        let path = dir.join(JOURNAL_FILE_NAME);
        let exists = io
            .exists(&path)
            .await
            .map_err(|e| ErasureError::Io(e.to_string()))?;

        if !exists {
            return Ok(JournalOpenResult {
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
            });
        }

        // Bestehende Datei lesen und prüfen.
        let bytes = io
            .read(&path)
            .await
            .map_err(|e| ErasureError::Io(e.to_string()))?;

        if bytes.is_empty() {
            // Leere Datei (0 Bytes) -> lazy bei Bedarf initialisieren.
            return Ok(JournalOpenResult {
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
            });
        }

        if bytes.len() < JOURNAL_HEADER_LEN {
            return Ok(JournalOpenResult {
                journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                records: Vec::new(),
                torn_tail_truncated: false,
                corrupt: true,
            });
        }

        let magic_ok = bytes.get(..8) == Some(JOURNAL_MAGIC.as_slice());
        let file_version = bytes
            .get(8..10)
            .and_then(|s| s.first_chunk::<2>().copied())
            .map(u16::from_le_bytes);
        let expected_v2_check = match file_key.as_deref() {
            Some(fk) => Some(journal_v2_key_check(fk)?),
            None => None,
        };

        let parsed_version = match (magic_ok, file_version, expected_v2_check) {
            (true, Some(JOURNAL_VERSION_PLAIN), _) if !(reject_legacy_v1 && file_key.is_some()) => {
                JOURNAL_VERSION_PLAIN
            }
            (true, Some(JOURNAL_VERSION_ENC), Some(expected_check))
                if bytes.get(10..16) == Some(expected_check.as_slice()) =>
            {
                JOURNAL_VERSION_ENC
            }
            // v2 im unverschlüsselten Store, v1 unter Strict-Mode, falscher Schlüssel,
            // unbekannte Version oder defektes Magic: fail-closed.
            _ => {
                return Ok(JournalOpenResult {
                    journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                    records: Vec::new(),
                    torn_tail_truncated: false,
                    corrupt: true,
                });
            }
        };

        let frame_overhead = if parsed_version == JOURNAL_VERSION_ENC {
            FRAME_HEADER_LEN_V2
        } else {
            FRAME_HEADER_LEN_V1
        };

        let mut pos = JOURNAL_HEADER_LEN;
        let mut records = Vec::new();
        let mut torn_tail_truncated = false;

        while pos < bytes.len() {
            // Prüfen, ob wir in den vorallokierten Nullbereich am Ende eingetreten sind:
            // Ein gültiges Frame hat len >= 1. `len == 0` bedeutet Ende des geschriebenen Bereichs,
            // sofern der Rest der Datei genullt ist.
            let Some(len_end) = pos.checked_add(4) else {
                torn_tail_truncated = true;
                break;
            };
            let Some(len_slice) = bytes.get(pos..len_end) else {
                // Unvollständiger Frame-Header am Dateiende -> Torn Tail.
                torn_tail_truncated = true;
                break;
            };
            let len_arr: [u8; 4] = match len_slice.try_into() {
                Ok(a) => a,
                Err(_) => {
                    torn_tail_truncated = true;
                    break;
                }
            };
            let payload_len = u32::from_le_bytes(len_arr);
            if payload_len == 0 {
                // Prüfen, ob der gesamte Rest der Datei 0x00 ist (Pre-Allokation).
                let rest = bytes.get(pos..).unwrap_or(&[]);
                if rest.iter().all(|b| *b == 0) {
                    break;
                }
                // Nicht-Null-Bytes nach len==0 -> Korruption in der Mitte!
                return Ok(JournalOpenResult {
                    journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                    records: Vec::new(),
                    torn_tail_truncated: false,
                    corrupt: true,
                });
            }

            if payload_len > max_plan_bytes {
                // Prüfen, ob es ein Torn Tail am Ende ist oder mitten in der Datei.
                let expected_end = pos
                    .saturating_add(frame_overhead)
                    .saturating_add(payload_len as usize);
                if expected_end >= bytes.len() {
                    torn_tail_truncated = true;
                    break;
                }
                return Ok(JournalOpenResult {
                    journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                    records: Vec::new(),
                    torn_tail_truncated: false,
                    corrupt: true,
                });
            }

            let Some(body_start) = pos.checked_add(frame_overhead) else {
                torn_tail_truncated = true;
                break;
            };
            let Some(frame_end) = body_start.checked_add(payload_len as usize) else {
                torn_tail_truncated = true;
                break;
            };

            let decoded_plain: Option<Vec<u8>>;
            let body_slice: &[u8];

            if parsed_version == JOURNAL_VERSION_ENC {
                let Some(fk) = file_key.as_deref() else {
                    return Ok(JournalOpenResult {
                        journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                        records: Vec::new(),
                        torn_tail_truncated: false,
                        corrupt: true,
                    });
                };
                let Some(nonce_end) = len_end.checked_add(12) else {
                    torn_tail_truncated = true;
                    break;
                };
                let Some(nonce_slice) = bytes.get(len_end..nonce_end) else {
                    torn_tail_truncated = true;
                    break;
                };
                let Some(tag_slice) = bytes.get(nonce_end..body_start) else {
                    torn_tail_truncated = true;
                    break;
                };
                let Some(ct) = bytes.get(body_start..frame_end) else {
                    torn_tail_truncated = true;
                    break;
                };
                let (Ok(nonce), Ok(tag)) = (
                    <[u8; 12]>::try_from(nonce_slice),
                    <[u8; 16]>::try_from(tag_slice),
                ) else {
                    torn_tail_truncated = true;
                    break;
                };
                let Ok(frame_offset) = u64::try_from(pos) else {
                    return Ok(JournalOpenResult {
                        journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                        records: Vec::new(),
                        torn_tail_truncated: false,
                        corrupt: true,
                    });
                };
                let aad = journal_v2_aad(frame_offset, payload_len);
                match fk.decrypt_with_nonce_and_aad(&nonce, &aad, ct, &tag) {
                    Ok(plain) => {
                        decoded_plain = Some(plain);
                        body_slice = match decoded_plain.as_deref() {
                            Some(p) => p,
                            None => &[],
                        };
                    }
                    Err(_) => {
                        let tail = bytes.get(frame_end..).unwrap_or(&[]);
                        if tail.is_empty() || tail.iter().all(|b| *b == 0) {
                            torn_tail_truncated = true;
                            break;
                        }
                        return Ok(JournalOpenResult {
                            journal: Self::corrupt_stub(
                                io,
                                dir,
                                path,
                                reserve_bytes,
                                max_plan_bytes,
                            ),
                            records: Vec::new(),
                            torn_tail_truncated: false,
                            corrupt: true,
                        });
                    }
                }
            } else {
                let Some(crc_slice) = bytes.get(len_end..body_start) else {
                    torn_tail_truncated = true;
                    break;
                };
                let crc_arr: [u8; 4] = match crc_slice.try_into() {
                    Ok(a) => a,
                    Err(_) => {
                        torn_tail_truncated = true;
                        break;
                    }
                };
                let expected_crc = u32::from_le_bytes(crc_arr);
                let Some(body) = bytes.get(body_start..frame_end) else {
                    // Frame ragt über EOF hinaus -> Torn Tail.
                    torn_tail_truncated = true;
                    break;
                };
                let actual_crc = crc32fast::hash(body);
                if actual_crc != expected_crc {
                    // Falsche CRC: Ist dies der letzte Frame (oder folgt nur vorallokiertes Nullpadding)?
                    let tail = bytes.get(frame_end..).unwrap_or(&[]);
                    if tail.is_empty() || tail.iter().all(|b| *b == 0) {
                        torn_tail_truncated = true;
                        break;
                    }
                    // Nach diesem fehlerhaften Frame folgen noch weitere Nicht-Null-Bytes -> Korruption!
                    return Ok(JournalOpenResult {
                        journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                        records: Vec::new(),
                        torn_tail_truncated: false,
                        corrupt: true,
                    });
                }
                body_slice = body;
            }

            match JournalRecord::decode_body(body_slice) {
                Ok(rec) => {
                    records.push(rec);
                    pos = frame_end;
                }
                Err(_) => {
                    return Ok(JournalOpenResult {
                        journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                        records: Vec::new(),
                        torn_tail_truncated: false,
                        corrupt: true,
                    });
                }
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
                file_key.as_deref(),
            )
        {
            return Ok(JournalOpenResult {
                journal: Self::corrupt_stub(io, dir, path, reserve_bytes, max_plan_bytes),
                records: Vec::new(),
                torn_tail_truncated: false,
                corrupt: true,
            });
        }

        let valid_end = pos as u64;
        let io_c = io.clone();
        let path_c = path.clone();
        let tmp = dir.join(JOURNAL_NEW_NAME);
        let current_len = bytes.len() as u64;
        let (file_arc, reserved_len) = tokio::task::spawn_blocking(
            move || -> Result<(SharedJournalFile, u64), ErasureError> {
                let io_error = |e: contextra_types::ContextraError| ErasureError::Io(e.to_string());
                let opts = VfsOpenOptions {
                    read: true,
                    write: true,
                    ..Default::default()
                };
                let final_len = if torn_tail_truncated {
                    let f = io_c.open(&path_c, &opts).map_err(io_error)?;
                    f.set_len(valid_end)
                        .map_err(|e| ErasureError::Io(e.to_string()))?;
                    f.sync_all().map_err(|e| ErasureError::Io(e.to_string()))?;
                    valid_end
                } else {
                    current_len.max(valid_end)
                };
                // Vor jedem Anhängen: Der gelesene Stand kann nach einem gescheiterten
                // `fsync` nur im Page-Cache stehen.
                let mut bytes = bytes;
                bytes.truncate(pos);
                crate::io_seam::harden_frames(
                    &io_c,
                    &path_c,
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
                let f = io_c.open(&path_c, &opts).map_err(io_error)?;
                Ok((Arc::new(Mutex::new(f)), final_len))
            },
        )
        .await
        .map_err(|e| ErasureError::Io(e.to_string()))??;

        let legacy_v1_records = if file_key.is_some() && parsed_version == JOURNAL_VERSION_PLAIN {
            records.clone()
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
            records,
            torn_tail_truncated,
            corrupt: false,
        })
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

    async fn ensure_initialized(&mut self) -> Result<Arc<Mutex<Box<dyn VfsFile>>>, ErasureError> {
        if let Some(ref f) = self.file {
            return Ok(Arc::clone(f));
        }
        let (hdr, version) = match self.file_key.as_deref() {
            Some(fk) => (encode_journal_header_v2(fk)?, JOURNAL_VERSION_ENC),
            None => (encode_journal_header_v1(), JOURNAL_VERSION_PLAIN),
        };
        self.io.create_dir_all(&self.dir).await.map_err(|_| {
            self.poisoned.store(true, Ordering::Release);
            ErasureError::JournalPoisoned
        })?;
        let io_c = self.io.clone();
        let dir_c = self.dir.clone();
        let path_c = self.path.clone();
        let target_len = self.reserve_bytes.max(JOURNAL_HEADER_LEN as u64);
        let poisoned = Arc::clone(&self.poisoned);
        let file_arc = tokio::task::spawn_blocking(
            move || -> Result<Arc<Mutex<Box<dyn VfsFile>>>, ErasureError> {
                let opts = VfsOpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                };
                let f = io_c.open(&path_c, &opts).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                write_all_at(&*f, &hdr, 0).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                f.set_len(target_len).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                f.sync_all().map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                io_c.vfs().sync_dir(&dir_c).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                if let Some(parent) = dir_c.parent() {
                    if !parent.as_os_str().is_empty() {
                        io_c.vfs().sync_dir(parent).map_err(|_| {
                            poisoned.store(true, Ordering::Release);
                            ErasureError::JournalPoisoned
                        })?;
                    }
                }
                Ok(Arc::new(Mutex::new(f)))
            },
        )
        .await
        .map_err(|_| {
            self.poisoned.store(true, Ordering::Release);
            ErasureError::JournalPoisoned
        })??;

        self.file = Some(Arc::clone(&file_arc));
        self.offset = JOURNAL_HEADER_LEN as u64;
        self.reserved_len = target_len;
        self.on_disk_version = version;
        Ok(file_arc)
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
        let mut cur_offset = write_offset;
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

        let new_offset = cur_offset;
        let poisoned = Arc::clone(&self.poisoned);
        let need_extend = new_offset > self.reserved_len;
        let new_reserved = if need_extend {
            new_offset.saturating_add(self.reserve_bytes)
        } else {
            self.reserved_len
        };

        let res = tokio::task::spawn_blocking(move || -> Result<(), ErasureError> {
            let f = f_arc.lock();
            if let Err(_e) = write_all_at(&**f, &buf, write_offset) {
                poisoned.store(true, Ordering::Release);
                return Err(ErasureError::JournalPoisoned);
            }
            if need_extend {
                if let Err(_e) = f.set_len(new_reserved) {
                    // Best-effort: wenn set_len fehlschlägt, versuchen wir dennoch sync_data,
                    // sofern write_all_at bereits erfolgreich war. Bei Fehler vergiften.
                    poisoned.store(true, Ordering::Release);
                    return Err(ErasureError::JournalPoisoned);
                }
            }
            if let Err(_e) = f.sync_data() {
                poisoned.store(true, Ordering::Release);
                return Err(ErasureError::JournalPoisoned);
            }
            Ok(())
        })
        .await
        .map_err(|_| {
            self.poisoned.store(true, Ordering::Release);
            ErasureError::JournalPoisoned
        })?;

        res?;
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

    /// Führt eine atomare Journal-Verdichtung (Rollover) durch (§5.5).
    ///
    /// Schreibt `journal.new` mit den übergebenen Records (bei gesetztem Schlüssel im v2-Format),
    /// ruft `sync_all`, benennt atomar in `journal.log` um und synchronisiert das Verzeichnis.
    pub(crate) async fn compact(&mut self, records: &[JournalRecord]) -> Result<(), ErasureError> {
        if self.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }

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
        let new_path = self.dir.join(JOURNAL_NEW_NAME);
        let log_path = self.path.clone();
        let dir_c = self.dir.clone();
        let io_c = self.io.clone();
        let poisoned = Arc::clone(&self.poisoned);

        let new_file_arc = tokio::task::spawn_blocking(
            move || -> Result<Arc<Mutex<Box<dyn VfsFile>>>, ErasureError> {
                let opts_w = VfsOpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    truncate: true,
                    ..Default::default()
                };
                let nf = io_c.open(&new_path, &opts_w).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                write_all_at(&*nf, &buf, 0).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                nf.set_len(target_len).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                nf.sync_all().map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                drop(nf);

                io_c.vfs().rename(&new_path, &log_path).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                io_c.vfs().sync_dir(&dir_c).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;

                let opts_rw = VfsOpenOptions {
                    read: true,
                    write: true,
                    ..Default::default()
                };
                let reopened = io_c.open(&log_path, &opts_rw).map_err(|_| {
                    poisoned.store(true, Ordering::Release);
                    ErasureError::JournalPoisoned
                })?;
                Ok(Arc::new(Mutex::new(reopened)))
            },
        )
        .await
        .map_err(|_| {
            self.poisoned.store(true, Ordering::Release);
            ErasureError::JournalPoisoned
        })??;

        self.file = Some(new_file_arc);
        self.offset = valid_end;
        self.reserved_len = target_len;
        self.on_disk_version = target_version;
        self.legacy_v1_records.clear();
        Ok(())
    }
}

/// `true`, wenn `<dir>/journal.log` existiert und einen v1-Klartextkopf (`CTXERJ01`, v1) trägt.
///
/// Dient dem Strict-Mode (`INCOMPAT_SEALED_SINCE_GENESIS`): In einem ab Genesis versiegelten
/// Store darf niemals ein v1-Klartextjournal liegen (`AP3-8`).
pub(crate) async fn is_legacy_v1_on_disk(
    io: &StoreIo,
    dir: &std::path::Path,
) -> contextra_types::Result<bool> {
    let path = dir.join(JOURNAL_FILE_NAME);
    if !io.exists(&path).await? {
        return Ok(false);
    }
    let vfs = Arc::clone(io.vfs());
    tokio::task::spawn_blocking(move || {
        let file = match vfs.open(&path, &VfsOpenOptions::read_only()) {
            Ok(file) => file,
            Err(contextra_types::ContextraError::NotFound(_)) => return Ok(false),
            Err(contextra_types::ContextraError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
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
    })
    .await
    .map_err(|e| {
        contextra_types::ContextraError::Storage(format!("Journal-Versionsprüfung: {e}").into())
    })?
}
