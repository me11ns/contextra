//! # Crash-Recovery des LSM-Trees (`MFW5` + `MANIFEST V5`, `D-81`, `D-90`, `D-92`, `D-96`)
//!
//! Prüft zuerst Dateisystemklasse (`SPEC §9.3`) und Store-Format rein lesend (`D-92`),
//! lädt gültige SSTables, spielt ausstehende `MFW5`-Segmente streaming mit 1-MiB-Puffer
//! über `CommitApplier` ein (`I-9`..`I-12`, `T-APPLY-1`, `T-APPLY-2`) und startet den
//! WAL-Writer-Aktor sowie Applier-Task.

use super::actor::{apply_batch_to_memtable, ActorInit, Mfw5PipelineHandle};
use super::*;
use crate::budget::BudgetLedger;
use crate::compaction::{CompactionEngine, MergeOperator};
use crate::io_seam::RewriteTarget;
use crate::manifest::{ManifestAccess, ManifestEdit, StoreOpenKind, WalPosition};
use crate::memtable::MemTable;
use crate::sstable::{create_block_cache_with_shards, SstableReader};
use crate::time_index::TimeIndex;
use crate::txn::{SnapshotRegistry, TxBuffer};
use crate::wal::mfw5::{
    discard_unstarted_segment, list_mfw5_segments, unsealed_segment, unstarted_segment,
    Mfw5ReplayReport, Mfw5SegmentReader, OpenReport, SegmentFacts,
};
use contextra_ports::gate::ReadGate;
use contextra_ports::{
    CommitApplier, NoopCommitApplier, ResourceBudget, ResourceTracker, Vfs, WalOp,
};
use contextra_sys::{classify_filesystem, SysFsClass};
use contextra_types::{CommitSeq, ContextraError, FsClass, ProfileId, Result, TOMBSTONE_BIT};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

pub(crate) use crate::util::next_temp_file_counter;

mod preflight;
pub(super) use preflight::*;

/// Prüft Konfigurationsinvarianten und Dateisystemklasse vor jedem Schreibzugriff (`D-57`, `D-201`).
fn validate_open_and_fs(config: &LsmConfig) -> Result<()> {
    if config.block_cache_shards == 0 || !config.block_cache_shards.is_power_of_two() {
        return Err(ContextraError::InvalidInput(
            format!(
                "block_cache_shards must be > 0 and a power of two, got {}",
                config.block_cache_shards
            )
            .into(),
        ));
    }

    // F1.3 / INV-ENOSPC-1 (`D-57`, `D-201`): Dateisystemklasse vor jedem Schreibzugriff prüfen.
    let fs_class = map_fs_class(classify_filesystem(&config.path));
    // B-55c: `tmpfs` nie still als `Local`: ohne ausdrückliches Opt-in abgelehnt.
    if matches!(fs_class, FsClass::OverlayFs) {
        tracing::warn!("Datenverzeichnis liegt auf overlayfs: Dauerhaftigkeit unbelegt");
    }
    if fs_class.is_rejected()
        || (matches!(fs_class, FsClass::Tmpfs) && !config.allow_volatile_fs)
        || (config.effective_reject_cow_fs() && matches!(fs_class, FsClass::CowWithHint))
    {
        return Err(ContextraError::UnsupportedFilesystem { class: fs_class });
    }

    // B-534: Laufzeitmessung der Kernel-/Dateisystemfähigkeiten auf Linux; `ext4 data=journal`
    // wird fail-closed abgelehnt, da `O_DIRECT` und Crash-Dauerhaftigkeit dort nicht gelten.
    #[cfg(target_os = "linux")]
    if config.path.is_dir() {
        match contextra_sys::capabilities::KernelCapabilities::probe(&config.path) {
            Ok(caps) if caps.ext4_data_journal == Some(true) => {
                tracing::error!(
                    pfad = ?config.path,
                    "Datenverzeichnis liegt auf ext4 mit data=journal: fail-closed abgelehnt"
                );
                return Err(ContextraError::UnsupportedFilesystem { class: fs_class });
            }
            Ok(caps) => {
                tracing::debug!(
                    fs_class = ?caps.fs_class,
                    dio_supported = caps.dio_supported,
                    ext4_data_journal = ?caps.ext4_data_journal,
                    outcome = ?caps.outcome,
                    "KernelCapabilities gemessen"
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ContextraError::Io(e)),
        }
    }
    Ok(())
}

/// Legt fehlende Datenverzeichnisse dauerhaft an (`B-55c`).
fn ensure_data_dir_durable_sync(config: &LsmConfig, vfs: &dyn Vfs) -> Result<()> {
    // B-55c: Vor `create_dir_all` fehlende Zwischenverzeichnisse merken, danach bis zum
    // Elternverzeichnis syncen (relative Pfade: `Some("")` -> `"."`).
    let mut dirs_to_sync = Vec::new();
    let mut cur = config.path.as_path();
    while !cur.as_os_str().is_empty() && !vfs.exists(cur)? {
        let parent = crate::io_seam::parent_dir(cur);
        dirs_to_sync.push(parent.to_path_buf());
        if parent == cur || parent == std::path::Path::new(".") {
            break;
        }
        cur = parent;
    }
    vfs.create_dir_all(&config.path)?;
    if dirs_to_sync.is_empty() {
        if let Some(parent) = config.path.parent() {
            let norm = if parent.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                parent
            };
            vfs.sync_dir(norm)?;
        }
    } else {
        for p in dirs_to_sync {
            vfs.sync_dir(&p)?;
        }
    }
    Ok(())
}

/// Synchroner Kern zu [`lock_dir`] (`0-tokio`-Pfad für M-4c).
// Übergangspfad D-194: wird in M-4c vom synchronen `open_full_sync` aufgerufen.
#[allow(dead_code)]
fn lock_dir_sync(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    vfs: &dyn Vfs,
    clock: &dyn contextra_ports::Clock,
) -> Result<(super::lifetime::StoreLifetime, StoreOpenKind)> {
    ensure_data_dir_durable_sync(config, vfs)?;
    let dir_lock = crate::lifetime::acquire_dir_lock_sync(
        &config.path,
        config.durability_mode,
        config.dir_lock_wait,
        clock,
    )?;
    let lifetime = super::lifetime::StoreLifetime::new(dir_lock);
    // SB-28: Zwischen Vorprüfung und Sperre kann ein anderer Öffner den Store angelegt
    // (`Fresh` → bestehend) oder verschlüsselt haben. Nur dieser Befund gilt.
    let open_kind = preflight_sync(config, store_io)?;
    Ok((lifetime, open_kind))
}

/// Legt fehlende Datenverzeichnisse dauerhaft an, erwirbt die Verzeichnissperre und
/// wiederholt die rein lesende Vorprüfung unter der Sperre (`SB-28`).
async fn lock_dir(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    vfs: &dyn Vfs,
    clock: &dyn contextra_ports::Clock,
) -> Result<(super::lifetime::StoreLifetime, StoreOpenKind)> {
    ensure_data_dir_durable_sync(config, vfs)?;

    let dir_lock = super::lifetime::acquire_dir_lock(
        &config.path,
        config.durability_mode,
        config.dir_lock_wait,
        clock,
    )
    .await?;
    let lifetime = super::lifetime::StoreLifetime::new(dir_lock);
    // SB-28: Zwischen Vorprüfung und Sperre kann ein anderer Öffner den Store angelegt
    // (`Fresh` → bestehend) oder verschlüsselt haben. Nur dieser Befund gilt.
    let open_kind = preflight_sync(config, store_io)?;
    Ok((lifetime, open_kind))
}

/// Öffnet oder erzeugt die Verschlüsselungsschlüssel gemäß `open_kind`.
async fn load_keys(
    config: &LsmConfig,
    open_kind: StoreOpenKind,
) -> Result<Option<super::keys::StoreKeys>> {
    match config.encryption_passphrase.clone() {
        Some(passphrase) => Some(super::keys::open_or_create(config, passphrase, open_kind).await),
        None => None,
    }
    .transpose()
}

/// Legt das `MANIFEST` neu an oder öffnet es, prüft `AP3-8`-Invarianten und verankert
/// ausstehende Schlüsselplätze (`D-215`).
async fn load_manifest(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    entropy: &dyn crate::key_source::KeyMaterialSource,
    clock_arc: &Arc<dyn contextra_ports::Clock>,
    keys: Option<super::keys::StoreKeys>,
    open_kind: StoreOpenKind,
) -> Result<(
    crate::manifest::Manifest,
    Option<super::keys::KeyRegistry>,
    bool,
)> {
    let key_manager_ref = keys.as_ref().map(|k| k.key_manager.as_ref());
    let access = ManifestAccess::new(
        store_io.clone(),
        &config.path,
        Arc::clone(clock_arc),
        key_manager_ref,
    )?;
    let manifest = match open_kind {
        StoreOpenKind::Fresh => {
            let store_id = match keys.as_ref().and_then(|k| k.store_id) {
                Some(store_id) => store_id,
                None => {
                    let mut store_id = [0u8; 16];
                    entropy.fill_key_bytes(&mut store_id)?;
                    store_id
                }
            };
            let profile = config.profile.map_or(ProfileId::STANDARD, ProfileId::from);
            let sealed_since_genesis = keys.as_ref().is_some_and(|k| k.registry.is_some());
            access.create_with_flags_sync(store_id, profile, sealed_since_genesis)?
        }
        StoreOpenKind::Existing => access.open_sync()?,
    };
    // `D-215`: Erst das `MANIFEST` mit der Epoche, dann die alten Schlüsselplätze nullen.
    let key_registry = keys.and_then(|k| k.registry);
    // `AP3-8`: v1-Downgrade verhindern (`INCOMPAT_DOC_DEK` erfordert `keys.hdr` v2).
    if manifest.state().doc_dek() && key_registry.is_none() {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    let sealed_since_genesis = manifest.state().sealed_since_genesis();
    // `AP3-8`: Strict-Mode bei `INCOMPAT_SEALED_SINCE_GENESIS` verbietet ein v1-Klartextjournal.
    if sealed_since_genesis
        && crate::erasure::journal::is_legacy_v1_on_disk_sync(
            store_io,
            &config.path.join("erasure"),
        )?
    {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    if let Some(registry) = &key_registry {
        super::keys::anchor_pending(registry, &manifest).await?;
    }
    Ok((manifest, key_registry, sealed_since_genesis))
}

mod cleanup;
use cleanup::*;

mod replay;
use replay::*;

struct BackgroundServicesCtx {
    config: LsmConfig,
    store_io: crate::io_seam::StoreIo,
    vfs: Arc<dyn Vfs>,
    merge_operator: Option<Arc<dyn MergeOperator>>,
    applier: Arc<dyn CommitApplier>,
    lifetime: super::lifetime::StoreLifetime,
    health: Arc<super::health::HealthState>,
    clock_arc: Arc<dyn contextra_ports::Clock>,
    clock_lock: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
    metrics_sink_container: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::MetricsSink>>>,
    erasure: Arc<crate::erasure::StoreErasureKernel>,
    erasure_boot_report: crate::erasure::BootReport,
    manifest: crate::manifest::Manifest,
    key_manager: Option<Arc<contextra_crypto::KeyManager>>,
    key_registry: Option<super::keys::KeyRegistry>,
    sealed_since_genesis: bool,
    block_cache: Arc<crate::sstable::BlockCache>,
    budget_ledger: Arc<BudgetLedger>,
    resource_tracker: Arc<ResourceTracker>,
    snapshot_registry: Arc<SnapshotRegistry>,
    sstables: Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    pins: Arc<super::pins::DurablePins>,
    replay_memtable: MemTable,
    initial_state: super::catalog_state::CatalogState,
    time_index: TimeIndex,
    persisted_time_entries: usize,
    segment_counter: Arc<AtomicU64>,
    open_report: OpenReport,
    lost_vector_segments: Vec<super::ops::segment_restore::LostVectorSegment>,
    derived_rebuild_needed: bool,
    min_replay_seg_id: u32,
    wal_anchor_tag: [u8; 16],
    current_tag: [u8; 16],
    highest_seq: CommitSeq,
    last_seg_info: Option<(u32, std::path::PathBuf, u64, [u8; 16], bool)>,
}

/// So lange wartet ein Commit auf freies Schreibbudget (SPEC §9.1).
const WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

struct ErasureAndManifest {
    erasure: Arc<crate::erasure::StoreErasureKernel>,
    erasure_boot_report: crate::erasure::BootReport,
    manifest: crate::manifest::Manifest,
    key_registry: Option<super::keys::KeyRegistry>,
    sealed_since_genesis: bool,
}

/// Öffnet den Löschkern früh, lädt bzw. erzeugt das `MANIFEST`, hängt es an
/// `pending-delete.list` an und räumt temporäre Löschreste ab (`!fail_closed`).
#[allow(clippy::too_many_arguments)]
async fn open_erasure_and_manifest(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    entropy: &dyn crate::key_source::KeyMaterialSource,
    health: &Arc<super::health::HealthState>,
    clock_arc: &Arc<dyn contextra_ports::Clock>,
    clock_lock: &Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
    keys: Option<super::keys::StoreKeys>,
    key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
    open_kind: StoreOpenKind,
) -> Result<ErasureAndManifest> {
    let erasure_cfg = crate::erasure::StoreErasureConfig::for_data_dir(&config.path);
    let (erasure_kernel, mut erasure_boot_report, erasure_temp_paths) =
        crate::erasure::StoreErasureKernel::open_early_with_key(
            erasure_cfg,
            config.path.clone(),
            store_io.clone(),
            Arc::clone(health),
            Arc::clone(clock_lock),
            key_manager.cloned(),
        )
        .await
        .map_err(|e| ContextraError::Storage(format!("Erasure kernel open failed: {e}").into()))?;
    let erasure = Arc::new(erasure_kernel);

    let (manifest, key_registry, sealed_since_genesis) =
        load_manifest(config, store_io, entropy, clock_arc, keys, open_kind).await?;
    #[cfg(all(not(contextra_loom), any(test, feature = "test-hooks")))]
    {
        let ledger = Arc::new(crate::file_ledger::FileLedger::new(config.path.clone()));
        ledger.sync_manifest_names(&manifest.state());
        store_io.attach_file_ledger(ledger);
    }
    erasure.pending_ref().attach_manifest(manifest.clone())?;
    if !erasure_boot_report.fail_closed {
        erasure_boot_report.pending_deleted = erasure
            .boot_cleanup(&erasure_temp_paths)
            .await
            .map_err(|e| {
                ContextraError::Storage(format!("Erasure kernel open failed: {e}").into())
            })?;
    }

    Ok(ErasureAndManifest {
        erasure,
        erasure_boot_report,
        manifest,
        key_registry,
        sealed_since_genesis,
    })
}

/// S-01 / WPS-05: Konservative Open-Inventur unbekannter abgeleiteter Dateien ohne
/// Manifest-Verweis; vorgemerkte Dateien in `pending-delete.list` bleiben geschützt.
fn inventory_orphan_derived_sync(
    open_kind: StoreOpenKind,
    store_io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    latest_artifacts: &crate::manifest::FusedFlushArtifacts,
    pending: &crate::erasure::pending::PendingDelete,
) -> Result<(u64, u64)> {
    if open_kind != StoreOpenKind::Existing {
        return Ok((0, 0));
    }
    let mut keep = latest_artifacts.file_names();
    // Vorgemerkte Dateien bleiben am Platz: Nach `orphan/` verschoben, hielte der nächste
    // Abbau sie für entfernt, obwohl ihr Inhalt noch da ist.
    keep.extend(
        pending
            .snapshot_entries_sync()
            .map_err(ContextraError::from)?,
    );
    handle_orphan_derived_inventory_sync(store_io, data_dir, &keep, pending)
}

/// WPS-03 (§3.4) + `F-01`: Sichten zuerst aus den Segmenten des letzten `FusedFlush` setzen.
/// Beschädigte Segmente sortiert `restore_segments` aus; SSTable, WAL und Manifest bleiben
/// fail-closed.
#[allow(clippy::too_many_arguments)]
async fn restore_initial_segments(
    store_io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    manifest: &crate::manifest::Manifest,
    latest_artifacts: &crate::manifest::FusedFlushArtifacts,
    restorable_views_seq: Option<CommitSeq>,
    key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
    initial_state: &super::catalog_state::CatalogState,
    applier: &dyn CommitApplier,
    now_unix_nanos: u64,
    open_report: &mut OpenReport,
) -> Result<(bool, Vec<super::ops::segment_restore::LostVectorSegment>)> {
    let restore = super::ops::segment_restore::restore_segments(
        store_io,
        data_dir,
        &latest_artifacts.segments,
        restorable_views_seq,
        key_manager.map(Arc::as_ref),
        initial_state,
        now_unix_nanos,
    )
    .await?;
    if let Some(views) = &restore.views {
        applier.restore(views)?;
        open_report.segments_loaded = restore.loaded;
    }
    if let Some(healthy) = restore.cleaned {
        let st = manifest.state();
        let mut cleaned = st.latest_artifacts().clone();
        cleaned.segments = healthy;
        let edit = ManifestEdit::default().artifacts(st.artifacts_seq(), &cleaned)?;
        manifest.publish_sync(edit)?;
    }
    open_report.derived_segments_degraded_total = restore.derived_broken;
    open_report.quarantine_files = open_report
        .quarantine_files
        .saturating_add(restore.quarantined);
    Ok((restore.rebuild_needed, restore.lost_vectors))
}

struct PreparedReplay {
    block_cache: Arc<crate::sstable::BlockCache>,
    sstables_vec: Vec<Arc<SstableReader>>,
    max_ram_bytes: u64,
    budget_ledger: Arc<BudgetLedger>,
    resource_tracker: Arc<ResourceTracker>,
    replay_flush_threshold: u64,
    initial_state: super::catalog_state::CatalogState,
    time_index: TimeIndex,
    persisted_time_entries: usize,
    wal_segments: Vec<(u32, std::path::PathBuf)>,
    min_replay_seg_id: u32,
    wal_anchor_tag: [u8; 16],
    sst_hwm: CommitSeq,
    next_expected_seq: CommitSeq,
    highest_seq: CommitSeq,
    open_report: OpenReport,
}

/// Bereitet Inventur, Startup-Cleanup, SSTable-Öffnung, Replay-Budget, Katalogzeilen und
/// bereinigte WAL-Segmentliste vor dem eigentlichen Replay vor.
#[allow(clippy::too_many_arguments)]
fn prepare_replay_state_sync(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    vfs: &Arc<dyn Vfs>,
    key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
    erasure: &crate::erasure::StoreErasureKernel,
    erasure_boot_report: &mut crate::erasure::BootReport,
    manifest_state: &crate::manifest::ManifestState,
    open_kind: StoreOpenKind,
    recovery_policy: super::config::RecoveryPolicy,
    clock: &dyn contextra_ports::Clock,
) -> Result<PreparedReplay> {
    let wal_checkpoint = manifest_state.wal_checkpoint();
    let manifest_applied_seq = manifest_state.applied_seq();
    let latest_artifacts = manifest_state.latest_artifacts();

    let (orphan_derived_quarantined, orphan_derived_deleted) = inventory_orphan_derived_sync(
        open_kind,
        store_io,
        &config.path,
        latest_artifacts,
        erasure.pending_ref(),
    )?;

    let listed_ssts = manifest_state.sst_names();
    let StartupCleanup {
        sst_files,
        reported_orphans,
        mut cleanup_failed_total,
        cleanup_sync_dir_failed,
    } = cleanup_startup_dir_sync(
        config,
        store_io,
        erasure.pending_ref(),
        &listed_ssts,
        recovery_policy,
        clock,
    )?;
    erasure_boot_report.orphans = reported_orphans;

    let (block_cache, sstables_vec, max_sst_seq) =
        open_sstables_sync(config, vfs, key_manager, sst_files)?;

    let max_ram_bytes = config
        .max_ram_mb
        .saturating_mul(1024 * 1024)
        .max(256 * 1024);
    let budget_ledger = Arc::new(BudgetLedger::new(max_ram_bytes));
    let resource_tracker = Arc::new(ResourceTracker::new(ResourceBudget {
        memory_limit: max_ram_bytes,
    }));
    // WPS-08: höchstens die Hälfte des Budgets im Replay-RAM, damit ein großer letzter
    // Batch nach dem letzten Zwischen-Flush noch hineinpasst.
    let replay_flush_threshold = budget_ledger
        .write_share_bytes()
        .min(max_ram_bytes / 2)
        .max(64 * 1024);

    let (initial_state, time_index) = load_catalog_rows(&sstables_vec, erasure.gate_ref())?;
    let persisted_time_entries = time_index.len();

    let mut wal_segments = list_mfw5_segments(store_io, &config.path)?;
    let min_replay_seg_id = wal_checkpoint.map_or(0, |cp| cp.min_replay_seg_id);
    // I-STO-7: Segmente unter dem Checkpoint stammen aus einem Absturz zwischen Manifest
    // und Unlink; der Replay überspringt sie ohnehin, also gleich entfernen.
    let pending = erasure.pending_ref();
    let sync_failures_before = pending.sync_failures();
    let stale_wal_deleted = remove_stale_wal_segments_sync(
        pending,
        &mut wal_segments,
        min_replay_seg_id,
        &mut cleanup_failed_total,
    );
    let sync_dir_failed_total = cleanup_sync_dir_failed
        .saturating_add(pending.sync_failures().saturating_sub(sync_failures_before));
    let quarantine_files = count_quarantine_files(store_io, &config.path)?;
    let wal_anchor_tag = wal_checkpoint.map_or([0u8; 16], |cp| cp.anchor_tag);
    let sst_hwm = crate::manifest::wire_seq_to_commit(max_sst_seq);
    let next_expected_seq = manifest_applied_seq.next().unwrap_or(manifest_applied_seq);
    let highest_seq = manifest_applied_seq.max(sst_hwm);

    let open_report = OpenReport {
        orphan_derived_deleted,
        orphan_derived_quarantined,
        stale_wal_deleted,
        quarantine_files,
        cleanup_failed_total,
        sync_dir_failed_total,
        ..OpenReport::default()
    };

    Ok(PreparedReplay {
        block_cache,
        sstables_vec,
        max_ram_bytes,
        budget_ledger,
        resource_tracker,
        replay_flush_threshold,
        initial_state,
        time_index,
        persisted_time_entries,
        wal_segments,
        min_replay_seg_id,
        wal_anchor_tag,
        sst_hwm,
        next_expected_seq,
        highest_seq,
        open_report,
    })
}

struct PostReplayCtx<'a> {
    config: &'a LsmConfig,
    store_io: &'a crate::io_seam::StoreIo,
    manifest: &'a crate::manifest::Manifest,
    block_cache: &'a crate::sstable::BlockCache,
    erasure: &'a crate::erasure::StoreErasureKernel,
    erasure_boot_report: &'a crate::erasure::BootReport,
    health: &'a super::health::HealthState,
    key_registry: Option<&'a super::keys::KeyRegistry>,
    budget_ledger: &'a BudgetLedger,
    resource_tracker: &'a ResourceTracker,
    snapshot_registry: &'a Arc<SnapshotRegistry>,
    max_ram_bytes: u64,
    derived_rebuild_needed: bool,
    highest_seq: CommitSeq,
}

/// Schließt die Phase nach dem WAL-Replay ab: SSTable-Sortierung, Stage-Bereinigung
/// (`WPS-10`), `orphan_deks_collected` (`AP3-7`), Budget-Prüfung (`WPS-08`) und
/// `DurablePins`.
async fn finalize_after_replay(
    ctx: PostReplayCtx<'_>,
    mut sstables_vec: Vec<Arc<SstableReader>>,
    initial_state: &mut super::catalog_state::CatalogState,
    replay_memtable: &MemTable,
    open_report: &mut OpenReport,
) -> Result<(
    Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    Arc<super::pins::DurablePins>,
)> {
    sstables_vec.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);
    let published = ctx.manifest.state();
    for sst in &sstables_vec {
        sst.set_oldest_tombstone_ms(published.oldest_tombstone_ms(sst.file_path()));
    }
    open_report.visible_seq = ctx.highest_seq;
    ctx.manifest.adopt_history_floor(ctx.highest_seq.as_u64())?;

    let sstables_vec = remove_orphan_stages_sync(
        OrphanStageCtx {
            data_dir: &ctx.config.path,
            store_io: ctx.store_io,
            manifest: ctx.manifest,
            block_cache: ctx.block_cache,
            pending: ctx.erasure.pending_ref(),
            initial_state,
        },
        sstables_vec,
        open_report,
    )?;

    // `D-229` §3 (AP3-7): Nach vollständigem WAL-Replay und Stage-Bereinigung, vor dem Start
    // des Schreibers und vor Rückgabe des Handles (exklusiver Zugriff), unreferenzierte
    // Dokument-DEKs fail-safe einsammeln.
    if let Some(registry) = ctx.key_registry {
        open_report.orphan_deks_collected =
            super::doc_keys::collect_orphan_deks_sync(super::doc_keys::OrphanDekScan {
                registry,
                manifest: ctx.manifest,
                io: ctx.store_io,
                data_dir: &ctx.config.path,
                erasure: ctx.erasure,
                erasure_boot_report: ctx.erasure_boot_report,
                health: ctx.health,
                derived_rebuild_needed: ctx.derived_rebuild_needed,
                open_report,
                catalog: initial_state,
                sstables: &sstables_vec,
                replay_memtable,
            })?;
    }

    // `B-599`: Aus den Katalogzeilen geladene Generationswechsel ohne eigene `cutover_seq`
    // gelten konservativ als beim letzten bekannten Stand geschehen.
    initial_state.init_loaded_cutover_seqs(ctx.highest_seq);

    let remaining_mem_bytes = replay_memtable.size() as u64;
    if remaining_mem_bytes > 0 {
        ctx.budget_ledger.add_memtable_bytes(remaining_mem_bytes);
        // Replay-Daten liegen schon im RAM und dürfen nicht verworfen werden;
        // eine Budgetüberschreitung wird sichtbar gemacht statt verschluckt.
        // WPS-08 (SB-08): fail-closed statt `warn!`. Nach den Zwischen-Flushes ist der Rest
        // kleiner als die Schwelle; ein Treffer hier heißt, die Konfiguration passt nicht.
        if ctx
            .resource_tracker
            .consume_memory(remaining_mem_bytes)
            .is_err()
        {
            return Err(ContextraError::ReplayBudgetExceeded {
                needed: remaining_mem_bytes,
                limit: ctx.max_ram_bytes,
            });
        }
    }

    let sstables = Arc::new(crate::lsm::lock_order::OrderedRwLock::new(
        crate::lsm::lock_order::RANK_SSTABLES_RWLOCK,
        sstables_vec,
    ));

    let pins = Arc::new(super::pins::DurablePins::load_sync(
        ctx.config.path.clone(),
        ctx.store_io.clone(),
        Arc::clone(ctx.snapshot_registry),
    )?);

    Ok((sstables, pins))
}

type FlushCtxInit = (
    TxBuffer<(Vec<u8>, Vec<u8>)>,
    super::ops::compaction::FlushCtx,
);

struct RuntimeLocks {
    staged_ssts: Arc<crate::lsm::ops::cutover::StagedSsts>,
    catalog_mutex: Arc<crate::lsm::lock_order::OrderedMutex<()>>,
    rewrite_gate: Arc<crate::lsm::lock_order::OrderedRwLock<()>>,
    flush_mutex: Arc<crate::lsm::lock_order::OrderedMutex<()>>,
    read_view: super::ops::read::ReadViewSlot,
    state: Arc<crate::lsm::lock_order::OrderedRwLock<LsmState>>,
}

struct InitialWalSegment {
    active_seg_id: u32,
    active_seg_path: std::path::PathBuf,
    active_seg_offset: u64,
    active_header_written: bool,
    initial_prev_tag: [u8; 16],
    initial_sealed_wal_paths: Vec<std::path::PathBuf>,
}

struct OpenReplayStage<'a> {
    config: &'a LsmConfig,
    store_io: &'a crate::io_seam::StoreIo,
    vfs: &'a Arc<dyn Vfs>,
    key_manager: Option<&'a Arc<contextra_crypto::KeyManager>>,
    key_registry: Option<&'a super::keys::KeyRegistry>,
    erasure: &'a crate::erasure::StoreErasureKernel,
    erasure_boot_report: &'a crate::erasure::BootReport,
    health: &'a super::health::HealthState,
    manifest: &'a crate::manifest::Manifest,
    applier: &'a dyn CommitApplier,
    clock: &'a dyn contextra_ports::Clock,
    snapshot_registry: &'a Arc<SnapshotRegistry>,
    wal_checkpoint_present: bool,
    manifest_applied_seq: CommitSeq,
    confirmed_wal: WalPosition,
    latest_artifacts: &'a crate::manifest::FusedFlushArtifacts,
    restorable_views_seq: Option<CommitSeq>,
    recovery_policy: super::config::RecoveryPolicy,
    sealed_since_genesis: bool,
}

struct ReplayedOpenState {
    sstables: Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    pins: Arc<super::pins::DurablePins>,
    replay_memtable: MemTable,
    initial_state: super::catalog_state::CatalogState,
    time_index: TimeIndex,
    open_report: OpenReport,
    lost_vector_segments: Vec<super::ops::segment_restore::LostVectorSegment>,
    derived_rebuild_needed: bool,
    current_tag: [u8; 16],
    highest_seq: CommitSeq,
    last_seg_info: Option<(u32, std::path::PathBuf, u64, [u8; 16], bool)>,
}

/// Führt Segment-Wiederherstellung, WAL-Replay und Abschlussphase nach `prepare_replay_state`
/// in unveränderter Reihenfolge aus.
async fn replay_and_finalize_open(
    stage: OpenReplayStage<'_>,
    prepared: &mut PreparedReplay,
) -> Result<ReplayedOpenState> {
    let mut replay_memtable = MemTable::new();
    let effective_tail_policy =
        if matches!(stage.recovery_policy, super::config::RecoveryPolicy::Fail) {
            crate::wal::mfw5::WalTailPolicy::Fail
        } else {
            stage.config.wal_tail_policy
        };

    let (derived_rebuild_needed, lost_vector_segments) = restore_initial_segments(
        stage.store_io,
        &stage.config.path,
        stage.manifest,
        stage.latest_artifacts,
        stage.restorable_views_seq,
        stage.key_manager,
        &prepared.initial_state,
        stage.applier,
        stage.clock.now_unix_nanos(),
        &mut prepared.open_report,
    )
    .await?;
    let applier_from_seq = stage.restorable_views_seq.unwrap_or(CommitSeq::ZERO);

    let WalReplayOutcome {
        current_tag,
        highest_seq,
        last_seg_info,
    } = replay_wal_segments(
        WalReplayCtx {
            config: stage.config,
            store_io: stage.store_io,
            vfs: stage.vfs,
            key_manager: stage.key_manager,
            manifest: stage.manifest,
            block_cache: &prepared.block_cache,
            applier: stage.applier,
            gate: stage.erasure.gate_ref(),
            wal_segments: &prepared.wal_segments,
            min_replay_seg_id: prepared.min_replay_seg_id,
            has_wal_checkpoint: stage.wal_checkpoint_present,
            manifest_applied_seq: stage.manifest_applied_seq,
            confirmed_wal: stage.confirmed_wal,
            applier_from_seq,
            effective_tail_policy,
            replay_flush_threshold: prepared.replay_flush_threshold,
            sealed_since_genesis: stage.sealed_since_genesis,
            sst_hwm: prepared.sst_hwm,
        },
        WalReplayState {
            initial_state: &mut prepared.initial_state,
            time_index: &mut prepared.time_index,
            replay_memtable: &mut replay_memtable,
            sstables_vec: &mut prepared.sstables_vec,
            open_report: &mut prepared.open_report,
            current_tag: prepared.wal_anchor_tag,
            next_expected_seq: prepared.next_expected_seq,
            highest_seq: prepared.highest_seq,
        },
    )
    .await?;

    let sstables_vec = std::mem::take(&mut prepared.sstables_vec);
    let (sstables, pins) = finalize_after_replay(
        PostReplayCtx {
            config: stage.config,
            store_io: stage.store_io,
            manifest: stage.manifest,
            block_cache: &prepared.block_cache,
            erasure: stage.erasure,
            erasure_boot_report: stage.erasure_boot_report,
            health: stage.health,
            key_registry: stage.key_registry,
            budget_ledger: &prepared.budget_ledger,
            resource_tracker: &prepared.resource_tracker,
            snapshot_registry: stage.snapshot_registry,
            max_ram_bytes: prepared.max_ram_bytes,
            derived_rebuild_needed,
            highest_seq,
        },
        sstables_vec,
        &mut prepared.initial_state,
        &replay_memtable,
        &mut prepared.open_report,
    )
    .await?;

    Ok(ReplayedOpenState {
        sstables,
        pins,
        replay_memtable,
        initial_state: std::mem::take(&mut prepared.initial_state),
        time_index: std::mem::replace(&mut prepared.time_index, TimeIndex::new()),
        open_report: std::mem::take(&mut prepared.open_report),
        lost_vector_segments,
        derived_rebuild_needed,
        current_tag,
        highest_seq,
        last_seg_info,
    })
}

impl LsmStorage {
    pub async fn new(config: LsmConfig) -> Result<Self> {
        Self::open_full(
            config,
            None,
            super::config::RecoveryPolicy::Quarantine,
            Arc::new(NoopCommitApplier),
        )
        .await
    }

    pub async fn new_with_recovery_policy(
        config: LsmConfig,
        recovery_policy: super::config::RecoveryPolicy,
    ) -> Result<Self> {
        Self::open_full(config, None, recovery_policy, Arc::new(NoopCommitApplier)).await
    }

    pub async fn open_with_recovery_policy(
        config: LsmConfig,
        recovery_policy: super::config::RecoveryPolicy,
    ) -> Result<Self> {
        Self::new_with_recovery_policy(config, recovery_policy).await
    }

    pub async fn new_with_merge_operator(
        config: LsmConfig,
        merge_operator: Option<Arc<dyn MergeOperator>>,
    ) -> Result<Self> {
        Self::open_full(
            config,
            merge_operator,
            super::config::RecoveryPolicy::Quarantine,
            Arc::new(NoopCommitApplier),
        )
        .await
    }

    pub(super) async fn open_full(
        mut config: LsmConfig,
        merge_operator: Option<Arc<dyn MergeOperator>>,
        recovery_policy: super::config::RecoveryPolicy,
        applier: Arc<dyn CommitApplier>,
    ) -> Result<Self> {
        validate_open_and_fs(&config)?;

        let env = config.env.clone();
        let store_io = env.io.clone();
        let vfs: Arc<dyn Vfs> = Arc::clone(store_io.vfs());

        // D-92: Ablehnung vor jeder Mutation (Verzeichnis, Sperrdateien, `keys.hdr`, MANIFEST),
        // damit ein abgelehntes Verzeichnis bitgleich bleibt. Der Befund ist nur ein Schutz;
        // maßgeblich ist die Wiederholung unter der Sperre (SB-28).
        preflight_sync(&config, &store_io)?;

        let (lifetime, open_kind) =
            lock_dir(&config, &store_io, vfs.as_ref(), env.clock.as_ref()).await?;

        let keys = load_keys(&config, open_kind).await?;
        let key_manager = keys.as_ref().map(|k| Arc::clone(&k.key_manager));
        let health = Arc::new(super::health::HealthState::default());
        // `INV-DELETE-5`: `Regulated` verkürzt die Löschfrist, nie verlängert es sie.
        if config.profile == Some(contextra_types::DeploymentProfile::Regulated) {
            let regulated = std::time::Duration::from_secs(
                u64::from(contextra_types::PURGE_DEADLINE_HOURS_REGULATED) * 3600,
            );
            config.compaction.tombstone_deadline =
                config.compaction.tombstone_deadline.min(regulated);
        }
        let clock_arc: Arc<dyn contextra_ports::Clock> = Arc::clone(&env.clock);
        let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock_arc)));
        let metrics_sink_container = Arc::new(parking_lot::RwLock::new(Arc::new(
            contextra_ports::NoopMetricsSink,
        )
            as Arc<dyn contextra_ports::MetricsSink>));

        let ErasureAndManifest {
            erasure,
            mut erasure_boot_report,
            manifest,
            key_registry,
            sealed_since_genesis,
        } = open_erasure_and_manifest(
            &config,
            &store_io,
            env.entropy.as_ref(),
            &health,
            &clock_arc,
            &clock_lock,
            keys,
            key_manager.as_ref(),
            open_kind,
        )
        .await?;

        let manifest_state = manifest.state();
        let latest_artifacts = manifest_state.latest_artifacts().clone();
        let mut prepared = prepare_replay_state_sync(
            &config,
            &store_io,
            &vfs,
            key_manager.as_ref(),
            &erasure,
            &mut erasure_boot_report,
            &manifest_state,
            open_kind,
            recovery_policy,
            clock_arc.as_ref(),
        )?;
        let segment_counter = Arc::new(AtomicU64::new(0));
        let snapshot_registry = Arc::new(SnapshotRegistry::with_clock(Arc::clone(&clock_arc)));

        let replayed = replay_and_finalize_open(
            OpenReplayStage {
                config: &config,
                store_io: &store_io,
                vfs: &vfs,
                key_manager: key_manager.as_ref(),
                key_registry: key_registry.as_ref(),
                erasure: &erasure,
                erasure_boot_report: &erasure_boot_report,
                health: &health,
                manifest: &manifest,
                applier: applier.as_ref(),
                clock: clock_arc.as_ref(),
                snapshot_registry: &snapshot_registry,
                wal_checkpoint_present: manifest_state.wal_checkpoint().is_some(),
                manifest_applied_seq: manifest_state.applied_seq(),
                confirmed_wal: manifest_state.confirmed_wal(),
                latest_artifacts: &latest_artifacts,
                restorable_views_seq: manifest_state.restorable_views_seq(),
                recovery_policy,
                sealed_since_genesis,
            },
            &mut prepared,
        )
        .await?;

        Self::start_background_services(BackgroundServicesCtx {
            config,
            store_io,
            vfs,
            merge_operator,
            applier,
            lifetime,
            health,
            clock_arc,
            clock_lock,
            metrics_sink_container,
            erasure,
            erasure_boot_report,
            manifest,
            key_manager,
            key_registry,
            sealed_since_genesis,
            block_cache: prepared.block_cache,
            budget_ledger: prepared.budget_ledger,
            resource_tracker: prepared.resource_tracker,
            snapshot_registry,
            sstables: replayed.sstables,
            pins: replayed.pins,
            replay_memtable: replayed.replay_memtable,
            initial_state: replayed.initial_state,
            time_index: replayed.time_index,
            persisted_time_entries: prepared.persisted_time_entries,
            segment_counter,
            open_report: replayed.open_report,
            lost_vector_segments: replayed.lost_vector_segments,
            derived_rebuild_needed: replayed.derived_rebuild_needed,
            min_replay_seg_id: prepared.min_replay_seg_id,
            wal_anchor_tag: prepared.wal_anchor_tag,
            current_tag: replayed.current_tag,
            highest_seq: replayed.highest_seq,
            last_seg_info: replayed.last_seg_info,
        })
        .await
    }

    /// Startet den `SystemPressureMonitor` mit angebundenem `MetricsSink`.
    fn spawn_pressure_monitor(
        spawner: &crate::lsm::lifetime::StoreSpawner,
        clock_arc: &Arc<dyn contextra_ports::Clock>,
        metrics_sink_container: &Arc<parking_lot::RwLock<Arc<dyn contextra_ports::MetricsSink>>>,
    ) -> tokio::sync::watch::Receiver<crate::system_pressure::SystemPressure> {
        let pressure_monitor = crate::system_pressure::SystemPressureMonitor::new_with_clock(
            std::time::Duration::from_millis(100),
            Arc::clone(clock_arc),
        );
        let pressure_rx = pressure_monitor.pressure_rx.clone();
        let ct_pressure = spawner.cancel_token();
        let metrics_sink_for_pressure = Arc::clone(metrics_sink_container);
        spawner.spawn(async move {
            pressure_monitor
                .run_with_metrics_sink(ct_pressure, || 0, || 0, 0, Some(metrics_sink_for_pressure))
                .await;
        });
        pressure_rx
    }

    /// Konfiguriert die `CompactionEngine`, synchronisiert die aktiven Generationen (`B-599`)
    /// und startet den Hintergrund-Loop.
    #[allow(clippy::too_many_arguments)]
    fn spawn_compaction_engine(
        config: &LsmConfig,
        vfs: &Arc<dyn Vfs>,
        merge_operator: Option<Arc<dyn MergeOperator>>,
        lifetime: &super::lifetime::StoreLifetime,
        clock_arc: &Arc<dyn contextra_ports::Clock>,
        erasure: &Arc<crate::erasure::StoreErasureKernel>,
        manifest: &crate::manifest::Manifest,
        key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
        block_cache: &Arc<crate::sstable::BlockCache>,
        resource_tracker: &Arc<ResourceTracker>,
        snapshot_registry: &Arc<SnapshotRegistry>,
        sstables: &Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        catalog_mutex: &Arc<crate::lsm::lock_order::OrderedMutex<()>>,
        rewrite_gate: &Arc<crate::lsm::lock_order::OrderedRwLock<()>>,
        read_view: &super::ops::read::ReadViewSlot,
        staged_ssts: &Arc<crate::lsm::ops::cutover::StagedSsts>,
        pressure_rx: &tokio::sync::watch::Receiver<crate::system_pressure::SystemPressure>,
        initial_state: &super::catalog_state::CatalogState,
    ) -> Arc<CompactionEngine> {
        let mut compaction_engine_builder = CompactionEngine::new(
            config.compaction.clone(),
            Arc::clone(snapshot_registry),
            Arc::clone(block_cache),
            key_manager.cloned(),
            Arc::clone(resource_tracker),
            Some(manifest.clone()),
        )
        .with_catalog_mutex(Arc::clone(catalog_mutex))
        .with_rewrite_gate(Arc::clone(rewrite_gate))
        .with_read_view(Arc::clone(read_view))
        .with_spawner(lifetime.spawner())
        .with_pressure_rx(pressure_rx.clone())
        .with_vfs(Arc::clone(vfs))
        .with_clock(Arc::clone(clock_arc))
        .with_deadline_clock(manifest.deadline_clock())
        .with_erase_filter(
            Arc::clone(erasure.gate_ref()),
            erasure.global_collapse_handle(),
        )
        .with_pending_delete(Arc::clone(erasure.pending_ref()))
        .with_staged_ssts(Arc::clone(staged_ssts));

        if let Some(mo) = merge_operator {
            compaction_engine_builder = compaction_engine_builder.with_merge_operator(mo);
        }
        let compaction_engine = Arc::new(compaction_engine_builder);
        // Vor dem Start der Verdichtung: Ohne den Stand bliebe eine abgelöste Generation in
        // einer ungestempelten Ausgabe liegen (`B-599`).
        crate::lsm::catalog_state::sync_active_generations(
            compaction_engine.active_generations(),
            initial_state.active_generations(),
        );

        let spawner = lifetime.spawner();
        let compaction_engine_for_loop = Arc::clone(&compaction_engine);
        let compaction_sstables = Arc::clone(sstables);
        let compaction_path = config.path.clone();
        let ct_clone = spawner.cancel_token();
        spawner.spawn(async move {
            compaction_engine_for_loop
                .run_loop(compaction_sstables, compaction_path, ct_clone)
                .await;
        });
        compaction_engine
    }

    /// Bestimmt das Start-WAL-Segment für den Writer und kapselt verschlüsselte Altsegmente
    /// ohne Flag `0x02` (`B-304`) als bereits versiegelt.
    fn resolve_initial_wal_segment(
        data_dir: &std::path::Path,
        min_replay_seg_id: u32,
        current_tag: [u8; 16],
        last_seg_info: Option<(u32, std::path::PathBuf, u64, [u8; 16], bool)>,
    ) -> Result<InitialWalSegment> {
        let mut initial_sealed_wal_paths = Vec::new();
        let (
            active_seg_id,
            active_seg_path,
            active_seg_offset,
            active_header_written,
            initial_prev_tag,
        ) = match last_seg_info {
            Some((seg_id, seg_path, _valid_end_offset, last_tag, true)) => {
                // `B-304`: Verschlüsseltes Altsegment ohne Flag `0x02` (roher Store-DEK) als
                // versiegelt behandeln und den Writer auf `seg_id + 1` starten, damit keine
                // gemischten Schlüssel in einem Segment entstehen.
                let next_seg_id = seg_id.checked_add(1).ok_or_else(|| {
                    ContextraError::limit_exceeded(u32::MAX as usize, "WAL segment id overflow")
                })?;
                let next_seg_path = data_dir.join(format!("wal_{:06}.wal", next_seg_id));
                initial_sealed_wal_paths.push(seg_path);
                (next_seg_id, next_seg_path, 0, false, last_tag)
            }
            Some((seg_id, seg_path, valid_end_offset, last_tag, false)) => {
                (seg_id, seg_path, valid_end_offset, true, last_tag)
            }
            None => {
                let seg_id = min_replay_seg_id.max(1);
                let seg_path = data_dir.join(format!("wal_{:06}.wal", seg_id));
                (seg_id, seg_path, 0, false, current_tag)
            }
        };
        Ok(InitialWalSegment {
            active_seg_id,
            active_seg_path,
            active_seg_offset,
            active_header_written,
            initial_prev_tag,
            initial_sealed_wal_paths,
        })
    }

    /// Startet nach `finalize_boot_gates` den Auto-Flush-, Frist-, Reserve-,
    /// Platzwiederherstellungs- und Merge-Loop (`ST-18`, `B-593`, `D-98`, `SB-33`).
    async fn spawn_background_loops(
        &self,
        reserve: Arc<crate::lsm::reserve::EraseReserve>,
    ) -> Result<()> {
        // ST-18: Auto-Flush erst nach vollständigem Boot starten.
        let spawner = self.lifetime.spawner();
        spawner.spawn(super::flush::run_flush_loop(
            self.flush_ctx.clone(),
            Arc::clone(&self.flush_notify),
            Arc::clone(&self.health),
            spawner.cancel_token(),
        ));
        // `B-593`: Frist auch bei ruhendem Store.
        spawner.spawn(super::flush::run_deadline_loop(
            self.flush_ctx.clone(),
            self.config.compaction.check_interval,
            self.config.compaction.tombstone_deadline,
            spawner.cancel_token(),
        ));
        // `D-98`: Reserve anlegen. Fehlt der Platz, öffnet der Store lesend statt zu scheitern.
        let filling = Arc::clone(&reserve);
        let filled = tokio::task::spawn_blocking(move || filling.refill())
            .await
            .map_err(|e| ContextraError::Storage(format!("RESERVE-Task: {e}").into()))?;
        if let Err(error) = filled {
            if !crate::lsm::ops::compaction::is_enospc_error(&error) {
                return Err(error);
            }
            tracing::warn!(%error, "Kein Platz für RESERVE, Store öffnet ReadOnlyDegraded");
            self.pipeline.set_read_only_degraded(true).await;
        }

        // `SB-33`, `INV-ENOSPC-1`: Neuschreib-Reserve plus eine volle MemTable müssen wieder passen.
        let reserve_bytes = resolve_reserve_fallback(reserve.bytes(), self.config.profile);
        let required_free = reserve_bytes
            .saturating_add(u64::try_from(self.config.memtable_size_limit).unwrap_or(u64::MAX));
        spawner.spawn(super::flush::run_space_recovery(
            self.pipeline.clone(),
            Arc::clone(&self.config.env.free_space),
            self.config.path.clone(),
            required_free,
            reserve,
            Arc::clone(&self.flush_notify),
            spawner.cancel_token(),
        ));
        spawner.spawn(super::ops::segment_merge::run_merge_loop(
            self.flush_ctx.clone(),
            spawner.cancel_token(),
        ));
        Ok(())
    }

    /// Startet den `MFW5`-WAL-Writer-Aktor samt Flush-Trigger (`SB-32`).
    #[allow(clippy::too_many_arguments)]
    fn spawn_wal_pipeline(
        config: &LsmConfig,
        store_io: &crate::io_seam::StoreIo,
        reserve: &Arc<crate::lsm::reserve::EraseReserve>,
        key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
        clock_arc: &Arc<dyn contextra_ports::Clock>,
        applier: Arc<dyn CommitApplier>,
        state: &Arc<crate::lsm::lock_order::OrderedRwLock<LsmState>>,
        read_view: &super::ops::read::ReadViewSlot,
        snapshot_registry: &Arc<SnapshotRegistry>,
        budget_ledger: &Arc<BudgetLedger>,
        highest_seq: CommitSeq,
        time_index: TimeIndex,
        persisted_time_entries: usize,
        manifest: &crate::manifest::Manifest,
        initial_wal: InitialWalSegment,
        initial_state: super::catalog_state::CatalogState,
        active_generations: crate::lsm::catalog_state::ActiveGenerations,
        lifetime: &super::lifetime::StoreLifetime,
        gate: &Arc<crate::erasure::gate::StoreGate>,
        sealed_since_genesis: bool,
        flush_notify: &Arc<tokio::sync::Notify>,
    ) -> Result<(
        Mfw5PipelineHandle,
        Arc<tokio::sync::Mutex<Vec<std::path::PathBuf>>>,
    )> {
        let sealed_wal_paths = Arc::new(tokio::sync::Mutex::new(
            initial_wal.initial_sealed_wal_paths,
        ));
        let max_segment_bytes = u64::try_from(config.memtable_size_limit)
            .unwrap_or(64 * 1024 * 1024)
            .max(64 * 1024);

        let pipeline = Mfw5PipelineHandle::spawn(ActorInit {
            reserve: Arc::clone(reserve),
            data_dir: config.path.clone(),
            durability_mode: config.durability_mode,
            max_segment_bytes,
            key_manager: key_manager.cloned(),
            clock: Arc::clone(clock_arc),
            entropy: Arc::clone(&config.env.entropy),
            applier,
            state: Arc::clone(state),
            read_view: Some(Arc::clone(read_view)),
            snapshots: Arc::clone(snapshot_registry),
            budget: Arc::clone(budget_ledger),
            initial_seq: highest_seq,
            initial_time_index: time_index,
            persisted_time_entries,
            deadline_clock: manifest.deadline_clock(),
            active_seg_id: initial_wal.active_seg_id,
            active_seg_path: initial_wal.active_seg_path,
            active_seg_offset: initial_wal.active_seg_offset,
            active_header_written: initial_wal.active_header_written,
            initial_prev_tag: initial_wal.initial_prev_tag,
            confirmed_wal: manifest.confirmed_wal(),
            initial_catalog_state: initial_state,
            active_generations,
            write_deadline: WRITE_DEADLINE,
            spawner: lifetime.spawner(),
            gate: Arc::clone(gate),
            io: store_io.clone(),
            sealed_since_genesis,
            flush_trigger: Some(super::actor::FlushTrigger {
                notify: Arc::clone(flush_notify),
                // `SB-32`: spätestens bei halbem Schreibanteil flushen, sonst läuft das Budget
                // voll, bevor die Schwelle erreicht wird.
                limit_bytes: config.memtable_size_limit.min(
                    usize::try_from(budget_ledger.write_share_bytes() / 2).unwrap_or(usize::MAX),
                ),
                max_wal_bytes: config.wal_checkpoint_max_bytes,
            }),
            #[cfg(feature = "fault-injection")]
            faults: crate::wal::WalFaults::default(),
        })?;
        manifest.attach_time_index(pipeline.time_index());
        Ok((pipeline, sealed_wal_paths))
    }

    /// Verdrahtet `StoreDeps`, hängt sie am Löschkern an, setzt das Rebuild-Flag und liefert
    /// `TxBuffer` sowie `FlushCtx` zurück.
    #[allow(clippy::too_many_arguments)]
    fn attach_deps_and_build_flush_ctx(
        config: &LsmConfig,
        store_io: &crate::io_seam::StoreIo,
        lifetime: &super::lifetime::StoreLifetime,
        health: &Arc<super::health::HealthState>,
        clock_arc: &Arc<dyn contextra_ports::Clock>,
        clock_lock: &Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
        erasure: &Arc<crate::erasure::StoreErasureKernel>,
        manifest: &crate::manifest::Manifest,
        key_manager: &Option<Arc<contextra_crypto::KeyManager>>,
        key_registry: &Option<super::keys::KeyRegistry>,
        block_cache: &Arc<crate::sstable::BlockCache>,
        resource_tracker: &Arc<ResourceTracker>,
        snapshot_registry: &Arc<SnapshotRegistry>,
        sstables: &Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
        state: &Arc<crate::lsm::lock_order::OrderedRwLock<LsmState>>,
        read_view: &super::ops::read::ReadViewSlot,
        rewrite_gate: Arc<crate::lsm::lock_order::OrderedRwLock<()>>,
        catalog_mutex: &Arc<crate::lsm::lock_order::OrderedMutex<()>>,
        flush_mutex: &Arc<crate::lsm::lock_order::OrderedMutex<()>>,
        staged_ssts: Arc<crate::lsm::ops::cutover::StagedSsts>,
        pipeline: &Mfw5PipelineHandle,
        sealed_wal_paths: &Arc<tokio::sync::Mutex<Vec<std::path::PathBuf>>>,
        wal_anchor: (u32, [u8; 16]),
        segment_counter: &Arc<AtomicU64>,
        derived_rebuild_needed: bool,
    ) -> FlushCtxInit {
        let tx_buffer = TxBuffer::new_with_clock_and_config(
            Arc::clone(clock_arc),
            16,
            crate::txn::buffer::TxBufferConfig {
                tx_timeout: config.tx_timeout,
                ..Default::default()
            },
        );
        let wal_anchor = Arc::new(parking_lot::Mutex::new(wal_anchor));

        let store_deps = crate::erasure::purge_lsm::StoreDeps {
            rewrite_gate,
            data_dir: config.path.clone(),
            io: store_io.clone(),
            key_manager: key_manager.clone(),
            key_registry: key_registry.clone(),
            state: Arc::clone(state),
            sstables: Arc::clone(sstables),
            read_view: Arc::clone(read_view),
            pipeline: pipeline.flush_barrier_handle(),
            snapshot_registry: Arc::clone(snapshot_registry),
            manifest: manifest.clone(),
            block_cache: Arc::clone(block_cache),
            budget: Arc::clone(resource_tracker),
            flush_mutex: Arc::clone(flush_mutex),
            catalog_mutex: Arc::clone(catalog_mutex),
            sealed_wal_paths: Arc::clone(sealed_wal_paths),
            wal_anchor,
            segment_counter: Arc::clone(segment_counter),
            quarantine_retention: config.quarantine_retention,
            staged_ssts,
            spawner: lifetime.spawner(),
        };
        erasure.attach_deps(store_deps.clone());
        if derived_rebuild_needed {
            health.set_derived_rebuild_needed(true);
        }
        let flush_ctx = super::ops::compaction::FlushCtx {
            deps: store_deps,
            erasure: Arc::clone(erasure),
            health: Arc::clone(health),
            merge: Arc::new(super::ops::segment_merge::MergeJob::new(
                config.compaction.max_io_bytes_per_second.unwrap_or(0),
                Arc::clone(clock_lock),
            )),
        };
        (tx_buffer, flush_ctx)
    }

    /// Legt die geordneten Laufzeit-Locks, `LsmState`, `ReadViewSlot` und `StagedSsts` an.
    async fn init_runtime_state(
        replay_memtable: MemTable,
        sstables: &crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>,
    ) -> RuntimeLocks {
        let staged_ssts = Arc::new(crate::lsm::ops::cutover::StagedSsts::default());
        let catalog_mutex = Arc::new(crate::lsm::lock_order::OrderedMutex::new(
            crate::lsm::lock_order::RANK_CATALOG_MUTEX,
            (),
        ));
        let rewrite_gate = Arc::new(crate::lsm::lock_order::OrderedRwLock::new(
            crate::lsm::lock_order::RANK_REWRITE_GATE,
            (),
        ));
        let flush_mutex = Arc::new(crate::lsm::lock_order::OrderedMutex::new(
            crate::lsm::lock_order::RANK_FLUSH_MUTEX,
            (),
        ));
        let initial_memtable = Arc::new(replay_memtable);
        let read_view: super::ops::read::ReadViewSlot = {
            let initial_sstables = sstables.read().await;
            Arc::new(parking_lot::RwLock::new(super::ops::read::build_read_view(
                &initial_memtable,
                &[],
                &initial_sstables,
            )))
        };
        let state = Arc::new(crate::lsm::lock_order::OrderedRwLock::new(
            crate::lsm::lock_order::RANK_STATE_RWLOCK,
            LsmState {
                memtable: initial_memtable,
                immutable_memtables: Vec::new(),
            },
        ));
        RuntimeLocks {
            staged_ssts,
            catalog_mutex,
            rewrite_gate,
            flush_mutex,
            read_view,
            state,
        }
    }

    /// Verdrahtet Laufzeitdienste (Druckmonitor, Compaction, `Mfw5PipelineHandle`, `StoreDeps`),
    /// schließt `finalize_boot_gates` ab und startet Auto-Flush-, Frist-, Reserve-,
    /// Platzwiederherstellungs- und Merge-Loops.
    async fn start_background_services(ctx: BackgroundServicesCtx) -> Result<Self> {
        let spawner = ctx.lifetime.spawner();
        let pressure_rx =
            Self::spawn_pressure_monitor(&spawner, &ctx.clock_arc, &ctx.metrics_sink_container);

        let RuntimeLocks {
            staged_ssts,
            catalog_mutex,
            rewrite_gate,
            flush_mutex,
            read_view,
            state,
        } = Self::init_runtime_state(ctx.replay_memtable, &ctx.sstables).await;
        let compaction_engine = Self::spawn_compaction_engine(
            &ctx.config,
            &ctx.vfs,
            ctx.merge_operator,
            &ctx.lifetime,
            &ctx.clock_arc,
            &ctx.erasure,
            &ctx.manifest,
            ctx.key_manager.as_ref(),
            &ctx.block_cache,
            &ctx.resource_tracker,
            &ctx.snapshot_registry,
            &ctx.sstables,
            &catalog_mutex,
            &rewrite_gate,
            &read_view,
            &staged_ssts,
            &pressure_rx,
            &ctx.initial_state,
        );

        let flush_notify = Arc::new(tokio::sync::Notify::new());
        let initial_wal = Self::resolve_initial_wal_segment(
            &ctx.config.path,
            ctx.min_replay_seg_id,
            ctx.current_tag,
            ctx.last_seg_info,
        )?;
        let reserve = Arc::new(crate::lsm::reserve::EraseReserve::new(
            ctx.store_io.clone(),
            ctx.config.path.clone(),
            ctx.config.erase_reserve_bytes,
        ));
        let (pipeline, sealed_wal_paths) = Self::spawn_wal_pipeline(
            &ctx.config,
            &ctx.store_io,
            &reserve,
            ctx.key_manager.as_ref(),
            &ctx.clock_arc,
            ctx.applier,
            &state,
            &read_view,
            &ctx.snapshot_registry,
            &ctx.budget_ledger,
            ctx.highest_seq,
            ctx.time_index,
            ctx.persisted_time_entries,
            &ctx.manifest,
            initial_wal,
            ctx.initial_state,
            Arc::clone(compaction_engine.active_generations()),
            &ctx.lifetime,
            ctx.erasure.gate_ref(),
            ctx.sealed_since_genesis,
            &flush_notify,
        )?;

        let (tx_buffer, flush_ctx) = Self::attach_deps_and_build_flush_ctx(
            &ctx.config,
            &ctx.store_io,
            &ctx.lifetime,
            &ctx.health,
            &ctx.clock_arc,
            &ctx.clock_lock,
            &ctx.erasure,
            &ctx.manifest,
            &ctx.key_manager,
            &ctx.key_registry,
            &ctx.block_cache,
            &ctx.resource_tracker,
            &ctx.snapshot_registry,
            &ctx.sstables,
            &state,
            &read_view,
            rewrite_gate,
            &catalog_mutex,
            &flush_mutex,
            staged_ssts,
            &pipeline,
            &sealed_wal_paths,
            (ctx.min_replay_seg_id, ctx.wal_anchor_tag),
            &ctx.segment_counter,
            ctx.derived_rebuild_needed,
        );

        let storage = Self {
            config: ctx.config,
            state,
            sstables: ctx.sstables,
            read_view,
            tx_buffer,
            budget: ctx.resource_tracker,
            pipeline,
            open_report: ctx.open_report,
            lost_vector_segments: ctx.lost_vector_segments,
            snapshot_registry: ctx.snapshot_registry,
            pins: ctx.pins,
            compaction_engine,
            manifest: ctx.manifest,
            flush_notify,
            health: ctx.health,
            lifetime: ctx.lifetime,
            closed: std::sync::atomic::AtomicBool::new(false),
            close_outcome: tokio::sync::OnceCell::new(),
            pressure_rx,
            clock: ctx.clock_lock,
            metrics_sink: ctx.metrics_sink_container,
            erasure: ctx.erasure,
            erasure_boot_report: ctx.erasure_boot_report,
            flush_ctx,
            key_registry: ctx.key_registry,
        };

        storage
            .erasure
            .finalize_boot_gates(ctx.highest_seq.as_u64())
            .await
            .map_err(|e| {
                ContextraError::Storage(
                    format!("Failed to finalize erasure boot gates: {e}").into(),
                )
            })?;

        storage.spawn_background_loops(reserve).await?;

        Ok(storage)
    }
}

/// Baut Katalog und Zeitindex aus den SSTables. Was ein laufender Löschauftrag verwerfen darf,
/// gilt als verworfen, auch wenn seine Bereinigung noch aussteht.
fn load_catalog_rows(
    ssts: &[Arc<SstableReader>],
    gate: &crate::erasure::gate::StoreGate,
) -> Result<(super::catalog_state::CatalogState, TimeIndex)> {
    let mut catalog = super::catalog_state::CatalogState::default();
    let mut time_index = TimeIndex::new();
    super::catalog_kv::for_each_row(
        ssts,
        |key, seq| may_drop(gate, key, seq),
        |row| match row {
            super::catalog_kv::CatalogRow::TimeIndex(entries) => entries
                .into_iter()
                .try_for_each(|(unix_ms, seq)| time_index.record(unix_ms, seq)),
            row => catalog.insert_row(row),
        },
    )?;
    Ok((catalog, time_index))
}

fn may_drop(gate: &crate::erasure::gate::StoreGate, key: &[u8], seq: u64) -> bool {
    gate.is_active()
        && gate.discard_rule(key, contextra_types::Seq(seq))
            == contextra_ports::gate::DiscardRule::MayDrop
}

const ORPHAN_OPEN_GEN_FILE: &str = ".open_gen";
const ORPHAN_RETENTION_OPENS: u64 = 2;

/// `B-579` (`#A8`): Prüft vor dem Entfernen einer verwaisten/überholten Datei auf externe
/// Hardlinks (`link_count > 1`) und persistiert den Fund in `pending-delete.list`.
fn record_hardlink_if_any_sync(
    io: &crate::io_seam::StoreIo,
    pending: &crate::erasure::pending::PendingDelete,
    path: &std::path::Path,
) -> Result<()> {
    match io.link_count_sync(path) {
        Ok(Some(links)) if links > 1 => {
            pending
                .record_external_hardlink_blocking(1)
                .map_err(ContextraError::from)?;
        }
        Ok(_) => {}
        Err(e) => {
            tracing::debug!(path = ?path, error = %e, "Open-Aufräumen: Namenszahl nicht lesbar");
        }
    }
    Ok(())
}

/// S-01: Konservative Open-Inventur für unbekannte abgeleitete Dateien.
///
/// Unbekannte Dateien werden nach `<data_dir>/orphan/g{gen:020}-{name}` verschoben statt
/// sofort gelöscht, und erst nach `ORPHAN_RETENTION_OPENS` weiteren sauberen Öffnungen entfernt.
fn handle_orphan_derived_inventory_sync(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    keep: &std::collections::BTreeSet<String>,
    pending: &crate::erasure::pending::PendingDelete,
) -> Result<(u64, u64)> {
    let orphan_dir = data_dir.join("orphan");
    let gen_path = orphan_dir.join(ORPHAN_OPEN_GEN_FILE);
    let prev_gen: u64 = match io.read_sync(&gen_path) {
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Ok(s) => match s.trim().parse::<u64>() {
                Ok(n) => n,
                Err(err) => {
                    tracing::warn!(error = %err, "S-01: orphan/.open_gen unlesbar, starte bei 0");
                    0
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "S-01: orphan/.open_gen kein UTF-8, starte bei 0");
                0
            }
        },
        Err(ContextraError::NotFound(_)) => 0,
        Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let current_gen = prev_gen.saturating_add(1);

    let mut unknown = Vec::new();
    for path in io.read_dir_sync(data_dir)? {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if super::ops::compaction::is_derived_file(name) && !keep.contains(name) {
            unknown.push(name.to_owned());
        }
    }

    let orphan_exists = io.exists_sync(&orphan_dir)?;
    if unknown.is_empty() && !orphan_exists {
        return Ok((0, 0));
    }

    if !orphan_exists {
        io.create_dir_all_sync(&orphan_dir)?;
    }

    let mut quarantined = 0u64;
    for name in &unknown {
        let src = data_dir.join(name);
        let dst = orphan_dir.join(format!("g{current_gen:020}-{name}"));
        io.rename_sync(&src, &dst)?;
        quarantined = quarantined.saturating_add(1);
    }

    io.write_atomic_blocking(&gen_path, current_gen.to_string().as_bytes())?;

    let mut deleted = 0u64;
    for entry in io.read_dir_sync(&orphan_dir)? {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == ORPHAN_OPEN_GEN_FILE {
            continue;
        }
        if let Some((digits, _)) = name.strip_prefix('g').and_then(|rest| rest.split_once('-')) {
            if let Ok(born) = digits.parse::<u64>() {
                if current_gen.saturating_sub(born) >= ORPHAN_RETENTION_OPENS {
                    let orphan_path = orphan_dir.join(name);
                    record_hardlink_if_any_sync(io, pending, &orphan_path)?;
                    io.remove_file_blocking(&orphan_path)?;
                    deleted = deleted.saturating_add(1);
                }
            }
        }
    }

    if quarantined > 0 || deleted > 0 {
        io.sync_dir_blocking(&orphan_dir)?;
    }
    if quarantined > 0 {
        io.sync_dir_blocking(data_dir)?;
    }
    Ok((quarantined, deleted))
}

/// Bestimmt die Soll-Reservegröße für `run_space_recovery` (`INV-ENOSPC-1`):
/// Ist `reserve_bytes == 0`, greift der profilabhängige Mindestwert aus `segments.rs`,
/// ohne Profil der bisherige Standardwert [`DEFAULT_ERASE_RESERVE_BYTES`].
///
/// [`DEFAULT_ERASE_RESERVE_BYTES`]: crate::segments::DEFAULT_ERASE_RESERVE_BYTES
pub(crate) const fn resolve_reserve_fallback(
    reserve_bytes: u64,
    profile: Option<contextra_types::DeploymentProfile>,
) -> u64 {
    if reserve_bytes != 0 {
        return reserve_bytes;
    }
    match profile {
        Some(p) => crate::segments::erase_reserve_min_bytes(p),
        None => crate::segments::DEFAULT_ERASE_RESERVE_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_reserve_fallback;
    use contextra_types::{
        DeploymentProfile, ERASE_RESERVE_MIN_BASE, ERASE_RESERVE_MIN_EDGE, ERASE_RESERVE_MIN_MICRO,
    };

    #[test]
    fn reserve_fallback_folgt_dem_profil() {
        assert_eq!(
            resolve_reserve_fallback(0, Some(DeploymentProfile::Micro)),
            ERASE_RESERVE_MIN_MICRO
        );
        assert_eq!(
            resolve_reserve_fallback(0, Some(DeploymentProfile::Edge)),
            ERASE_RESERVE_MIN_EDGE
        );
        assert_eq!(
            resolve_reserve_fallback(0, Some(DeploymentProfile::Standard)),
            ERASE_RESERVE_MIN_BASE
        );
        assert_eq!(
            resolve_reserve_fallback(0, Some(DeploymentProfile::Regulated)),
            ERASE_RESERVE_MIN_BASE
        );
        assert_eq!(
            resolve_reserve_fallback(0, None),
            crate::segments::DEFAULT_ERASE_RESERVE_BYTES
        );
        assert_eq!(
            resolve_reserve_fallback(4096, Some(DeploymentProfile::Micro)),
            4096
        );
    }
}
