use crate::erasure::journal::{Journal, JournalRecord};
use contextra_ports::erasure::{
    EraseRequest, EraseTarget, KeyPattern, KeyScope, ResolvedScope, Verdict,
};
use contextra_types::{
    ErasureId, ErasurePolicy, ErasureReason, ErasureState, TargetKind, TenantId,
};
use std::sync::Arc;
use std::time::Duration;

use crate::{LsmConfig, LsmStorage};

fn auftrag() -> (EraseRequest, ResolvedScope) {
    let id = ErasureId([7; 16]);
    let target = EraseTarget::Tenant {
        tenant: TenantId(9),
    };
    let keys = KeyScope::new(vec![(KeyPattern::Prefix(b"t:9:".to_vec()), Verdict::In)]).unwrap();
    let plan = ResolvedScope::new(id, TargetKind::Tenant, &target, keys, vec![], 0);
    let req = EraseRequest {
        id,
        target,
        reason: ErasureReason::LegalRequest,
        policy: ErasurePolicy::default(),
    };
    (req, plan)
}

/// Früher schrieb `seal` ohne Belege trotzdem `Sealed`; `complete` lehnte danach für immer ab.
#[tokio::test]
async fn siegel_ohne_beleg_laesst_den_auftrag_wiederholbar() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    };
    let (req, plan) = auftrag();
    let id = req.id;
    {
        let storage = LsmStorage::open(cfg.clone()).await.unwrap();
        let kernel = storage.erasure_kernel();
        kernel.accept(&req, &plan).await.unwrap();
        kernel.publish_gate(id).await.unwrap();
        kernel.begin_purge(id).await.unwrap();
        let siegel = kernel.seal(id, &[]).await.unwrap();
        assert!(!siegel.guarantee.purged);
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
        assert!(kernel.complete(id).await.is_err());
        storage.close().await.unwrap();
    }
    let storage = LsmStorage::open(cfg).await.unwrap();
    let kernel = storage.erasure_kernel();
    assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
    kernel.begin_purge(id).await.unwrap();
    storage.close().await.unwrap();
}

/// Ältere Journale tragen je beendetem Auftrag einen `Summary`-Satz. Sie müssen weiter
/// öffnen, ohne den Kern fail-closed zu schalten.
#[tokio::test]
async fn altes_journal_mit_summary_saetzen_oeffnet() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    };
    LsmStorage::open(cfg.clone())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let mut journal = Journal::open(
        cfg.env.io.clone(),
        dir.path().join("erasure"),
        64 * 1024,
        16 * 1024 * 1024,
    )
    .await
    .unwrap()
    .journal;
    journal
        .compact(&[JournalRecord::Summary {
            id_hmac: [1; 32],
            plan_hmac: [2; 32],
            guarantee: 3,
            completed_at: 4,
        }])
        .await
        .unwrap();
    drop(journal);

    let storage = LsmStorage::open(cfg).await.unwrap();
    let (req, plan) = auftrag();
    storage.erasure_kernel().accept(&req, &plan).await.unwrap();
    storage.close().await.unwrap();
}

/// Ein Stoppsignal beendet den Aufräum-Worker auch dann, wenn es vor seinem ersten Warten kommt.
#[tokio::test]
async fn aufraeum_worker_verliert_kein_stoppsignal() {
    let dir = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    })
    .await
    .unwrap();
    let storage = Arc::new(storage);
    storage.pending_delete_signal().stop().unwrap();
    let worker = Arc::clone(&storage);
    let run = tokio::task::spawn_blocking(move || worker.run_pending_delete_worker());
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("Stoppsignal verloren")
        .unwrap()
        .unwrap();
    Arc::into_inner(storage).unwrap().close().await.unwrap();
}

/// `D-222` Nr. 12: Ein Auftrag mit `holds > 0` darf im Siegel niemals `purged = true`
/// erhalten, selbst wenn alle erwarteten Schichten `remaining == 0` melden.
#[tokio::test]
async fn seal_verweigert_purged_bei_aktivem_hold() {
    use super::{StoreErasureConfig, StoreErasureKernel};
    use contextra_ports::erasure::ErasureKernel;
    use contextra_ports::scanner::ScanTechnique;
    use contextra_types::{ErasureException, RequestContext, TxId};

    let dir_store = tempfile::tempdir().unwrap();
    let dir_kernel = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir_store.path().to_path_buf(),
        ..LsmConfig::default()
    })
    .await
    .unwrap();
    let deps = storage.store_deps_for_test();
    let clock: Arc<dyn contextra_ports::Clock> =
        Arc::new(contextra_ports::clock::SystemClock::new());
    let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
    let health = Arc::new(crate::health::HealthState::default());

    let (kernel, report, _) = StoreErasureKernel::open_early(
        StoreErasureConfig::for_data_dir(dir_kernel.path()),
        dir_store.path().to_path_buf(),
        deps.io.clone(),
        health,
        clock_lock,
    )
    .await
    .unwrap();
    assert!(!report.fail_closed);
    kernel.attach_deps(deps);

    let (req, plan) = auftrag();
    let id = req.id;
    kernel.accept(&req, &plan).await.unwrap();
    kernel.publish_gate(id).await.unwrap();
    kernel.begin_purge(id).await.unwrap();

    {
        let mut ks = kernel.state.lock().await;
        ks.jobs.get_mut(&id).unwrap().holds = 1;
    }

    let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
    let mut witnesses = Vec::new();
    for scanner in kernel.store_scanners() {
        witnesses.push(
            scanner
                .scan(&ctx, &plan, ScanTechnique::Structural, clock.as_ref())
                .unwrap(),
        );
    }
    assert!(!witnesses.is_empty());
    assert!(witnesses.iter().all(|w| w.remaining() == 0));

    let receipt = kernel.seal(id, &witnesses).await.unwrap();
    assert!(receipt.guarantee.gated);
    assert!(
        !receipt.guarantee.purged,
        "mit aktivem Hold darf seal niemals purged=true vergeben"
    );
    assert!(
        receipt
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::LegalHold { .. })),
        "LegalHold-Ausnahme fehlt: {:?}",
        receipt.exceptions
    );
    assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
    assert!(kernel.complete(id).await.is_err());

    // Gegenprobe: Sobald kein Hold mehr aktiv ist, siegelt derselbe Zeugenstand mit purged=true.
    {
        let mut ks = kernel.state.lock().await;
        ks.jobs.get_mut(&id).unwrap().holds = 0;
    }
    let receipt_unheld = kernel.seal(id, &witnesses).await.unwrap();
    assert!(receipt_unheld.guarantee.purged);
    assert_eq!(kernel.status(id).unwrap().state, ErasureState::Sealed);

    drop(kernel);
    storage.close().await.unwrap();
}

#[tokio::test]
async fn seal_mit_ueberlappendem_snapshot_ergibt_kein_purged() {
    use super::{StoreErasureConfig, StoreErasureKernel};
    use contextra_ports::erasure::ErasureKernel;
    use contextra_ports::scanner::ScanTechnique;
    use contextra_types::{ErasureException, RequestContext, TxId};

    let dir_store = tempfile::tempdir().unwrap();
    let dir_kernel = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir_store.path().to_path_buf(),
        ..LsmConfig::default()
    })
    .await
    .unwrap();
    let deps = storage.store_deps_for_test();
    let snap_registry = Arc::clone(&deps.snapshot_registry);
    let clock: Arc<dyn contextra_ports::Clock> =
        Arc::new(contextra_ports::clock::SystemClock::new());
    let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
    let health = Arc::new(crate::health::HealthState::default());

    let (kernel, report, _) = StoreErasureKernel::open_early(
        StoreErasureConfig::for_data_dir(dir_kernel.path()),
        dir_store.path().to_path_buf(),
        deps.io.clone(),
        health,
        clock_lock,
    )
    .await
    .unwrap();
    assert!(!report.fail_closed);
    kernel.attach_deps(deps);

    let (req, plan) = auftrag();
    let id = req.id;
    kernel.accept(&req, &plan).await.unwrap();
    // Ein Leser von vor dem Gate.
    let guard = storage.pin_current();
    let gate = kernel.publish_gate(id).await.unwrap();
    kernel.begin_purge(id).await.unwrap();

    let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
    let mut witnesses = Vec::new();
    for scanner in kernel.store_scanners() {
        witnesses.push(
            scanner
                .scan(&ctx, &plan, ScanTechnique::Structural, clock.as_ref())
                .unwrap(),
        );
    }
    assert!(witnesses.iter().all(|w| w.remaining() == 0));

    let receipt = kernel.seal(id, &witnesses).await.unwrap();
    assert!(receipt.guarantee.gated);
    assert!(
        !receipt.guarantee.purged,
        "mit überlappendem Snapshot darf seal niemals purged=true vergeben"
    );
    assert!(
        receipt
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::OverlappingSnapshotPinned { .. })),
        "OverlappingSnapshotPinned-Ausnahme fehlt: {:?}",
        receipt.exceptions
    );
    assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);

    // Gegenprobe: Nach Freigabe des Snapshots siegelt derselbe Zeugenstand mit purged=true.
    // Ein Leser von nach dem Gate steht auf derselben Sequenz. Er sieht das Gate und darf
    // weder Siegel noch Abschluss aufhalten, sonst hungern neue Leser die Löschung aus.
    let _late = snap_registry.register(gate.gated_seq.0);
    drop(guard);
    let receipt_unpinned = kernel.seal(id, &witnesses).await.unwrap();
    assert!(receipt_unpinned.guarantee.purged);
    assert_eq!(kernel.status(id).unwrap().state, ErasureState::Sealed);
    kernel.complete(id).await.unwrap();

    drop(kernel);
    storage.close().await.unwrap();
}

#[tokio::test]
async fn seal_kontaminiert_folgende_siegel_nicht_durch_hardlinked() {
    use super::{StoreErasureConfig, StoreErasureKernel};
    use contextra_ports::erasure::ErasureKernel;
    use contextra_ports::scanner::ScanTechnique;
    use contextra_types::{ErasureException, RequestContext, TxId};

    let dir_store = tempfile::tempdir().unwrap();
    let dir_kernel = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir_store.path().to_path_buf(),
        ..LsmConfig::default()
    })
    .await
    .unwrap();
    let deps = storage.store_deps_for_test();
    let clock: Arc<dyn contextra_ports::Clock> =
        Arc::new(contextra_ports::clock::SystemClock::new());
    let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
    let health = Arc::new(crate::health::HealthState::default());

    let (kernel, report, _) = StoreErasureKernel::open_early(
        StoreErasureConfig::for_data_dir(dir_kernel.path()),
        dir_store.path().to_path_buf(),
        deps.io.clone(),
        health,
        clock_lock,
    )
    .await
    .unwrap();
    assert!(!report.fail_closed);
    kernel.attach_deps(deps);

    // 1. Auftrag mit einem zuvor entfernten Hardlink: Ausnahme muss im Siegel stehen.
    kernel.pending.record_external_hardlink_blocking(1).unwrap();
    let (req1, plan1) = auftrag();
    let id1 = req1.id;
    kernel.accept(&req1, &plan1).await.unwrap();
    kernel.publish_gate(id1).await.unwrap();
    kernel.begin_purge(id1).await.unwrap();
    let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
    let witnesses1: Vec<_> = kernel
        .store_scanners()
        .into_iter()
        .map(|s| {
            s.scan(&ctx, &plan1, ScanTechnique::Structural, clock.as_ref())
                .unwrap()
        })
        .collect();
    let receipt1 = kernel.seal(id1, &witnesses1).await.unwrap();
    assert!(receipt1.guarantee.purged);
    assert!(receipt1
        .exceptions
        .iter()
        .any(|e| matches!(e, ErasureException::ExternalHardlink { files: 1 })));
    assert_eq!(kernel.pending.hardlinked_removals(), 0);

    // 2. Nächster Auftrag ohne neuen Hardlink darf die alte Ausnahme nicht erben.
    let (mut req2, plan2) = auftrag();
    req2.id = ErasureId([0x43; 16]);
    let id2 = req2.id;
    kernel.accept(&req2, &plan2).await.unwrap();
    kernel.publish_gate(id2).await.unwrap();
    kernel.begin_purge(id2).await.unwrap();
    let witnesses2: Vec<_> = kernel
        .store_scanners()
        .into_iter()
        .map(|s| {
            s.scan(&ctx, &plan2, ScanTechnique::Structural, clock.as_ref())
                .unwrap()
        })
        .collect();
    let receipt2 = kernel.seal(id2, &witnesses2).await.unwrap();
    assert!(receipt2.guarantee.purged);
    assert!(
        !receipt2
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::ExternalHardlink { .. })),
        "alter Hardlink-Befund darf Folgesiegel nicht kontaminieren: {:?}",
        receipt2.exceptions
    );

    drop(kernel);
    storage.close().await.unwrap();
}

/// `B-590a`: Zwei gleichzeitig bereite Löschaufträge auf derselben SSTable werden in
/// genau einer Gate-Epoche auf `Erased` geschaltet und in einem einzigen
/// `erase_compact_tick_for_scopes`-Durchlauf mit nur 1× SSTable-Rewrite bereinigt.
/// Ein dritter gehaltener (`LegalHold`) Schlüssel bleibt unberührt, und ein Batch mit
/// einem Auftrag auf diesem gehaltenen Schlüssel wird fail-closed abgelehnt.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn begin_purge_batch_buendelt_sst_rewrite_und_schuetzt_legal_hold() {
    use super::purge_lsm::{build_filter, erase_compact_tick_for_scopes, CompactTickJob};
    use super::{StoreErasureConfig, StoreErasureKernel};
    use contextra_ports::erasure::{
        Cancel, ErasureKernel, IoBudget, IoClass, PressureHint, ProgressSink, PurgeCx,
    };
    use contextra_ports::gate::{DiscardRule, ReadGate};
    use contextra_ports::scanner::WitnessLayer;
    use contextra_ports::{BoxFuture, StorageEngine};
    use contextra_types::{ErasureError, LayerProgress, Seq, TxId};

    struct NoCancel;
    impl Cancel for NoCancel {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn cancelled(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    struct UnlimitedBudget;
    impl IoBudget for UnlimitedBudget {
        fn acquire<'a>(
            &'a self,
            _class: IoClass,
            _bytes: u64,
        ) -> BoxFuture<'a, Result<(), ErasureError>> {
            Box::pin(async { Ok(()) })
        }
        fn pressure(&self) -> PressureHint {
            PressureHint::Normal
        }
    }

    struct NoopProgress;
    impl ProgressSink for NoopProgress {
        fn record<'a>(
            &'a self,
            _layer: &'a WitnessLayer,
            _p: &'a LayerProgress,
        ) -> BoxFuture<'a, Result<(), ErasureError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let dir_store = tempfile::tempdir().unwrap();
    let dir_kernel = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir_store.path().to_path_buf(),
        ..LsmConfig::default()
    })
    .await
    .unwrap();

    storage.put(TxId(1), b"victim-1", b"val-1").await.unwrap();
    storage.put(TxId(1), b"victim-2", b"val-2").await.unwrap();
    storage.put(TxId(1), b"held-3", b"val-3").await.unwrap();
    storage.commit(TxId(1)).await.unwrap();
    storage.flush().await.unwrap();

    let deps = storage.store_deps_for_test();
    let ssts_before = deps.sstables.read().await.clone();
    assert_eq!(ssts_before.len(), 1, "genau eine SSTable erwartet");
    let sst_path_before = ssts_before[0].file_path().to_path_buf();

    let clock: Arc<dyn contextra_ports::Clock> =
        Arc::new(contextra_ports::clock::SystemClock::new());
    let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
    let health = Arc::new(crate::health::HealthState::default());

    let (kernel, report, _) = StoreErasureKernel::open_early(
        StoreErasureConfig::for_data_dir(dir_kernel.path()),
        dir_store.path().to_path_buf(),
        deps.io.clone(),
        health,
        clock_lock,
    )
    .await
    .unwrap();
    assert!(!report.fail_closed);
    kernel.attach_deps(deps.clone());

    let make_job = |id_byte: u8, key: &[u8]| {
        let id = ErasureId([id_byte; 16]);
        let target = EraseTarget::Tenant {
            tenant: TenantId(9),
        };
        let keys = KeyScope::new(vec![(KeyPattern::Exact(key.to_vec()), Verdict::In)]).unwrap();
        let plan = ResolvedScope::new(id, TargetKind::Tenant, &target, keys, vec![], 0);
        let req = EraseRequest {
            id,
            target,
            reason: ErasureReason::LegalRequest,
            policy: ErasurePolicy::default(),
        };
        (req, plan)
    };

    let (req1, plan1) = make_job(0x11, b"victim-1");
    let (req2, plan2) = make_job(0x22, b"victim-2");
    let (req_held, plan_held) = make_job(0x33, b"held-3");
    let (id1, id2, id_held) = (req1.id, req2.id, req_held.id);

    kernel.accept(&req1, &plan1).await.unwrap();
    kernel.accept(&req2, &plan2).await.unwrap();
    kernel.accept(&req_held, &plan_held).await.unwrap();
    kernel.publish_gate(id1).await.unwrap();
    kernel.publish_gate(id2).await.unwrap();
    kernel.publish_gate(id_held).await.unwrap();

    // Dritten Auftrag über `holds` sperren: ein Batch mit ihm muss fail-closed ablehnen.
    {
        let mut ks = kernel.state.lock().await;
        ks.jobs.get_mut(&id_held).unwrap().holds = 1;
    }
    let err = kernel
        .begin_purge_batch(&[id1, id_held])
        .await
        .expect_err("Batch mit gehaltenem Job muss abgelehnt werden");
    assert!(matches!(err, ErasureError::InvalidTransition), "{err:?}");
    assert_eq!(kernel.status(id1).unwrap().state, ErasureState::Gated);
    assert_eq!(kernel.status(id_held).unwrap().state, ErasureState::Gated);

    // Die beiden bereiten Jobs werden atomar in genau einer neuen Epoche auf `Erased` geschaltet.
    let epoch_before = kernel.gate_ref().epoch();
    let started = kernel.begin_purge_batch(&[id1, id2]).await.unwrap();
    let epoch_after = kernel.gate_ref().epoch();
    assert_eq!(started.len(), 2);
    assert_eq!(
        epoch_after,
        epoch_before + 1,
        "beide Jobs müssen in genau einem Gate-Snapshot-Wechsel umgeschaltet werden"
    );
    assert_eq!(kernel.status(id1).unwrap().state, ErasureState::Purging);
    assert_eq!(kernel.status(id2).unwrap().state, ErasureState::Purging);
    assert_eq!(kernel.status(id_held).unwrap().state, ErasureState::Gated);

    assert_eq!(
        kernel.gate_ref().discard_rule(b"victim-1", Seq(1)),
        DiscardRule::MayDrop
    );
    assert_eq!(
        kernel.gate_ref().discard_rule(b"victim-2", Seq(1)),
        DiscardRule::MayDrop
    );
    assert_eq!(
        kernel.gate_ref().discard_rule(b"held-3", Seq(1)),
        DiscardRule::Keep
    );

    let collapse = kernel.collapse_snapshot();
    let filter = build_filter(kernel.gate_ref(), &collapse);
    let budget = UnlimitedBudget;
    let cancel = NoCancel;
    let progress = NoopProgress;
    let reader = kernel.privileged_reader(started[0].0).unwrap();
    let cx = PurgeCx {
        erasure_id: started[0].0,
        clock: clock.as_ref(),
        cancel: &cancel,
        budget: &budget,
        cursor: None,
        reader: reader.as_ref(),
        progress: &progress,
        max_units: 16,
    };
    let scopes: Vec<&ResolvedScope> = started.iter().map(|(_, s, _)| s.as_ref()).collect();
    let (next_cursor, units, _freed) = erase_compact_tick_for_scopes(
        &deps,
        CompactTickJob {
            id: started[0].0,
            scope: scopes[0],
            filter: &filter,
            collapse: &collapse,
            reserve_bytes: kernel.cfg.reserve_bytes,
            attempt: started[0].2,
        },
        &scopes,
        &cx,
        kernel.pending_ref(),
        kernel.state_ref(),
    )
    .await
    .unwrap();

    assert!(next_cursor.is_none());
    assert_eq!(
        units, 1,
        "die gemeinsame SSTable darf nur genau 1× umgeschrieben werden"
    );

    let ssts_after = deps.sstables.read().await.clone();
    assert_eq!(ssts_after.len(), 1);
    assert_ne!(
        ssts_after[0].file_path(),
        sst_path_before.as_path(),
        "SSTable muss ersetzt worden sein"
    );
    assert!(ssts_after[0]
        .get_at(b"victim-1", u64::MAX, u64::MAX)
        .await
        .unwrap()
        .is_none());
    assert!(ssts_after[0]
        .get_at(b"victim-2", u64::MAX, u64::MAX)
        .await
        .unwrap()
        .is_none());
    let kept = ssts_after[0]
        .get_at(b"held-3", u64::MAX, u64::MAX)
        .await
        .unwrap()
        .expect("gehaltener Schlüssel muss erhalten bleiben");
    assert_eq!(kept.0.as_ref(), b"val-3");

    drop(kernel);
    storage.close().await.unwrap();
}
