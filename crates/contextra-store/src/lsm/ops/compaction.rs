//! # Flush- und Compaction-Anbindung (Ring 1)
//!
//! Verschmolzener Flush (`V4`, `I-12`, `F1.4` ENOSPC) über [`FlushBarrier`].

use super::super::guard::LsmState;
use super::super::{MemTable, SstableBuilder, SstableReader};
use crate::compaction::deadline::Staleness;
use crate::compaction::{retain_key_versions_with_horizon, OutputGuard};
use crate::erasure::pending::PendingDelete;
use crate::manifest::ManifestEdit;
pub(crate) use crate::segments::{write_fused_artifacts, ChainBase, SegmentWriteTarget};
use crate::wal::mfw5::WalCheckpoint;
use bytes::Bytes;
use contextra_ports::gate::ReadGate;
use contextra_ports::ResourceTracker;
use contextra_types::{CommitSeq, ContextraError, Result, TOMBSTONE_BIT};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) use crate::io_seam::{is_enospc_error, is_enospc_io};
use crate::lsm::flush::cleanup_sealed_wals;
pub(crate) use crate::lsm::flush::{cleanup_obsolete_artifacts, is_derived_file};
use crate::manifest::v3::DurableFileWitness;
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Alles, was ein Flush braucht, als Bündel geteilter Handles (ST-18).
///
/// `LsmStorage` ist kein `Arc`; ein Hintergrund-Task kann ihn daher nicht halten. Der Kontext
/// besteht nur aus `Arc`s bzw. klonbaren Handles, die der Store ohnehin teilt, und kann so
/// ohne Lebensdauer-Zyklus an die Flush-Schleife gegeben werden.
#[derive(Clone)]
pub(crate) struct FlushCtx {
    pub(crate) deps: crate::erasure::purge_lsm::StoreDeps,
    pub(crate) erasure: Arc<crate::erasure::StoreErasureKernel>,
    pub(crate) health: Arc<crate::lsm::health::HealthState>,
    /// Hintergrund-Job für die Segmentketten (`Q8`); der Flush löst ihn nur aus.
    pub(crate) merge: Arc<super::segment_merge::MergeJob>,
}

/// Führt eine `FlushBarrier` durch WAL-Writer -> Applier aus und schreibt die eingefrorene
/// MemTable atomar als SSTable samt `WalCheckpointV5` und `FusedFlush` (`V4`, `I-12`).
pub(crate) async fn flush(ctx: &FlushCtx) -> Result<()> {
    let res = flush_inner(ctx).await;
    if res.is_ok() {
        // `Q8`: Zusammenführen ist Sache des Jobs, nicht des Flush-Pfads.
        ctx.merge.request();
    }
    res
}

async fn flush_inner(ctx: &FlushCtx) -> Result<()> {
    let storage = &ctx.deps;
    crate::lsm::lock_order::operation(async move {
        storage.pipeline.ensure_unpoisoned()?;
        let flush_lock = Arc::clone(&storage.flush_mutex).lock_owned().await;
        // Poison kann während des Wartens auf die Sperre eingetreten sein (ST-06).
        storage.pipeline.ensure_unpoisoned()?;

        if is_flush_empty(storage).await {
            return Ok(());
        }

        // WPS-04: Liegt ein vollständiger Segmentstand `S` vor, friert der Applier nur `(S, cut]`
        // ein und die neuen Segmente werden an die Kette gehängt. Sonst beginnt eine neue Kette
        // mit dem Vollstand (erster Flush, oder ein Purge hat `applied_seq` vorgeschoben).
        let chain_base = ChainBase::from_manifest(&storage.manifest);
        let barrier = storage
            .pipeline
            .flush_barrier(chain_base.view_freeze())
            .await?;
        if let Some(ref sealed_path) = barrier.sealed_wal_path {
            storage
                .sealed_wal_paths
                .lock()
                .await
                .push(sealed_path.clone());
        }

        let to_flush = {
            let state = storage.state.read().await;
            state.immutable_memtables.clone()
        };

        let cut_seq = barrier.cut_seq;
        let wal_checkpoint = barrier.wal_checkpoint;
        let frozen_views = barrier.frozen_views;

        if to_flush.is_empty() {
            return commit_artifacts_only_flush(
                ctx,
                cut_seq,
                wal_checkpoint,
                &frozen_views,
                &chain_base,
            )
            .await;
        }

        let sst_path = storage.manifest.allocate_sst().await?;

        let phase3_res: Result<()> = build_and_commit_flush_sstable(
            ctx,
            flush_lock,
            to_flush,
            sst_path,
            cut_seq,
            wal_checkpoint,
            frozen_views,
            chain_base,
        )
        .await;

        if let Err(ref err) = phase3_res {
            if is_enospc_error(err) {
                storage.pipeline.set_read_only_degraded(true).await;
                return Err(ContextraError::ReadOnlyDegraded);
            }
            tracing::warn!(
                "Flush failed; frozen memtables retained in memory and WAL intact: {err}"
            );
        }

        phase3_res
    })
    .await
}

/// Prüft unter bestehender Sperrreihenfolge (`state` vor `sealed_wal_paths`), ob nichts
/// zu flushen oder zu versiegeln ist.
async fn is_flush_empty(storage: &crate::erasure::purge_lsm::StoreDeps) -> bool {
    let state = storage.state.read().await;
    let sealed = storage.sealed_wal_paths.lock().await;
    state.memtable.is_empty() && state.immutable_memtables.is_empty() && sealed.is_empty()
}

/// Schreibt und veröffentlicht einen Flush ohne MemTable-Daten (nur WAL-Checkpoint und
/// abgeleitete Sichten-Artefakte).
async fn commit_artifacts_only_flush(
    ctx: &FlushCtx,
    cut_seq: CommitSeq,
    wal_checkpoint: WalCheckpoint,
    frozen_views: &contextra_ports::FrozenViews,
    chain_base: &ChainBase,
) -> Result<()> {
    let storage = &ctx.deps;
    let target = SegmentWriteTarget {
        io: &storage.io,
        data_dir: &storage.data_dir,
        segment_counter: &storage.segment_counter,
        key_manager: storage.key_manager.as_deref(),
    };
    let artifacts = write_fused_artifacts(
        &target,
        ctx.erasure.gate_ref(),
        ctx.erasure.pending_ref(),
        cut_seq,
        frozen_views,
        chain_base,
    )
    .await?;
    let _catalog_lock = storage.catalog_mutex.lock().await;
    let edit = ManifestEdit::default()
        .checkpoint(wal_checkpoint)
        .artifacts(cut_seq, &artifacts)?;
    storage.manifest.publish(edit).await?;
    *storage.wal_anchor.lock() = (wal_checkpoint.min_replay_seg_id, wal_checkpoint.anchor_tag);
    cleanup_sealed_wals(&storage.sealed_wal_paths, ctx.erasure.pending_ref()).await;
    Ok(())
}

// Die Implementierung von `write_fused_artifacts` liegt in `crate::segments`.

/// Ergebnis des durablen SSTable-Baus für einen Flush vor dem Manifest-Commit.
struct BuiltFlushSstable {
    reader: Arc<SstableReader>,
    output_guard: OutputGuard,
    witness: DurableFileWitness,
    stamp: u64,
    history_floor: u64,
}

/// Sammelt alle Einträge aus den eingefrorenen MemTables geordnet nach Schlüssel.
fn collect_memtable_versions(
    to_flush: &[Arc<MemTable>],
) -> BTreeMap<Bytes, Vec<(Bytes, u64, u64)>> {
    let mut key_map: BTreeMap<Bytes, Vec<(Bytes, u64, u64)>> = BTreeMap::new();
    for mt in to_flush {
        for (k, v, seq, tx) in mt.iter() {
            key_map.entry(k).or_default().push((v, seq, tx));
        }
    }
    key_map
}

/// Filtert, sortiert und kürzt die Versionen eines Schlüssels für den Flush-SSTable-Bau
/// (`0-tokio`-Kern ohne I/O). Liefert die zu schreibenden Versionen sowie den
/// dabei verworfenen Historien-Horizont (`history_floor`).
fn filter_memtable_versions_sync(
    key: &[u8],
    mut versions: Vec<(Bytes, u64, u64)>,
    filter: Option<&crate::erasure::filter::EraseFilter>,
    floor_seq: u64,
    staleness: &mut Staleness,
) -> (Vec<(Bytes, u64, u64)>, u64) {
    if let Some(filter) = filter {
        versions.retain(|(_v, seq, _tx)| {
            filter.decide(key, *seq & !TOMBSTONE_BIT, (*seq & TOMBSTONE_BIT) != 0)
                == crate::erasure::filter::Decision::Keep
        });
        if versions.is_empty() {
            return (versions, 0);
        }
    }
    // Bei gleicher raw_seq (z. B. Put + Delete im selben Batch) zählt der spätere MemTable-Eintrag zuerst.
    versions.reverse();
    versions.sort_by(|a, b| (b.1 & !TOMBSTONE_BIT).cmp(&(a.1 & !TOMBSTONE_BIT)));
    let (retained, dropped) =
        retain_key_versions_with_horizon(versions, |(_, seq, _)| *seq, floor_seq);
    staleness.observe(
        key,
        retained.len(),
        retained.iter().any(|(_, seq, _)| seq & TOMBSTONE_BIT != 0),
    );
    (retained, dropped)
}

/// Schreibt die eingefrorenen MemTables unter Berücksichtigung von Lösch-Gate und
/// Snapshot-Horizont durabel als neue SSTable und öffnet deren Reader.
async fn build_flush_sstable(
    ctx: &FlushCtx,
    to_flush: &[Arc<MemTable>],
    sst_path: PathBuf,
    cut_seq: CommitSeq,
) -> Result<BuiltFlushSstable> {
    let storage = &ctx.deps;
    let floor_seq = storage.snapshot_registry.min_active_seqno();
    let mut history_floor = 0u64;
    let key_map = collect_memtable_versions(to_flush);

    let output_guard = OutputGuard::new(Arc::clone(storage.io.vfs()), sst_path.clone());

    let mut builder = SstableBuilder::create_with_vfs(
        &sst_path,
        storage.key_manager.clone(),
        Arc::clone(storage.io.vfs()),
    )
    .await?
    .with_max_seq_override(cut_seq.as_u64());

    let gate = ctx.erasure.gate_ref();
    let filter_opt = if gate.is_active() {
        Some(crate::erasure::purge_lsm::build_filter(
            gate,
            &ctx.erasure.collapse_snapshot(),
        ))
    } else {
        None
    };

    let mut staleness = Staleness::new(storage.sstables.read().await.clone());
    for (k, versions) in key_map {
        let (retained, dropped) = filter_memtable_versions_sync(
            k.as_ref(),
            versions,
            filter_opt.as_ref(),
            floor_seq,
            &mut staleness,
        );
        if retained.is_empty() {
            continue;
        }
        history_floor = history_floor.max(dropped);
        for (v, seq, tx) in retained {
            builder.add(&k, &v, seq, tx).await?;
        }
    }

    let (_metadata, witness) = builder.finish_durable().inspect_err(|err| {
        if crate::io_seam::is_replaced_sync_open(err) {
            storage.io.write_stats().record_replaced_sync_open();
        }
    })?;

    let reader = SstableReader::open_with_vfs(
        &sst_path,
        Arc::clone(&storage.block_cache),
        storage.key_manager.clone(),
        Arc::clone(storage.io.vfs()),
    )
    .await?;
    let born = to_flush
        .iter()
        .map(|mt| mt.born_ms())
        .filter(|ms| *ms != 0)
        .min();
    let stamp = staleness.stamp(
        born.unwrap_or(0),
        storage.manifest.deadline_clock().now_unix_ms(),
    );
    reader.set_oldest_tombstone_ms(stamp);

    Ok(BuiltFlushSstable {
        reader: Arc::new(reader),
        output_guard,
        witness,
        stamp,
        history_floor,
    })
}

#[allow(clippy::too_many_arguments)]
async fn build_and_commit_flush_sstable(
    ctx: &FlushCtx,
    flush_lock: crate::lsm::lock_order::Ranked<OwnedMutexGuard<()>>,
    to_flush: Vec<Arc<MemTable>>,
    sst_path: PathBuf,
    cut_seq: CommitSeq,
    wal_checkpoint: WalCheckpoint,
    frozen_views: contextra_ports::FrozenViews,
    chain_base: ChainBase,
) -> Result<()> {
    let storage = &ctx.deps;
    let built = build_flush_sstable(ctx, &to_flush, sst_path, cut_seq).await?;

    let target = SegmentWriteTarget {
        io: &ctx.deps.io,
        data_dir: &ctx.deps.data_dir,
        segment_counter: &ctx.deps.segment_counter,
        key_manager: ctx.deps.key_manager.as_deref(),
    };
    let artifacts = write_fused_artifacts(
        &target,
        ctx.erasure.gate_ref(),
        ctx.erasure.pending_ref(),
        cut_seq,
        &frozen_views,
        &chain_base,
    )
    .await?;

    let edit = ManifestEdit::default()
        .add_sst(built.witness, built.stamp)
        .history_floor(built.history_floor)
        .checkpoint(wal_checkpoint)
        .artifacts(cut_seq, &artifacts)?;

    let commit = FlushCommit {
        io: storage.io.clone(),
        data_dir: storage.data_dir.clone(),
        _flush_lock: flush_lock,
        catalog_lock: Arc::clone(&storage.catalog_mutex).lock_owned().await,
        manifest: storage.manifest.clone(),
        edit,
        output_guard: built.output_guard,
        state: Arc::clone(&storage.state),
        sstables: Arc::clone(&storage.sstables),
        read_view: Arc::clone(&storage.read_view),
        reader: built.reader,
        sealed_wal_paths: Arc::clone(&storage.sealed_wal_paths),
        wal_anchor: Arc::clone(&storage.wal_anchor),
        wal_anchor_next: (wal_checkpoint.min_replay_seg_id, wal_checkpoint.anchor_tag),
        pending_delete: Arc::clone(ctx.erasure.pending_ref()),
        budget: Arc::clone(&storage.budget),
        budget_ledger: Arc::clone(storage.pipeline.budget()),
        to_flush,
    };

    let bytes_freed = storage
        .spawner
        .run_to_completion(commit.run())
        .await
        .map_err(|e| ContextraError::Storage(format!("Flush commit task failed: {e}").into()))??;

    tracing::info!("Flushed memtable to SSTable: {} bytes", bytes_freed);
    Ok(())
}

/// Slots einer Collection, die zum Freeze-Zeitpunkt ein Löschauftrag sperrt (`D-99`).
struct FlushCommit {
    io: crate::io_seam::StoreIo,
    data_dir: PathBuf,
    _flush_lock: crate::lsm::lock_order::Ranked<OwnedMutexGuard<()>>,
    catalog_lock: crate::lsm::lock_order::Ranked<OwnedMutexGuard<()>>,
    manifest: crate::manifest::Manifest,
    edit: ManifestEdit,
    output_guard: OutputGuard,
    state: Arc<crate::lsm::lock_order::OrderedRwLock<LsmState>>,
    sstables: Arc<crate::lsm::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    read_view: crate::lsm::ops::read::ReadViewSlot,
    reader: Arc<SstableReader>,
    sealed_wal_paths: Arc<Mutex<Vec<PathBuf>>>,
    wal_anchor: Arc<parking_lot::Mutex<(u32, [u8; 16])>>,
    wal_anchor_next: (u32, [u8; 16]),
    pending_delete: Arc<PendingDelete>,
    budget: Arc<ResourceTracker>,
    budget_ledger: Arc<crate::budget::BudgetLedger>,
    to_flush: Vec<Arc<MemTable>>,
}

/// Synchroner `0-tokio`-Kern der Flush-Zustandsumschaltung: entfernt geflushte
/// MemTables, reiht die neue SSTable ein und veröffentlicht die neue `ReadView`.
fn publish_flush_state_sync(
    state: &mut LsmState,
    sstables: &mut Vec<Arc<SstableReader>>,
    read_view: &crate::lsm::ops::read::ReadViewSlot,
    to_flush: &[Arc<MemTable>],
    reader: &Arc<SstableReader>,
) {
    state
        .immutable_memtables
        .retain(|mt| !to_flush.iter().any(|tf| Arc::ptr_eq(mt, tf)));

    sstables.push(Arc::clone(reader));
    sstables.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);
    crate::lsm::ops::read::publish_read_view(
        read_view,
        &state.memtable,
        &state.immutable_memtables,
        sstables,
    );
}

/// Synchroner `0-tokio`-Kern für die Budget-Freigabe nach einem durablen Flush.
fn release_flush_budget_sync(
    to_flush: &[Arc<MemTable>],
    budget: &ResourceTracker,
    budget_ledger: &crate::budget::BudgetLedger,
) -> u64 {
    let bytes_freed: u64 = to_flush.iter().map(|mt| mt.size() as u64).sum();
    budget.release_memory(bytes_freed);
    budget_ledger.release_memtable_bytes(bytes_freed);
    bytes_freed
}

impl FlushCommit {
    async fn run(mut self) -> Result<u64> {
        self.output_guard
            .commit_via(&self.manifest, self.edit)
            .await?;
        self.io.write_stats().record_write(
            crate::io_seam::IoWriteCategory::SstFlush,
            self.reader.metadata().file_size,
        );

        *self.wal_anchor.lock() = self.wal_anchor_next;

        let mut state = self.state.write().await;
        let mut sstables = self.sstables.write().await;
        publish_flush_state_sync(
            &mut state,
            &mut sstables,
            &self.read_view,
            &self.to_flush,
            &self.reader,
        );

        drop(sstables);
        drop(state);
        drop(self.catalog_lock);

        // B-511: Erst aus dem dauerhaften Stand ableiten, was bleibt.
        let keep_artifacts = self.manifest.state().latest_artifacts().file_names();

        cleanup_sealed_wals(&self.sealed_wal_paths, &self.pending_delete).await;
        // Der Flush ist bereits durabel; ein Aufräumfehler darf ihn nicht als
        // fehlgeschlagen melden. Liegengebliebenes räumt der nächste Flush ab.
        if let Err(e) = cleanup_obsolete_artifacts(
            &self.io,
            &self.data_dir,
            &keep_artifacts,
            self.wal_anchor_next.0,
            &self.pending_delete,
        )
        .await
        {
            tracing::error!(error = %e, "ST-14/ST-17: alte Artefakte oder WAL-Segmente nicht entfernt, nächster Flush versucht es erneut");
        }

        let bytes_freed =
            release_flush_budget_sync(&self.to_flush, &self.budget, &self.budget_ledger);
        Ok(bytes_freed)
    }
}

#[cfg(test)]
mod hnsw_snapshot_crypto_tests {
    use crate::segments::{
        decode_hnsw_snapshot, encode_hnsw_snapshot, HNSW_SNAPSHOT_FLAG_AEAD, HNSW_SNAPSHOT_MAGIC,
        HNSW_SNAPSHOT_VERSION,
    };
    use contextra_crypto::KeyManager;
    use contextra_types::{CatalogColId, GenerationId, TenantId};

    #[test]
    fn hnsw_snapshot_roundtrip_and_aad_binding() {
        let km = KeyManager::try_new("hnsw-passphrase", &[0x7Au8; 32]).unwrap();
        let wrong_km = KeyManager::try_new("wrong-passphrase", &[0x7Au8; 32]).unwrap();
        let tenant = TenantId::SYSTEM;
        let col = CatalogColId(1);
        let gen = GenerationId(3);
        let covered = 42u32;
        let name = "hnsw-t0-c1-g3-s00000000000000000010.bin";
        let plain = b"GEHEIMER_HNSW_VEKTOR_SNAPSHOT_4711".to_vec();

        let sealed =
            encode_hnsw_snapshot(Some(&km), tenant, col, gen, covered, name, &plain).unwrap();
        assert_eq!(&sealed[..8], HNSW_SNAPSHOT_MAGIC);
        assert_eq!(sealed[8], HNSW_SNAPSHOT_VERSION);
        assert_eq!(sealed[9], HNSW_SNAPSHOT_FLAG_AEAD);
        assert_eq!(&sealed[10..12], &[0, 0]);
        assert!(
            !sealed.windows(plain.len()).any(|w| w == plain.as_slice()),
            "versiegelter Snapshot darf keinen Klartext enthalten"
        );

        // Roundtrip mit passendem Schlüssel und AAD.
        let opened =
            decode_hnsw_snapshot(Some(&km), tenant, col, gen, covered, name, &sealed).unwrap();
        assert_eq!(opened, plain);

        // Falscher Name / geänderte AAD / falscher Schlüssel / fehlender Schlüssel -> fail-closed.
        assert!(decode_hnsw_snapshot(
            Some(&km),
            tenant,
            col,
            gen,
            covered,
            "hnsw-t0-c1-g3-s00000000000000000011.bin",
            &sealed
        )
        .is_err());
        assert!(
            decode_hnsw_snapshot(Some(&km), tenant, col, gen, covered + 1, name, &sealed).is_err()
        );
        assert!(decode_hnsw_snapshot(
            Some(&km),
            TenantId::try_new(9).unwrap(),
            col,
            gen,
            covered,
            name,
            &sealed
        )
        .is_err());
        assert!(
            decode_hnsw_snapshot(Some(&wrong_km), tenant, col, gen, covered, name, &sealed)
                .is_err()
        );
        assert!(decode_hnsw_snapshot(None, tenant, col, gen, covered, name, &sealed).is_err());
        assert!(decode_hnsw_snapshot(Some(&km), tenant, col, gen, covered, name, &plain).is_err());

        // Unverschlüsselter Store bleibt Identität.
        let plain_out =
            encode_hnsw_snapshot(None, tenant, col, gen, covered, name, &plain).unwrap();
        assert_eq!(plain_out, plain);
        assert_eq!(
            decode_hnsw_snapshot(None, tenant, col, gen, covered, name, &plain_out).unwrap(),
            plain
        );
    }
}
