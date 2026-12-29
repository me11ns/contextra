//! ACL-Labels an der Fassade (`D-232`, `B-773`): Labels setzen, beim Lesen durchsetzen und
//! beschränkte Dokumente trotzdem vollständig löschen.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::{BTreeMap, BTreeSet};

use contextra::{
    scan_bytes, CollectionName, DocKey, DocumentWrite, EraseStage, ExpectedVersion, IngestChunk,
    ManifestSource, RecordFlags,
};

const CANARY: &str = "qqaclmarke7x2vgeheim";

fn name() -> CollectionName {
    CollectionName::try_new("notizen".to_string()).unwrap()
}

fn labeled(key: &str, uri: &str, label: &str, text: &str) -> DocumentWrite {
    DocumentWrite {
        collection: name(),
        doc_key: DocKey::try_new(key.as_bytes().to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s0".to_string(),
            text: text.to_string(),
            vector: None,
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: uri.to_string(),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: BTreeSet::from([label.into()]),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    }
}

/// `B-773`: Ein beschränktes Dokument mit selbst gewähltem Schlüssel wird über die Quelle
/// gefunden und vollständig gelöscht, auch ohne dass die Instanz das Label führt.
#[tokio::test]
async fn beschraenktes_dokument_ist_ueber_die_quelle_loeschbar() {
    let data = tempfile::tempdir().unwrap();
    let db = contextra::open(data.path()).await.unwrap();
    let col = db.create_collection(name(), 0, b"").await.unwrap();
    col.upsert(labeled("eigen", "mem://akte", "geheim", CANARY))
        .await
        .unwrap();

    let report = db
        .delete_source(&name(), "mem://akte", false)
        .await
        .unwrap();
    assert_eq!(report.stage, Some(EraseStage::Purged), "{report:?}");
    assert_eq!(report.chunks, 1, "{report:?}");
    db.close().await.unwrap();
    let scan = scan_bytes(data.path(), CANARY).unwrap();
    assert_eq!(scan.hits, 0, "{scan:?}");
}

fn labels(list: &[&str]) -> BTreeSet<Box<str>> {
    list.iter().map(|l| Box::from(*l)).collect()
}

async fn open_as(data: &std::path::Path, held: &[&str]) -> contextra::Contextra {
    contextra::builder(data)
        .with_acl_labels(held.iter().copied())
        .build()
        .await
        .unwrap()
}

async fn hits(db: &contextra::Contextra) -> (usize, usize) {
    let search = db.search_text(&name(), CANARY, 5).await.unwrap();
    let recall = db
        .recall(&name(), CANARY, contextra::RecallOptions::default())
        .await
        .unwrap();
    (search.hits.len(), recall.evidence.len())
}

#[tokio::test]
async fn labels_beschraenken_lesen_und_bleiben_beim_neueinlesen() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let datei = docs.path().join("akte.txt");
    std::fs::write(&datei, format!("Erste Fassung {CANARY}.")).unwrap();

    let db = open_as(data.path(), &[]).await;
    db.ingest_path(&name(), docs.path()).await.unwrap();
    assert_eq!(hits(&db).await, (1, 1));

    // Nur die Labels ändern sich: Die unveränderte Datei wird neu geschrieben.
    let report = contextra::ingest_path_with_labels(&db, &name(), docs.path(), labels(&["geheim"]))
        .await
        .unwrap();
    assert_eq!(report.updated, 1, "{report:?}");
    assert_eq!(hits(&db).await, (0, 0));

    // `ingest_path` ohne Angabe gibt nichts frei, weder unverändert noch geändert.
    let report = db.ingest_path(&name(), docs.path()).await.unwrap();
    assert_eq!(report.unchanged, 1, "{report:?}");
    std::fs::write(&datei, format!("Zweite Fassung {CANARY}.")).unwrap();
    let report = db.ingest_path(&name(), docs.path()).await.unwrap();
    assert_eq!(report.updated, 1, "{report:?}");
    assert_eq!(hits(&db).await, (0, 0));
    db.close().await.unwrap();

    let db = open_as(data.path(), &["fremd"]).await;
    assert_eq!(hits(&db).await, (0, 0));
    db.close().await.unwrap();

    let db = open_as(data.path(), &["geheim"]).await;
    assert_eq!(hits(&db).await, (1, 1));
    db.close().await.unwrap();

    // Ohne Label: Die entfernte Datei zieht ihr beschränktes Dokument trotzdem zurück.
    let db = open_as(data.path(), &[]).await;
    std::fs::remove_file(&datei).unwrap();
    let report = db.ingest_path(&name(), docs.path()).await.unwrap();
    assert_eq!(report.removed, 1, "{report:?}");
    let purge = db.purge().await.unwrap();
    assert_eq!(purge.stage, Some(EraseStage::Purged), "{purge:?}");
    db.close().await.unwrap();
    assert_eq!(scan_bytes(data.path(), CANARY).unwrap().hits, 0);
}

#[tokio::test]
async fn zu_viele_labels_blenden_nichts_aus() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), CANARY).unwrap();
    let db = open_as(data.path(), &[]).await;
    db.ingest_path(&name(), docs.path()).await.unwrap();

    let viele = (0..33).map(|i| Box::from(format!("l{i}"))).collect();
    let err = contextra::ingest_path_with_labels(&db, &name(), docs.path(), viele).await;
    assert!(
        matches!(err, Err(contextra::ContextraError::InvalidInput(_))),
        "{err:?}"
    );
    assert_eq!(hits(&db).await, (1, 1));
    db.close().await.unwrap();
}

/// `B-784`: Umbenannt oder kopiert bleibt ein beschränkter Inhalt beschränkt.
#[tokio::test]
async fn umbenannt_oder_kopiert_bleibt_beschraenkt() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let alt = docs.path().join("akte.txt");
    std::fs::write(&alt, format!("Gehalt {CANARY}.")).unwrap();
    let db = open_as(data.path(), &[]).await;
    contextra::ingest_path_with_labels(&db, &name(), docs.path(), labels(&["geheim"]))
        .await
        .unwrap();

    std::fs::copy(&alt, docs.path().join("kopie.txt")).unwrap();
    std::fs::rename(&alt, docs.path().join("neu.txt")).unwrap();
    let report = db.ingest_path(&name(), docs.path()).await.unwrap();
    assert_eq!((report.added, report.removed), (2, 1), "{report:?}");
    assert_eq!(hits(&db).await, (0, 0));
    db.close().await.unwrap();

    let db = open_as(data.path(), &["geheim"]).await;
    // `recall` fasst textgleiche Passagen zusammen.
    assert_eq!(hits(&db).await, (2, 1));
    db.close().await.unwrap();
}
