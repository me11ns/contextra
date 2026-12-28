//! # Kompaktierungs-Engine (Ring 1)
//!
//! Fuehrt das Zusammenfuehren ueberlappender SSTables durch und bereinigt alte Versionen.

use super::config::CompactionConfig;
use super::deadline::DeadlineClock;
use super::merge_operator::MergeOperator;
use super::selection::TombstoneAge;
use crate::catalog::state::ActiveGenerations;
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
    /// Höchste verworfene Version (ST-00b).
    history_floor: u64,
    witness: DurableFileWitness,
}

/// Besitz aller Teile, die der Commit-Abschnitt einer Kompaktierung gemeinsam ändert.
struct CompactionCommit {
    catalog_guard: crate::locking::lock_order::Ranked<tokio::sync::OwnedMutexGuard<()>>,
    /// Ohne Store gibt es kein `MANIFEST` (nur Tests und Messungen).
    manifest: Option<crate::manifest::Manifest>,
    witness: DurableFileWitness,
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
                .add_sst(self.witness, self.new_reader.oldest_tombstone_ms());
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

fn tombstone_ages(ssts: &[Arc<SstableReader>]) -> Vec<TombstoneAge> {
    ssts.iter()
        .map(|sst| TombstoneAge {
            max_seq: sst.metadata().max_seq & !TOMBSTONE_BIT,
            oldest_ms: sst.oldest_tombstone_ms(),
        })
        .collect()
}

type ActiveGenMap = std::collections::BTreeMap<
    (contextra_types::TenantId, contextra_types::CatalogColId),
    (contextra_types::GenerationId, contextra_types::CommitSeq),
>;

/// Prüft, ob `key` ein Datensatz- oder Vektorschlüssel einer durch `CompactCutover`
/// abgelösten Generation ist (`B-599`). Liefert `Some(cutover_seq)`, wenn `g < active_gen`.
fn stale_generation_cutover(
    active_gens: &ActiveGenMap,
    key: &[u8],
) -> Option<contextra_types::CommitSeq> {
    if active_gens.is_empty() {
        return None;
    }
    let (tenant, col, gen, _) =
        crate::record::decode_record_key(key).or_else(|| crate::record::decode_vector_key(key))?;
    let &(active_gen, cutover_seq) = active_gens.get(&(tenant, col))?;
    (gen < active_gen).then_some(cutover_seq)
}

/// Ein Eintrag aus einem der Merge-Eingabeströme im k-Wege-Min-Heap.
struct HeapItem {
    key: bytes::Bytes,
    value: bytes::Bytes,
    seq: u64,
    tx: u64,
    source_idx: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && (self.seq & !TOMBSTONE_BIT) == (other.seq & !TOMBSTONE_BIT)
            && self.source_idx == other.source_idx
    }
}

impl Eq for HeapItem {}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Schluessel umgekehrt vergleichen, damit der kleinste Schluessel oben liegt.
        match other.key.cmp(&self.key) {
            std::cmp::Ordering::Equal => {
                // Bei gleichem Schluessel groesste logische Sequenz zuerst.
                let self_raw = self.seq & !TOMBSTONE_BIT;
                let other_raw = other.seq & !TOMBSTONE_BIT;
                self_raw
                    .cmp(&other_raw)
                    .then_with(|| self.source_idx.cmp(&other.source_idx))
            }
            ord => ord,
        }
    }
}

/// Teil 1 der Compaction-Pipeline: k-Wege-Iteration über sortierte SSTable-Eingabeströme.
struct MergeCursor {
    streams: Vec<crate::sstable::SstableStream>,
    heap: std::collections::BinaryHeap<HeapItem>,
}

impl MergeCursor {
    async fn open(inputs: &[Arc<SstableReader>]) -> Result<Self> {
        let mut streams = Vec::with_capacity(inputs.len());
        for sst in inputs {
            streams.push(sst.stream().await?);
        }

        let mut heap = std::collections::BinaryHeap::new();
        for (source_idx, stream) in streams.iter_mut().enumerate() {
            if let Some((key, value, seq, tx)) = stream.next_entry().await? {
                heap.push(HeapItem {
                    key,
                    value,
                    seq,
                    tx,
                    source_idx,
                });
            }
        }
        Ok(Self { streams, heap })
    }

    fn pop(&mut self) -> Option<HeapItem> {
        self.heap.pop()
    }

    fn peek(&self) -> Option<&HeapItem> {
        self.heap.peek()
    }

    fn has_tombstone_for_key(&self, key: &[u8]) -> bool {
        self.heap
            .iter()
            .any(|h| h.key == key && (h.seq & TOMBSTONE_BIT) != 0)
    }

    async fn advance(&mut self, source_idx: usize) -> Result<()> {
        if let Some((key, value, seq, tx)) = stream_at(&mut self.streams, source_idx)?
            .next_entry()
            .await?
        {
            self.heap.push(HeapItem {
                key,
                value,
                seq,
                tx,
                source_idx,
            });
        }
        Ok(())
    }
}

/// Metadaten einer einzelnen Version für die reine Entscheidungsfunktion.
#[derive(Clone, Copy)]
struct VersionEntry<'a> {
    key: &'a [u8],
    raw_seq: u64,
    is_tombstone: bool,
}

impl<'a> VersionEntry<'a> {
    fn from_item(item: &'a HeapItem) -> Self {
        Self {
            key: item.key.as_ref(),
            raw_seq: item.seq & !TOMBSTONE_BIT,
            is_tombstone: (item.seq & TOMBSTONE_BIT) != 0,
        }
    }
}

/// Unveränderliche Rahmenbedingungen der reinen Versionsentscheidung.
struct VersionContext<'a> {
    min_snapshot_seq: u64,
    is_full_compaction: bool,
    /// `true`, wenn ein `MergeOperator` aktiv und keine Verschlüsselung eingeschaltet ist.
    merge_enabled: bool,
    active_gens: &'a ActiveGenMap,
    erase_filter: Option<&'a crate::erase_filter::EraseFilter>,
}

/// Teil 2 der Compaction-Pipeline: Ergebnis der reinen Entscheidungsfunktion je Version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VersionDecision {
    /// Version in die Ausgabedatei übernehmen.
    Keep {
        /// Markiert die Ausgabe als `stale` (Grabstein oder noch nicht bereinigte Altgeneration).
        marks_stale: bool,
    },
    /// Zwei aufeinanderfolgende Put-Versionen unterhalb `min_snapshot_seq` per `MergeOperator` zusammenführen.
    Merge,
    /// Version verwerfen und optional `history_floor` anheben (`ST-00b`).
    Drop { raise_history_floor: Option<u64> },
}

/// Reine Filterentscheidung nach Retention: Grabstein-GC, Altgenerations-GC und Löschgate.
fn decide_emit_filters(entry: VersionEntry<'_>, ctx: &VersionContext<'_>) -> VersionDecision {
    // Grabsteine werden nur in einer Vollverdichtung unterhalb des ältesten aktiven Snapshots entfernt,
    // weil darunter keine älteren SSTables mehr liegen können.
    let should_gc_tombstone =
        entry.is_tombstone && ctx.is_full_compaction && entry.raw_seq <= ctx.min_snapshot_seq;
    let stale_gen = stale_generation_cutover(ctx.active_gens, entry.key);
    let should_gc_old_gen = stale_gen.is_some_and(|cutover_seq| {
        ctx.is_full_compaction && cutover_seq.as_u64() <= ctx.min_snapshot_seq
    });
    if should_gc_old_gen {
        return VersionDecision::Drop {
            raise_history_floor: stale_gen.map(contextra_types::CommitSeq::as_u64),
        };
    }
    let skip_erased = ctx.erase_filter.is_some_and(|f| {
        f.decide(entry.key, entry.raw_seq, entry.is_tombstone)
            == crate::erase_filter::Decision::Drop
    });
    if should_gc_tombstone || skip_erased {
        return VersionDecision::Drop {
            raise_history_floor: None,
        };
    }
    VersionDecision::Keep {
        marks_stale: entry.is_tombstone || stale_gen.is_some(),
    }
}

/// Reine Entscheidungsfunktion je Version aus Retention, Snapshot-Pins, Löschgate und Merge-Eignung.
fn decide_version(
    entry: VersionEntry<'_>,
    next_entry: Option<VersionEntry<'_>>,
    has_tombstone_in_heap: bool,
    floor_emitted: bool,
    floor_version_seq: u64,
    ctx: &VersionContext<'_>,
) -> VersionDecision {
    // Zwei Put-Versionen unterhalb min_snapshot_seq dürfen nur zusammengeführt werden,
    // wenn kein Grabstein für denselben Schlüssel in den Eingaben liegt.
    if ctx.merge_enabled && !entry.is_tombstone && entry.raw_seq < ctx.min_snapshot_seq {
        if let Some(next) = next_entry {
            if next.key == entry.key
                && !next.is_tombstone
                && next.raw_seq < ctx.min_snapshot_seq
                && !has_tombstone_in_heap
            {
                return VersionDecision::Merge;
            }
        }
    }

    // LSM-Retention: Alle Versionen über min_snapshot_seq bleiben erhalten plus die jüngste
    // Floor-Version darunter; noch ältere Versionen werden verworfen.
    let keep_by_retention = entry.raw_seq > ctx.min_snapshot_seq || !floor_emitted;
    if !keep_by_retention {
        return VersionDecision::Drop {
            raise_history_floor: Some(floor_version_seq),
        };
    }
    decide_emit_filters(entry, ctx)
}

/// Laufender Schlüssel- und Floor-Zustand innerhalb der k-Wege-Merge-Schleife.
#[derive(Default)]
struct MergeLoopState {
    last_key: Option<bytes::Bytes>,
    floor_emitted: bool,
    floor_version_seq: u64,
}

/// Ergebnis eines `MergeOperator`-Versuchs für zwei benachbarte Put-Versionen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeAttempt {
    Merged,
    FailedKeep,
    NotApplicable,
}

/// Teil 3 der Compaction-Pipeline: Ausgabe-Schreiber mit I/O-Drosselung und `ST-00b`-Buchführung.
struct MergeWriter {
    builder: SstableBuilder,
    io_bucket: crate::io_budget::TokenBucket,
    history_floor: u64,
    stale: bool,
    written_key: Option<bytes::Bytes>,
}

impl MergeWriter {
    async fn create(
        output_path: &std::path::Path,
        key_manager: Option<Arc<KeyManager>>,
        vfs: Arc<dyn Vfs>,
        max_seq_override: u64,
        io_bucket: crate::io_budget::TokenBucket,
    ) -> Result<Self> {
        let builder = SstableBuilder::create_with_vfs(output_path, key_manager, vfs)
            .await?
            // Seq-Obergrenze der Eingaben erhalten, auch wenn deren Einträge wegfallen.
            .with_max_seq_override(max_seq_override);
        Ok(Self {
            builder,
            io_bucket,
            history_floor: 0,
            stale: false,
            written_key: None,
        })
    }

    async fn write_entry(
        &mut self,
        key: &bytes::Bytes,
        value: &bytes::Bytes,
        seq: u64,
        tx: u64,
        marks_stale: bool,
        track_written_key: bool,
    ) -> Result<()> {
        let entry_bytes = (key.len() + value.len() + 16) as u64;
        self.builder.add(key, value, seq, tx).await?;
        let dup_key = track_written_key && self.written_key.as_ref() == Some(key);
        self.stale |= marks_stale || dup_key;
        if track_written_key {
            self.written_key = Some(key.clone());
        }
        self.io_bucket.charge(entry_bytes).await;
        Ok(())
    }

    fn raise_history_floor(&mut self, seq: u64) {
        self.history_floor = self.history_floor.max(seq);
    }

    fn finish(self) -> Result<MergeOutput> {
        let (_metadata, witness) = self.builder.finish_durable()?;
        Ok(MergeOutput {
            history_floor: self.history_floor,
            stale: self.stale,
            witness,
        })
    }
}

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

    /// Öffnet die frisch geschriebene Ausgabedatei und überträgt `ST-00b`-Horizont und Grabsteinstempel.
    async fn open_compacted_reader(
        &self,
        output_path: &std::path::Path,
        input_ssts: &[Arc<SstableReader>],
        merged_history_floor: u64,
        merged_stale: bool,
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
        // ST-00b: Die Ausgabe erbt die Horizonte der Eingaben und trägt den eigenen.
        new_reader.raise_history_floor(
            input_ssts
                .iter()
                .map(|sst| sst.history_floor())
                .fold(merged_history_floor, u64::max),
        );
        // Ab der ältesten Tabelle liegt nichts mehr darunter: Ohne Grabstein und Altfassung in der
        // Ausgabe ist die Frist erfüllt. Sonst gilt der älteste Stempel der Eingaben weiter.
        let inherited = input_ssts
            .iter()
            .map(|sst| sst.oldest_tombstone_ms())
            .filter(|ms| *ms != 0)
            .min();
        let stamp = match (merged_stale, is_full_compaction) {
            (true, _) => inherited.unwrap_or_else(|| self.deadline_clock.now_unix_ms().max(1)),
            (false, false) => inherited.unwrap_or(0),
            (false, true) => 0,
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
            let min_snapshot_seq = self.snapshot_registry.min_active_seqno();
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
                .open_compacted_reader(
                    &output_path,
                    &input_ssts,
                    merged.history_floor,
                    merged.stale,
                    is_full_compaction,
                )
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
                self.snapshot_registry.min_active_seqno(),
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
            self.snapshot_registry.min_active_seqno(),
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
        .map(|merged| merged.history_floor)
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
                                false,
                            )
                            .await?;
                    }
                    VersionDecision::Drop {
                        raise_history_floor,
                    } => {
                        if let Some(seq) = raise_history_floor {
                            writer.raise_history_floor(seq);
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
                if let Some(seq) = raise_history_floor {
                    writer.raise_history_floor(seq);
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
                writer
                    .write_entry(&item.key, &item.value, item.seq, item.tx, marks_stale, true)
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
        let ctx = VersionContext {
            min_snapshot_seq,
            is_full_compaction,
            // Verschluesselte Werte duerfen nie als Rohbytes gemergt werden.
            merge_enabled: self.merge_operator.is_some() && self.key_manager.is_none(),
            active_gens: &active_gens,
            erase_filter: erase_filter_opt.as_ref(),
        };

        let mut state = MergeLoopState::default();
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
            let entry = VersionEntry::from_item(&item);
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
                    writer.raise_history_floor(entry.raw_seq);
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
mod b599_tests {
    use super::*;
    use contextra_types::{CatalogColId, ChunkSlot, CommitSeq, DocKey, GenerationId, TenantId};

    #[test]
    fn stale_generation_cutover_erkennt_nur_alte_datensaetze_und_vektoren() {
        let tenant = TenantId(1);
        let col = CatalogColId(2);
        let cutover = CommitSeq::from_wire(42);
        let mut active = std::collections::BTreeMap::new();
        active.insert((tenant, col), (GenerationId(1), cutover));

        let old_rec = crate::record::record_key(tenant, col, GenerationId(0), ChunkSlot(0));
        let old_vec = crate::record::vector_key(tenant, col, GenerationId(0), ChunkSlot(0));
        let cur_rec = crate::record::record_key(tenant, col, GenerationId(1), ChunkSlot(0));
        let cur_vec = crate::record::vector_key(tenant, col, GenerationId(1), ChunkSlot(0));
        let other_col =
            crate::record::record_key(tenant, CatalogColId(3), GenerationId(0), ChunkSlot(0));
        let manifest =
            crate::record::manifest_key(tenant, col, &DocKey::try_new(b"doc".to_vec()).unwrap());

        assert_eq!(stale_generation_cutover(&active, &old_rec), Some(cutover));
        assert_eq!(stale_generation_cutover(&active, &old_vec), Some(cutover));
        assert_eq!(stale_generation_cutover(&active, &cur_rec), None);
        assert_eq!(stale_generation_cutover(&active, &cur_vec), None);
        assert_eq!(stale_generation_cutover(&active, &other_col), None);
        assert_eq!(stale_generation_cutover(&active, &manifest), None);
    }

    #[test]
    fn active_generations_accessor_shares_state() {
        let engine = CompactionEngine::new(
            CompactionConfig::default(),
            Arc::new(SnapshotRegistry::new()),
            crate::sstable::create_block_cache(1),
            None,
            Arc::new(contextra_ports::ResourceTracker::new(
                contextra_ports::ResourceBudget {
                    memory_limit: 1024 * 1024,
                },
            )),
            None,
        );
        assert!(engine.active_generations().read().is_empty());
        let cutover = CommitSeq::from_wire(9);
        engine
            .active_generations()
            .write()
            .insert((TenantId(1), CatalogColId(1)), (GenerationId(1), cutover));
        assert_eq!(
            engine
                .active_generations()
                .read()
                .get(&(TenantId(1), CatalogColId(1))),
            Some(&(GenerationId(1), cutover))
        );
    }

    #[test]
    fn decide_version_retention_und_snapshot_pins() {
        let active = ActiveGenMap::new();
        let ctx = VersionContext {
            min_snapshot_seq: 10,
            is_full_compaction: false,
            merge_enabled: false,
            active_gens: &active,
            erase_filter: None,
        };
        let pinned = VersionEntry {
            key: b"k",
            raw_seq: 11,
            is_tombstone: false,
        };
        assert_eq!(
            decide_version(pinned, None, false, true, 9, &ctx),
            VersionDecision::Keep { marks_stale: false }
        );
        let floor = VersionEntry {
            key: b"k",
            raw_seq: 10,
            is_tombstone: false,
        };
        assert_eq!(
            decide_version(floor, None, false, false, 0, &ctx),
            VersionDecision::Keep { marks_stale: false }
        );
        let older = VersionEntry {
            key: b"k",
            raw_seq: 5,
            is_tombstone: false,
        };
        assert_eq!(
            decide_version(older, None, false, true, 10, &ctx),
            VersionDecision::Drop {
                raise_history_floor: Some(10),
            }
        );
    }

    #[test]
    fn decide_version_tombstone_gc_nur_bei_vollverdichtung() {
        let active = ActiveGenMap::new();
        let tomb = VersionEntry {
            key: b"k",
            raw_seq: 10,
            is_tombstone: true,
        };
        let partial = VersionContext {
            min_snapshot_seq: 10,
            is_full_compaction: false,
            merge_enabled: false,
            active_gens: &active,
            erase_filter: None,
        };
        assert_eq!(
            decide_version(tomb, None, false, false, 0, &partial),
            VersionDecision::Keep { marks_stale: true }
        );
        let full = VersionContext {
            is_full_compaction: true,
            ..partial
        };
        assert_eq!(
            decide_version(tomb, None, false, false, 0, &full),
            VersionDecision::Drop {
                raise_history_floor: None,
            }
        );
    }

    #[test]
    fn decide_version_merge_und_altgeneration() {
        let tenant = TenantId(1);
        let col = CatalogColId(2);
        let cutover = CommitSeq::from_wire(15);
        let mut active = ActiveGenMap::new();
        active.insert((tenant, col), (GenerationId(1), cutover));
        let ctx = VersionContext {
            min_snapshot_seq: 20,
            is_full_compaction: true,
            merge_enabled: true,
            active_gens: &active,
            erase_filter: None,
        };
        let cur = VersionEntry {
            key: b"k",
            raw_seq: 9,
            is_tombstone: false,
        };
        let next = VersionEntry {
            key: b"k",
            raw_seq: 8,
            is_tombstone: false,
        };
        assert_eq!(
            decide_version(cur, Some(next), false, false, 0, &ctx),
            VersionDecision::Merge
        );
        assert_eq!(
            decide_version(cur, Some(next), true, false, 0, &ctx),
            VersionDecision::Keep { marks_stale: false }
        );
        let old_gen_key = crate::record::record_key(tenant, col, GenerationId(0), ChunkSlot(0));
        let old_gen_entry = VersionEntry {
            key: &old_gen_key,
            raw_seq: 10,
            is_tombstone: false,
        };
        assert_eq!(
            decide_version(old_gen_entry, None, false, false, 0, &ctx),
            VersionDecision::Drop {
                raise_history_floor: Some(15),
            }
        );
    }

    #[test]
    fn decide_version_tombstone_aktiver_snapshot_vs_abgelaufener_snapshot() {
        let active = ActiveGenMap::new();
        let tomb = VersionEntry {
            key: b"k",
            raw_seq: 12,
            is_tombstone: true,
        };
        let active_snap = VersionContext {
            min_snapshot_seq: 10,
            is_full_compaction: true,
            merge_enabled: false,
            active_gens: &active,
            erase_filter: None,
        };
        assert_eq!(
            decide_version(tomb, None, false, false, 0, &active_snap),
            VersionDecision::Keep { marks_stale: true }
        );
        let expired_snap = VersionContext {
            min_snapshot_seq: 12,
            ..active_snap
        };
        assert_eq!(
            decide_version(tomb, None, false, false, 0, &expired_snap),
            VersionDecision::Drop {
                raise_history_floor: None,
            }
        );
    }

    #[test]
    fn decide_version_altgeneration_respektiert_cutover_snapshot_und_teilverdichtung() {
        let tenant = TenantId(1);
        let col = CatalogColId(2);
        let cutover = CommitSeq::from_wire(15);
        let mut active = ActiveGenMap::new();
        active.insert((tenant, col), (GenerationId(1), cutover));
        let old_gen_key = crate::record::record_key(tenant, col, GenerationId(0), ChunkSlot(0));
        let old_gen_entry = VersionEntry {
            key: &old_gen_key,
            raw_seq: 10,
            is_tombstone: false,
        };

        // Aktiver Snapshot vor cutover_seq hält die alte Generation fest.
        let pinned = VersionContext {
            min_snapshot_seq: 14,
            is_full_compaction: true,
            merge_enabled: false,
            active_gens: &active,
            erase_filter: None,
        };
        assert_eq!(
            decide_version(old_gen_entry, None, false, false, 0, &pinned),
            VersionDecision::Keep { marks_stale: true }
        );

        // Teilverdichtung darf die alte Generation trotz abgelaufenem Snapshot nicht droppen.
        let partial = VersionContext {
            min_snapshot_seq: 15,
            is_full_compaction: false,
            ..pinned
        };
        assert_eq!(
            decide_version(old_gen_entry, None, false, false, 0, &partial),
            VersionDecision::Keep { marks_stale: true }
        );

        // Erst Vollverdichtung mit min_snapshot_seq >= cutover_seq verwirft und hebt den Floor.
        let full = VersionContext {
            is_full_compaction: true,
            ..partial
        };
        assert_eq!(
            decide_version(old_gen_entry, None, false, false, 0, &full),
            VersionDecision::Drop {
                raise_history_floor: Some(15),
            }
        );
    }

    #[test]
    fn check_cancelled_und_backpressure_step_ohne_tokio() {
        assert!(check_cancelled(false, "phase").is_ok());
        let err = check_cancelled(true, "merge stream processing").unwrap_err();
        assert!(err.to_string().contains("merge stream processing"));

        let engine = CompactionEngine::new(
            CompactionConfig {
                max_backpressure_wait: std::time::Duration::from_millis(20),
                check_interval: std::time::Duration::from_millis(5),
                ..CompactionConfig::default()
            },
            Arc::new(SnapshotRegistry::new()),
            crate::sstable::create_block_cache(1),
            None,
            Arc::new(contextra_ports::ResourceTracker::new(
                contextra_ports::ResourceBudget {
                    memory_limit: 1024 * 1024,
                },
            )),
            None,
        );
        let now = engine.clock.monotonic_nanos();
        assert_eq!(
            engine.backpressure_step(now, false).unwrap(),
            BACKPRESSURE_SLEEP
        );
        assert!(engine.backpressure_step(now, true).is_err());

        std::thread::sleep(std::time::Duration::from_millis(25));
        assert!(matches!(
            engine.backpressure_step(now, false),
            Err(contextra_types::ContextraError::MemoryBudgetExceeded { .. })
        ));
    }

    #[test]
    fn run_sync_loop_fuehrt_initial_und_stoppt_bei_sync_cancel() {
        let engine = CompactionEngine::new(
            CompactionConfig {
                check_interval: std::time::Duration::from_millis(5),
                ..CompactionConfig::default()
            },
            Arc::new(SnapshotRegistry::new()),
            crate::sstable::create_block_cache(1),
            None,
            Arc::new(contextra_ports::ResourceTracker::new(
                contextra_ports::ResourceBudget {
                    memory_limit: 1024 * 1024,
                },
            )),
            None,
        );
        let shutdown = crate::lifetime::SyncCancel::new();
        let mut calls = 0usize;
        engine.run_sync_loop(&shutdown, true, || {
            calls += 1;
            if calls >= 2 {
                shutdown.cancel();
            }
            Ok(true)
        });
        assert_eq!(calls, 2);
    }
}
