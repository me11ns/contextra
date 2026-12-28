//! # MemTable-Flush-Mechanismus (Ring 1)
//!
//! Schreibt volle MemTables als neue L0-SSTables asynchron auf Platte.

use super::*;
use contextra_types::{ContextraError, Result};
use std::sync::Arc;

impl LsmStorage {
    pub async fn force_flush(&self) -> Result<()> {
        self.flush().await
    }

    /// Führt zu lange Segmentketten sofort zusammen (derselbe Pfad wie der Hintergrund-Job).
    /// Liefert die Zahl ersetzter Fenster. Für Tests und Wartung.
    #[doc(hidden)]
    pub async fn force_segment_merge(&self) -> Result<u64> {
        crate::lsm::ops::segment_merge::merge_pass(
            &self.flush_ctx,
            &self.lifetime.spawner().cancel_token(),
        )
        .await
    }

    /// Pausiert bzw. startet den Merge-Job (Test-Naht für `T-FLUSH-2`).
    #[doc(hidden)]
    pub fn set_segment_merge_paused(&self, paused: bool) {
        self.flush_ctx.merge.set_paused(paused);
    }

    /// Anzahl ersetzter Merge-Fenster seit dem Start (Zähler für `T-FLUSH-2`).
    #[doc(hidden)]
    pub fn merged_segment_windows(&self) -> u64 {
        self.flush_ctx.merge.merged_windows()
    }

    /// Fehlgeschlagene Merge-Läufe seit dem Start (Fehler werden nicht verschluckt, `Q8`).
    #[doc(hidden)]
    pub fn failed_segment_merges(&self) -> u64 {
        self.flush_ctx.merge.failed_passes()
    }

    /// Evaluates whether compaction should run and performs it if needed.
    /// Uses the persistent CompactionEngine instance to maintain a stable counter
    /// across calls, preventing SSTable filename collisions (audit H-3).
    #[doc(hidden)]
    pub async fn maybe_compact(&self) -> Result<bool> {
        // ST-06: nach Poison keine Änderung am Verzeichnis mehr.
        self.pipeline.ensure_unpoisoned()?;
        let res = self
            .compaction_engine
            .maybe_compact(&self.sstables, &self.config.path)
            .await;
        self.degrade_on_enospc(res).await
    }

    async fn degrade_on_enospc(&self, res: Result<bool>) -> Result<bool> {
        if let Err(ref err) = res {
            if crate::lsm::ops::compaction::is_enospc_error(err) {
                self.pipeline.set_read_only_degraded(true).await;
                return Err(contextra_types::ContextraError::ReadOnlyDegraded);
            }
        }
        res
    }

    /// Ein Durchlauf der Löschfrist (`INV-DELETE-5`): flusht eine MemTable, die die halbe Frist
    /// alt ist, und verdichtet, was überfällig ist.
    ///
    /// `Ok` heißt: Keine Tabelle trägt eine überfällige Löschung, und keine abgelöste Datei
    /// wartet mehr auf ihr Entfernen (`L-4`). [`LsmStorage::close`] prüft dasselbe.
    ///
    /// # Errors
    /// Flush- und Verdichtungsfehler. [`ContextraError::Conflict`], wenn ein Rest bleibt:
    /// gescheitertes Entfernen, Sicherungs-Lease oder Lese-Snapshot unter dem Grabstein.
    pub async fn run_deadline_maintenance(&self) -> Result<()> {
        self.pipeline.ensure_unpoisoned()?;
        flush_overdue(&self.flush_ctx, self.config.compaction.tombstone_deadline).await?;
        // Ein gerade laufender Flush merkt sein versiegeltes WAL erst am Ende zum Entfernen vor.
        crate::lsm::lock_order::operation(async {
            drop(self.flush_ctx.deps.flush_mutex.lock().await);
        })
        .await;
        self.compact_overdue().await?;
        self.ensure_no_remnants().await
    }

    pub(super) async fn compact_overdue(&self) -> Result<()> {
        // Beschränkt, falls ein Merge eine Altfassung behalten muss (`MergeOperator`-Fehler).
        for _ in 0..DEADLINE_PASSES {
            self.pipeline.ensure_unpoisoned()?;
            let res = self
                .compaction_engine
                .compact_expired(&self.sstables, &self.config.path)
                .await;
            if !self.degrade_on_enospc(res).await? {
                break;
            }
        }
        Ok(())
    }

    /// Kein Erfolg, solange gelöschte Daten über die Frist hinaus auf der Platte liegen (`L-4`,
    /// `L-5`). Welche abgelöste Datei solche enthält, ist nicht bekannt; jede zählt.
    pub(super) async fn ensure_no_remnants(&self) -> Result<()> {
        let outstanding_files = self
            .erasure
            .pending_ref()
            .drain_and_count_left()
            .await
            .map_err(ContextraError::from)?;
        if outstanding_files > 0 {
            return Err(contextra_types::ErasureError::PendingUnlink { outstanding_files }.into());
        }
        let overdue = self
            .compaction_engine
            .overdue_tables(&self.sstables.read().await);
        if overdue > 0 {
            return Err(ContextraError::Conflict(
                format!(
                    "deletion deadline not met: {overdue} table(s) still hold overdue \
                     deletions (held by a read snapshot)"
                )
                .into(),
            ));
        }
        Ok(())
    }
}

/// Höchstzahl der Fristverdichtungen je Durchlauf.
const DEADLINE_PASSES: usize = 4;

/// Untergrenze des Fristtakts; `check_interval = 0` darf den Store nicht heißlaufen lassen.
const DEADLINE_TICK_MIN: std::time::Duration = std::time::Duration::from_millis(10);

/// Anteil der Frist, um den der Zeitstand im `MANIFEST` höchstens hinterherläuft.
const CLOCK_HEARTBEAT_FRACTION: u32 = 24;

/// Flusht, wenn die älteste MemTable die halbe Frist erreicht hat. Die zweite Hälfte bleibt der
/// Verdichtung.
async fn flush_overdue(
    ctx: &crate::lsm::ops::compaction::FlushCtx,
    deadline: std::time::Duration,
) -> Result<()> {
    let born = {
        let state = ctx.deps.state.read().await;
        state
            .immutable_memtables
            .iter()
            .chain(std::iter::once(&state.memtable))
            .filter(|mt| mt.size() > 0)
            .map(|mt| mt.born_ms())
            .filter(|ms| *ms != 0)
            .min()
    };
    let half = u64::try_from((deadline / 2).as_millis()).unwrap_or(u64::MAX);
    let now = ctx.deps.manifest.deadline_clock().now_unix_ms();
    match born {
        Some(born) if now >= born.saturating_add(half) => {
            crate::lsm::ops::compaction::flush(ctx).await
        }
        _ => Ok(()),
    }
}

/// Hält den Zeitstand im `MANIFEST` aktuell: Ohne ihn begänne die Frist nach einem Absturz oder
/// bei zurückgestellter Uhr wieder beim letzten Schreibvorgang (`INV-CLOCK-1`).
async fn persist_clock(
    ctx: &crate::lsm::ops::compaction::FlushCtx,
    deadline: std::time::Duration,
) -> Result<()> {
    let step = u64::try_from((deadline / CLOCK_HEARTBEAT_FRACTION).as_millis()).unwrap_or(u64::MAX);
    let manifest = &ctx.deps.manifest;
    let now = manifest.deadline_clock().now_unix_ms();
    if now < manifest.state().clock_hwm_unix_ms().saturating_add(step) {
        return Ok(());
    }
    crate::lsm::lock_order::operation(async {
        let _catalog = ctx.deps.catalog_mutex.lock().await;
        manifest
            .publish(crate::manifest::ManifestEdit::default())
            .await
    })
    .await
}

/// Takt der Löschfrist (`B-593`): läuft auch, wenn niemand schreibt.
pub(crate) async fn run_deadline_loop(
    ctx: crate::lsm::ops::compaction::FlushCtx,
    interval: std::time::Duration,
    deadline: std::time::Duration,
    cancel: tokio_util::sync::CancellationToken,
) {
    let interval = interval.max(DEADLINE_TICK_MIN);
    while !cancel.is_cancelled() && !ctx.deps.pipeline.is_poisoned() {
        // Ein laufender Flush wird nie mitten im Schreiben abgebrochen.
        if let Err(error) = flush_overdue(&ctx, deadline).await {
            tracing::error!(%error, "Frist-Flush fehlgeschlagen, neuer Versuch im nächsten Takt");
        }
        if let Err(error) = persist_clock(&ctx, deadline).await {
            tracing::warn!(%error, "Zeitstand nicht festgehalten");
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(interval) => {}
        }
    }
}

/// Untere und obere Grenze des Backoffs nach einem fehlgeschlagenen Auto-Flush (ST-18).
const FLUSH_BACKOFF_MIN: std::time::Duration = std::time::Duration::from_millis(10);
const FLUSH_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// Prüfabstand für die Rückkehr aus `ReadOnlyDegraded` (SPEC §9.1).
const SPACE_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Hebt `ReadOnlyDegraded` auf, sobald wieder `required_free` Bytes frei sind (`SB-33`).
///
/// Ein fehlgeschlagener Abfrageaufruf lässt den Zustand bestehen. Die Schwelle ist eine
/// Vorhersage: Reicht der Platz doch nicht, setzt der nächste Flush den Zustand erneut.
pub(crate) async fn run_space_recovery(
    pipeline: crate::lsm::actor::Mfw5PipelineHandle,
    free_space: Arc<crate::io_seam::FreeSpaceProbe>,
    data_dir: std::path::PathBuf,
    required_free: u64,
    reserve: Arc<crate::lsm::reserve::EraseReserve>,
    flush_notify: Arc<tokio::sync::Notify>,
    cancel: tokio_util::sync::CancellationToken,
) {
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(SPACE_CHECK_INTERVAL) => {}
        }
        if !pipeline.is_read_only_degraded() || pipeline.is_poisoned() {
            continue;
        }
        match free_space(&data_dir) {
            Ok(free) if free >= required_free => {
                // Erst die Reserve wiederherstellen, dann Writes annehmen.
                let filling = Arc::clone(&reserve);
                match tokio::task::spawn_blocking(move || filling.refill()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "RESERVE nicht anlegbar, Store bleibt read-only");
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "RESERVE-Task abgebrochen");
                        continue;
                    }
                }
                tracing::info!(free, required_free, "Wieder Platz, Store nimmt Writes an");
                pipeline.set_read_only_degraded(false).await;
                flush_notify.notify_one();
            }
            Ok(free) => tracing::debug!(free, required_free, "Store bleibt read-only"),
            Err(error) => tracing::warn!(%error, "Freier Platz nicht abfragbar"),
        }
    }
}

/// Hintergrund-Flush (ST-18): wartet auf das Signal des Appliers und schreibt die MemTable.
///
/// Läuft ausschließlich über den `StoreSpawner` und endet mit dessen `CancellationToken`.
/// Ein laufender Flush wird nie mitten im Schreiben abgebrochen; nur das Warten ist
/// abbrechbar. Fehler werden nicht verschluckt:
/// - `ReadOnlyDegraded` (z. B. ENOSPC) und Poison: der Store nimmt keine Schreiber mehr an,
///   die Schleife endet; der Zustand bleibt über `health()` sichtbar.
/// - sonstige Fehler: `health = FlushFailing`, protokollieren, begrenzter verdoppelnder
///   Backoff, dann neuer Versuch. Erfolg löscht das Flush-Bit in `health`.
pub(crate) async fn run_flush_loop(
    ctx: crate::lsm::ops::compaction::FlushCtx,
    notify: Arc<tokio::sync::Notify>,
    health: Arc<super::health::HealthState>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let mut backoff = FLUSH_BACKOFF_MIN;
    let mut retry_pending = false;
    loop {
        if !retry_pending {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = notify.notified() => {}
            }
        }
        if cancel.is_cancelled() {
            return;
        }
        match crate::lsm::ops::compaction::flush(&ctx).await {
            Ok(()) => {
                health.set_flush_failing(false);
                backoff = FLUSH_BACKOFF_MIN;
                retry_pending = false;
            }
            Err(ContextraError::ReadOnlyDegraded) => {
                tracing::error!("Auto-Flush: Store read-only (Platte voll)");
                // `run_space_recovery` weckt die Schleife, sobald wieder Platz ist.
                retry_pending = false;
            }
            Err(err) if ctx.deps.pipeline.is_poisoned() => {
                tracing::error!(error = %err, "Auto-Flush: Journal vergiftet, Schleife endet");
                return;
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    return;
                }
                health.set_flush_failing(true);
                tracing::error!(error = %err, ?backoff, "Auto-Flush fehlgeschlagen, neuer Versuch");
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = backoff.saturating_mul(2).min(FLUSH_BACKOFF_MAX);
                retry_pending = true;
            }
        }
    }
}

/// Merkt versiegelte `MFW5`-WAL-Dateien nach erfolgreichem Commit zum Entfernen vor.
pub(crate) async fn cleanup_sealed_wals(
    sealed_wal_paths: &Arc<tokio::sync::Mutex<Vec<std::path::PathBuf>>>,
    pending_delete: &Arc<crate::erasure::pending::PendingDelete>,
) {
    let mut guard = sealed_wal_paths.lock().await;
    if guard.is_empty() {
        return;
    }
    let to_remove: Vec<std::path::PathBuf> = guard.drain(..).collect();
    // Lock vor Datei-I/O freigeben, damit `sealed_wal_paths` rein im RAM bleibt.
    drop(guard);
    if let Err(e) = pending_delete.remove_after_commit(&to_remove).await {
        tracing::warn!("Pending-delete for sealed MFW5 WALs deferred: {e}");
    }
}

/// Dateiklasse „abgeleitet“ (§3.1): vom Store aus Sichten erzeugt und jederzeit aus Manifest
/// plus WAL ersetzbar. Nur solche Dateien darf die Mengendifferenz löschen.
pub(crate) fn is_derived_file(name: &str) -> bool {
    let hnsw = name.starts_with("hnsw-") && name.ends_with(".bin");
    let segment = name.ends_with(".csg");
    // Altformat (`store_format` 6): kommt nur als Rest eines Abbruchs vor.
    let legacy_segment = name.ends_with(".vseg") || name.ends_with(".tseg");
    hnsw || segment || legacy_segment
}

/// Segment-Id aus `wal_<id>.wal`, sonst `None`.
fn wal_segment_id(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("wal_")?.strip_suffix(".wal")?;
    // Fremde Namen sind keine Fehler, nur keine WAL-Segmente.
    match digits.parse::<u32>() {
        Ok(id) if digits.bytes().all(|b| b.is_ascii_digit()) => Some(id),
        Ok(_) | Err(_) => None,
    }
}

/// Entscheidet, ob ein Verzeichniseintrag nach dem aktuellen Commit überholt ist.
fn is_obsolete_artifact(
    name: &str,
    keep: &std::collections::BTreeSet<String>,
    min_replay_seg_id: u32,
) -> bool {
    // WPS-05: Mengendifferenz „abgeleitete Dateien − Manifest-Referenzen“.
    let stale_artifact = is_derived_file(name) && !keep.contains(name);
    let stale_wal = wal_segment_id(name).is_some_and(|id| id < min_replay_seg_id);
    stale_artifact || stale_wal
}

/// Entfernt überholte abgeleitete Dateien (ST-14) und WAL-Segmente unter dem neuen
/// Checkpoint (ST-17, auch Reste früherer Läufe). Nur nach durablem Manifest aufrufen.
///
/// Arbeitet per Verzeichnis-Scan statt über eine Merkliste: Bleibt eine Datei nach einem
/// Fehler liegen (oder stammt sie aus einem Lauf vor einem Absturz), räumt der nächste
/// Flush sie mit ab. Gelöscht wird über `PendingDelete` (Liste, `remove`, `sync_dir`).
pub(crate) async fn cleanup_obsolete_artifacts(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    keep: &std::collections::BTreeSet<String>,
    min_replay_seg_id: u32,
    pending_delete: &crate::erasure::pending::PendingDelete,
) -> Result<()> {
    let obsolete: Vec<std::path::PathBuf> = io
        .read_dir(data_dir)
        .await?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| is_obsolete_artifact(name, keep, min_replay_seg_id))
        })
        .map(|path| data_dir.join(path.file_name().unwrap_or_default()))
        .collect();
    pending_delete
        .remove_after_commit(&obsolete)
        .await
        .map_err(|e| ContextraError::Storage(format!("artifact cleanup: {e}").into()))?;
    Ok(())
}
