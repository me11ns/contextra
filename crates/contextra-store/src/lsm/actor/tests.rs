use super::segment::prezero_sync_and_advise;
use super::*;
use crate::memtable::MemTable;
use bytes::Bytes;
use contextra_ports::{
    ApplyInvariantViolation, FrozenViews, NoopCommitApplier, SystemClock, WalOp,
};
use contextra_types::GenerationId;
use std::sync::atomic::AtomicUsize;

fn test_init(
    dir: &std::path::Path,
    applier: Arc<dyn CommitApplier>,
) -> (ActorInit, crate::lsm::lifetime::StoreLifetime) {
    let lock = crate::util::StoreDirLock::try_acquire(dir, DurabilityMode::Synced)
        .unwrap()
        .unwrap();
    let lifetime = crate::lsm::lifetime::StoreLifetime::new(lock);
    let state = Arc::new(OrderedRwLock::new(
        crate::lsm::lock_order::RANK_STATE_RWLOCK,
        LsmState {
            memtable: Arc::new(MemTable::new()),
            immutable_memtables: Vec::new(),
        },
    ));
    let init = ActorInit {
        reserve: Arc::new(crate::lsm::reserve::EraseReserve::new(
            crate::io_seam::StoreEnv::system().io,
            dir.to_path_buf(),
            0,
        )),
        data_dir: dir.to_path_buf(),
        durability_mode: DurabilityMode::Synced,
        max_segment_bytes: 1024 * 1024,
        key_manager: None,
        clock: Arc::new(SystemClock::new()),
        entropy: Arc::new(crate::key_source::OsKeyMaterialSource),
        applier,
        state,
        read_view: None,
        snapshots: Arc::new(SnapshotRegistry::new()),
        budget: Arc::new(BudgetLedger::new(64 * 1024 * 1024)),
        initial_seq: CommitSeq::ZERO,
        initial_time_index: TimeIndex::new(),
        persisted_time_entries: 0,
        deadline_clock: Arc::new(crate::compaction::deadline::DeadlineClock::resume(
            Arc::new(contextra_testkit::ManualClock::default()),
            0,
        )),
        confirmed_wal: Arc::default(),
        active_seg_id: 1,
        active_seg_path: dir.join("wal_000001.wal"),
        active_seg_offset: 0,
        active_header_written: false,
        initial_prev_tag: [0u8; 16],
        initial_catalog_state: CatalogState::default(),
        active_generations: ActiveGenerations::default(),
        write_deadline: std::time::Duration::from_millis(50),
        spawner: lifetime.spawner(),
        gate: Arc::new(StoreGate::new()),
        io: crate::io_seam::StoreEnv::system().io,
        sealed_since_genesis: false,
        flush_trigger: None,
        #[cfg(feature = "fault-injection")]
        faults: crate::wal::WalFaults::default(),
    };
    (init, lifetime)
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn actor_pipeline_assigns_seq_and_slots_and_fcw_and_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let applied_count = Arc::new(AtomicUsize::new(0));
    struct CountingApplier(Arc<AtomicUsize>);
    impl CommitApplier for CountingApplier {
        fn apply_batch(
            &self,
            _batch: &DurableBatch,
        ) -> std::result::Result<(), ApplyInvariantViolation> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
        fn restore(&self, _views: &contextra_ports::FrozenViews) -> contextra_types::Result<()> {
            // Testapplier ohne Segmentstand: Restore bewusst ohne Wirkung.
            Ok(())
        }

        fn freeze_at(&self, seq: CommitSeq) -> Result<FrozenViews> {
            Ok(FrozenViews {
                seq,
                collections: Vec::new(),
            })
        }
    }

    let (init, _lifetime) = test_init(
        dir.path(),
        Arc::new(CountingApplier(Arc::clone(&applied_count))),
    );
    let handle = Mfw5PipelineHandle::spawn(init).unwrap();

    let t = TenantId::try_new(1).unwrap();
    let col_name = contextra_types::CollectionName::try_new("docs").unwrap();
    // D-97 (b): concurrent collection creation allocates exactly one ID.
    let (o1, o2) = tokio::join!(
        handle.submit(CommitRequest::CreateCollection {
            tenant: t,
            name: col_name.clone(),
            expected_dim: None,
            fingerprint_bytes: None,
        }),
        handle.submit(CommitRequest::CreateCollection {
            tenant: t,
            name: col_name,
            expected_dim: None,
            fingerprint_bytes: None,
        }),
    );
    assert!(matches!(o1, CommitOutcome::Committed(_)));
    assert!(matches!(o2, CommitOutcome::Committed(_)));

    // D-97 (a): first BindFingerprint wins, mismatch gets ModelMismatch!
    let c = CatalogColId(1);
    assert!(matches!(
        handle
            .submit(CommitRequest::BindFingerprint {
                tenant: t,
                col: c,
                dim: 4,
                fingerprint_bytes: Bytes::from_static(b"fp-a"),
            })
            .await,
        CommitOutcome::Committed(_)
    ));
    let conflict = handle
        .submit(CommitRequest::BindFingerprint {
            tenant: t,
            col: c,
            dim: 4,
            fingerprint_bytes: Bytes::from_static(b"fp-b"),
        })
        .await;
    assert!(
        matches!(
            conflict,
            CommitOutcome::Rejected(ContextraError::ModelMismatch(_))
        ),
        "{conflict:?}"
    );

    // PutChunk + PutManifest FCW (`I-2`, `D-83`)
    let dk = contextra_types::DocKey::try_new(b"d1".to_vec()).unwrap();
    let ok1 = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![
                StagedOp::PutChunk {
                    tenant: t,
                    col: c,
                    record_bytes: Bytes::from_static(b"r0"),
                    vector: Some((4, vec![1.0, 0.0, 0.0, 0.0])),
                },
                StagedOp::PutManifest {
                    tenant: t,
                    col: c,
                    expected_version: None,
                    doc_key: dk.clone(),
                    manifest_bytes: Bytes::from_static(b"m1"),
                },
            ],
        })
        .await;
    assert!(matches!(ok1, CommitOutcome::Committed(_)));

    // Zweiter Writer mit veralteter `expected_version: None` -> Rejected(Conflict)
    let fcw_err = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::PutManifest {
                tenant: t,
                col: c,
                expected_version: None,
                doc_key: dk,
                manifest_bytes: Bytes::from_static(b"m2"),
            }],
        })
        .await;
    assert!(
        matches!(
            fcw_err,
            CommitOutcome::Rejected(ContextraError::Conflict(_))
        ),
        "{fcw_err:?}"
    );

    // Retire out-of-range slot -> Rejected(InvalidInput)
    let bad_retire = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::Retire {
                tenant: t,
                col: c,
                gen: GenerationId(0),
                slot: ChunkSlot(999),
            }],
        })
        .await;
    assert!(
        matches!(
            bad_retire,
            CommitOutcome::Rejected(ContextraError::InvalidInput(_))
        ),
        "{bad_retire:?}"
    );

    // PutChunk wrong vector dimension against bound fingerprint (dim=4) -> Rejected(EmbeddingDimensionMismatch)
    let bad_dim = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::PutChunk {
                tenant: t,
                col: c,
                record_bytes: Bytes::from_static(b"r_bad"),
                vector: Some((2, vec![1.0, 2.0])),
            }],
        })
        .await;
    assert!(
        matches!(
            bad_dim,
            CommitOutcome::Rejected(ContextraError::EmbeddingDimensionMismatch {
                expected: 4,
                got: 2
            })
        ),
        "{bad_dim:?}"
    );

    // DeleteManifest + re-insert must NOT reset version to 1 (ABA prevention)
    let dk2 = contextra_types::DocKey::try_new(b"d_aba".to_vec()).unwrap();
    assert!(matches!(
        handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutManifest {
                    tenant: t,
                    col: c,
                    expected_version: None,
                    doc_key: dk2.clone(),
                    manifest_bytes: Bytes::from_static(b"v1"),
                }],
            })
            .await,
        CommitOutcome::Committed(_)
    ));
    assert!(matches!(
        handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::DeleteManifest {
                    tenant: t,
                    col: c,
                    expected_version: 1,
                    doc_key: dk2.clone(),
                }],
            })
            .await,
        CommitOutcome::Committed(_)
    ));
    assert!(matches!(
        handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutManifest {
                    tenant: t,
                    col: c,
                    expected_version: None,
                    doc_key: dk2.clone(),
                    manifest_bytes: Bytes::from_static(b"v2"),
                }],
            })
            .await,
        CommitOutcome::Committed(_)
    ));
    // Now version is 2, so expected_version: Some(1) MUST fail with Conflict!
    let aba_check = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::PutManifest {
                tenant: t,
                col: c,
                expected_version: Some(1),
                doc_key: dk2,
                manifest_bytes: Bytes::from_static(b"stale"),
            }],
        })
        .await;
    assert!(
        matches!(
            aba_check,
            CommitOutcome::Rejected(ContextraError::Conflict(_))
        ),
        "{aba_check:?}"
    );

    // I-6 / T-OUT-4: Abbruch der Aufrufer-Future nach Einreihen bricht Commit nicht ab!
    let mut watch = handle.watch_visible();
    let target_before = *watch.borrow();
    let (ticket, completer) = CommitTicket::pair();
    let reservation = handle.budget.try_reserve_write(64, 25).unwrap();
    handle
        .tx
        .send(WriterCmd::Commit {
            reservation,
            req: CommitRequest::SubmitBatch {
                ops: vec![StagedOp::KvPut {
                    key: Bytes::from_static(b"k_cancel"),
                    value: Bytes::from_static(b"v_cancel"),
                }],
            },
            completer,
        })
        .await
        .expect("enqueue commit before caller drops handle");
    drop(ticket);

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        watch.wait_for(|seq| *seq > target_before),
    )
    .await
    .expect("watch must observe I-6 commit")
    .expect("watch channel open");
    assert!(
        *watch.borrow() > target_before,
        "I-6: cancelled caller future must still publish commit via watch"
    );
    assert!(applied_count.load(Ordering::Acquire) >= 4);

    handle.shutdown().await.unwrap();
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn t_out_2_and_3_poison_and_budget_rejection_boundaries() {
    // Budget boundary test: batch over budget => Rejected, nothing written
    let dir = tempfile::tempdir().unwrap();
    let (mut init, _lifetime) = test_init(dir.path(), Arc::new(NoopCommitApplier));
    init.budget = Arc::new(BudgetLedger::with_write_limit(1000, 128));
    let handle = Mfw5PipelineHandle::spawn(init).unwrap();

    let over = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::KvPut {
                key: Bytes::from_static(b"big_key"),
                value: Bytes::from(vec![b'x'; 512]),
            }],
        })
        .await;
    assert!(matches!(
        over,
        CommitOutcome::Rejected(ContextraError::InvalidInput(_))
    ));
    assert!(!dir.path().join("wal_000001.wal").exists());
    handle.shutdown().await.unwrap();
}

/// `B-514`: Auch der Fehlerpfad des Writers meldet `shutdown` erst nach dem Drain des Appliers.
#[cfg(feature = "fault-injection")]
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_queued_during_failing_sync_waits_for_applier() {
    use std::time::Duration;
    struct GatedApplier {
        entered: parking_lot::Mutex<std::sync::mpsc::Sender<()>>,
        release: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl CommitApplier for GatedApplier {
        fn apply_batch(
            &self,
            _batch: &DurableBatch,
        ) -> std::result::Result<(), ApplyInvariantViolation> {
            let _ = self.entered.lock().send(());
            let _ = self.release.lock().recv_timeout(Duration::from_secs(20));
            Ok(())
        }
        fn restore(&self, _views: &FrozenViews) -> contextra_types::Result<()> {
            Ok(())
        }
        fn freeze_at(&self, seq: CommitSeq) -> Result<FrozenViews> {
            Ok(FrozenViews {
                seq,
                collections: Vec::new(),
            })
        }
    }
    let put = |key: &'static [u8]| CommitRequest::SubmitBatch {
        ops: vec![StagedOp::KvPut {
            key: Bytes::from_static(key),
            value: Bytes::from_static(b"v"),
        }],
    };

    let dir = tempfile::tempdir().unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (mut init, _lifetime) = test_init(
        dir.path(),
        Arc::new(GatedApplier {
            entered: parking_lot::Mutex::new(entered_tx),
            release: parking_lot::Mutex::new(release_rx),
        }),
    );
    init.write_deadline = Duration::from_secs(30);
    let faults = init.faults.clone();
    let handle = Arc::new(Mfw5PipelineHandle::spawn(init).unwrap());

    let h = Arc::clone(&handle);
    let first = tokio::spawn(async move { h.submit(put(b"a")).await });
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();

    let latch = crate::wal::fault::Latch::new();
    let _block = faults.block_next_sync(latch.clone());
    let _fail = faults.fail_next_syncs(1, 5);
    let h = Arc::clone(&handle);
    let second = tokio::spawn(async move { h.submit(put(b"b")).await });
    latch.entered().await;

    let h = Arc::clone(&handle);
    let mut shutdown = tokio::spawn(async move { h.shutdown().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    latch.release();

    let early = tokio::time::timeout(Duration::from_millis(700), &mut shutdown).await;
    release_tx.send(()).unwrap();
    assert!(
        early.is_err(),
        "shutdown vor dem Drain des Appliers beendet"
    );
    shutdown.await.unwrap().unwrap();
    assert!(matches!(first.await.unwrap(), CommitOutcome::Committed(_)));
    assert!(matches!(
        second.await.unwrap(),
        CommitOutcome::DurabilityOutcomeUnknown { .. }
    ));
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn manifest_slots_match_receipt() {
    use crate::record::{ChunkSlotRef, DocumentManifest, ManifestSource, StagedDocumentManifest};
    use contextra_types::DocKey;
    use std::collections::BTreeSet;

    let dir = tempfile::tempdir().unwrap();
    let captured_manifests = Arc::new(parking_lot::Mutex::new(Vec::<Bytes>::new()));
    struct CaptureApplier {
        manifests: Arc<parking_lot::Mutex<Vec<Bytes>>>,
    }
    impl CommitApplier for CaptureApplier {
        fn apply_batch(
            &self,
            batch: &contextra_ports::DurableBatch,
        ) -> std::result::Result<(), contextra_ports::ApplyInvariantViolation> {
            for op in &batch.ops {
                if let WalOp::PutManifest { manifest_bytes, .. } = op {
                    self.manifests.lock().push(manifest_bytes.clone());
                }
            }
            Ok(())
        }
        fn restore(&self, _views: &contextra_ports::FrozenViews) -> contextra_types::Result<()> {
            // Testapplier ohne Segmentstand: Restore bewusst ohne Wirkung.
            Ok(())
        }

        fn freeze_at(&self, seq: CommitSeq) -> Result<contextra_ports::FrozenViews> {
            Ok(contextra_ports::FrozenViews {
                seq,
                collections: Vec::new(),
            })
        }
    }

    let (init, _lifetime) = test_init(
        dir.path(),
        Arc::new(CaptureApplier {
            manifests: Arc::clone(&captured_manifests),
        }),
    );
    let handle = Mfw5PipelineHandle::spawn(init).unwrap();

    let tenant = TenantId::SYSTEM;
    let create = handle
        .submit(CommitRequest::CreateCollection {
            tenant,
            name: contextra_types::CollectionName::try_new("docs").unwrap(),
            expected_dim: None,
            fingerprint_bytes: None,
        })
        .await;
    assert!(matches!(create, CommitOutcome::Committed(_)));
    let col = CatalogColId(1);
    let bind = handle
        .submit(CommitRequest::BindFingerprint {
            tenant,
            col,
            dim: 4,
            fingerprint_bytes: Bytes::from_static(b"fp-v1"),
        })
        .await;
    assert!(matches!(bind, CommitOutcome::Committed(_)));

    let staged = StagedDocumentManifest {
        content_hash: [0xAB; 32],
        chunk_slots: vec![ChunkSlotRef::New(0), ChunkSlotRef::New(1)],
        source: ManifestSource {
            uri: "file:///doc.md".into(),
            mime: "text/markdown".into(),
            pages: 1,
        },
        acl_labels: BTreeSet::from(["team:a".to_string()]),
        embedding_fingerprint: vec![1, 2, 3],
        ingested_at_ms: 42,
        version: 1,
    };
    let doc_key = DocKey::try_new(b"doc-1".to_vec()).unwrap();
    let outcome = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![
                StagedOp::PutChunk {
                    tenant,
                    col,
                    record_bytes: Bytes::from_static(b"chunk0"),
                    vector: Some((4, vec![1.0, 0.0, 0.0, 0.0])),
                },
                StagedOp::PutChunk {
                    tenant,
                    col,
                    record_bytes: Bytes::from_static(b"chunk1"),
                    vector: None,
                },
                StagedOp::PutManifest {
                    tenant,
                    col,
                    expected_version: None,
                    doc_key: doc_key.clone(),
                    manifest_bytes: Bytes::from(staged.encode().unwrap()),
                },
            ],
        })
        .await;
    let receipt = match outcome {
        CommitOutcome::Committed(r) => r,
        other => panic!("expected Committed, got {other:?}"),
    };
    assert_eq!(receipt.slots.len(), 2);

    {
        let captured = captured_manifests.lock();
        assert_eq!(captured.len(), 1);
        let decoded = DocumentManifest::decode(&captured[0]).unwrap();
        assert_eq!(decoded.chunk_slots, receipt.slots);
        assert_eq!(decoded.chunk_count, 2);
    }

    // Negativfall: ChunkSlotRef::New(99) außerhalb des Batches => Rejected(InvalidInput)
    let bad = StagedDocumentManifest {
        content_hash: [0xCD; 32],
        chunk_slots: vec![ChunkSlotRef::New(99)],
        source: ManifestSource {
            uri: "file:///bad.md".into(),
            mime: "text/markdown".into(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 43,
        version: 1,
    };
    let bad_outcome = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::PutManifest {
                tenant,
                col,
                expected_version: None,
                doc_key: DocKey::try_new(b"doc-bad".to_vec()).unwrap(),
                manifest_bytes: Bytes::from(bad.encode().unwrap()),
            }],
        })
        .await;
    assert!(matches!(
        bad_outcome,
        CommitOutcome::Rejected(ContextraError::InvalidInput(_))
    ));

    handle.shutdown().await.unwrap();
}

/// `SB-32`: Die Frist läuft über den `Clock`-Port; freiwerdendes Budget beendet das Warten.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn sb32_submit_waits_for_budget_until_write_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let (mut init, _lifetime) = test_init(dir.path(), Arc::new(NoopCommitApplier));
    let clock = Arc::new(contextra_testkit::ManualClock::new(1));
    let budget = Arc::new(BudgetLedger::with_write_limit(1000, 300));
    budget.add_memtable_bytes(250);
    init.clock = clock.clone();
    init.budget = Arc::clone(&budget);
    init.write_deadline = std::time::Duration::from_secs(2);
    let handle = Mfw5PipelineHandle::spawn(init).unwrap();
    let submit = |h: Mfw5PipelineHandle| {
        tokio::spawn(async move {
            h.submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::KvPut {
                    key: Bytes::from_static(b"k"),
                    value: Bytes::from_static(b"v"),
                }],
            })
            .await
        })
    };
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(50));

    let waiting = submit(handle.clone());
    pause().await;
    assert!(!waiting.is_finished(), "Commit muss warten");
    clock.advance(std::time::Duration::from_secs(3));
    let out = waiting.await.unwrap();
    assert!(
        matches!(
            out,
            CommitOutcome::Rejected(ContextraError::Overloaded { .. })
        ),
        "{out:?}"
    );

    let waiting = submit(handle.clone());
    pause().await;
    budget.release_memtable_bytes(250);
    let out = waiting.await.unwrap();
    assert!(matches!(out, CommitOutcome::Committed(_)), "{out:?}");
    handle.shutdown().await.unwrap();
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn retire_with_stale_generation_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (init, _lifetime) = test_init(dir.path(), Arc::new(contextra_ports::NoopCommitApplier));
    let handle = Mfw5PipelineHandle::spawn(init).unwrap();
    let t = TenantId::SYSTEM;

    // 1. Collection anlegen und Chunk in Generation 0 schreiben.
    let r_col = handle
        .submit(CommitRequest::CreateCollection {
            tenant: t,
            name: contextra_types::CollectionName::try_new("gen_test").unwrap(),
            expected_dim: None,
            fingerprint_bytes: None,
        })
        .await;
    assert!(matches!(r_col, CommitOutcome::Committed(_)), "{r_col:?}");
    let c = CatalogColId(1);

    let r_put = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::PutChunk {
                tenant: t,
                col: c,
                record_bytes: Bytes::from_static(b"rec_g0"),
                vector: None,
            }],
        })
        .await;
    let put_seq = match r_put {
        CommitOutcome::Committed(rec) => rec.seq,
        other => panic!("unexpected put outcome: {other:?}"),
    };

    // 2. Cutover in Generation 1 (mit 1 übernommenem Slot).
    let r_cut = handle
        .submit(CommitRequest::CompactCutover {
            tenant: t,
            col: c,
            new_gen: GenerationId(1),
            new_next_slot: 1,
            rewritten_manifests: Vec::new(),
            expected_mutation: put_seq,
        })
        .await;
    assert!(matches!(r_cut, CommitOutcome::Committed(_)), "{r_cut:?}");

    // 3. Retire mit veralteter Generation 0 muss abgewiesen werden.
    let stale = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::Retire {
                tenant: t,
                col: c,
                gen: GenerationId(0),
                slot: ChunkSlot(0),
            }],
        })
        .await;
    assert!(
        matches!(
            stale,
            CommitOutcome::Rejected(ContextraError::InvalidInput(_))
        ),
        "stale generation retire must be rejected, got {stale:?}"
    );

    // 4. Retire mit aktueller Generation 1 auf gültigen Slot gelingt.
    let fresh = handle
        .submit(CommitRequest::SubmitBatch {
            ops: vec![StagedOp::Retire {
                tenant: t,
                col: c,
                gen: GenerationId(1),
                slot: ChunkSlot(0),
            }],
        })
        .await;
    assert!(matches!(fresh, CommitOutcome::Committed(_)), "{fresh:?}");

    handle.shutdown().await.unwrap();
}

#[test]
fn s05_adaptive_batch_policy_zero_for_p0_and_single_writer() {
    let mut policy = AdaptiveBatchPolicy::for_profile(contextra_types::DeploymentProfile::Standard);
    policy.record_sync_us(2_000);
    // Einzelschreiber und P0 bekommen strikt 0 µs Wartezeit (D-208 §4.5).
    assert_eq!(policy.delay_us(1, false), 0);
    assert_eq!(policy.delay_us(4, true), 0);
    // Ab min_siblings = 2 greift die EWMA-gedeckelte Wartezeit (<= 300 µs).
    let delay = policy.delay_us(2, false);
    assert!(delay > 0 && delay <= 300, "unexpected delay: {delay}");

    let mut micro = AdaptiveBatchPolicy::for_profile(contextra_types::DeploymentProfile::Micro);
    micro.record_sync_us(8_000);
    assert_eq!(micro.delay_us(1, false), 0);
    assert_eq!(micro.delay_us(8, true), 0);
    let micro_delay = micro.delay_us(3, false);
    assert!(
        micro_delay > 300 && micro_delay <= 1_500,
        "unexpected micro delay: {micro_delay}"
    );
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn s05_bg_prezero_and_wa_stats_steady_state() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = crate::lsm::LsmConfig {
        path: dir.path().to_path_buf(),
        ..crate::lsm::LsmConfig::default()
    };
    let store = crate::lsm::LsmStorage::open(cfg).await.unwrap();

    // Schreibe > 2,2 MiB Nutzlast in 64-KiB-Commits (überschreitet zweimal die 1-MiB-Grenze).
    let payload = bytes::Bytes::from(vec![0x5Au8; 64 * 1024]);
    let mut steady_inline_before = 0u64;
    for i in 0..38u32 {
        let outcome = store
            .submit_commit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::KvPut {
                    key: bytes::Bytes::from(format!("wa-k-{i:04}")),
                    value: payload.clone(),
                }],
            })
            .await;
        assert!(
            matches!(outcome, CommitOutcome::Committed(_)),
            "{outcome:?}"
        );
        if i == 1 {
            // Nach der initialen 1-MiB-Segmentanlage muss der Dauerbetrieb ohne Inline-Prezero laufen.
            steady_inline_before = store.io_write_stats().wal_inline_prezero_total;
        }
        // Kurzer Yield, damit der Hintergrund-Prezero-Task bei 50 % Füllung fertig wird.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    let stats = store.io_write_stats();
    assert_eq!(
            stats.wal_inline_prezero_total, steady_inline_before,
            "S-05: Dauerbetrieb darf keinen Inline-Prezero auf dem Commit-Pfad auslösen (vorher={steady_inline_before}, nachher={})",
            stats.wal_inline_prezero_total
        );
    assert!(stats.wal_bytes > 2 * 1024 * 1024);
    assert!(stats.commit_payload_bytes > 2 * 1024 * 1024);
    assert!(stats.sync_data_total > 0);
    assert!(stats.write_amplification() > 0.0);

    store.close().await.unwrap();
}

#[test]
fn b548_write_buf_shrinks_after_large_commit() {
    let mut buf = Vec::with_capacity(2 * 1024 * 1024);
    buf.extend_from_slice(&[0xABu8; 1024]);
    buf.clear();
    shrink_write_buf(&mut buf);
    assert!(
        buf.capacity() <= WAL_WRITE_BUF_SHRINK_CAP,
        "write_buf capacity {} überschreitet {WAL_WRITE_BUF_SHRINK_CAP}",
        buf.capacity()
    );
}

#[test]
fn b548_bg_prezero_calls_advise_dontneed() {
    struct CountingFile {
        sync_all_calls: AtomicU64,
        sync_data_calls: AtomicU64,
        advise_ranges: parking_lot::Mutex<Vec<(u64, u64)>>,
    }
    impl contextra_ports::VfsFile for CountingFile {
        fn read_at(&self, _buf: &mut [u8], _offset: u64) -> std::io::Result<usize> {
            Ok(0)
        }
        fn write_at(&self, buf: &[u8], _offset: u64) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn set_len(&self, _len: u64) -> std::io::Result<()> {
            Ok(())
        }
        fn len(&self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn sync_data(&self) -> std::io::Result<()> {
            self.sync_data_calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn sync_all(&self) -> std::io::Result<()> {
            self.sync_all_calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn advise_dontneed(&self, offset: u64, len: u64) -> std::io::Result<()> {
            self.advise_ranges.lock().push((offset, len));
            Ok(())
        }
    }

    let f = CountingFile {
        sync_all_calls: AtomicU64::new(0),
        sync_data_calls: AtomicU64::new(0),
        advise_ranges: parking_lot::Mutex::new(Vec::new()),
    };
    prezero_sync_and_advise(&f, 4096, 8192).unwrap();
    assert_eq!(f.sync_all_calls.load(Ordering::Relaxed), 1);
    assert_eq!(f.sync_data_calls.load(Ordering::Relaxed), 0);
    assert_eq!(*f.advise_ranges.lock(), vec![(4096, 4096)]);
}
