use crate::lsm::{LsmConfig, LsmStorage};
use bytes::Bytes;
use contextra_ports::erasure::{
    EraseRequest, EraseTarget, KeyPattern, KeyScope, ResolvedScope, TargetKind, Verdict,
};
use contextra_ports::scanner::{ScanTechnique, WitnessLayer};
use contextra_ports::{ErasureId, RequestContext, StorageEngine};
use contextra_types::{ErasurePolicy, ErasureReason, TenantId, TxId, TOMBSTONE_BIT};

/// `B-737h`: Nur ein Tombstone hinter der Gate-Grenze ist kein Rest. Ein Wert hinter der
/// Grenze und ein Tombstone bis zur Grenze zählen weiter.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn spaeter_tombstone_ist_kein_rest_alles_andere_schon() {
    // (Tombstone, Abstand zur Grenze, erwartete Reste)
    for (tomb, offset, expected) in [(true, 1u64, 0u64), (false, 1, 1), (true, 0, 1)] {
        for flush in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let storage = LsmStorage::open(LsmConfig {
                path: dir.path().to_path_buf(),
                ..Default::default()
            })
            .await
            .unwrap();
            let tenant = TenantId::try_new(1).unwrap();
            storage.put(TxId(1), b"other", b"x").await.unwrap();
            storage.commit(TxId(1)).await.unwrap();

            let id = ErasureId([0x37; 16]);
            let target = EraseTarget::Tenant { tenant };
            let scope = ResolvedScope::new(
                id,
                TargetKind::Tenant,
                &target,
                KeyScope::new(vec![(KeyPattern::Exact(b"victim".to_vec()), Verdict::In)]).unwrap(),
                vec![],
                0,
            );
            let kernel = storage.erasure_kernel();
            let request = EraseRequest {
                id,
                target,
                reason: ErasureReason::UserRequest,
                policy: ErasurePolicy::default(),
            };
            kernel.accept(&request, &scope).await.unwrap();
            kernel.publish_gate(id).await.unwrap();

            let deps = storage.store_deps_for_test();
            // Die Annahme setzt die Grenze auf die letzte angewandte Sequenz (hier 1).
            let seq = 1 + offset;
            let (value, seq) = if tomb {
                (Bytes::new(), seq | TOMBSTONE_BIT)
            } else {
                (Bytes::from_static(b"neu"), seq)
            };
            deps.state
                .read()
                .await
                .memtable
                .put(Bytes::from_static(b"victim"), value, seq, 2);
            if flush {
                storage.flush().await.unwrap();
            }

            let layer = if flush {
                WitnessLayer::SsTableAllLevels
            } else {
                WitnessLayer::LsmMemtable
            };
            let ctx = RequestContext::new(tenant, TxId(0));
            let clock = contextra_ports::SystemClock::new();
            let scanner = kernel
                .store_scanners()
                .into_iter()
                .find(|s| s.layer() == layer)
                .unwrap();
            let witness = scanner
                .scan(&ctx, &scope, ScanTechnique::Structural, &clock)
                .unwrap();
            assert_eq!(
                witness.remaining(),
                expected,
                "tomb={tomb} offset={offset} flush={flush}"
            );
        }
    }
}
