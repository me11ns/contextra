//! # Kompaktierungs-Engine (Ring 1)
//!
//! Fuehrt das Zusammenfuehren ueberlappender SSTables durch und bereinigt alte Versionen.

use super::config::CompactionConfig;
use super::deadline::DeadlineClock;
use super::merge_operator::MergeOperator;
use super::retention::{KeyRetention, Retention, Step};
use super::selection::TombstoneAge;
use crate::catalog::state::ActiveGenerations;
use crate::manifest::history::{self, Drops};
use crate::manifest::v3::DurableFileWitness;
use crate::sstable::{BlockCache, SstableBuilder, SstableReader};
use crate::txn::SnapshotRegistry;
use crate::wal::KeyManager;
use contextra_ports::gate::ReadGate;
use contextra_ports::Vfs;
use contextra_types::{Result, TOMBSTONE_BIT};
use std::path::PathBuf;
use std::sync::Arc;
use tracing;

/// Erase-Filter der Compaction: G1-Gate plus aktuelle Collapse-Map (`D-34`).
type EraseFilter = (
    Arc<crate::gate::StoreGate>,
    Arc<parking_lot::RwLock<Arc<crate::erase_filter::CollapseMap>>>,
);

/// Feste Wartezeit zwischen zwei Backpressure- oder Critical-Pressure-Prüfungen.
const BACKPRESSURE_SLEEP: std::time::Duration = std::time::Duration::from_millis(50);

/// Prüft eine bereits ausgewertete Abbruchbedingung (`0-tokio`) und liefert den
/// einheitlichen Abbruchfehler für den jeweiligen Kompaktierungsabschnitt.
fn check_cancelled(cancelled: bool, phase: &'static str) -> Result<()> {
    if cancelled {
        return Err(contextra_types::ContextraError::Internal(
            format!("Compaction cancelled during {phase}").into(),
        ));
    }
    Ok(())
}

/// Liest das optionale Tokio-Abbruchtoken in einen `bool` für die `0-tokio`-Helfer.
fn is_cancel_requested(cancel_token: Option<&tokio_util::sync::CancellationToken>) -> bool {
    cancel_token.is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
}

/// Panikfreier Zugriff auf einen Merge-Eingabestrom (`source_idx` stammt aus dem Heap).
fn stream_at(
    streams: &mut [crate::sstable::SstableStream],
    idx: usize,
) -> Result<&mut crate::sstable::SstableStream> {
    streams.get_mut(idx).ok_or_else(|| {
        contextra_types::ContextraError::Internal(
            format!("compaction: invalid stream index {idx}").into(),
        )
    })
}

/// Löscht eine noch nicht ins Manifest übernommene Ausgabedatei beim `drop`.
pub(crate) struct OutputGuard {
    vfs: Arc<dyn Vfs>,
    path: PathBuf,
    armed: bool,
}

impl OutputGuard {
    pub(crate) fn new(vfs: Arc<dyn Vfs>, path: PathBuf) -> Self {
        Self {
            vfs,
            path,
            armed: true,
        }
    }

    pub(crate) fn commit(&mut self) {
        self.armed = false;
    }

    /// Trägt die Ausgabedatei mit `edit` ins `MANIFEST` ein.
    ///
    /// Gelöscht wird die Datei danach nur, wenn das `MANIFEST` sie sicher nicht nennt.
    /// Vergiftet der Aufruf das `MANIFEST`, kann es auf der Platte schon die neue Fassung sein,
    /// der die Eingaben fehlen. Die Datei bleibt dann liegen; nennt das `MANIFEST` sie beim
    /// nächsten Öffnen nicht, entfernt die Recovery sie.
    pub(crate) async fn commit_via(
        &mut self,
        manifest: &crate::manifest::Manifest,
        edit: crate::manifest::ManifestEdit,
    ) -> Result<()> {
        let was_poisoned = manifest.poison_cause().is_some();
        // Vor dem `await` entschärft: Auch ein verworfenes Future darf nicht löschen.
        self.armed = false;
        let published = manifest.publish(edit).await;
        if published.is_err() && (was_poisoned || manifest.poison_cause().is_none()) {
            self.armed = true;
        }
        published
    }
}

impl Drop for OutputGuard {
    fn drop(&mut self) {
        if self.armed && !matches!(self.vfs.exists(&self.path), Ok(false)) {
            if let Err(error) = self.vfs.remove_file(&self.path) {
                tracing::warn!(path = ?self.path, error = %error, "Failed to clean up uncommitted compaction output");
            }
        }
    }
}

/// Fertige Ausgabe eines Merges.
struct MergeOutput {
    /// Die Ausgabe trägt noch Grabsteine oder Altfassungen.
    stale: bool,
    /// Höchste verworfene Version je Bereich (ST-00b, `D-249`).
    drops: Drops,
    /// Die Ausgabe trägt Fassungen, die nur die Historie hält.
    held: bool,
    witness: DurableFileWitness,
}

/// Besitz aller Teile, die der Commit-Abschnitt einer Kompaktierung gemeinsam ändert.
struct CompactionCommit {
    catalog_guard: crate::locking::lock_order::Ranked<tokio::sync::OwnedMutexGuard<()>>,
    /// Ohne Store gibt es kein `MANIFEST` (nur Tests und Messungen).
    manifest: Option<crate::manifest::Manifest>,
    witness: DurableFileWitness,
    /// ST-00b: geht atomar mit dem Tausch ins `MANIFEST`.
    drops: Drops,
    output_guard: OutputGuard,
    sstables: Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    read_view: Option<crate::read_view::ReadViewSlot>,
    new_reader: Arc<SstableReader>,
    input_ssts: Vec<Arc<SstableReader>>,
    old_paths: Vec<PathBuf>,
    insertion_point: usize,
    block_cache: Arc<BlockCache>,
    pending_delete: Option<Arc<crate::pending_delete::PendingDelete>>,
    vfs: Arc<dyn Vfs>,
    /// Hält bis nach dem Entfernen der Eingaben.
    permit: CompactionPermit,
}

/// Recht auf eine laufende Verdichtung. Es endet erst, wenn die Eingaben entfernt oder
/// vorgemerkt sind.
struct CompactionPermit {
    /// Bis dahin entscheidet kein Siegel (`B-595`).
    _rewrite: crate::locking::lock_order::Ranked<tokio::sync::OwnedRwLockReadGuard<()>>,
    /// Bis dahin beginnt keine zweite Verdichtung und kein Fristlauf meldet Erfolg (`L-4`).
    _single: crate::locking::lock_order::Ranked<tokio::sync::OwnedMutexGuard<()>>,
}

impl CompactionCommit {
    async fn run(mut self) -> Result<()> {
        if let Some(ref manifest) = self.manifest {
            // Den Grabsteinstempel liefert `DR1-13`; 0 heißt bis dahin nur „keine Frist“.
            let mut edit = crate::manifest::ManifestEdit::default()
                .add_sst(self.witness, self.new_reader.oldest_tombstone_ms())
                .history_drops(self.drops);
            for path in &self.old_paths {
                edit = edit.remove_file(path)?;
            }
            self.output_guard.commit_via(manifest, edit).await?;
        } else {
            self.output_guard.commit();
        }

        let input_ssts = &self.input_ssts;
        let mut ssts = self.sstables.write().await;
        debug_assert!(
            input_ssts.iter().enumerate().all(|(idx, input)| {
                ssts.get(self.insertion_point + idx)
                    .is_some_and(|current| Arc::ptr_eq(input, current))
            }),
            "catalog changed without catalog_mutex"
        );
        ssts.retain(|sst| !input_ssts.iter().any(|input| Arc::ptr_eq(input, sst)));
        let insert_idx = self.insertion_point.min(ssts.len());
        ssts.insert(insert_idx, Arc::clone(&self.new_reader));
        ssts.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);
        debug_assert!(
            ssts.windows(2).all(|w| match w {
                [a, b] =>
                    (a.metadata().max_seq & !TOMBSTONE_BIT)
                        <= (b.metadata().max_seq & !TOMBSTONE_BIT),
                _ => true,
            }),
            "SSTable list must be sorted by max_seq in ascending order after compaction swap"
        );
        if let Some(ref read_view) = self.read_view {
            crate::read_view::publish_read_view_sstables(read_view, &ssts);
        }
        drop(ssts);
        drop(self.catalog_guard);

        for old_sst in input_ssts {
            self.block_cache.try_evict_file(old_sst.file_id())?;
        }

        // Delete old SSTable files (WP-4.1 PendingDelete wenn konfiguriert)
        if let Some(ref pending) = self.pending_delete {
            if let Err(e) = pending.remove_after_commit(&self.old_paths).await {
                tracing::warn!("Pending-delete for compacted SSTables deferred: {}", e);
            }
        } else {
            let mut parents_to_sync = std::collections::BTreeSet::new();
            for path in &self.old_paths {
                match self.vfs.remove_file(path) {
                    Ok(()) => {
                        parents_to_sync.insert(crate::io_seam::parent_dir(path).to_path_buf());
                    }
                    Err(e) => {
                        tracing::warn!("Failed to delete compacted SSTable {:?}: {}", path, e);
                    }
                }
            }
            for parent in parents_to_sync {
                if let Err(e) = self.vfs.sync_dir(&parent) {
                    tracing::warn!(dir = ?parent, error = %e, "B-55c: sync_dir nach Compaction-Cleanup fehlgeschlagen");
                }
            }
        }
        drop(self.permit);
        Ok(())
    }
}

mod merge;
pub(crate) use merge::superseded_on_disk;
use merge::*;

// ANCHOR[contextra-store:COMP-ENG-001]
/// Orchestriert die periodische Verdichtung und Bereinigung von SSTables.
pub struct CompactionEngine {
    config: CompactionConfig,
    pub(super) snapshot_registry: Arc<SnapshotRegistry>,
    block_cache: Arc<BlockCache>,
    key_manager: Option<Arc<KeyManager>>,
    budget: Arc<contextra_ports::ResourceTracker>,
    manifest: Option<crate::manifest::Manifest>,
    pressure_rx: Option<tokio::sync::watch::Receiver<crate::system_pressure::SystemPressure>>,
    merge_operator: Option<Arc<dyn MergeOperator>>,
    clock: Arc<dyn contextra_ports::Clock>,
    deadline_clock: Arc<DeadlineClock>,
    pub(crate) vfs: Arc<dyn Vfs>,
    erase_filter: Option<EraseFilter>,
    pending_delete: Option<Arc<crate::pending_delete::PendingDelete>>,
    /// Gestagete SSTs eines laufenden Generationswechsels (WPS-10); nie Compaction-Eingabe.
    staged_ssts: Option<Arc<crate::read_view::StagedSsts>>,
    /// Aktive Generation und letzte `cutover_seq` je Collection (`B-599`). Reine Blattsperre,
    /// wird vor dem Merge einmal geklont und nie über `.await` gehalten.
    active_generations: ActiveGenerations,
    catalog_mutex: Arc<crate::locking::lock_order::OrderedMutex<()>>,
    /// Gesetzt für die Engine eines Stores: trägt den Commit-Abschnitt (WP-T2).
    spawner: Option<crate::lifetime::StoreSpawner>,
    rewrite_gate: Arc<crate::locking::lock_order::OrderedRwLock<()>>,
    /// Atomarer Lesepfad-Slot (`E-1`); `None` in isolierten Compaction-Tests.
    read_view: Option<crate::read_view::ReadViewSlot>,
    /// Höchstens eine Verdichtung je Engine: Zwei wählten dieselben Eingaben, und die
    /// Verliererin meldete „nichts zu tun“, bevor die Gewinnerin die Dateien entfernt hat.
    single_flight: Arc<crate::locking::lock_order::OrderedMutex<()>>,
}

impl CompactionEngine {
    /// Creates a new compaction engine.
    pub fn new(
        config: CompactionConfig,
        snapshot_registry: Arc<SnapshotRegistry>,
        block_cache: Arc<BlockCache>,
        key_manager: Option<Arc<KeyManager>>,
        budget: Arc<contextra_ports::ResourceTracker>,
        manifest: Option<crate::manifest::Manifest>,
    ) -> Self {
        let clock = Arc::clone(snapshot_registry.clock());
        Self {
            config,
            snapshot_registry,
            block_cache,
            key_manager,
            budget,
            manifest,
            pressure_rx: None,
            merge_operator: None,
            deadline_clock: Arc::new(DeadlineClock::resume(Arc::clone(&clock), 0)),
            clock,
            vfs: Arc::clone(crate::io_seam::StoreEnv::system().io.vfs()),
            erase_filter: None,
            pending_delete: None,
            staged_ssts: None,
            active_generations: Arc::new(parking_lot::RwLock::new(
                std::collections::BTreeMap::new(),
            )),
            catalog_mutex: Arc::new(crate::locking::lock_order::OrderedMutex::new(
                crate::locking::lock_order::RANK_CATALOG_MUTEX,
                (),
            )),
            spawner: None,
            rewrite_gate: Arc::new(crate::locking::lock_order::OrderedRwLock::new(
                crate::locking::lock_order::RANK_REWRITE_GATE,
                (),
            )),
            read_view: None,
            single_flight: Arc::new(crate::locking::lock_order::OrderedMutex::new(
                crate::locking::lock_order::RANK_COMPACTION_GATE,
                (),
            )),
        }
    }

    async fn permit(&self) -> CompactionPermit {
        let single = Arc::clone(&self.single_flight).lock_owned().await;
        CompactionPermit {
            _single: single,
            _rewrite: self.rewrite_gate.read_owned().await,
        }
    }

    /// Shares the store's serialized catalog-publication lock.
    pub(crate) fn with_catalog_mutex(
        mut self,
        mutex: Arc<crate::locking::lock_order::OrderedMutex<()>>,
    ) -> Self {
        self.catalog_mutex = mutex;
        self
    }

    /// Teilt die Sperre, über die das Siegel laufende Umschreibungen abwartet (`B-595`).
    pub(crate) fn with_rewrite_gate(
        mut self,
        gate: Arc<crate::locking::lock_order::OrderedRwLock<()>>,
    ) -> Self {
        self.rewrite_gate = gate;
        self
    }

    /// Verknüpft den atomaren Lesepfad-Slot (`ReadView`, `E-1`).
    pub(crate) fn with_read_view(mut self, read_view: crate::read_view::ReadViewSlot) -> Self {
        self.read_view = Some(read_view);
        self
    }

    /// Binds the commit section of a compaction to the store's task tracker.
    pub(crate) fn with_spawner(mut self, spawner: crate::lifetime::StoreSpawner) -> Self {
        self.spawner = Some(spawner);
        self
    }

    /// Configures a custom VFS implementation for compaction file operations.
    pub fn with_vfs(mut self, vfs: Arc<dyn Vfs>) -> Self {
        self.vfs = vfs;
        self
    }

    /// Verknüpft das Erasure-Gate und die Collapse-Map für H-7-Filterung beim Merge.
    pub(crate) fn with_erase_filter(
        mut self,
        gate: Arc<crate::gate::StoreGate>,
        collapse: Arc<parking_lot::RwLock<Arc<crate::erase_filter::CollapseMap>>>,
    ) -> Self {
        self.erase_filter = Some((gate, collapse));
        self
    }

    /// Verknüpft die Pending-Delete-Liste für sichere Datei-Entsorgung (WP-4.1).
    pub(crate) fn with_pending_delete(
        mut self,
        pending: Arc<crate::pending_delete::PendingDelete>,
    ) -> Self {
        self.pending_delete = Some(pending);
        self
    }

    /// Gestagete SSTs eines Generationswechsels von der Compaction ausnehmen (WPS-10).
    pub(crate) fn with_staged_ssts(mut self, staged: Arc<crate::read_view::StagedSsts>) -> Self {
        self.staged_ssts = Some(staged);
        self
    }

    /// Geteilter Stand der aktiven Generationen je Collection für die Bereinigung
    /// abgelöster Generationen nach `CompactCutover` (`B-599`).
    pub(crate) fn active_generations(&self) -> &ActiveGenerations {
        &self.active_generations
    }

    /// Attaches a custom merge operator for compaction value merging (§4.12).
    pub fn with_merge_operator(mut self, merge_operator: Arc<dyn MergeOperator>) -> Self {
        self.merge_operator = Some(merge_operator);
        self
    }

    /// Attaches a custom clock port for deterministic execution timing (P28).
    pub fn with_clock(mut self, clock: Arc<dyn contextra_ports::Clock>) -> Self {
        self.deadline_clock = Arc::new(DeadlineClock::resume(Arc::clone(&clock), 0));
        self.clock = clock;
        self
    }

    /// Setzt die Fristuhr des Stores, die den Stand vor dem Neustart kennt. Nach
    /// [`Self::with_clock`] aufrufen.
    pub(crate) fn with_deadline_clock(mut self, clock: Arc<DeadlineClock>) -> Self {
        self.deadline_clock = clock;
        self
    }

    /// Attaches a system pressure watch receiver to enable pressure-aware compaction backpressure.
    pub fn with_pressure_rx(
        mut self,
        rx: tokio::sync::watch::Receiver<crate::system_pressure::SystemPressure>,
    ) -> Self {
        self.pressure_rx = Some(rx);
        self
    }

    /// Evaluates whether compaction should run and performs it if needed.
    ///
    /// Takes a write-lock on the SSTable list to atomically swap old SSTables
    /// for the compacted result.
    // AI-TAG[SMELL][RESOLVED] audit-H-3: LsmStorage hält eine persistente CompactionEngine-Instanz (LsmStorage.compaction_engine), wodurch Compaction-State & Zähler erhalten bleiben.
    pub async fn maybe_compact(
        &self,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
    ) -> Result<bool> {
        self.maybe_compact_with_cancel(sstables, data_path, None)
            .await
    }

    /// Evaluates whether compaction should run and performs it with an optional cancellation token.
    pub async fn maybe_compact_with_cancel(
        &self,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<bool> {
        let permit = self.permit().await;
        self.compact_selected(sstables, data_path, cancel_token, permit)
            .await
    }

    /// Verdichtet, wenn die Löschfrist es verlangt. `Ok(false)` heißt: Nichts ist überfällig
    /// oder wählbar, und keine frühere Verdichtung hat noch Dateien zu entfernen.
    pub(crate) async fn compact_expired(
        &self,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
    ) -> Result<bool> {
        let permit = self.permit().await;
        let expired = self.has_expired(&sstables.read().await);
        if !expired {
            return Ok(false);
        }
        self.compact_selected(sstables, data_path, None, permit)
            .await
    }

    async fn compact_selected(
        &self,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
        permit: CompactionPermit,
    ) -> Result<bool> {
        // 1. Select candidates under a single read-lock window.
        // Both candidate decision, Arc cloning, and full-compaction determination
        // happen atomically under one lock acquisition to prevent TOCTOU race conditions.
        let (mut input_ssts, is_full_compaction) = {
            let ssts = sstables.read().await;
            let Some(candidates) = self.select_compaction_candidates(&ssts) else {
                return Ok(false);
            };
            // Grabsteine dürfen weg, sobald die älteste Tabelle dabei ist: Darunter liegt
            // nichts mehr, jüngere Tabellen überdecken ohnehin.
            let has_oldest = candidates
                .first()
                .zip(ssts.first())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b));
            (candidates, has_oldest)
        };

        input_ssts.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);

        tracing::info!(
            "Compaction triggered: merging {} SSTables",
            input_ssts.len()
        );

        self.execute_compaction_for_candidates(
            input_ssts,
            is_full_compaction,
            sstables,
            data_path,
            cancel_token,
            permit,
        )
        .await
    }

    /// Forces a full compaction over all existing SSTables.
    ///
    /// This maintenance API merges all currently registered SSTables into a single
    /// consolidated SSTable, evaluating tombstones against the active snapshot watermark.
    pub async fn compact_all(
        &self,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
    ) -> Result<bool> {
        let permit = self.permit().await;
        let (mut input_ssts, is_full) = {
            let ssts = sstables.read().await;
            if ssts.len() < 2 {
                return Ok(false);
            }
            (ssts.clone(), true)
        };

        input_ssts.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);

        self.execute_compaction_for_candidates(
            input_ssts, is_full, sstables, data_path, None, permit,
        )
        .await
    }

    /// Compacts all SSTables that overlap with the specified key range `[start, end]`.
    ///
    /// Neutral maintenance API without domain-specific erasure/shredding semantics.
    pub async fn compact_range(
        &self,
        range: std::ops::RangeInclusive<&[u8]>,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
    ) -> Result<bool> {
        let permit = self.permit().await;
        let (start_key, end_key) = range.into_inner();
        let (mut input_ssts, is_full) = {
            let ssts = sstables.read().await;
            if ssts.len() < 2 {
                return Ok(false);
            }

            let mut overlapping = Vec::new();
            for sst in ssts.iter() {
                // If SSTable has key bounds, check overlap.
                // An SSTable overlaps if its range intersects [start_key, end_key].
                let meta = sst.metadata();
                let first = meta.first_key.as_ref();
                let last = meta.last_key.as_ref();
                if !(last < start_key || first > end_key) {
                    overlapping.push(Arc::clone(sst));
                }
            }

            if overlapping.len() < 2 {
                return Ok(false);
            }

            let is_full = overlapping.len() == ssts.len();
            (overlapping, is_full)
        };

        input_ssts.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);

        self.execute_compaction_for_candidates(
            input_ssts, is_full, sstables, data_path, None, permit,
        )
        .await
    }

    /// Prüft Vorbedingungen vor dem Merge: gestagete Cutover-SSTs (`WPS-10`) und Speichergrenze.
    fn check_compaction_preconditions(&self, input_ssts: &[Arc<SstableReader>]) -> Result<bool> {
        // WPS-10: Eine gestagete SST bleibt bis zur Entscheidung über den Cutover eigenständig,
        // damit eine Abweisung sie als Ganzes austragen kann. Die Runde fällt dann aus.
        if let Some(staged) = &self.staged_ssts {
            let staged = staged.lock();
            if input_ssts
                .iter()
                .any(|sst| staged.contains(sst.file_path()))
            {
                return Ok(false);
            }
        }
        // Peak Memory Estimation Check
        if let Some(limit_bytes) = self.config.max_peak_memory_bytes {
            let estimated_peak = self.estimate_compaction_peak_bytes(input_ssts);
            if estimated_peak > limit_bytes {
                let used_mb = estimated_peak.div_ceil(1024 * 1024);
                let limit_mb = limit_bytes.div_ceil(1024 * 1024);
                tracing::warn!(
                    "Compaction aborted: estimated peak memory {} bytes ({}MB) exceeds max_peak_memory_bytes limit {} bytes ({}MB)",
                    estimated_peak,
                    used_mb,
                    limit_bytes,
                    limit_mb
                );
                return Err(contextra_types::ContextraError::MemoryBudgetExceeded {
                    used_mb,
                    limit_mb,
                });
            }
        }
        Ok(true)
    }

    /// Öffnet die frisch geschriebene Ausgabedatei und überträgt den Grabsteinstempel.
    async fn open_compacted_reader(
        &self,
        output_path: &std::path::Path,
        input_ssts: &[Arc<SstableReader>],
        merged: &MergeOutput,
        is_full_compaction: bool,
    ) -> Result<Arc<SstableReader>> {
        let new_reader = Arc::new(
            SstableReader::open_with_vfs(
                output_path,
                Arc::clone(&self.block_cache),
                self.key_manager.clone(),
                Arc::clone(&self.vfs),
            )
            .await?,
        );
        // Ab der ältesten Tabelle liegt nichts mehr darunter: Ohne Grabstein und Altfassung in der
        // Ausgabe ist die Frist erfüllt. Sonst gilt der älteste Stempel der Eingaben weiter.
        let inherited = input_ssts
            .iter()
            .map(|sst| sst.oldest_tombstone_ms())
            .filter(|ms| *ms != 0)
            .min();
        let now = self.deadline_clock.now_unix_ms().max(1);
        let stamp = match (merged.stale, merged.held, is_full_compaction) {
            (true, _, _) => inherited.unwrap_or(now),
            // Gehaltene Historie ist nicht überfällig; die Frist beginnt neu, sonst schriebe jeder
            // Lauf dieselbe Tabelle. Aus dem Fenster Gefallenes geht spätestens eine Frist später.
            (false, true, _) => now,
            (false, false, false) => inherited.unwrap_or(0),
            (false, false, true) => 0,
        };
        new_reader.set_oldest_tombstone_ms(stamp);
        Ok(new_reader)
    }

    /// Prüft unter `catalog_mutex`, ob `input_ssts` noch lückenlos in der Liste stehen, und
    /// liefert ihre Startposition.
    async fn find_contiguous_insertion_point(
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        input_ssts: &[Arc<SstableReader>],
    ) -> Option<usize> {
        let start_opt = match input_ssts.first() {
            Some(first_input) => {
                let ssts = sstables.read().await;
                ssts.iter().position(|s| Arc::ptr_eq(s, first_input))
            }
            None => None,
        };
        let is_contiguous = if let Some(start) = start_opt {
            let ssts = sstables.read().await;
            start + input_ssts.len() <= ssts.len()
                && input_ssts.iter().enumerate().all(|(idx, input)| {
                    ssts.get(start + idx)
                        .is_some_and(|current| Arc::ptr_eq(input, current))
                })
        } else {
            false
        };
        if !is_contiguous {
            tracing::warn!("Compaction aborted: input SSTables are no longer contiguous");
            return None;
        }
        Some(start_opt.unwrap_or(0))
    }

    /// Führt den Commit-Abschnitt über den Store-Spawner (oder inline ohne Store) aus (`WP-T2`).
    async fn run_compaction_commit(&self, commit: CompactionCommit) -> Result<()> {
        match &self.spawner {
            Some(spawner) => spawner
                .run_to_completion(commit.run())
                .await
                .map_err(|e| {
                    contextra_types::ContextraError::Storage(
                        format!("Compaction commit task failed: {e}").into(),
                    )
                })??,
            None => commit.run().await?,
        }
        Ok(())
    }

    /// Helper executing candidate merge, swap and manifest recording for a determined set of SSTables.
    async fn execute_compaction_for_candidates(
        &self,
        input_ssts: Vec<Arc<SstableReader>>,
        is_full_compaction: bool,
        sstables: &Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: &std::path::Path,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
        permit: CompactionPermit,
    ) -> Result<bool> {
        crate::locking::lock_order::operation(async move {
            if !self.check_compaction_preconditions(&input_ssts)? {
                return Ok(false);
            }

            // Perform the merge
            let min_snapshot_seq = self.merge_floor(&input_ssts);
            let output_path = match &self.manifest {
                Some(manifest) => manifest.allocate_sst().await?,
                None => self.next_free_sst_path(data_path)?,
            };
            // Vor dem Merge: auch ein verworfener Merge lässt keine Teildatei zurück.
            let output_guard = OutputGuard::new(Arc::clone(&self.vfs), output_path.clone());
            let merged = self
                .merge_to_witness(
                    &input_ssts,
                    &output_path,
                    min_snapshot_seq,
                    is_full_compaction,
                    cancel_token,
                )
                .await?;

            let new_reader = self
                .open_compacted_reader(&output_path, &input_ssts, &merged, is_full_compaction)
                .await?;

            // Catalog mutations serialize publication, while the SSTables write lock covers only RAM work.
            let catalog_guard = Arc::clone(&self.catalog_mutex).lock_owned().await;
            let Some(insertion_point) =
                Self::find_contiguous_insertion_point(sstables, &input_ssts).await
            else {
                return Ok(false);
            };
            let old_paths: Vec<PathBuf> = input_ssts
                .iter()
                .map(|sst| sst.file_path().to_path_buf())
                .collect();

            let input_count = input_ssts.len();
            let commit = CompactionCommit {
                catalog_guard,
                manifest: self.manifest.clone(),
                witness: merged.witness,
                drops: merged.drops,
                output_guard,
                sstables: Arc::clone(sstables),
                read_view: self.read_view.clone(),
                new_reader,
                input_ssts,
                old_paths,
                insertion_point,
                block_cache: Arc::clone(&self.block_cache),
                pending_delete: self.pending_delete.clone(),
                vfs: Arc::clone(&self.vfs),
                permit,
            };
            self.run_compaction_commit(commit).await?;

            tracing::info!(
                "Compaction complete: merged {} SSTables into {:?}",
                input_count,
                output_path
            );

            Ok(true)
        })
        .await
    }

    /// Wählt benachbarte, ähnlich große SSTables aus `ssts` (älteste zuerst).
    pub fn select_compaction_candidates(
        &self,
        ssts: &[Arc<SstableReader>],
    ) -> Option<Vec<Arc<SstableReader>>> {
        let sizes: Vec<u64> = ssts.iter().map(|s| s.metadata().file_size).collect();
        let select = |fits: &dyn Fn(usize, usize) -> bool| {
            super::selection::select_window(
                &sizes,
                self.config.min_sstables_per_tier,
                self.config.size_ratio,
                fits,
            )
        };
        let ages = tombstone_ages(ssts);
        let expired = |fits: &dyn Fn(usize, usize) -> bool| {
            super::selection::select_expired(
                &ages,
                self.due_before_ms(),
                self.snapshot_registry.min_reader_seqno(),
                |end| fits(0, end),
            )
            .map(|end| (0, end))
        };
        let within_peak = |start: usize, end: usize| {
            self.config.max_peak_memory_bytes.is_none_or(|limit| {
                ssts.get(start..end)
                    .is_some_and(|w| self.estimate_compaction_peak_bytes(w) <= limit)
            })
        };
        // Passt nichts in die Speichergrenze, bleibt die Auswahl stehen: Der Merge meldet dann
        // `MemoryBudgetExceeded`, statt still nichts zu tun.
        let (start, end) = expired(&within_peak)
            .or_else(|| select(&within_peak))
            .or_else(|| expired(&|_, _| true))
            .or_else(|| select(&|_, _| true))?;
        ssts.get(start..end).map(<[_]>::to_vec)
    }

    /// Verwerf-Horizont eines Merges. Ist eine Löschung darin überfällig, halten nur noch Leser
    /// Fassungen fest: Die Löschfrist geht dauerhaften Pins vor (`L-4`).
    fn merge_floor(&self, inputs: &[Arc<SstableReader>]) -> u64 {
        if self.overdue_tables(inputs) > 0 {
            self.snapshot_registry.min_reader_seqno()
        } else {
            self.snapshot_registry.min_active_seqno()
        }
    }

    fn due_before_ms(&self) -> u64 {
        let deadline_ms =
            u64::try_from(self.config.tombstone_deadline.as_millis()).unwrap_or(u64::MAX);
        self.deadline_clock
            .now_unix_ms()
            .saturating_sub(deadline_ms)
    }

    /// Ob die Frist eine Verdichtung verlangt und kein Snapshot sie aufschiebt.
    pub(crate) fn has_expired(&self, ssts: &[Arc<SstableReader>]) -> bool {
        super::selection::select_expired(
            &tombstone_ages(ssts),
            self.due_before_ms(),
            self.snapshot_registry.min_reader_seqno(),
            |_| true,
        )
        .is_some()
    }

    /// Zahl der Tabellen mit überfälligen Löschungen, auch der von einem Snapshot festgehaltenen.
    pub(crate) fn overdue_tables(&self, ssts: &[Arc<SstableReader>]) -> usize {
        let due_before = self.due_before_ms();
        tombstone_ages(ssts)
            .iter()
            .filter(|t| t.oldest_ms != 0 && t.oldest_ms <= due_before)
            .count()
    }

    /// Schätzt den Spitzenbedarf eines Merges. Er liest blockweise und schreibt blockweise;
    /// mit der Datenmenge wachsen nur Index und Bloom-Paare der Ausgabe (`B-586`).
    pub(super) fn estimate_compaction_peak_bytes(&self, candidates: &[Arc<SstableReader>]) -> u64 {
        /// Block, entschlüsselte Kopie und Heap-Eintrag je Strom, auch für die Ausgabe.
        const STREAM_BYTES: u64 = 64 * 1024;
        let (mut file_bytes, mut keys) = (0u64, 0u64);
        for candidate in candidates {
            file_bytes = file_bytes.saturating_add(candidate.metadata().file_size);
            keys = keys.saturating_add(candidate.key_count_bound());
        }
        let streams = (candidates.len() as u64 + 1) * STREAM_BYTES;
        // Index: ein Eintrag von höchstens 128 Byte je Block ab 4 KiB.
        let index = file_bytes / 32;
        // 16 Byte Hash-Paar und knapp 2 Byte Filter je Schlüssel.
        streams
            .saturating_add(index)
            .saturating_add(keys.saturating_mul(18))
    }

    /// Performs a multi-way merge of input SSTables into a single output SSTable.
    ///
    /// During merge:
    /// - Duplicate keys: newest sequence number wins
    /// - Tombstones: removed if `seq_no <= min_snapshot_seq` (no snapshot sees an older version)
    pub async fn merge_sstables(
        &self,
        inputs: &[Arc<SstableReader>],
        output_path: &std::path::Path,
        min_snapshot_seq: u64,
        is_full_compaction: bool,
    ) -> Result<u64> {
        self.merge_sstables_with_cancel(
            inputs,
            output_path,
            min_snapshot_seq,
            is_full_compaction,
            None,
        )
        .await
    }

    /// Performs a multi-way merge with an optional cancellation token.
    pub async fn merge_sstables_with_cancel(
        &self,
        inputs: &[Arc<SstableReader>],
        output_path: &std::path::Path,
        min_snapshot_seq: u64,
        is_full_compaction: bool,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<u64> {
        self.merge_to_witness(
            inputs,
            output_path,
            min_snapshot_seq,
            is_full_compaction,
            cancel_token,
        )
        .await
        .map(|merged| merged.drops.max())
    }

    async fn merge_to_witness(
        &self,
        inputs: &[Arc<SstableReader>],
        output_path: &std::path::Path,
        min_snapshot_seq: u64,
        is_full_compaction: bool,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<MergeOutput> {
        let merge_res = self
            .merge_sstables_inner(
                inputs,
                output_path,
                min_snapshot_seq,
                is_full_compaction,
                cancel_token,
            )
            .await;

        if merge_res.is_err() {
            if let Err(e) = self.vfs.remove_file(output_path) {
                if !matches!(e, contextra_ports::ContextraError::NotFound(_)) {
                    tracing::warn!(
                        "Failed to clean up partial compaction output file {:?}: {}",
                        output_path,
                        e
                    );
                }
            }
        }

        merge_res
    }

    /// Prüft den Systemdruck und liefert die empfohlene Wartezeit (`0-tokio`).
    fn pressure_delay(&self) -> Option<std::time::Duration> {
        let pressure_rx = self.pressure_rx.as_ref()?;
        let level = pressure_rx.borrow().pressure_level;
        if level == crate::system_pressure::PressureLevel::Critical {
            tracing::warn!("Compaction merge delayed due to Critical system pressure.");
            Some(BACKPRESSURE_SLEEP)
        } else {
            if level == crate::system_pressure::PressureLevel::Elevated {
                tracing::debug!("Compaction merge active under Elevated system pressure.");
            }
            None
        }
    }

    /// Bewertet einen einzelnen Backpressure-Warteschritt bei erschöpftem Speicherbudget (`0-tokio`).
    ///
    /// Gibt die Wartezeit zurück oder bricht bei Fristablauf bzw. Abbruchsignal mit Fehler ab.
    fn backpressure_step(
        &self,
        wait_start_nanos: u64,
        cancelled: bool,
    ) -> Result<std::time::Duration> {
        let max_wait_nanos =
            u64::try_from(self.config.max_backpressure_wait.as_nanos()).unwrap_or(u64::MAX);
        let wait_elapsed_nanos = self
            .clock
            .monotonic_nanos()
            .saturating_sub(wait_start_nanos);
        if wait_elapsed_nanos >= max_wait_nanos {
            let limit_bytes = self.config.max_memory_bytes.unwrap_or(128 * 1024 * 1024);
            let used_mb = limit_bytes.div_ceil(1024 * 1024);
            let limit_mb = limit_bytes.div_ceil(1024 * 1024);
            tracing::error!(
                "Compaction aborted: backpressure wait timeout exceeded ({:?}) while memory budget exhausted",
                self.config.max_backpressure_wait
            );
            return Err(contextra_types::ContextraError::MemoryBudgetExceeded {
                used_mb,
                limit_mb,
            });
        }
        check_cancelled(cancelled, "memory budget wait")?;
        tracing::warn!("Compaction engine paused due to memory budget exhaustion.");
        Ok(BACKPRESSURE_SLEEP)
    }

    /// Prüft Abbruch, Systemdruck und Speicherbudget an Batch-Grenzen der Merge-Schleife.
    async fn check_pressure_and_budget(
        &self,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<()> {
        if let Some(delay) = self.pressure_delay() {
            tokio::time::sleep(delay).await;
        }

        if !self.budget.has_memory_capacity() {
            let wait_start_nanos = self.clock.monotonic_nanos();
            while !self.budget.has_memory_capacity() {
                let delay =
                    self.backpressure_step(wait_start_nanos, is_cancel_requested(cancel_token))?;
                tokio::time::sleep(delay).await;
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    /// Erstellt den aktiven H-7-Löschfilter aus Gate und aktueller Collapse-Map, sofern aktiv.
    fn build_active_erase_filter(&self) -> Option<crate::erase_filter::EraseFilter> {
        self.erase_filter.as_ref().and_then(|(gate, collapse)| {
            if gate.is_active() {
                Some(crate::erase_filter::EraseFilter::from_gate(
                    gate,
                    &Arc::clone(&collapse.read()),
                ))
            } else {
                None
            }
        })
    }

    /// Führt zwei aufeinanderfolgende Put-Versionen über den `MergeOperator` zusammen (mit Zeitlimit).
    async fn try_merge_adjacent_entries(
        &self,
        item: &HeapItem,
        entry: VersionEntry<'_>,
        cursor: &mut MergeCursor,
        writer: &mut MergeWriter,
        ctx: &VersionContext<'_>,
    ) -> Result<MergeAttempt> {
        let (Some(ref merge_op), Some(next_item)) = (&self.merge_operator, cursor.peek()) else {
            return Ok(MergeAttempt::NotApplicable);
        };
        let start_nanos = self.clock.monotonic_nanos();
        let merge_res = merge_op.merge(&next_item.value, &item.value);
        let elapsed_nanos = self.clock.monotonic_nanos().saturating_sub(start_nanos);
        let timeout_nanos =
            u64::try_from(self.config.merge_wall_clock_timeout.as_nanos()).unwrap_or(u64::MAX);
        let merge_res = if timeout_nanos > 0 && elapsed_nanos > timeout_nanos {
            Err(contextra_types::ContextraError::Sandbox(
                "Merge operator wall-clock timeout exceeded".into(),
            ))
        } else {
            merge_res
        };
        match merge_res {
            Ok(merged_val) => {
                if let Some(popped_next) = cursor.pop() {
                    cursor.advance(popped_next.source_idx).await?;
                }
                let merged_bytes = bytes::Bytes::from(merged_val);
                match decide_emit_filters(entry, ctx) {
                    VersionDecision::Keep { marks_stale } => {
                        writer
                            .write_entry(
                                &item.key,
                                &merged_bytes,
                                item.seq,
                                item.tx,
                                marks_stale,
                                Written::Merged,
                            )
                            .await?;
                    }
                    VersionDecision::Drop {
                        raise_history_floor,
                    } => {
                        if let Some(seq) = raise_history_floor {
                            writer.raise_history_floor(&item.key, seq);
                        }
                    }
                    VersionDecision::Merge => {}
                }
                Ok(MergeAttempt::Merged)
            }
            Err(err) => {
                tracing::warn!(
                    "Merge operator error for key {:?}: {}, retaining both versions (fail-safe)",
                    item.key,
                    err
                );
                Ok(MergeAttempt::FailedKeep)
            }
        }
    }

    /// Überträgt eine nicht-gemergte Versionsentscheidung auf Zustand und Ausgabeschreiber.
    async fn apply_version_decision(
        decision: VersionDecision,
        item: &HeapItem,
        entry: VersionEntry<'_>,
        failed_merge_keep: bool,
        state: &mut MergeLoopState,
        writer: &mut MergeWriter,
        ctx: &VersionContext<'_>,
    ) -> Result<()> {
        match decision {
            VersionDecision::Drop {
                raise_history_floor,
            } => {
                let step = state.step;
                if let Some(seq) = raise_history_floor.filter(|_| step.records_drop) {
                    writer.raise_history_floor(&item.key, seq);
                }
                // Retention-Drop lässt last_key/floor unverändert; Filter-Drops
                // (Grabstein-GC, Altgeneration, Löschgate) markieren den Schlüssel.
                if entry.raw_seq > ctx.min_snapshot_seq || !state.floor_emitted {
                    state.last_key = Some(item.key.clone());
                    if entry.raw_seq <= ctx.min_snapshot_seq && !failed_merge_keep {
                        state.floor_emitted = true;
                        state.floor_version_seq = entry.raw_seq;
                    }
                }
            }
            VersionDecision::Keep { marks_stale } => {
                state.last_key = Some(item.key.clone());
                if entry.raw_seq <= ctx.min_snapshot_seq
                    && !state.floor_emitted
                    && !failed_merge_keep
                {
                    state.floor_emitted = true;
                    state.floor_version_seq = entry.raw_seq;
                }
                // Alte Generation, die nur die Historie hält, ist nicht überfällig.
                let step = state.step;
                let marks_stale = marks_stale && (entry.is_tombstone || !step.held);
                writer
                    .write_entry(
                        &item.key,
                        &item.value,
                        item.seq,
                        item.tx,
                        marks_stale,
                        Written::Version { held: step.held },
                    )
                    .await?;
            }
            VersionDecision::Merge => {}
        }
        Ok(())
    }

    async fn merge_sstables_inner(
        &self,
        inputs: &[Arc<SstableReader>],
        output_path: &std::path::Path,
        min_snapshot_seq: u64,
        is_full_compaction: bool,
        cancel_token: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<MergeOutput> {
        let mut cursor = MergeCursor::open(inputs).await?;
        let max_seq_override = inputs
            .iter()
            .map(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT)
            .max()
            .unwrap_or(0);
        let io_bucket = crate::io_budget::TokenBucket::new(
            self.config.max_io_bytes_per_second.unwrap_or(0),
            Arc::clone(&self.clock),
        );
        let mut writer = MergeWriter::create(
            output_path,
            self.key_manager.clone(),
            Arc::clone(&self.vfs),
            max_seq_override,
            io_bucket,
        )
        .await?;

        let erase_filter_opt = self.build_active_erase_filter();
        // Schnappschuss der aktiven Generationen vor der Schleife (`B-599`): Blattsperre fällt
        // sofort vor jedem `.await`.
        let active_gens = self.active_generations.read().clone();
        let retention = Retention::new(
            self.manifest.as_ref(),
            min_snapshot_seq,
            self.snapshot_registry.min_reader_seqno(),
            self.snapshot_registry.min_active_seqno(),
        );
        let ctx = VersionContext {
            min_snapshot_seq,
            is_full_compaction,
            // Verschluesselte Werte duerfen nie als Rohbytes gemergt werden.
            merge_enabled: self.merge_operator.is_some() && self.key_manager.is_none(),
            active_gens: &active_gens,
            erase_filter: erase_filter_opt.as_ref(),
        };

        let mut state = MergeLoopState::default();
        // Eigener Merker: `last_key` rückt bei verworfenen Fassungen nicht vor.
        let mut rule_key: Option<bytes::Bytes> = None;
        let mut processed_count = 0usize;

        while let Some(item) = cursor.pop() {
            check_cancelled(is_cancel_requested(cancel_token), "merge stream processing")?;
            processed_count += 1;
            if processed_count % self.config.yield_threshold == 0 {
                self.check_pressure_and_budget(cancel_token).await?;
            }

            if state.last_key.as_ref() != Some(&item.key) {
                state.floor_emitted = false;
            }
            if rule_key.as_ref() != Some(&item.key) {
                rule_key = Some(item.key.clone());
                state.rule = Some(retention.key(&item.key));
            }
            let entry = VersionEntry::from_item(&item);
            let Some(rule) = state.rule.as_mut() else {
                return Err(contextra_types::ContextraError::Internal(
                    "Verdichtung ohne Verwerfregel".into(),
                ));
            };
            let step = rule.observe(entry.raw_seq, entry.is_tombstone);
            state.step = step;
            let ctx = VersionContext {
                min_snapshot_seq: step.floor,
                ..ctx
            };
            let next_entry = cursor.peek().map(VersionEntry::from_item);
            let has_tombstone = next_entry.is_some_and(|n| n.key == entry.key)
                && cursor.has_tombstone_for_key(entry.key);
            let decision = decide_version(
                entry,
                next_entry,
                has_tombstone,
                state.floor_emitted,
                state.floor_version_seq,
                &ctx,
            );

            let attempt = if decision == VersionDecision::Merge {
                self.try_merge_adjacent_entries(&item, entry, &mut cursor, &mut writer, &ctx)
                    .await?
            } else {
                MergeAttempt::NotApplicable
            };

            match attempt {
                MergeAttempt::Merged => {
                    state.last_key = Some(item.key.clone());
                    state.floor_emitted = true;
                    state.floor_version_seq = entry.raw_seq;
                    writer.raise_history_floor(&item.key, entry.raw_seq);
                }
                MergeAttempt::FailedKeep => {
                    let effective = decide_version(
                        entry,
                        None,
                        false,
                        state.floor_emitted,
                        state.floor_version_seq,
                        &ctx,
                    );
                    Self::apply_version_decision(
                        effective,
                        &item,
                        entry,
                        true,
                        &mut state,
                        &mut writer,
                        &ctx,
                    )
                    .await?;
                }
                MergeAttempt::NotApplicable => {
                    Self::apply_version_decision(
                        decision,
                        &item,
                        entry,
                        false,
                        &mut state,
                        &mut writer,
                        &ctx,
                    )
                    .await?;
                }
            }

            cursor.advance(item.source_idx).await?;
        }

        writer.finish()
    }

    /// Freier Name für eine Engine ohne Store, also ohne Vergabe durch das `MANIFEST`.
    fn next_free_sst_path(&self, data_path: &std::path::Path) -> Result<PathBuf> {
        use crate::manifest::v3::{parse_sst_file_name, sst_file_name};
        let names = self.vfs.list_dir(data_path)?;
        let highest = names
            .iter()
            .filter_map(|name| parse_sst_file_name(name))
            .max();
        let next = highest.unwrap_or(0).checked_add(1).ok_or_else(|| {
            contextra_types::ContextraError::Internal("SSTable-Kennungen erschöpft".into())
        })?;
        Ok(data_path.join(sst_file_name(next)))
    }

    fn log_cycle_outcome(outcome: Result<bool>) {
        match outcome {
            Ok(true) => {
                tracing::debug!("Background compaction cycle completed successfully");
            }
            Ok(false) => {
                tracing::trace!("No compaction needed");
            }
            Err(e) => {
                tracing::error!("Background compaction failed: {}", e);
            }
        }
    }

    /// Synchroner `check_interval`-Takt auf Basis von [`crate::lifetime::SyncCancel`] (`0-tokio`).
    ///
    /// Führt vor dem ersten Warten `run_cycle` aus, wenn `initial_overdue` gesetzt ist, und
    /// wiederholt den Zyklus danach im Abstand `self.config.check_interval`, bis `shutdown`
    /// signalisiert wird.
    // Übergangspfad D-194: wird in M-4c zusammen mit `lsm/recovery.rs` aktiviert.
    #[allow(dead_code)]
    pub(crate) fn run_sync_loop(
        &self,
        shutdown: &crate::lifetime::SyncCancel,
        initial_overdue: bool,
        mut run_cycle: impl FnMut() -> Result<bool>,
    ) {
        if initial_overdue {
            if let Err(error) = run_cycle() {
                tracing::error!(%error, "Fristverdichtung beim Start fehlgeschlagen");
            }
        }
        while !shutdown.is_cancelled() {
            if shutdown.wait_timeout(self.config.check_interval) {
                tracing::info!("Compaction engine shutting down via signal");
                break;
            }
            Self::log_cycle_outcome(run_cycle());
        }
    }

    /// Runs the background compaction loop.
    ///
    /// Periodically checks if compaction is needed and performs it.
    /// Designed to be spawned via `tokio::spawn`.
    pub async fn run_loop(
        self: Arc<Self>,
        sstables: Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        data_path: PathBuf,
        shutdown: tokio_util::sync::CancellationToken,
    ) {
        // Kurzlebige Prozesse erreichen den ersten Takt nicht: Überfälliges sofort räumen.
        let overdue = self.has_expired(&sstables.read().await);
        if overdue {
            if let Err(error) = self
                .maybe_compact_with_cancel(&sstables, &data_path, Some(&shutdown))
                .await
            {
                tracing::error!(%error, "Fristverdichtung beim Start fehlgeschlagen");
            }
        }
        loop {
            // Check for shutdown signal
            if shutdown.is_cancelled() {
                tracing::info!("Compaction engine received shutdown signal");
                break;
            }

            // Wait for interval OR shutdown signal
            tokio::select! {
                _ = tokio::time::sleep(self.config.check_interval) => {
                    Self::log_cycle_outcome(
                        self.maybe_compact_with_cancel(&sstables, &data_path, Some(&shutdown)).await,
                    );
                }
                _ = shutdown.cancelled() => {
                    tracing::info!("Compaction engine shutting down via signal");
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod b599_tests;
