//! Integrationstests für Legal Hold über `contextra::compliance(&db)` (`D-231`, `AP4`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use contextra::{
    compliance, erase_tenant, open, CollectionName, ContextraError, DocKey, DocumentWrite,
    EraseStage, ErasureEvidence, ExpectedVersion, IngestChunk, ManifestSource, RecordFlags,
    SourceEraseOptions,
};

const COL: &str = "notizen";

fn col_name() -> CollectionName {
    CollectionName::try_new(COL.to_string()).unwrap()
}

fn write_source(dir: &std::path::Path, file_name: &str, text: &str) -> String {
    let path = dir.join(file_name);
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn set_hold_sperrt_loeschung_und_release_hold_bereinigt() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let source = write_source(
        docs.path(),
        "akte.txt",
        "Vertraulicher Akteninhalt unter Aufbewahrungspflicht mit eindeutiger Marke akte-hold-alpha-91.",
    );

    let db = open(data.path()).await.unwrap();
    db.ingest_path(&col_name(), &source).await.unwrap();

    // Ausgangszustand: keine Holds, nicht restricted.
    let initial = compliance(&db).hold_state(COL, &source).await.unwrap();
    assert!(initial.holds.is_empty());
    assert!(!initial.restricted);

    // Hold setzen.
    compliance(&db)
        .set_hold(COL, &source, "hold-1", "Steuerpruefung")
        .await
        .unwrap();
    let held = compliance(&db).hold_state(COL, &source).await.unwrap();
    assert_eq!(held.holds.len(), 1);
    assert!(held.holds.contains("hold-1"));
    assert!(!held.restricted);

    // Physisches Löschen sperrt nur (`Restricted`), niemals `Purged`.
    let report = db.delete_source(&col_name(), &source, false).await.unwrap();
    assert_eq!(report.stage, Some(EraseStage::Restricted), "{report:?}");

    let restricted = compliance(&db).hold_state(COL, &source).await.unwrap();
    assert!(restricted.holds.contains("hold-1"));
    assert!(restricted.restricted);

    let verified = db.verify_erased(Some(&col_name()), &source).await.unwrap();
    assert_eq!(verified.evidence, ErasureEvidence::Restricted);
    assert_eq!(verified.stage, Some(EraseStage::Restricted));

    // Hold aufheben: die aufgeschobene Löschung läuft sofort durch.
    let after = compliance(&db)
        .release_hold(COL, &source, "hold-1")
        .await
        .unwrap();
    assert!(after.holds.is_empty(), "{after:?}");
    assert!(!after.restricted, "{after:?}");

    // Danach liefert ein erneutes Löschen bzw. Verifizieren den bereinigten Zustand.
    let verified_after = db.verify_erased(Some(&col_name()), &source).await.unwrap();
    assert!(
        matches!(verified_after.evidence, ErasureEvidence::Purged { .. }),
        "unerwarteter Beleg nach Hold-Freigabe: {verified_after:?}"
    );
    assert_eq!(verified_after.stage, Some(EraseStage::Purged));

    db.close().await.unwrap();
}

#[tokio::test]
async fn mehrfach_holds_bereinigen_erst_nach_letzter_freigabe() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let source = write_source(
        docs.path(),
        "mehrfach.txt",
        "Dokument mit zwei parallelen Legal Holds und eindeutiger Marke multi-hold-beta-42.",
    );

    let db = open(data.path()).await.unwrap();
    db.ingest_path(&col_name(), &source).await.unwrap();

    compliance(&db)
        .set_hold(COL, &source, "h-eins", "Grund A")
        .await
        .unwrap();
    compliance(&db)
        .set_hold(COL, &source, "h-zwei", "Grund B")
        .await
        .unwrap();

    let both = compliance(&db).hold_state(COL, &source).await.unwrap();
    assert_eq!(both.holds.len(), 2);
    assert!(!both.restricted);

    // Löschversuch sperrt das Dokument.
    let report = db.delete_source(&col_name(), &source, false).await.unwrap();
    assert_eq!(report.stage, Some(EraseStage::Restricted));

    // Ersten Hold aufheben: Dokument bleibt `Restricted`, weil `h-zwei` noch gilt.
    let one_left = compliance(&db)
        .release_hold(COL, &source, "h-eins")
        .await
        .unwrap();
    assert_eq!(one_left.holds.len(), 1);
    assert!(one_left.holds.contains("h-zwei"));
    assert!(one_left.restricted);

    let still_restricted = db.verify_erased(Some(&col_name()), &source).await.unwrap();
    assert_eq!(still_restricted.evidence, ErasureEvidence::Restricted);

    // Zweiten (letzten) Hold aufheben: erst jetzt wird bereinigt.
    let none_left = compliance(&db)
        .release_hold(COL, &source, "h-zwei")
        .await
        .unwrap();
    assert!(none_left.holds.is_empty());
    assert!(!none_left.restricted);

    let purged = db.verify_erased(Some(&col_name()), &source).await.unwrap();
    assert!(
        matches!(purged.evidence, ErasureEvidence::Purged { .. }),
        "unerwarteter Beleg nach letzter Hold-Freigabe: {purged:?}"
    );
    assert_eq!(purged.stage, Some(EraseStage::Purged));

    db.close().await.unwrap();
}

/// `B-781`: Liegen unter einer Quelle ein lebendes und unter anderem Schlüssel ein
/// ausgeblendetes Dokument, hält `set_hold` beide, und `purge` lässt das ausgeblendete stehen.
/// Grün erst mit der Engine, die ausgeblendete Dokumente halten kann.
#[tokio::test]
async fn set_hold_erfasst_auch_das_ausgeblendete_geschwister() {
    const QUELLE: &str = "mem://akte-geschwister";
    let data = tempfile::tempdir().unwrap();
    let db = open(data.path()).await.unwrap();
    let col = db.create_collection(col_name(), 0, b"").await.unwrap();
    let ausgeblendet = DocKey::try_new(QUELLE.as_bytes().to_vec()).unwrap();
    let lebend = DocKey::try_new(b"zweit".to_vec()).unwrap();
    for key in [&ausgeblendet, &lebend] {
        col.upsert(DocumentWrite {
            collection: col_name(),
            doc_key: key.clone(),
            chunks: vec![IngestChunk {
                chunk_index: 0,
                section_id: "s0".to_string(),
                text: "Akteninhalt unter Aufbewahrungspflicht.".to_string(),
                vector: None,
                metadata: std::collections::BTreeMap::new(),
                flags: RecordFlags::new(false, 0),
            }],
            source: ManifestSource {
                uri: QUELLE.to_string(),
                mime: "text/plain".to_string(),
                pages: 1,
            },
            acl_labels: std::collections::BTreeSet::new(),
            expected_version: ExpectedVersion::Any,
            embedding_fingerprint: Vec::new(),
            ingested_at_ms: 0,
        })
        .await
        .unwrap();
    }
    let weich = SourceEraseOptions {
        soft: true,
        ..SourceEraseOptions::default()
    };
    db.erase_batch(&col_name(), vec![ausgeblendet.clone()], weich)
        .await
        .unwrap();

    compliance(&db)
        .set_hold(COL, QUELLE, "h1", "Pruefung")
        .await
        .unwrap();
    for key in [&ausgeblendet, &lebend] {
        let stand = col.hold_state(key).await.unwrap();
        assert!(stand.holds.contains("h1"), "{key:?}: {stand:?}");
    }

    db.purge().await.unwrap();
    let nach = col.erasure_evidence(&ausgeblendet).await.unwrap();
    assert!(
        matches!(
            nach,
            ErasureEvidence::Retired { .. } | ErasureEvidence::Restricted
        ),
        "{nach:?}"
    );

    let unbekannt = compliance(&db)
        .set_hold(COL, "mem://gibt-es-nicht", "h1", "Pruefung")
        .await;
    assert!(
        matches!(unbekannt, Err(ContextraError::NotFound(_))),
        "{unbekannt:?}"
    );
    db.close().await.unwrap();
}

/// `B-749e`: `purge` und `erase_tenant` melden keinen Löscherfolg, solange eine verlangte
/// Löschung unter Hold zurücksteht.
#[tokio::test]
async fn purge_unter_hold_meldet_restricted() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let source = write_source(
        docs.path(),
        "purge.txt",
        "Akte unter Hold mit eindeutiger Marke purge-hold-gamma-17.",
    );

    let db = open(data.path()).await.unwrap();
    db.ingest_path(&col_name(), &source).await.unwrap();
    compliance(&db)
        .set_hold(COL, &source, "h1", "Pruefung")
        .await
        .unwrap();
    db.delete_source(&col_name(), &source, false).await.unwrap();

    let report = db.purge().await.unwrap();
    assert_eq!(report.stage, Some(EraseStage::Restricted), "{report:?}");
    let tenant = erase_tenant(&db, false).await;
    assert!(tenant.is_err(), "erase_tenant umgeht den Hold: {tenant:?}");

    compliance(&db)
        .release_hold(COL, &source, "h1")
        .await
        .unwrap();
    let report = db.purge().await.unwrap();
    assert_eq!(report.stage, Some(EraseStage::Purged), "{report:?}");
    db.close().await.unwrap();
}
