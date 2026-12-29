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
