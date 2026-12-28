//! WAL-Segment-Rotation, Pre-Warming, Hintergrund-Vornullung und Batch-Schreibpfad (`D-176`, `B-544`, `B-548`, `S-05`).

use super::{release_reserve, WalWriterActorCtx};
use contextra_types::{ContextraError, DurabilityMode, PoisonCauseKind, Result};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const WAL_PREZERO_CHUNK_BYTES: u64 = 1024 * 1024;
/// 4 KiB statt 64 KiB, damit unter Linux >= 6.16 (`ext4` Large Folios) kein 64-KiB-Folio
/// je Commit als schmutzig abgerechnet wird (`B-544`, `D-208`).
const WAL_ZERO_BUF_BYTES: usize = 4 * 1024;

/// Wo eine Vornullung im Hintergrund gescheitert ist.
#[derive(Debug)]
pub(super) enum PrezeroError {
    /// Öffnen oder Schreiben: Nichts Zugesichertes betroffen, der Commit-Pfad füllt selbst vor
    /// und meldet den Fehler dort.
    Write(std::io::Error),
    /// `fsync`: Der Kernel meldet einen Write-back-Fehler nur einmal; der Store wird vergiftet
    /// (fsyncgate).
    Sync(std::io::Error),
}

/// Ergebnis der Hintergrund-Vornullung.
pub(super) type PrezeroHandle = tokio::task::JoinHandle<std::result::Result<(), PrezeroError>>;

pub(super) type PrewarmHandle = tokio::task::JoinHandle<
    std::result::Result<(Arc<dyn contextra_ports::VfsFile>, u64), PrezeroError>,
>;

/// Verdrängt synchronisierte Seiten in `[from, to)` per `fadvise(DONTNEED)` aus dem Page-Cache
/// (`B-548`). Angebrochene Seiten am Rand lässt der Kernel stehen.
fn advise_written(file: &dyn contextra_ports::VfsFile, from: u64, to: u64) {
    if from >= to {
        return;
    }
    if let Err(e) = file.advise_dontneed(from, to - from) {
        tracing::debug!("fadvise(dontneed) after prezero failed: {e}");
    }
}

/// Nullt `[from, target)` vor, synchronisiert und gibt die Seiten frei ([`advise_written`]).
pub(super) fn prezero_sync_and_advise(
    file: &dyn contextra_ports::VfsFile,
    from: u64,
    target: u64,
) -> std::result::Result<(), PrezeroError> {
    prezero(file, from, target).map_err(PrezeroError::Write)?;
    crate::io_seam::sync_written(file, true).map_err(PrezeroError::Sync)?;
    advise_written(file, from, target);
    Ok(())
}

impl WalWriterActorCtx {
    /// Startet im Hintergrund das Pre-Warming (Öffnen, 4-KiB-Prezero, `sync_all` + `sync_dir`)
    /// für das nächste WAL-Segment, sobald das aktive Segment zur Hälfte gefüllt ist (`B-544`).
    pub(super) fn maybe_spawn_prewarm(&mut self) {
        if self.durability_mode == DurabilityMode::MemoryOnly
            || !self.header_written
            || self.next_prewarmed.is_some()
            || self.seg_offset < self.max_segment_bytes / 2
            || self.is_poisoned()
        {
            return;
        }
        let Some(next_id) = self.seg_id.checked_add(1) else {
            return;
        };
        let next_path = self.data_dir.join(format!("wal_{:06}.wal", next_id));
        let target = WAL_PREZERO_CHUNK_BYTES.min(self.max_segment_bytes);
        let io = self.io.clone();
        let data_dir = self.data_dir.clone();
        let handle = self
            .spawner
            .spawn_blocking(move || prewarm_segment_sync(&io, &data_dir, &next_path, target));
        self.next_prewarmed = Some((next_id, handle));
    }

    /// S-05: Startet im Hintergrund die Vornullung des nächsten 1-MiB-Blocks im aktiven
    /// Segment, sobald der vorbereitete Bereich zu mindestens 50 % gefüllt ist.
    pub(super) fn maybe_spawn_bg_prezero(&mut self) {
        if self.durability_mode == DurabilityMode::MemoryOnly
            || self.is_poisoned()
            || self.bg_prezero.is_some()
            || self.preallocated_len == 0
            || self.preallocated_len >= self.max_segment_bytes
        {
            return;
        }
        let threshold = self
            .preallocated_len
            .saturating_sub(WAL_PREZERO_CHUNK_BYTES / 2);
        if self.seg_offset < threshold {
            return;
        }
        if self.seg_file.is_none() {
            return;
        }
        let from = self.preallocated_len;
        let target = from
            .saturating_add(WAL_PREZERO_CHUNK_BYTES)
            .min(self.max_segment_bytes);
        if target <= from {
            return;
        }
        let seg_id = self.seg_id;
        let io = self.io.clone();
        let path = self.seg_path.clone();
        let handle = self
            .spawner
            .spawn_blocking(move || prezero_active_segment_sync(&io, &path, from, target));
        self.bg_prezero = Some((seg_id, target, handle));
    }

    /// Übernimmt eine fertige (oder bei `wait == true` laufende) Hintergrund-Vornullung.
    pub(super) async fn poll_bg_prezero(&mut self, wait: bool) {
        let should_take = match self.bg_prezero.as_ref() {
            Some((_, _, h)) => wait || h.is_finished(),
            None => false,
        };
        if !should_take {
            return;
        }
        if let Some((seg_id, target, handle)) = self.bg_prezero.take() {
            if self.settle_prezero(handle.await).is_some() && seg_id == self.seg_id {
                self.preallocated_len = self.preallocated_len.max(target);
                self.synced_prealloc = self.synced_prealloc.max(target);
            }
        }
    }

    /// Wertet eine Hintergrund-Vornullung aus. Ein gescheiterter `fsync` (oder eine
    /// abgebrochene Task mit ungewissem Ausgang) vergiftet den Store.
    fn settle_prezero<T>(
        &self,
        joined: std::result::Result<std::result::Result<T, PrezeroError>, tokio::task::JoinError>,
    ) -> Option<T> {
        match joined {
            Ok(Ok(value)) => Some(value),
            Ok(Err(PrezeroError::Write(error))) => {
                tracing::warn!(%error, "WAL-Vornullung gescheitert, Commit-Pfad füllt selbst vor");
                None
            }
            Ok(Err(PrezeroError::Sync(error))) => {
                tracing::error!(%error, "fsync der WAL-Vornullung gescheitert");
                self.poison(PoisonCauseKind::FsyncFailed);
                None
            }
            Err(error) => {
                tracing::error!(%error, "WAL-Vornullung abgebrochen");
                self.poison(PoisonCauseKind::FsyncFailed);
                None
            }
        }
    }

    /// Rotiert bei Segment-Größenlimit oder `frame_counter == u32::MAX` (`I-13`).
    pub(super) async fn prepare_segment_rotation(&mut self) -> Option<PathBuf> {
        // Vorabgefüllt, aber ohne Header: weiterverwenden. Sonst bliebe hinter dem neuen
        // Segment ein unbeschriebenes zurück, das die Recovery als Korruption wertet.
        if !self.header_written && self.preallocated_len > 0 {
            return None;
        }
        // Vornullung des alten und Pre-Warming des neuen Segments beenden. Meldet eine davon
        // einen gescheiterten `fsync`, ist der Store vergiftet: Ein weiterer `fsync` könnte
        // Erfolg für Seiten melden, die der Kernel schon verworfen hat.
        self.poll_bg_prezero(true).await;
        let prewarmed = match self.next_prewarmed.take() {
            Some((id, handle)) => self.settle_prezero(handle.await).map(|ready| (id, ready)),
            None => None,
        };
        if self.is_poisoned() {
            return None;
        }
        // Vor jeder Änderung: Mit dem alten Präfix und Zähler 0 wiederholten sich Nonces.
        let mut boot_random = [0u8; 8];
        if let Err(error) = self.entropy.fill_key_bytes(&mut boot_random) {
            tracing::error!(%error, "kein Zufall für das neue WAL-Segment");
            self.poison(PoisonCauseKind::WriteFailed);
            return None;
        }
        let old = if self.header_written {
            Some(self.seg_path.clone())
        } else {
            None
        };
        self.seg_id = self.seg_id.saturating_add(1);
        self.seg_path = self.data_dir.join(format!("wal_{:06}.wal", self.seg_id));
        self.seg_offset = 0;
        self.durable_to = 0;
        self.preallocated_len = 0;
        self.synced_prealloc = 0;
        self.header_written = false;
        // Das alte Handle wird hier geschlossen. Im Modus `Synced` ist jeder Batch bereits per
        // `fsync` dauerhaft, ein weiteres `fsync` entfällt (`R-4`). In `Buffered` bliebe das
        // abgelöste Segment sonst ungesynct: Nach Stromausfall fehlte es ganz oder teilweise,
        // der Nachfolger aber hätte Frames (`B-526`). Darum einmal `fsync` samt Verzeichnis.
        if self.durability_mode == DurabilityMode::Buffered {
            if let Some(file) = self.seg_file.as_ref() {
                let failed = match crate::io_seam::sync_written(file.as_ref(), true) {
                    Ok(()) => self
                        .io
                        .vfs()
                        .sync_dir(&self.data_dir)
                        .err()
                        .map(|e| e.to_string()),
                    Err(e) => Some(e.to_string()),
                };
                if let Some(err) = failed {
                    tracing::error!(error = %err, "abgelöstes WAL-Segment nicht dauerhaft (Buffered)");
                    self.poison(PoisonCauseKind::FsyncFailed);
                }
            }
        }
        self.seg_file = None;
        if let Some((id, (file, prealloc_len))) = prewarmed {
            if id == self.seg_id {
                self.seg_file = Some(file);
                self.preallocated_len = prealloc_len;
                self.synced_prealloc = prealloc_len;
            }
        }
        self.frame_counter = 0;
        self.boot_random = boot_random;
        old
    }

    /// Füllt das aktive Segment so weit vor, dass `bound` Byte hineinpassen, bevor eine
    /// Anfrage den Zustand verändert (`D-176`). `ENOSPC` ist so ein eindeutiges Nein.
    async fn prefill_wal(&mut self, bound: u64) -> std::io::Result<()> {
        let start = if self.header_written {
            self.seg_offset
        } else {
            crate::wal::mfw5::MFW5_HEADER_LEN as u64
        };
        let need = start.saturating_add(bound);
        if need <= self.preallocated_len {
            return Ok(());
        }
        // Eine laufende Vornullung schreibt Nullen ab `preallocated_len`. Liefe sie neben dieser
        // Vorabfüllung weiter, überschriebe sie womöglich Frames, die danach dort landen.
        self.poll_bg_prezero(true).await;
        if need <= self.preallocated_len || self.is_poisoned() {
            return Ok(());
        }
        let target = prefill_target(self.preallocated_len, need, self.max_segment_bytes);
        let (io, path) = (self.io.clone(), self.seg_path.clone());
        let (cached, from) = (self.seg_file.take(), self.preallocated_len);
        let file = self
            .spawner
            .spawn_blocking(move || prefill_wal_sync(&io, &path, cached, from, target))
            .await
            .map_err(std::io::Error::other)??;
        self.seg_file = Some(file);
        self.preallocated_len = target;
        Ok(())
    }

    /// Entfernt ein Segment, dessen Vorabfüllung vor dem Header gescheitert ist.
    fn discard_unwritten_segment(&mut self) -> Result<()> {
        if self.header_written {
            return Ok(());
        }
        self.seg_file = None;
        self.preallocated_len = 0;
        self.synced_prealloc = 0;
        if self.io.vfs().exists(&self.seg_path)? {
            self.io.vfs().remove_file(&self.seg_path)?;
            self.io.vfs().sync_dir(&self.data_dir)?;
        }
        Ok(())
    }

    /// Schafft Platz für die Gruppe oder liefert die Absage an alle. Ohne Reserve bleibt es
    /// beim bisherigen Verhalten (`ENOSPC` beim Schreiben vergiftet).
    pub(super) async fn ensure_wal_space(&mut self, bound: u64) -> Result<()> {
        if !self.reserve.enabled()
            || self.durability_mode == DurabilityMode::MemoryOnly
            || self.is_poisoned()
        {
            return Ok(());
        }
        let mut result = self.prefill_wal(bound).await;
        if matches!(&result, Err(e) if crate::lsm::ops::compaction::is_enospc_io(e)) {
            self.read_only_degraded.store(true, Ordering::Release);
            tracing::warn!("WAL-ENOSPC: Store wechselt auf ReadOnlyDegraded (D-176)");
            release_reserve(&self.reserve).await;
            // Mit dem freigegebenen Platz laufen reine Löschungen weiter.
            result = self.prefill_wal(bound).await;
        }
        let Err(error) = result else {
            return Ok(());
        };
        let discarded = self.discard_unwritten_segment();
        if crate::lsm::ops::compaction::is_enospc_io(&error) && discarded.is_ok() {
            return Err(ContextraError::ReadOnlyDegraded);
        }
        tracing::error!(%error, ?discarded, "WAL-Vorabfüllung gescheitert");
        self.poison(PoisonCauseKind::WriteFailed);
        Err(ContextraError::Poisoned {
            cause: PoisonCauseKind::WriteFailed,
        })
    }
}

/// Synchroner Kern für das Pre-Warming des nächsten WAL-Segments (`0 tokio`, `M-4c`).
fn prewarm_segment_sync(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    next_path: &std::path::Path,
    target: u64,
) -> std::result::Result<(Arc<dyn contextra_ports::VfsFile>, u64), PrezeroError> {
    let file = open_segment(io, next_path).map_err(|e| PrezeroError::Write(into_io(e)))?;
    prezero_sync_and_advise(file.as_ref(), 0, target)?;
    io.vfs()
        .sync_dir(data_dir)
        .map_err(|e| PrezeroError::Sync(into_io(e)))?;
    io.write_stats()
        .record_write(crate::io_seam::IoWriteCategory::Wal, target);
    io.write_stats().record_sync_written(true);
    io.write_stats().record_sync_dir();
    Ok((file, target))
}

/// Synchroner Kern für die Hintergrund-Vornullung des aktiven Segments (`0 tokio`, `M-4c`).
///
/// Öffnet ein eigenes Handle: Linux meldet einen Write-back-Fehler je geöffneter Datei nur
/// einmal. Über ein geteiltes Handle nähme dieser `fsync` dem Commit den Fehler weg.
fn prezero_active_segment_sync(
    io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
    from: u64,
    target: u64,
) -> std::result::Result<(), PrezeroError> {
    let file = open_segment(io, path).map_err(|e| PrezeroError::Write(into_io(e)))?;
    prezero_sync_and_advise(file.as_ref(), from, target)?;
    io.write_stats().record_write(
        crate::io_seam::IoWriteCategory::Wal,
        target.saturating_sub(from),
    );
    io.write_stats().record_sync_written(true);
    Ok(())
}

/// Synchroner Kern für das Inline-Vorabfüllen eines aktiven Segments (`0 tokio`, `M-4c`).
fn prefill_wal_sync(
    io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
    cached: Option<Arc<dyn contextra_ports::VfsFile>>,
    from: u64,
    target: u64,
) -> std::io::Result<Arc<dyn contextra_ports::VfsFile>> {
    let file = match cached {
        Some(file) => file,
        None => open_segment(io, path).map_err(into_io)?,
    };
    prezero(file.as_ref(), from, target)?;
    io.write_stats().record_wal_inline_prezero();
    io.write_stats().record_write(
        crate::io_seam::IoWriteCategory::Wal,
        target.saturating_sub(from),
    );
    Ok(file)
}

fn into_io(error: ContextraError) -> std::io::Error {
    match error {
        ContextraError::Io(error) => error,
        other => std::io::Error::other(other.to_string()),
    }
}

fn open_segment(
    io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
) -> Result<Arc<dyn contextra_ports::VfsFile>> {
    if let Some(parent) = path.parent() {
        io.vfs().create_dir_all(parent)?;
    }
    let opts = contextra_ports::VfsOpenOptions::write_create();
    Ok(Arc::from(io.vfs().open(path, &opts)?))
}

/// Ziel der Vorabfüllung: mindestens ein Block mehr, höchstens bis zur Segmentgrenze.
fn prefill_target(preallocated: u64, need: u64, max_segment: u64) -> u64 {
    need.max(preallocated.saturating_add(WAL_PREZERO_CHUNK_BYTES))
        .min(max_segment.max(need))
}

/// Schreibt explizite Nullen in `[from, to)`.
fn prezero(file: &dyn contextra_ports::VfsFile, from: u64, to: u64) -> std::io::Result<()> {
    let zeros = [0u8; WAL_ZERO_BUF_BYTES];
    let mut pos = from;
    while pos < to {
        let want = usize::try_from((to - pos).min(WAL_ZERO_BUF_BYTES as u64))
            .unwrap_or(WAL_ZERO_BUF_BYTES);
        let n = file.write_at(zeros.get(..want).unwrap_or(&zeros), pos)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        pos = pos.saturating_add(n as u64);
    }
    Ok(())
}

/// Steuerdaten für [`write_wal_batch`] (Fehlerinjektion und `fsync`-Bedarf).
pub(super) struct WalBatchWrite {
    pub(super) do_sync: bool,
    pub(super) need_header: bool,
    pub(super) preallocated_len: u64,
    pub(super) synced_prealloc: u64,
    pub(super) max_segment_bytes: u64,
    pub(super) torn_write: Option<usize>,
    pub(super) injected_sync_errno: Option<i32>,
}

/// Schreibt einen kodierten Batch ab `offset` in das aktive Segment (`I-1`, `I-STO-11`, `SPEC-HO B4`).
///
/// Öffnet das Segment nur, wenn `cached` leer ist (erster Batch im Segment oder nach
/// einem Fehler), und liefert das Handle samt neuer Vorabfüll-Länge zurück. Neue
/// Segmente werden schrittweise mit expliziten Nullbytes (ohne `fallocate`) vorab befüllt;
/// innerhalb des vorab gefüllten Bereichs genügt `sync_data`, bei Dateiwachstum `sync_all`.
pub(super) fn write_wal_batch(
    io: &crate::io_seam::StoreIo,
    seg_path: &std::path::Path,
    cached: Option<Arc<dyn contextra_ports::VfsFile>>,
    bytes: &[u8],
    offset: u64,
    ctl: WalBatchWrite,
) -> std::result::Result<(Arc<dyn contextra_ports::VfsFile>, u64), (PoisonCauseKind, String)> {
    let write_failed = |what: &str, e: &dyn std::fmt::Display| {
        (PoisonCauseKind::WriteFailed, format!("{what}: {e}"))
    };
    let file: Arc<dyn contextra_ports::VfsFile> = match cached {
        Some(file) => file,
        None => {
            if let Some(parent) = seg_path.parent() {
                io.vfs()
                    .create_dir_all(parent)
                    .map_err(|e| write_failed("create wal dir failed", &e))?;
            }
            let opts = contextra_ports::VfsOpenOptions::write_create();
            Arc::from(
                io.vfs()
                    .open(seg_path, &opts)
                    .map_err(|e| write_failed("open wal failed", &e))?,
            )
        }
    };
    let write_all_at = |slice: &[u8], base: u64| {
        crate::io_seam::write_all_at(file.as_ref(), slice, base)
            .map_err(|e| write_failed("write wal failed", &e))
    };
    if let Some(limit) = ctl.torn_write {
        let prefix_len = limit.min(bytes.len());
        if let Some(slice) = bytes.get(..prefix_len) {
            write_all_at(slice, offset)?;
        }
        return Err((
            PoisonCauseKind::WriteFailed,
            format!("WAL torn write injected at {prefix_len} bytes"),
        ));
    }
    let write_end = offset.saturating_add(bytes.len() as u64);
    let new_prealloc = if write_end > ctl.preallocated_len {
        let target = prefill_target(ctl.preallocated_len, write_end, ctl.max_segment_bytes);
        // S-05: Zähle jeden synchronen Inline-Prezero-Rückfall auf dem Commit-Pfad.
        io.write_stats().record_wal_inline_prezero();
        prezero(file.as_ref(), ctl.preallocated_len, target)
            .map_err(|e| write_failed("write wal failed", &e))?;
        io.write_stats().record_write(
            crate::io_seam::IoWriteCategory::Wal,
            target.saturating_sub(ctl.preallocated_len),
        );
        target
    } else {
        ctl.preallocated_len
    };
    let grew = new_prealloc > ctl.synced_prealloc;
    write_all_at(bytes, offset)?;
    io.write_stats().record_write(
        crate::io_seam::IoWriteCategory::Wal,
        u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    );
    if ctl.do_sync {
        if let Some(errno) = ctl.injected_sync_errno {
            return Err((
                PoisonCauseKind::FsyncFailed,
                format!("WAL fsync failed (injected errno {errno})"),
            ));
        }
        crate::io_seam::sync_written(file.as_ref(), grew).map_err(|e| {
            (
                PoisonCauseKind::FsyncFailed,
                format!("WAL fsync failed: {e}"),
            )
        })?;
        io.write_stats().record_sync_written(grew);
        advise_written(
            file.as_ref(),
            write_end.max(ctl.synced_prealloc),
            new_prealloc,
        );
        if ctl.need_header {
            if let Some(parent) = seg_path.parent() {
                io.vfs().sync_dir(parent).map_err(|e| {
                    (
                        PoisonCauseKind::FsyncFailed,
                        format!("WAL sync_dir failed: {e}"),
                    )
                })?;
            }
        }
    }
    Ok((file, new_prealloc))
}
