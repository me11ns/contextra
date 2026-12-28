//! Integrationstests für Legal Hold über `contextra::compliance(&db)` (`D-231`, `AP4`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use contextra::{compliance, open, CollectionName, EraseStage, ErasureEvidence};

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
