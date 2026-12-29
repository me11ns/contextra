use super::KernelStoreScanner;
use crate::lsm::{LsmConfig, LsmStorage};
use contextra_ports::erasure::{
    EraseTarget, KeyPattern, KeyScope, ResolvedScope, TargetKind, Verdict,
};
use contextra_ports::scanner::{LayerScanner, ScanTechnique, WitnessLayer};
use contextra_ports::StorageEngine;
use contextra_ports::{ErasureId, RequestContext};
use contextra_types::{TenantId, TxId};

/// KA-01: Ein blinder Scanner (Prädikat schlägt nie an) darf keinen Nachweis erzeugen,
/// in keiner Schicht und unabhängig davon, ob die Schicht Daten hält.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn blind_store_scanner_never_mints_witness() {
    let dir = tempfile::tempdir().unwrap();
    let storage = LsmStorage::open(LsmConfig {
        path: dir.path().to_path_buf(),
        ..Default::default()
    })
    .await
    .unwrap();
    let clock = contextra_ports::SystemClock::new();
    let tenant = TenantId::try_new(1).unwrap();
    let ctx = RequestContext::new(tenant, TxId(99));
    let target = EraseTarget::Document {
        tenant,
        collection: "c".to_string(),
        key: "d".to_string(),
    };
    let scope = ResolvedScope::new(
        ErasureId([0x01; 16]),
        TargetKind::Document,
        &target,
        KeyScope::new(vec![(KeyPattern::Exact(b"victim".to_vec()), Verdict::In)]).unwrap(),
        vec![],
        0,
    );
    let layers = [
        WitnessLayer::LsmMemtable,
        WitnessLayer::SsTableAllLevels,
        WitnessLayer::WalAllSegments,
        WitnessLayer::VectorSegments,
        WitnessLayer::TextSegments,
    ];
    let check = |phase: &str| {
        for layer in &layers {
            let deps = storage.store_deps_for_test();
            let seeing = KernelStoreScanner::new(layer.clone(), deps.clone());
            assert!(
                seeing
                    .scan(&ctx, &scope, ScanTechnique::Structural, &clock)
                    .is_ok(),
                "{phase}: sehender Scanner {layer:?} muss einen Nachweis liefern"
            );
            let blind = KernelStoreScanner::new(layer.clone(), deps).with_detector(|_, _| false);
            assert!(
                blind
                    .scan(&ctx, &scope, ScanTechnique::Structural, &clock)
                    .is_err(),
                "{phase}: blinder Scanner {layer:?} darf keinen Nachweis liefern"
            );
        }
    };
    check("leer");
    storage.put(TxId(1), b"other", b"x").await.unwrap();
    storage.commit(TxId(1)).await.unwrap();
    storage.flush().await.unwrap();
    storage.put(TxId(2), b"other2", b"y").await.unwrap();
    storage.commit(TxId(2)).await.unwrap();
    check("befuellt");
}
