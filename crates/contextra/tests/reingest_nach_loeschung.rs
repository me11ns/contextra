//! Regressionstest zu Abschnitt 3.1: `ingest → erase → ingest → search`.
//!
//! Prüft ehrlich, ob eine nach `delete_source(..., false)` noch im Ordner liegende Quelldatei
//! beim nächsten `ingest_path` wieder aufgenommen wird (fehlende Re-Ingest-Sperrliste).
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use contextra::{CollectionName, EraseStage};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reingest_nach_loeschung_bringt_daten_zurueck() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let file = docs.path().join("patient.txt");
    let marker = "kanarie-reingest-9f3a1c";
    std::fs::write(&file, format!("Befund {marker} vertraulich")).unwrap();
    let canonical = file.canonicalize().unwrap().to_str().unwrap().to_string();

    let db = contextra::open(data.path()).await.unwrap();
    let name = CollectionName::try_new("default".to_string()).unwrap();

    let r1 = db.ingest_path(&name, docs.path()).await.unwrap();
    assert_eq!(r1.added, 1, "{r1:?}");

    let erased = db.delete_source(&name, &canonical, false).await.unwrap();
    assert_eq!(erased.stage, Some(EraseStage::Purged), "{erased:?}");

    let after_erase = db.search_text(&name, marker, 10).await.unwrap();
    assert!(
        after_erase.hits.is_empty(),
        "Direkt nach erase darf kein Treffer erscheinen: {after_erase:?}"
    );

    // Die Quelldatei liegt noch unverändert im Ordner; der nächste Ingest-Lauf läuft.
    let r2 = db.ingest_path(&name, docs.path()).await.unwrap();
    let after_reingest = db.search_text(&name, marker, 10).await.unwrap();

    // Dokumentiert den aktuellen Befund (3.1): Ohne Sperrliste liest `ingest_path`
    // die gelöschte Quelle erneut ein, sodass sie wieder auffindbar ist.
    assert_eq!(r2.added, 1, "Erwartet Befund 3.1 (Re-Ingest): {r2:?}");
    assert!(
        !after_reingest.hits.is_empty(),
        "Erwartet Befund 3.1 (Treffer nach Re-Ingest): {after_reingest:?}"
    );

    db.close().await.unwrap();
}
