//! Rücksicherung ohne Wiederkehr gelöschter Daten (`L-10`, `INV-DELETE-7`, `B-782`, `D-193`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::{Path, PathBuf};

use contextra::{
    compliance, drop_collection, erase_tenant, ChunkRelations, CollectionName, Contextra,
    ContextraError, DerivedPolicy, DocKey, DocumentWrite, ExpectedVersion, IngestChunk,
    ManifestSource, RecordFlags, SourceEraseOptions,
};

use contextra::builder::DeploymentProfile;

const COL: &str = "notizen";
const PASSWORT: &str = "rueck-sicherung";

fn col() -> CollectionName {
    CollectionName::try_new(COL.to_string()).unwrap()
}

struct Ort {
    _dir: tempfile::TempDir,
    daten: PathBuf,
    sicherung: PathBuf,
    liste: PathBuf,
}

fn ort() -> Ort {
    let dir = tempfile::tempdir().unwrap();
    Ort {
        daten: dir.path().join("daten"),
        sicherung: dir.path().join("sicherung"),
        liste: dir.path().join("aussen").join("loeschliste"),
        _dir: dir,
    }
}

fn kopieren(von: &Path, nach: &Path) {
    let _ = std::fs::remove_dir_all(nach);
    std::fs::create_dir_all(nach).unwrap();
    for eintrag in std::fs::read_dir(von).unwrap() {
        let eintrag = eintrag.unwrap();
        let ziel = nach.join(eintrag.file_name());
        if eintrag.file_type().unwrap().is_dir() {
            kopieren(&eintrag.path(), &ziel);
        } else {
            std::fs::copy(eintrag.path(), ziel).unwrap();
        }
    }
}

async fn oeffnen(ort: &Ort, verschluesselt: bool) -> Result<Contextra, ContextraError> {
    let mut b = contextra::builder(&ort.daten).with_deletion_list(&ort.liste);
    if verschluesselt {
        b = b.with_encryption_passphrase(PASSWORT);
    }
    b.build().await
}

fn dokument(key: &str) -> DocumentWrite {
    DocumentWrite {
        collection: col(),
        doc_key: schluessel(key),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s0".to_string(),
            text: format!("Vertraulicher Inhalt von {key}"),
            vector: None,
            metadata: Default::default(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: format!("mem://{key}"),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: Default::default(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    }
}

fn schluessel(key: &str) -> DocKey {
    DocKey::try_new(key.as_bytes().to_vec()).unwrap()
}

/// Legt Collection und Dokumente an, schließt und sichert.
async fn sichern(ort: &Ort, verschluesselt: bool, keys: &[&str]) {
    let db = oeffnen(ort, verschluesselt).await.unwrap();
    let handle = db.create_collection(col(), 0, b"").await.unwrap();
    for key in keys {
        handle.insert(dokument(key)).await.unwrap();
    }
    db.close().await.unwrap();
    kopieren(&ort.daten, &ort.sicherung);
}

fn zurueckspielen(ort: &Ort) {
    kopieren(&ort.sicherung, &ort.daten);
}

async fn lesbar(db: &Contextra, key: &str) -> bool {
    let handle = db.collection(&col()).await.unwrap();
    let doc = schluessel(key);
    let get = handle
        .get(&doc, &contextra::principal(db), Default::default())
        .await;
    let treffer = db
        .search_text(&col(), &format!("Inhalt {key}"), 10)
        .await
        .unwrap();
    let gefunden = treffer.hits.iter().any(|h| h.doc_key == doc);
    match get {
        Ok(_) => true,
        Err(ContextraError::NotFound(_)) => gefunden,
        Err(e) => panic!("{e}"),
    }
}

async fn loeschen(db: &Contextra, keys: &[&str], options: impl Into<SourceEraseOptions>) {
    let keys: Vec<DocKey> = keys.iter().map(|k| schluessel(k)).collect();
    db.erase_batch(&col(), keys, options).await.unwrap();
}

/// `L-10`: sichern, löschen, zurückspielen, öffnen; verschlüsselt und unverschlüsselt (`L-1`).
#[tokio::test]
async fn ruecksicherung_bringt_geloeschtes_nicht_zurueck() {
    for verschluesselt in [false, true] {
        let ort = ort();
        sichern(&ort, verschluesselt, &["weg", "ausgeblendet", "bleibt"]).await;

        let db = oeffnen(&ort, verschluesselt).await.unwrap();
        loeschen(&db, &["weg"], false).await;
        loeschen(&db, &["ausgeblendet"], true).await;
        db.close().await.unwrap();
        zurueckspielen(&ort);

        let db = oeffnen(&ort, verschluesselt).await.unwrap();
        assert!(!lesbar(&db, "weg").await, "verschlüsselt={verschluesselt}");
        assert!(!lesbar(&db, "ausgeblendet").await);
        assert!(lesbar(&db, "bleibt").await);
        db.close().await.unwrap();
        if !verschluesselt {
            let rest = contextra::scan_bytes(&ort.daten, "Inhalt von weg").unwrap();
            assert_eq!(rest.hits, 0, "{rest:?}");
        }

        // Ohne Angabe der Liste findet der Store sie über seinen Stand selbst.
        let mut b = contextra::builder(&ort.daten);
        if verschluesselt {
            b = b.with_encryption_passphrase(PASSWORT);
        }
        let db = b.build().await.unwrap();
        assert!(!lesbar(&db, "weg").await);
        db.close().await.unwrap();

        // Die Liste nennt weder Schlüssel noch Inhalt.
        let liste = std::fs::read(&ort.liste).unwrap();
        for wort in ["weg", "Vertraulich", "mem://", COL] {
            assert!(
                !liste.windows(wort.len()).any(|w| w == wort.as_bytes()),
                "{wort} steht in der Liste"
            );
        }
    }
}

/// Ein Absturz zwischen Listeneintrag und Löschung hinterlässt denselben Zustand wie diese
/// Rücksicherung: Die Liste kennt die Löschung, Bestand und Stand nicht.
///
/// Eine Sicherung, die vor der Bindung an die Liste entstand, wird ebenso nachgezogen.
/// Wird der Nachlauf nicht vermerkt (Abbruch), läuft er beim nächsten Start noch einmal.
#[tokio::test]
async fn nachlauf_ist_wiederholbar() {
    let ort = ort();
    sichern(&ort, false, &["weg", "bleibt"]).await;
    let db = oeffnen(&ort, false).await.unwrap();
    loeschen(&db, &["weg"], false).await;
    db.close().await.unwrap();

    zurueckspielen(&ort);
    oeffnen(&ort, false).await.unwrap().close().await.unwrap();
    // Zweite Rücksicherung desselben Stands: dieselbe Ausgangslage wie nach einem Abbruch.
    zurueckspielen(&ort);
    let db = oeffnen(&ort, false).await.unwrap();
    assert!(!lesbar(&db, "weg").await);
    assert!(lesbar(&db, "bleibt").await);
    db.close().await.unwrap();

    std::fs::remove_file(ort.sicherung.join("loeschliste.stand")).unwrap();
    zurueckspielen(&ort);
    let db = oeffnen(&ort, false).await.unwrap();
    assert!(!lesbar(&db, "weg").await);
    db.close().await.unwrap();
}

/// Neu eingelesen und danach gesichert: Der Nachlauf löscht das neue Dokument nicht.
#[tokio::test]
async fn neu_angelegtes_dokument_bleibt() {
    let ort = ort();
    sichern(&ort, false, &["a"]).await;
    let db = oeffnen(&ort, false).await.unwrap();
    loeschen(&db, &["a"], false).await;
    let handle = db.collection(&col()).await.unwrap();
    handle.insert(dokument("a")).await.unwrap();
    db.close().await.unwrap();
    kopieren(&ort.daten, &ort.sicherung);
    zurueckspielen(&ort);
    let db = oeffnen(&ort, false).await.unwrap();
    assert!(lesbar(&db, "a").await);
    db.close().await.unwrap();
}

/// Holds der Liste gelten auch für den älteren Bestand: Die nachgeholte Löschung sperrt nur.
#[tokio::test]
async fn hold_der_liste_gilt_nach_ruecksicherung() {
    let ort = ort();
    sichern(&ort, false, &["akte"]).await;
    let db = oeffnen(&ort, false).await.unwrap();
    compliance(&db)
        .set_hold(COL, "akte", "hold-1", "Pruefung")
        .await
        .unwrap();
    loeschen(&db, &["akte"], false).await;
    db.close().await.unwrap();
    zurueckspielen(&ort);

    let db = oeffnen(&ort, false).await.unwrap();
    assert!(!lesbar(&db, "akte").await);
    let state = compliance(&db).hold_state(COL, "akte").await.unwrap();
    assert!(
        state.holds.contains("hold-1") && state.restricted,
        "{state:?}"
    );
    db.close().await.unwrap();
}

#[tokio::test]
async fn collection_und_mandant_bleiben_geloescht() {
    for mandant in [false, true] {
        let ort = ort();
        sichern(&ort, false, &["a"]).await;
        let db = oeffnen(&ort, false).await.unwrap();
        if mandant {
            erase_tenant(&db, false).await.unwrap();
        } else {
            drop_collection(&db, &col(), false).await.unwrap();
        }
        db.close().await.unwrap();
        zurueckspielen(&ort);
        let db = oeffnen(&ort, false).await.unwrap();
        assert!(db.collections().await.unwrap().is_empty(), "{mandant}");
        db.close().await.unwrap();
    }
}

fn erwarte_grund(ergebnis: Result<Contextra, ContextraError>, grund: &str) {
    let fehler = ergebnis.map(|_| ()).expect_err(grund);
    assert!(fehler.to_string().contains(grund), "{grund}: {fehler}");
}

#[tokio::test]
async fn fehlende_oder_falsche_liste_verweigert_den_start() {
    let ort = ort();
    sichern(&ort, false, &["a"]).await;
    let db = oeffnen(&ort, false).await.unwrap();
    loeschen(&db, &["a"], false).await;
    db.close().await.unwrap();
    let original = std::fs::read(&ort.liste).unwrap();

    std::fs::remove_file(&ort.liste).unwrap();
    erwarte_grund(oeffnen(&ort, false).await, "fehlt");
    erwarte_grund(contextra::open(&ort.daten).await, "fehlt");

    std::fs::write(&ort.liste, &original[..original.len() - 7]).unwrap();
    erwarte_grund(oeffnen(&ort, false).await, "abgeschnitten");
    let mut kaputt = original.clone();
    kaputt[50] ^= 1;
    std::fs::write(&ort.liste, kaputt).unwrap();
    erwarte_grund(oeffnen(&ort, false).await, "beschädigt");

    // Die Liste eines anderen Stores.
    let fremd = self::ort();
    sichern(&fremd, false, &[]).await;
    std::fs::copy(&fremd.liste, &ort.liste).unwrap();
    erwarte_grund(oeffnen(&ort, false).await, "anderen Store");

    // Nur ausdrücklich beginnt eine neue Liste.
    std::fs::remove_file(&ort.liste).unwrap();
    let db = contextra::builder(&ort.daten)
        .with_deletion_list(&ort.liste)
        .recreate_deletion_list()
        .build()
        .await
        .unwrap();
    db.close().await.unwrap();
    oeffnen(&ort, false).await.unwrap().close().await.unwrap();
}

#[tokio::test]
async fn regulated_und_server_verlangen_die_liste() {
    let ort = ort();
    let regulated = || contextra::builder(&ort.daten).with_profile(DeploymentProfile::Regulated);
    erwarte_grund(regulated().build().await, "Löschliste");
    erwarte_grund(
        contextra::builder(&ort.daten)
            .require_deletion_list()
            .build()
            .await,
        "Löschliste",
    );
    assert!(!ort.daten.exists(), "abgelehntes Öffnen legt nichts an");
    regulated()
        .with_deletion_list(&ort.liste)
        .build()
        .await
        .unwrap()
        .close()
        .await
        .unwrap();

    erwarte_grund(
        contextra::builder(&ort.daten)
            .with_deletion_list(ort.daten.join("liste"))
            .build()
            .await,
        "außerhalb",
    );
}

/// Aufgehobener Hold: Die aufgeschobene Löschung läuft auch auf dem älteren Bestand durch.
#[tokio::test]
async fn aufgehobener_hold_wird_ebenso_nachgeholt() {
    let ort = ort();
    sichern(&ort, false, &["akte"]).await;
    let db = oeffnen(&ort, false).await.unwrap();
    compliance(&db)
        .set_hold(COL, "akte", "hold-1", "Pruefung")
        .await
        .unwrap();
    loeschen(&db, &["akte"], false).await;
    compliance(&db)
        .release_hold(COL, "akte", "hold-1")
        .await
        .unwrap();
    db.close().await.unwrap();
    zurueckspielen(&ort);

    let db = oeffnen(&ort, false).await.unwrap();
    assert!(!lesbar(&db, "akte").await);
    let state = compliance(&db).hold_state(COL, "akte").await.unwrap();
    assert!(state.holds.is_empty() && !state.restricted, "{state:?}");
    db.close().await.unwrap();
}

/// Behaltene Ableitungen verlieren auch nach der Rücksicherung den Verweis auf die Quelle.
#[tokio::test]
async fn behaltene_ableitung_bleibt_ohne_quellverweis() {
    let ort = ort();
    let db = oeffnen(&ort, false).await.unwrap();
    let handle = db.create_collection(col(), 0, b"").await.unwrap();
    handle.insert(dokument("urquelle-7f3a")).await.unwrap();
    let mut abgeleitet = dokument("auszug");
    ChunkRelations {
        derived_from: vec![schluessel("urquelle-7f3a")],
        ..ChunkRelations::default()
    }
    .attach(&mut abgeleitet.chunks[0])
    .unwrap();
    handle.insert(abgeleitet).await.unwrap();
    db.close().await.unwrap();
    kopieren(&ort.daten, &ort.sicherung);

    let db = oeffnen(&ort, false).await.unwrap();
    let options = SourceEraseOptions {
        derived: DerivedPolicy::Keep,
        confirm_keep_derived: true,
        ..SourceEraseOptions::default()
    };
    loeschen(&db, &["urquelle-7f3a"], options).await;
    db.close().await.unwrap();
    zurueckspielen(&ort);

    let db = oeffnen(&ort, false).await.unwrap();
    assert!(!lesbar(&db, "urquelle-7f3a").await);
    assert!(lesbar(&db, "auszug").await);
    db.close().await.unwrap();
    let rest = contextra::scan_bytes(&ort.daten, "urquelle-7f3a").unwrap();
    assert_eq!(rest.hits, 0, "{rest:?}");
}

/// An einem Hold wird nichts gelöscht; der Versuch darf den Store nach einer Rücksicherung
/// nicht zuhalten (`B-782`).
#[tokio::test]
async fn abgewiesene_loeschung_unter_hold_sperrt_den_start_nicht() {
    for soft in [false, true] {
        let ort = ort();
        sichern(&ort, false, &["akte"]).await;
        let db = oeffnen(&ort, false).await.unwrap();
        compliance(&db)
            .set_hold(COL, "akte", "hold-1", "Pruefung")
            .await
            .unwrap();
        // Weich wird unter Hold je Dokument abgewiesen, physisch wird nur gesperrt.
        db.erase_batch(&col(), vec![schluessel("akte")], soft)
            .await
            .unwrap();
        db.close().await.unwrap();
        zurueckspielen(&ort);
        let db = oeffnen(&ort, false).await.expect("Store muss öffnen");
        db.close().await.unwrap();
    }
}
