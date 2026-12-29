//! Personensuche (`B-766`): Trefferquote über abweichende Schreibweisen, Fundstellen,
//! Grenzen, Rechte und der Übergang zu Auskunft, Hold und Löschung.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::{BTreeMap, BTreeSet};

use contextra::{
    compliance, export_sources, find_person, CollectionName, Contextra, ContextraError, DocKey,
    DocumentWrite, ExpectedVersion, IngestChunk, ManifestSource, MatchKind, MetadataScalar,
    PersonField, PersonQuery, PersonSearchReport, RecordFlags,
};

fn name(s: &str) -> CollectionName {
    CollectionName::try_new(s.to_string()).unwrap()
}

struct Doc<'a> {
    id: &'a str,
    texts: &'a [&'a str],
    metadata: &'a [(&'a str, &'a str)],
    label: Option<&'a str>,
}

impl<'a> Doc<'a> {
    fn text(id: &'a str, texts: &'a [&'a str]) -> Self {
        Self {
            id,
            texts,
            metadata: &[],
            label: None,
        }
    }
}

async fn put(db: &Contextra, collection: &str, doc: Doc<'_>) {
    let col = match db.collection(&name(collection)).await {
        Ok(col) => col,
        Err(_) => db
            .create_collection(name(collection), 0, b"")
            .await
            .unwrap(),
    };
    let metadata: BTreeMap<String, MetadataScalar> = doc
        .metadata
        .iter()
        .map(|(k, v)| ((*k).to_string(), MetadataScalar::Str((*v).to_string())))
        .collect();
    col.upsert(DocumentWrite {
        collection: name(collection),
        doc_key: DocKey::try_new(doc.id.as_bytes().to_vec()).unwrap(),
        chunks: doc
            .texts
            .iter()
            .zip(0u32..)
            .map(|(text, i)| IngestChunk {
                chunk_index: i,
                section_id: format!("s{i}"),
                text: (*text).to_string(),
                vector: None,
                metadata: metadata.clone(),
                flags: RecordFlags::new(false, 0),
            })
            .collect(),
        source: ManifestSource {
            uri: format!("mem://{}", doc.id),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: doc.label.iter().map(|l| (*l).into()).collect(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    })
    .await
    .unwrap();
}

fn person() -> PersonQuery {
    PersonQuery {
        names: vec!["Jürgen Müller-Lüdenscheidt".to_string()],
        emails: vec!["juergen.ml@example.org".to_string()],
        identifiers: vec![
            "KD-4711-08".to_string(),
            "DE89 3704 0044 0532 0130 00".to_string(),
        ],
    }
}

/// Dokumente, die die Person meinen. `false`: bekannte Lücke der Suche.
const POSITIVES: &[(&str, &str, bool)] = &[
    (
        "exakt",
        "Vertrag mit Jürgen Müller-Lüdenscheidt vom Mai.",
        true,
    ),
    (
        "umschrift",
        "Herr Juergen Mueller-Luedenscheidt rief an.",
        true,
    ),
    ("ohne-zeichen", "Jurgen Muller-Ludenscheidt, Berlin", true),
    ("versalien", "JÜRGEN MÜLLER-LÜDENSCHEIDT", true),
    ("nachname-zuerst", "Müller-Lüdenscheidt, Jürgen", true),
    ("titel", "Müller-Lüdenscheidt, Prof. Dr. Jürgen", true),
    ("ohne-bindestrich", "Jürgen Müller Lüdenscheidt", true),
    (
        "zusammen",
        "Konto juergenmuellerluedenscheidt gesperrt",
        true,
    ),
    (
        "zerlegt",
        "Ju\u{0308}rgen Mu\u{0308}ller-Lu\u{0308}denscheidt",
        true,
    ),
    ("trennung", "Jürgen Müller-Lüden-\nscheidt", true),
    (
        "weiches-trennzeichen",
        "Jürgen Mül\u{00ad}ler-Lüdenscheidt",
        true,
    ),
    ("zeilenumbruch", "Jürgen\n   Müller-Lüdenscheidt", true),
    ("genitiv", "Jürgen Müller-Lüdenscheidts Akte", true),
    ("initiale", "gez. J. Müller-Lüdenscheidt", true),
    (
        "nur-nachname",
        "Frau Schmidt trifft Müller-Lüdenscheidt.",
        true,
    ),
    ("tippfehler", "Jürgen Müller-Lüdenschiedt", true),
    ("mail", "Antwort an JUERGEN.ML@EXAMPLE.ORG bitte", true),
    ("mail-at", "juergen.ml (at) example.org", true),
    ("kundennummer", "Kundennummer: KD 4711 08", true),
    ("iban", "IBAN DE89370400440532013000", true),
    // Über den Nachnamen mit einem abweichenden Zeichen.
    ("texterkennung", "J0rgen Mu11er-Lüdenschei6t", true),
    // Bekannte Lücken.
    ("nur-vorname", "Jürgen kommt morgen.", false),
    ("zwei-fehler", "Jürgen Möller-Ludenschaid", false),
    ("kyrillisch", "Юрген Мюллер-Люденшайдт", false),
    ("rolle", "Der Mieter aus Wohnung 4 hat gekündigt.", false),
];

/// Dokumente, die niemanden davon meinen.
const NEGATIVES: &[(&str, &str)] = &[
    ("fremd", "Erika Musterfrau bestellt Schrauben."),
    ("strasse", "Büro in der Müllerstraße, Lüdenscheid."),
    ("andere-nummer", "Kundennummer KD-4711-09 und 94711080"),
    ("andere-mail", "juergen.ml@example.com"),
    ("teilname", "Herr Müller aus Hamburg"),
];

#[tokio::test]
async fn trefferquote_ueber_abweichende_schreibweisen() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    for (id, text, _) in POSITIVES {
        put(&db, "akten", Doc::text(id, &[text])).await;
    }
    for (id, text) in NEGATIVES {
        put(&db, "akten", Doc::text(id, &[text])).await;
    }

    let report = find_person(&db, &person(), 500).await.unwrap();
    let found: BTreeSet<&str> = report
        .hits
        .iter()
        .map(|h| h.source.trim_start_matches("mem://"))
        .collect();
    let expected: BTreeSet<&str> = POSITIVES
        .iter()
        .filter(|(_, _, hit)| *hit)
        .map(|(id, _, _)| *id)
        .collect();
    let hits: BTreeSet<&str> = found
        .iter()
        .copied()
        .filter(|id| POSITIVES.iter().any(|(p, _, _)| p == id))
        .collect();
    assert_eq!(hits, expected);
    // Gemessen: Trefferquote 21/25 = 84 %.
    assert_eq!((hits.len(), POSITIVES.len()), (21, 25));
    // Ein falscher Treffer unter 5 Gegenproben: der Ort „Lüdenscheid“ liegt ein Zeichen neben
    // dem Nachnamen und steht als schwacher Treffer in der Liste.
    let false_hits: Vec<&str> = found.difference(&hits).copied().collect();
    assert_eq!(false_hits, ["strasse"]);
    assert!(report
        .hits
        .iter()
        .any(|h| h.source == "mem://strasse" && h.kind == MatchKind::Similar));
    assert_eq!(report.documents_searched, POSITIVES.len() + NEGATIVES.len());
    assert!(!report.truncated_or_unreadable(), "{report:?}");
    assert_eq!(report.hits[0].kind, MatchKind::Email);
    assert_eq!(report.hits.last().unwrap().kind, MatchKind::SurnameOnly);
    db.close().await.unwrap();
}

#[tokio::test]
async fn fundstellen_ueber_metadaten_collections_und_abschnitte_trotz_label() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    put(
        &db,
        "post",
        Doc {
            id: "meta",
            texts: &["Ohne Bezug.", "Auch ohne."],
            metadata: &[("kunde", "Müller-Lüdenscheidt, Jürgen")],
            label: Some("personal"),
        },
    )
    .await;
    put(
        &db,
        "akten",
        Doc::text(
            "grenze",
            &["Unterzeichnet von Jürgen", "Müller-Lüdenscheidt."],
        ),
    )
    .await;
    put(
        &db,
        "akten",
        Doc::text("j.mueller-luedenscheidt", &["leer"]),
    )
    .await;

    let report = find_person(&db, &person(), 500).await.unwrap();
    assert_eq!(report.collections_searched, 2);
    let hit = |source: &str| {
        report
            .hits
            .iter()
            .find(|h| h.source == source)
            .unwrap_or_else(|| panic!("{source} fehlt"))
    };
    let meta = hit("mem://meta");
    assert_eq!(meta.collection, name("post"));
    // Gleiche Metadaten an zwei Abschnitten sind eine Fundstelle.
    assert_eq!(meta.locations.len(), 1, "{meta:?}");
    assert!(
        matches!(&meta.locations[0].field, PersonField::Metadata { key, .. } if key == "kunde")
    );
    let boundary = hit("mem://grenze");
    assert_eq!(boundary.kind, MatchKind::FullName);
    assert!(boundary.locations[0].excerpt.contains("von Jürgen"));
    assert!(hit("mem://j.mueller-luedenscheidt")
        .locations
        .iter()
        .any(|l| l.field == PersonField::Source));
    db.close().await.unwrap();
}

#[tokio::test]
async fn grenze_und_nicht_durchsuchtes_stehen_im_ergebnis() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    for id in ["a", "b", "c"] {
        put(&db, "akten", Doc::text(id, &["Jürgen Müller-Lüdenscheidt"])).await;
    }
    put(
        &db,
        "akten",
        Doc::text("weg", &["Jürgen Müller-Lüdenscheidt"]),
    )
    .await;
    db.delete_source(&name("akten"), "mem://weg", true)
        .await
        .unwrap();

    let report = find_person(&db, &person(), 2).await.unwrap();
    assert_eq!((report.hits.len(), report.hits_omitted), (2, 1));
    assert!(report.truncated_or_unreadable());
    assert!(report.retired_records > 0, "{report:?}");
    db.close().await.unwrap();
}

#[tokio::test]
async fn bestaetigte_treffer_gehen_in_auskunft_hold_und_loeschung() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    put(
        &db,
        "akten",
        Doc {
            id: "akte",
            texts: &["Jürgen Müller-Lüdenscheidt", "Zweiter Abschnitt."],
            metadata: &[("ablage", "B7")],
            label: Some("personal"),
        },
    )
    .await;
    let report: PersonSearchReport = find_person(&db, &person(), 500).await.unwrap();
    let confirmed = vec![report.hits[0].source.clone()];

    let sources = [confirmed[0].clone(), "mem://fehlt".to_string()];
    let export = export_sources(&db, &name("akten"), &sources).await.unwrap();
    assert_eq!(export.documents.len(), 1);
    assert_eq!(export.documents[0].chunks.len(), 2);
    assert_eq!(export.not_exported.len(), 1);
    assert_eq!(export.not_exported[0].0, "mem://fehlt");

    compliance(&db)
        .set_hold("akten", &confirmed[0], "h1", "Verfahren")
        .await
        .unwrap();
    compliance(&db)
        .release_hold("akten", &confirmed[0], "h1")
        .await
        .unwrap();
    db.erase_batch(&name("akten"), confirmed, false)
        .await
        .unwrap();
    assert!(find_person(&db, &person(), 500)
        .await
        .unwrap()
        .hits
        .is_empty());
    db.close().await.unwrap();
}

#[tokio::test]
async fn suchbegriffe_stehen_weder_in_fehlern_noch_in_debug() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    let debug = format!("{:?}", person());
    assert!(
        !debug.contains("Müller") && !debug.contains("4711"),
        "{debug}"
    );
    for query in [
        PersonQuery::default(),
        PersonQuery {
            emails: vec!["geheimname".to_string()],
            ..PersonQuery::default()
        },
        PersonQuery {
            identifiers: vec!["qz7".to_string()],
            ..PersonQuery::default()
        },
    ] {
        let err = find_person(&db, &query, 10).await.unwrap_err();
        assert!(matches!(err, ContextraError::InvalidInput(_)), "{err:?}");
        let text = err.to_string();
        assert!(
            !text.contains("geheimname") && !text.contains("qz7"),
            "{text}"
        );
    }
    assert!(find_person(&db, &person(), 0).await.is_err());
    db.close().await.unwrap();
}
