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
        let overdue = self
            .compaction_engine
            .overdue_tables(&self.sstables.read().await);
        check_remnants_overdue(outstanding_files, overdue)
    }
}

/// Reine `0-tokio`-Prüfung, ob nach dem Fristlauf noch zu entfernende Dateien oder überfällige
/// Tabellen übrig sind (`L-4`, `L-5`).
pub(super) fn check_remnants_overdue(outstanding_files: usize, overdue: usize) -> Result<()> {
    if outstanding_files > 0 {
        return Err(contextra_types::ErasureError::PendingUnlink { outstanding_files }.into());
    }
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

/// Höchstzahl der Fristverdichtungen je Durchlauf.
const DEADLINE_PASSES: usize = 4;

/// Untergrenze des Fristtakts; `check_interval = 0` darf den Store nicht heißlaufen lassen.
const DEADLINE_TICK_MIN: std::time::Duration = std::time::Duration::from_millis(10);

/// Anteil der Frist, um den der Zeitstand im `MANIFEST` höchstens hinterherläuft.
const CLOCK_HEARTBEAT_FRACTION: u32 = 24;

/// Älteste Geburtszeit einer nicht-leeren MemTable (`0-tokio`, geteilt zwischen `async`-Pfad
/// und künftigem `MaintActor` in M-4c).
pub(super) fn oldest_memtable_born_ms(state: &super::guard::LsmState) -> Option<u64> {
    state
        .immutable_memtables
        .iter()
        .chain(std::iter::once(&state.memtable))
        .filter(|mt| mt.size() > 0)
        .map(|mt| mt.born_ms())
        .filter(|ms| *ms != 0)
        .min()
}

/// Entscheidet rein synchron, ob die älteste MemTable die halbe Löschfrist erreicht hat.
pub(super) fn is_memtable_overdue(
    born_ms: Option<u64>,
    now_ms: u64,
    deadline: std::time::Duration,
) -> bool {
    let half = u64::try_from((deadline / 2).as_millis()).unwrap_or(u64::MAX);
    matches!(born_ms, Some(born) if now_ms >= born.saturating_add(half))
}

/// Entscheidet rein synchron, ob der Zeitstand im `MANIFEST` fortgeschrieben werden muss.
pub(super) fn should_persist_clock(
    now_ms: u64,
    hwm_ms: u64,
    deadline: std::time::Duration,
) -> bool {
    let step = u64::try_from((deadline / CLOCK_HEARTBEAT_FRACTION).as_millis()).unwrap_or(u64::MAX);
    now_ms >= hwm_ms.saturating_add(step)
}

/// Begrenzt das Fristtakt-Intervall auf mindestens [`DEADLINE_TICK_MIN`].
pub(super) fn clamped_deadline_interval(interval: std::time::Duration) -> std::time::Duration {
    interval.max(DEADLINE_TICK_MIN)
}

/// Flusht, wenn die älteste MemTable die halbe Frist erreicht hat. Die zweite Hälfte bleibt der
/// Verdichtung.
async fn flush_overdue(
    ctx: &crate::lsm::ops::compaction::FlushCtx,
    deadline: std::time::Duration,
) -> Result<()> {
    let born = {
        let state = ctx.deps.state.read().await;
        oldest_memtable_born_ms(&state)
    };
    let now = ctx.deps.manifest.deadline_clock().now_unix_ms();
    if is_memtable_overdue(born, now, deadline) {
        crate::lsm::ops::compaction::flush(ctx).await
    } else {
        Ok(())
    }
}

/// Hält den Zeitstand im `MANIFEST` aktuell: Ohne ihn begänne die Frist nach einem Absturz oder
/// bei zurückgestellter Uhr wieder beim letzten Schreibvorgang (`INV-CLOCK-1`).
async fn persist_clock(
    ctx: &crate::lsm::ops::compaction::FlushCtx,
    deadline: std::time::Duration,
) -> Result<()> {
    let manifest = &ctx.deps.manifest;
    let now = manifest.deadline_clock().now_unix_ms();
    if !should_persist_clock(now, manifest.state().clock_hwm_unix_ms(), deadline) {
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
    let interval = clamped_deadline_interval(interval);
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

/// Synchroner `0-tokio`-Kern der Platzprüfung und `RESERVE`-Wiederherstellung (`SB-33`).
///
/// Liefert `true`, wenn wieder mindestens `required_free` Bytes frei waren und `RESERVE`
/// erfolgreich angelegt wurde; der Aufrufer hebt dann `ReadOnlyDegraded` auf und weckt den Flush.
pub(super) fn try_refill_space_recovery_sync(
    pipeline: &crate::lsm::actor::Mfw5PipelineHandle,
    free_space: &crate::io_seam::FreeSpaceProbe,
    data_dir: &std::path::Path,
    required_free: u64,
    reserve: &crate::lsm::reserve::EraseReserve,
) -> bool {
    if !pipeline.is_read_only_degraded() || pipeline.is_poisoned() {
        return false;
    }
    match free_space(data_dir) {
        Ok(free) if free >= required_free => {
            // Erst die Reserve wiederherstellen, dann Writes annehmen.
            match reserve.refill() {
                Ok(()) => {
                    tracing::info!(free, required_free, "Wieder Platz, Store nimmt Writes an");
                    true
                }
                Err(error) => {
                    tracing::warn!(%error, "RESERVE nicht anlegbar, Store bleibt read-only");
                    false
                }
            }
        }
        Ok(free) => {
            tracing::debug!(free, required_free, "Store bleibt read-only");
            false
        }
        Err(error) => {
            tracing::warn!(%error, "Freier Platz nicht abfragbar");
            false
        }
    }
}

/// Synchroner `0-tokio`-Warteloop für die `RESERVE`-Wiederherstellung (`SB-33`).
///
/// Nutzt [`crate::lifetime::SyncCancel`] und denselben [`try_refill_space_recovery_sync`]-Kern
/// wie [`run_space_recovery`].
#[allow(dead_code)] // Übergang bis M-4c (`MaintActor`).
pub(crate) fn run_space_recovery_sync(
    pipeline: &crate::lsm::actor::Mfw5PipelineHandle,
    free_space: &crate::io_seam::FreeSpaceProbe,
    data_dir: &std::path::Path,
    required_free: u64,
    reserve: &crate::lsm::reserve::EraseReserve,
    cancel: &crate::lifetime::SyncCancel,
    on_recovered: impl Fn(),
) {
    while !cancel.wait_timeout(SPACE_CHECK_INTERVAL) {
        if try_refill_space_recovery_sync(pipeline, free_space, data_dir, required_free, reserve) {
            on_recovered();
        }
    }
}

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
        let check_pipeline = pipeline.clone();
        let check_free = Arc::clone(&free_space);
        let check_dir = data_dir.clone();
        let filling = Arc::clone(&reserve);
        match tokio::task::spawn_blocking(move || {
            try_refill_space_recovery_sync(
                &check_pipeline,
                check_free.as_ref(),
                &check_dir,
                required_free,
                &filling,
            )
        })
        .await
        {
            Ok(true) => {
                pipeline.set_read_only_degraded(false).await;
                flush_notify.notify_one();
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "RESERVE-Task abgebrochen");
            }
        }
    }
}

/// Folgeaktion des Hintergrund-Flush nach einem Durchlauf (`0-tokio`, geteilt mit M-4c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlushOutcomeAction {
    /// Auf das nächste Flush-Signal warten.
    WaitNext,
    /// Nach begrenztem Backoff erneut flushen.
    RetryAfter(std::time::Duration),
    /// Schleife beenden (Journal vergiftet oder Abbruch angefordert).
    Stop,
}

/// Bewertet ein Flush-Ergebnis, aktualisiert `health` und den Backoff und liefert die Folgeaktion.
pub(super) fn classify_flush_result(
    res: &Result<()>,
    is_poisoned: bool,
    is_cancelled: bool,
    health: &super::health::HealthState,
    backoff: &mut std::time::Duration,
) -> FlushOutcomeAction {
    match res {
        Ok(()) => {
            health.set_flush_failing(false);
            *backoff = FLUSH_BACKOFF_MIN;
            FlushOutcomeAction::WaitNext
        }
        Err(ContextraError::ReadOnlyDegraded) => {
            tracing::error!("Auto-Flush: Store read-only (Platte voll)");
            // `run_space_recovery` weckt die Schleife, sobald wieder Platz ist.
            FlushOutcomeAction::WaitNext
        }
        Err(err) if is_poisoned => {
            tracing::error!(error = %err, "Auto-Flush: Journal vergiftet, Schleife endet");
            FlushOutcomeAction::Stop
        }
        Err(err) => {
            if is_cancelled {
                return FlushOutcomeAction::Stop;
            }
            health.set_flush_failing(true);
            let wait = *backoff;
            tracing::error!(error = %err, backoff = ?wait, "Auto-Flush fehlgeschlagen, neuer Versuch");
            *backoff = backoff.saturating_mul(2).min(FLUSH_BACKOFF_MAX);
            FlushOutcomeAction::RetryAfter(wait)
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
        let res = crate::lsm::ops::compaction::flush(&ctx).await;
        match classify_flush_result(
            &res,
            ctx.deps.pipeline.is_poisoned(),
            cancel.is_cancelled(),
            &health,
            &mut backoff,
        ) {
            FlushOutcomeAction::WaitNext => retry_pending = false,
            FlushOutcomeAction::Stop => return,
            FlushOutcomeAction::RetryAfter(wait) => {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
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

pub(crate) use crate::pending_delete::{cleanup_obsolete_artifacts, is_derived_file};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn is_memtable_overdue_respects_half_deadline_and_overflow() {
        let deadline = Duration::from_secs(10);
        assert!(!is_memtable_overdue(None, 100_000, deadline));
        assert!(!is_memtable_overdue(Some(1_000), 5_999, deadline));
        assert!(is_memtable_overdue(Some(1_000), 6_000, deadline));
        assert!(!is_memtable_overdue(
            Some(1_000),
            u64::MAX - 1,
            Duration::MAX
        ));
    }

    #[test]
    fn should_persist_clock_respects_heartbeat_fraction() {
        let deadline = Duration::from_secs(24);
        // 24 s / 24 = 1 s = 1000 ms
        assert!(!should_persist_clock(1_999, 1_000, deadline));
        assert!(should_persist_clock(2_000, 1_000, deadline));
        assert!(!should_persist_clock(u64::MAX - 1, 1, Duration::MAX));
    }

    #[test]
    fn clamped_deadline_interval_enforces_floor() {
        assert_eq!(clamped_deadline_interval(Duration::ZERO), DEADLINE_TICK_MIN);
        assert_eq!(
            clamped_deadline_interval(Duration::from_millis(5)),
            DEADLINE_TICK_MIN
        );
        assert_eq!(
            clamped_deadline_interval(Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn check_remnants_overdue_reports_files_and_tables() {
        assert!(check_remnants_overdue(0, 0).is_ok());
        let expected = ContextraError::from(contextra_types::ErasureError::PendingUnlink {
            outstanding_files: 2,
        });
        assert_eq!(
            check_remnants_overdue(2, 0).err().map(|e| e.to_string()),
            Some(expected.to_string())
        );
        assert!(matches!(
            check_remnants_overdue(0, 1),
            Err(ContextraError::Conflict(_))
        ));
    }

    #[test]
    fn classify_flush_result_handles_backoff_health_and_stop() {
        let health = super::super::health::HealthState::default();
        let mut backoff = FLUSH_BACKOFF_MIN;

        let err: Result<()> = Err(ContextraError::Storage("io".into()));
        assert_eq!(
            classify_flush_result(&err, false, false, &health, &mut backoff),
            FlushOutcomeAction::RetryAfter(FLUSH_BACKOFF_MIN)
        );
        assert_eq!(backoff, FLUSH_BACKOFF_MIN * 2);

        // Bis zur Obergrenze kappen.
        backoff = FLUSH_BACKOFF_MAX;
        assert_eq!(
            classify_flush_result(&err, false, false, &health, &mut backoff),
            FlushOutcomeAction::RetryAfter(FLUSH_BACKOFF_MAX)
        );
        assert_eq!(backoff, FLUSH_BACKOFF_MAX);

        // ReadOnlyDegraded wartet auf Space-Recovery.
        let ro: Result<()> = Err(ContextraError::ReadOnlyDegraded);
        assert_eq!(
            classify_flush_result(&ro, false, false, &health, &mut backoff),
            FlushOutcomeAction::WaitNext
        );

        // Poison oder Cancel beendet die Schleife.
        assert_eq!(
            classify_flush_result(&err, true, false, &health, &mut backoff),
            FlushOutcomeAction::Stop
        );
        assert_eq!(
            classify_flush_result(&err, false, true, &health, &mut backoff),
            FlushOutcomeAction::Stop
        );

        // Erfolg setzt Backoff zurück.
        let ok: Result<()> = Ok(());
        assert_eq!(
            classify_flush_result(&ok, false, false, &health, &mut backoff),
            FlushOutcomeAction::WaitNext
        );
        assert_eq!(backoff, FLUSH_BACKOFF_MIN);
    }
}
