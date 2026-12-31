//! Abgleich einer Dateifreigabe (`B-1204`, `INV-SYNC-1`, `SPEC §10.2` P-3): was ankommt, was
//! wann verschwindet und vor allem, was nie gelöscht werden darf.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use contextra::{
    scan_bytes, sync_share, CollectionName, Contextra, ShareSync, SyncReport, BLOCKED_LABEL,
    SHARE_MARKER,
};

const CANARY: &str = "qqabgleich7x2vkanarie";

fn name() -> CollectionName {
    CollectionName::try_new("freigabe".to_string()).unwrap()
}

/// Zuordnung: erstes Verzeichnis bestimmt die Labels; `ohne` ist nicht zugeordnet.
type Rights = BTreeMap<String, BTreeSet<String>>;

fn rights(rules: &[(&str, &[&str])]) -> Rights {
    rules
        .iter()
        .map(|(dir, labels)| {
            let labels = labels.iter().map(ToString::to_string).collect();
            ((*dir).to_string(), labels)
        })
        .collect()
}

fn standard() -> Rights {
    rights(&[("a", &["team"]), ("b", &["team", "leitung"])])
}

struct Share {
    data: tempfile::TempDir,
    root: tempfile::TempDir,
}

impl Share {
    fn new() -> Self {
        let share = Self {
            data: tempfile::tempdir().unwrap(),
            root: tempfile::tempdir().unwrap(),
        };
        share.mark();
        share
    }

    fn mark(&self) {
        std::fs::write(self.root.path().join(SHARE_MARKER), "").unwrap();
    }

    fn path(&self, file: &str) -> PathBuf {
        self.root.path().join(file)
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.path(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{text} {CANARY}")).unwrap();
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.path(file)).unwrap();
    }

    async fn open(&self) -> Contextra {
        contextra::builder(self.data.path())
            .with_acl_labels(["team", "leitung", "fremd"])
            .build()
            .await
            .unwrap()
    }

    async fn sync(&self, db: &Contextra, rights: &Rights) -> SyncReport {
        self.sync_with(db, rights, None, false).await
    }

    async fn sync_with(
        &self,
        db: &Contextra,
        rights: &Rights,
        confirmed: Option<&str>,
        stop: bool,
    ) -> SyncReport {
        let labels_for = |path: &Path| {
            let first = path.components().next()?.as_os_str().to_str()?;
            rights.get(first).cloned()
        };
        sync_share(
            db,
            &name(),
            ShareSync {
                root: self.root.path(),
                labels_for: &labels_for,
                max_removals: 3,
                max_removal_percent: 100,
                confirmed,
                stop: &AtomicBool::new(stop),
            },
        )
        .await
        .unwrap()
    }
}

/// Lebende Dokumente: Dateiname relativ zur Wurzel und Labels.
async fn stored(db: &Contextra, share: &Share) -> BTreeMap<String, BTreeSet<String>> {
    let col = db.collection(&name()).await.unwrap();
    let root = share.root.path().canonicalize().unwrap();
    col.source_keys()
        .unwrap()
        .into_iter()
        .map(|(_, source, labels)| {
            let file = Path::new(&source.uri).strip_prefix(&root).unwrap();
            // Windows: Die URI trägt `\\`, verglichen wird mit `/`.
            let parts: Vec<_> = file.iter().map(|part| part.to_str().unwrap()).collect();
            (parts.join("/"), labels)
        })
        .collect()
}

async fn files(db: &Contextra, share: &Share) -> Vec<String> {
    stored(db, share).await.into_keys().collect()
}

fn set(labels: &[&str]) -> BTreeSet<String> {
    labels.iter().map(ToString::to_string).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn neu_geaendert_umbenannt_und_geloescht() {
    let share = Share::new();
    share.write("a/eins.txt", "Erster Vermerk");
    share.write("a/zwei.txt", "Zweiter Vermerk qqalterstand");
    share.write("b/drei.txt", "Dritter Vermerk");
    share.write("b/vier.txt", "Vierter Vermerk qqgeloescht");
    let db = share.open().await;

    let first = share.sync(&db, &standard()).await;
    assert!(first.available && first.added == 4, "{first:?}");
    assert_eq!(stored(&db, &share).await["a/eins.txt"], set(&["team"]));

    share.write("a/zwei.txt", "Zweiter Vermerk, neu gefasst");
    std::fs::rename(share.path("a/eins.txt"), share.path("b/eins.txt")).unwrap();
    share.remove("b/vier.txt");
    share.write("a/fuenf.txt", "Fuenfter Vermerk");

    let next = share.sync(&db, &standard()).await;
    assert_eq!((next.added, next.updated), (2, 1), "{next:?}");
    // Beim Umbenennen steht derselbe Text weiter im Bestand: keine Stichprobe, also kein
    // belegtes `Purged` für die alte Stelle.
    assert_eq!(
        (next.removed, next.unproven, next.moved),
        (1, 1, 1),
        "{next:?}"
    );
    assert_eq!(next.pending, None, "{next:?}");
    assert_eq!(
        files(&db, &share).await,
        ["a/fuenf.txt", "a/zwei.txt", "b/drei.txt", "b/eins.txt"]
    );
    assert_eq!(
        stored(&db, &share).await["b/eins.txt"],
        set(&["leitung", "team"])
    );
    let again = share.sync(&db, &standard()).await;
    assert_eq!((again.unchanged, again.removed), (4, 0), "{again:?}");

    // Gelöschtes ist auch physisch weg, nicht nur ausgeblendet.
    db.purge().await.unwrap();
    db.close().await.unwrap();
    for gone in ["qqgeloescht", "qqalterstand"] {
        assert_eq!(
            scan_bytes(share.data.path(), gone).unwrap().hits,
            0,
            "{gone}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rechte_wirken_ohne_inhaltsaenderung_und_unbeschriftetes_wird_abgewiesen() {
    let share = Share::new();
    share.write("a/akte.txt", "Akte");
    share.write("ohne/lose.txt", "Ohne Zuordnung");
    let db = share.open().await;

    let first = share.sync(&db, &standard()).await;
    assert_eq!((first.added, first.unmapped), (1, 1), "{first:?}");
    assert_eq!(files(&db, &share).await, ["a/akte.txt"]);

    // Entzug und neue Gruppe in einem.
    let moved = share.sync(&db, &rights(&[("a", &["leitung"])])).await;
    assert_eq!((moved.restricted, moved.updated), (1, 1), "{moved:?}");
    assert_eq!(stored(&db, &share).await["a/akte.txt"], set(&["leitung"]));
    let wider = share
        .sync(&db, &rights(&[("a", &["leitung", "team"])]))
        .await;
    assert_eq!((wider.restricted, wider.updated), (0, 1), "{wider:?}");

    // Keine Zuordnung mehr: verborgen, aber nicht gelöscht; später wieder sichtbar.
    let none = share.sync(&db, &Rights::new()).await;
    assert_eq!((none.restricted, none.removed), (1, 0), "{none:?}");
    assert_eq!(
        stored(&db, &share).await["a/akte.txt"],
        set(&[BLOCKED_LABEL])
    );
    assert!(db
        .search_text(&name(), CANARY, 5)
        .await
        .unwrap()
        .hits
        .is_empty());
    let back = share.sync(&db, &standard()).await;
    assert_eq!(back.updated, 1, "{back:?}");
    assert_eq!(
        db.search_text(&name(), CANARY, 5).await.unwrap().hits.len(),
        1
    );
    db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ausfall_und_leerer_einhaengepunkt_loeschen_nichts_entzug_wirkt_trotzdem() {
    let share = Share::new();
    share.write("b/eins.txt", "Eins");
    share.write("b/zwei.txt", "Zwei");
    let db = share.open().await;
    share.sync(&db, &standard()).await;

    // Leerer Einhängepunkt: Verzeichnis da, Inhalt und Markierung nicht.
    share.remove("b/eins.txt");
    share.remove("b/zwei.txt");
    share.remove(SHARE_MARKER);
    let narrow = rights(&[("b", &["leitung"])]);
    let down = share.sync(&db, &narrow).await;
    assert!(!down.available, "{down:?}");
    assert_eq!((down.removed, down.pending.clone()), (0, None), "{down:?}");
    assert_eq!(down.restricted, 2, "{down:?}");
    assert_eq!(stored(&db, &share).await.len(), 2);
    assert_eq!(stored(&db, &share).await["b/eins.txt"], set(&["leitung"]));

    // Ohne Freigabe kommen keine Rechte hinzu.
    let down = share.sync(&db, &standard()).await;
    assert_eq!(down.restricted, 0, "{down:?}");
    assert_eq!(stored(&db, &share).await["b/eins.txt"], set(&["leitung"]));

    // Wurzel ganz verschwunden.
    let moved = share.root.path().with_extension("weg");
    std::fs::rename(share.root.path(), &moved).unwrap();
    let gone = share
        .sync_with(&db, &standard(), Some("beliebig"), false)
        .await;
    assert!(!gone.available && gone.removed == 0, "{gone:?}");
    std::fs::rename(&moved, share.root.path()).unwrap();
    assert_eq!(files(&db, &share).await.len(), 2);
    db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn viele_loeschungen_warten_auf_genau_diese_bestaetigung() {
    let share = Share::new();
    for i in 0..10 {
        share.write(&format!("a/{i}.txt"), &format!("Vermerk {i}"));
    }
    let db = share.open().await;
    share.sync(&db, &standard()).await;

    for i in 0..4 {
        share.remove(&format!("a/{i}.txt"));
    }
    let held = share.sync(&db, &standard()).await;
    let pending = held.pending.clone().unwrap();
    assert_eq!((pending.count, held.removed), (4, 0), "{held:?}");
    assert_eq!(files(&db, &share).await.len(), 10);
    let wrong = share
        .sync_with(&db, &standard(), Some("falsch"), false)
        .await;
    assert_eq!((wrong.pending, wrong.removed), (Some(pending.clone()), 0));

    // Eine andere Menge ist eine andere Entscheidung.
    share.remove("a/4.txt");
    let grown = share
        .sync_with(&db, &standard(), Some(&pending.token), false)
        .await;
    assert_eq!(grown.removed, 0, "{grown:?}");
    let pending = grown.pending.unwrap();
    assert_eq!(pending.count, 5);

    let done = share
        .sync_with(&db, &standard(), Some(&pending.token), false)
        .await;
    assert_eq!((done.removed, done.pending), (5, None));
    assert_eq!(files(&db, &share).await.len(), 5);

    // Der ganze Rest auf einmal, auch unter der Grenze je Lauf: immer mit Bestätigung.
    let small = Share::new();
    small.write("a/einzig.txt", "Einzige Akte");
    let other = small.open().await;
    small.sync(&other, &standard()).await;
    small.remove("a/einzig.txt");
    let all = small.sync(&other, &standard()).await;
    assert_eq!(all.removed, 0, "{all:?}");
    assert_eq!(all.pending.unwrap().count, 1);
    other.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn umbenannter_ordner_braucht_keine_bestaetigung() {
    let share = Share::new();
    for i in 0..5 {
        share.write(&format!("a/{i}.txt"), &format!("Vermerk {i}"));
    }
    let db = share.open().await;
    share.sync(&db, &standard()).await;
    std::fs::rename(share.path("a"), share.path("b")).unwrap();
    let report = share.sync(&db, &standard()).await;
    assert_eq!(
        (report.added, report.moved, report.unproven, report.pending),
        (5, 5, 5, None)
    );
    assert!(files(&db, &share).await.iter().all(|f| f.starts_with("b/")));
    db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn abbruch_loescht_nichts_und_der_naechste_lauf_setzt_fort() {
    let share = Share::new();
    share.write("a/eins.txt", "Eins");
    share.write("a/zwei.txt", "Zwei");
    let db = share.open().await;
    share.sync(&db, &standard()).await;
    share.remove("a/eins.txt");
    share.write("a/drei.txt", "Drei");

    let stopped = share.sync_with(&db, &standard(), None, true).await;
    assert!(stopped.aborted && stopped.removed == 0, "{stopped:?}");
    assert_eq!(files(&db, &share).await, ["a/eins.txt", "a/zwei.txt"]);
    db.close().await.unwrap();

    let db = share.open().await;
    let next = share.sync(&db, &standard()).await;
    assert_eq!(
        (next.added, next.unchanged, next.removed),
        (1, 1, 1),
        "{next:?}"
    );
    assert_eq!(files(&db, &share).await, ["a/drei.txt", "a/zwei.txt"]);
    db.close().await.unwrap();
}

/// Lesefehler löschen nichts, auch nicht bei Verzeichnissen; der Entzug wirkt trotzdem.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn nicht_lesbares_bleibt_und_wird_trotzdem_enger() {
    use std::os::unix::fs::PermissionsExt;
    let share = Share::new();
    share.write("a/datei.txt", "Datei");
    share.write("b/unten/tief.txt", "Tief");
    share.write("b/oben.txt", "Oben");
    let db = share.open().await;
    share.sync(&db, &standard()).await;

    let mode = |file: &str, mode: u32| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(share.path(file), permissions).unwrap();
    };
    mode("a/datei.txt", 0o000);
    mode("b/unten", 0o000);
    assert!(
        std::fs::read_dir(share.path("b/unten")).is_err(),
        "Test verlangt einen Lauf ohne Rootrechte"
    );
    let report = share
        .sync(&db, &rights(&[("a", &["leitung"]), ("b", &["leitung"])]))
        .await;
    mode("a/datei.txt", 0o600);
    mode("b/unten", 0o700);
    assert_eq!((report.removed, report.unreadable), (0, 1), "{report:?}");
    assert_eq!(report.failed, 1, "{report:?}");
    let docs = stored(&db, &share).await;
    assert_eq!(docs.len(), 3);
    assert_eq!(docs["b/unten/tief.txt"], set(&["leitung"]));
    assert_eq!(docs["a/datei.txt"], set(&[BLOCKED_LABEL]));
    db.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn legal_hold_haelt_und_wird_gemeldet() {
    let share = Share::new();
    share.write("a/eins.txt", "Eins");
    share.write("a/zwei.txt", "Zwei");
    let db = share.open().await;
    share.sync(&db, &standard()).await;
    let source = share.path("a/eins.txt").canonicalize().unwrap();
    contextra::compliance(&db)
        .set_hold("freigabe", source.to_str().unwrap(), "az-1", "Aufbewahrung")
        .await
        .unwrap();
    // Grenze (`B-791`): Unter einem Hold lehnt der Store jeden Schreibvorgang ab, auch den
    // Entzug. Er wird als Fehlschlag gemeldet; die Nachbarn verlieren ihre Rechte trotzdem.
    let narrow = share.sync(&db, &rights(&[("a", &["leitung"])])).await;
    assert!(narrow.failed > 0, "{narrow:?}");
    assert_eq!(stored(&db, &share).await["a/eins.txt"], set(&["team"]));
    assert_eq!(stored(&db, &share).await["a/zwei.txt"], set(&["leitung"]));

    share.remove("a/eins.txt");
    let report = share.sync(&db, &rights(&[("a", &["leitung"])])).await;
    assert_eq!((report.removed, report.held), (0, 1), "{report:?}");
    // Gesperrt: nicht mehr lesbar. Weitere Läufe melden den Hold, keinen Fehlschlag.
    let again = share.sync(&db, &rights(&[("a", &["leitung"])])).await;
    assert_eq!(
        (again.failed, again.held, again.removed),
        (0, 1, 0),
        "{again:?}"
    );
    assert_eq!(
        db.search_text(&name(), CANARY, 5).await.unwrap().hits.len(),
        1
    );
    // Gesperrt: nicht mehr lesbar, weitere Läufe melden den Hold und keinen Fehlschlag.
    let again = share.sync(&db, &standard()).await;
    assert_eq!(
        (again.failed, again.held, again.removed),
        (0, 1, 0),
        "{again:?}"
    );
    assert_eq!(
        db.search_text(&name(), CANARY, 5).await.unwrap().hits.len(),
        1
    );
    db.close().await.unwrap();
}

/// Verschlüsselter Bestand: Die Rechteänderung schreibt ein versiegeltes Manifest.
#[tokio::test(flavor = "multi_thread")]
async fn rechteaenderung_im_verschluesselten_bestand() {
    let share = Share::new();
    share.write("a/akte.txt", "Akte");
    let open = || async {
        contextra::builder(share.data.path())
            .with_encryption_passphrase("nur-fuer-den-test")
            .with_acl_labels(["leitung"])
            .build()
            .await
            .unwrap()
    };
    let db = open().await;
    share.sync(&db, &standard()).await;
    assert!(db
        .search_text(&name(), CANARY, 5)
        .await
        .unwrap()
        .hits
        .is_empty());
    let report = share.sync(&db, &rights(&[("a", &["leitung"])])).await;
    assert_eq!((report.failed, report.updated), (0, 1), "{report:?}");
    db.close().await.unwrap();
    let db = open().await;
    assert_eq!(
        db.search_text(&name(), CANARY, 5).await.unwrap().hits.len(),
        1
    );
    db.close().await.unwrap();
}
