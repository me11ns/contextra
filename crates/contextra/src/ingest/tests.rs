use super::*;
use contextra_ports::{BoxFuture, EmbeddingError, EmbeddingProvider};
use contextra_types::CollectionName;

struct Fest;

impl EmbeddingProvider for Fest {
    fn provider_name(&self) -> &str {
        "fest"
    }
    fn embed<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<f32>, EmbeddingError>> {
        Box::pin(async { Ok(vec![1.0, 0.0, 0.0, 0.0]) })
    }
    fn embedding_dim(&self) -> usize {
        4
    }
}

fn mit_provider(db: &mut crate::Contextra) {
    db.provider = ProviderStatus::Ready {
        embedder: Arc::new(Fest),
        fingerprint: b"fest".to_vec(),
        dim: 4,
    };
}

/// Eine Text-Collection bleibt Text, auch wenn später ein Provider dazukommt; eine
/// neue Collection bekommt Vektoren.
#[tokio::test]
async fn provider_bindet_nur_passende_collections() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), "Alpha").unwrap();
    let text = CollectionName::try_new("text".to_string()).unwrap();
    let hybrid = CollectionName::try_new("hybrid".to_string()).unwrap();

    let mut db = crate::open(data.path()).await.unwrap();
    db.ingest_path(&text, docs.path()).await.unwrap();
    mit_provider(&mut db);
    std::fs::write(docs.path().join("b.txt"), "Beta").unwrap();
    assert_eq!(db.ingest_path(&text, docs.path()).await.unwrap().added, 1);
    assert_eq!(
        db.search_text(&text, "Beta", 5).await.unwrap().hits.len(),
        1
    );

    db.ingest_path(&hybrid, docs.path()).await.unwrap();
    // Ohne Textfund trägt nur das Vektorsignal.
    let hits = db.search_text(&hybrid, "Gamma", 5).await.unwrap().hits;
    assert_eq!(hits.len(), 2);
    db.close().await.unwrap();
}

/// B4: Bei nicht erreichbarem Provider darf `ingest_path` keine `dim 0`-Collection anlegen.
#[tokio::test]
async fn unreachable_provider_does_not_create_dim0_collection() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), "Alpha").unwrap();
    let col = CollectionName::try_new("b4".to_string()).unwrap();

    let mut db = crate::open(data.path()).await.unwrap();
    db.provider = ProviderStatus::Unreachable("timeout".into());
    let err = db.ingest_path(&col, docs.path()).await.unwrap_err();
    assert!(err.class().retryable(), "{err:?}");
    assert!(db.collections().await.unwrap().is_empty());
    db.close().await.unwrap();
}

struct ShortBatch;
impl EmbeddingProvider for ShortBatch {
    fn provider_name(&self) -> &str {
        "short"
    }
    fn embed<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<f32>, EmbeddingError>> {
        Box::pin(async { Ok(vec![1.0, 0.0, 0.0, 0.0]) })
    }
    fn embed_batch<'a>(
        &'a self,
        _: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbeddingError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn embedding_dim(&self) -> usize {
        4
    }
}

/// H2: Liefert `embed_batch` weniger Vektoren als Texte, wird die Datei übersprungen statt
/// still `vector: None` zu schreiben.
#[tokio::test]
async fn mismatched_embed_batch_is_skipped() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), "Alpha Inhalt").unwrap();
    let col = CollectionName::try_new("h2".to_string()).unwrap();

    let mut db = crate::open(data.path()).await.unwrap();
    db.provider = ProviderStatus::Ready {
        embedder: Arc::new(ShortBatch),
        fingerprint: b"short".to_vec(),
        dim: 4,
    };
    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!(report.added, 0, "{report:?}");
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    db.close().await.unwrap();
}

struct FailOnWord(&'static str);
impl EmbeddingProvider for FailOnWord {
    fn provider_name(&self) -> &str {
        "fail_on_word"
    }
    fn embed<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<f32>, EmbeddingError>> {
        Box::pin(async { Ok(vec![1.0, 0.0, 0.0, 0.0]) })
    }
    fn embed_batch<'a>(
        &'a self,
        texts: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbeddingError>> {
        let needle = self.0;
        let fail = texts.iter().any(|t| t.contains(needle));
        let n = texts.len();
        Box::pin(async move {
            if fail {
                Err(EmbeddingError::ComputationFailed("kaputt".into()))
            } else {
                Ok(vec![vec![1.0, 0.0, 0.0, 0.0]; n])
            }
        })
    }
    fn embedding_dim(&self) -> usize {
        4
    }
}

/// H3: Ein Embedding-Fehler bei einer Datei bricht weder andere Dateien noch das
/// Zurückziehen fehlender Quellen ab.
#[tokio::test]
async fn embedding_error_does_not_abort_retire() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("ok.txt"), "Guter Text").unwrap();
    std::fs::write(docs.path().join("weg.txt"), "Wird entfernt").unwrap();
    let col = CollectionName::try_new("h3".to_string()).unwrap();

    let mut db = crate::open(data.path()).await.unwrap();
    db.provider = ProviderStatus::Ready {
        embedder: Arc::new(FailOnWord("BOOM")),
        fingerprint: b"fow".to_vec(),
        dim: 4,
    };
    assert_eq!(db.ingest_path(&col, docs.path()).await.unwrap().added, 2);

    std::fs::remove_file(docs.path().join("weg.txt")).unwrap();
    std::fs::write(docs.path().join("bad.txt"), "Enthaelt BOOM Fehler").unwrap();
    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!(report.removed, 1, "{report:?}");
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    db.close().await.unwrap();
}

/// `B-752`: Ein Dokument knapp unter der Eingabegrenze wird ganz aufgenommen.
#[tokio::test]
async fn neun_mib_text_wird_aufgenommen() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let satz = "Dieser Satz füllt das Dokument mit gewöhnlichem Fließtext. ";
    let mut text = satz.repeat(9 * 1024 * 1024 / satz.len());
    text.push_str("Schlussmarke xylophonkanarie.");
    std::fs::write(docs.path().join("gross.txt"), text).unwrap();
    let col = CollectionName::try_new("gross".to_string()).unwrap();

    let db = crate::open(data.path()).await.unwrap();
    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.added, report.skipped.len()), (1, 0), "{report:?}");
    let hits = db.search_text(&col, "xylophonkanarie", 5).await.unwrap();
    assert_eq!(hits.hits.len(), 1);
    db.close().await.unwrap();
}

/// `B-751`: Eine Quelle mit dem Hash einer älteren Zerlegung wird neu eingelesen.
#[tokio::test]
async fn alte_zerlegung_wird_neu_eingelesen() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let inhalt = "Alpha Inhalt";
    std::fs::write(docs.path().join("a.txt"), inhalt).unwrap();
    let col = CollectionName::try_new("alt".to_string()).unwrap();

    let db = crate::open(data.path()).await.unwrap();
    db.ingest_path(&col, docs.path()).await.unwrap();
    let handle = db.collection(&col).await.unwrap();
    let principal = Principal::for_tenant(db.tenant());
    let (key, source) = handle.sources(&principal).unwrap().pop().unwrap();
    let alt = format!("2:{}", blake3::hash(inhalt.as_bytes()).to_hex());
    let extracted = Extracted {
        sections: chunk_text(inhalt),
        mime: "text/plain",
        warnings: Vec::new(),
    };
    let write = document(&handle, &db.provider, key, source.uri, extracted, &alt)
        .await
        .unwrap();
    handle.upsert(write).await.unwrap();

    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.updated, report.unchanged), (1, 0), "{report:?}");
    db.close().await.unwrap();
}

/// Stellt den Bestand der Zerlegung 3 nach: gleicher Dateiinhalt, aber Abschnitte mit Text,
/// den die heutige Zerlegung auslässt.
async fn schreibe_alten_stand(db: &crate::Contextra, col: &CollectionName, text: &str) {
    let handle = db.collection(col).await.unwrap();
    let principal = Principal::for_tenant(db.tenant());
    let (key, source) = handle.sources(&principal).unwrap().pop().unwrap();
    let bytes = std::fs::read(&source.uri).unwrap();
    let alt = format!("3:{}", blake3::hash(&bytes).to_hex());
    let extracted = Extracted {
        sections: chunk_text(text),
        mime: "text/plain",
        warnings: Vec::new(),
    };
    let write = document(&handle, &db.provider, key, source.uri, extracted, &alt)
        .await
        .unwrap();
    handle.upsert(write).await.unwrap();
}

/// `B-614`: Die neue Zerlegung ersetzt alte Abschnitte, und `purge` entfernt ihre Bytes.
#[tokio::test]
async fn alte_abschnitte_werden_ersetzt_und_physisch_geloescht() {
    const GEHEIM: &str = "zqxgeloeschterrest7f3a";
    for passphrase in [None, Some("b614-passphrase")] {
        let data = tempfile::tempdir().unwrap();
        let docs = tempfile::tempdir().unwrap();
        std::fs::write(docs.path().join("a.txt"), "Sichtbarer Inhalt").unwrap();
        let col = CollectionName::try_new("v3".to_string()).unwrap();

        let mut builder = crate::builder(data.path());
        if let Some(passphrase) = passphrase {
            builder = builder.with_encryption_passphrase(passphrase);
        }
        let db = builder.build().await.unwrap();
        db.ingest_path(&col, docs.path()).await.unwrap();
        let alt = format!("Sichtbarer Inhalt\n\n{GEHEIM}");
        schreibe_alten_stand(&db, &col, &alt).await;
        assert_eq!(db.search_text(&col, GEHEIM, 5).await.unwrap().hits.len(), 1);
        // Positivkontrolle: Im Klartextspeicher findet die Bytesuche den alten Text.
        if passphrase.is_none() {
            assert!(crate::scan_bytes(data.path(), GEHEIM).unwrap().hits > 0);
        }

        let report = db.ingest_path(&col, docs.path()).await.unwrap();
        assert_eq!((report.updated, report.unchanged), (1, 0), "{report:?}");
        let hits = db.search_text(&col, GEHEIM, 5).await.unwrap().hits;
        assert!(hits.is_empty(), "{hits:?}");

        let purged = db.purge().await.unwrap();
        assert_eq!(purged.stage, Some(crate::EraseStage::Purged), "{purged:?}");
        assert_eq!(db.doctor().await.unwrap().retired_records, 0);
        assert_eq!(crate::scan_bytes(data.path(), GEHEIM).unwrap().hits, 0);
        let again = db.ingest_path(&col, docs.path()).await.unwrap();
        assert_eq!(again.unchanged, 1, "{again:?}");
        db.close().await.unwrap();
    }
}

/// `B-614`: Lässt sich eine unveränderte Datei nicht neu zerlegen, bleibt der alte Stand,
/// aber der Bericht verschweigt ihn nicht.
#[tokio::test]
async fn gescheiterte_neuzerlegung_nennt_den_alten_stand() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    std::fs::write(docs.path().join("a.txt"), "Alpha").unwrap();
    let col = CollectionName::try_new("bleibt".to_string()).unwrap();

    let mut db = crate::open(data.path()).await.unwrap();
    mit_provider(&mut db);
    db.ingest_path(&col, docs.path()).await.unwrap();
    schreibe_alten_stand(&db, &col, "altbestandkanarie").await;
    db.provider = ProviderStatus::Ready {
        embedder: Arc::new(ShortBatch),
        fingerprint: b"fest".to_vec(),
        dim: 4,
    };

    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.removed, report.skipped.len()), (0, 1), "{report:?}");
    assert!(
        report.skipped[0].reason.contains("früheren Zerlegung"),
        "{report:?}"
    );
    db.close().await.unwrap();
}

/// Legt unter `datei` einen Bestand der Zerlegung 3 mit passendem Inhaltshash an.
async fn alter_stand_zur_datei(
    db: &crate::Contextra,
    col: &CollectionName,
    datei: &Path,
    text: &str,
) {
    let handle = db.create_collection(col.clone(), 0, b"").await.unwrap();
    let uri = std::fs::canonicalize(datei).unwrap();
    let uri = uri.to_str().unwrap().to_string();
    let bytes = std::fs::read(datei).unwrap();
    let alt = format!("3:{}", blake3::hash(&bytes).to_hex());
    let extracted = Extracted {
        sections: chunk_text(text),
        mime: "text/plain",
        warnings: Vec::new(),
    };
    let key = doc_key_for(&handle, &uri).unwrap();
    let write = document(&handle, &db.provider, key, uri, extracted, &alt)
        .await
        .unwrap();
    handle.upsert(write).await.unwrap();
}

/// `B-775`: Weist die heutige Zerlegung eine unveränderte Datei als beschädigt ab, bleibt
/// der alte Stand nicht suchbar.
#[cfg(feature = "ingest-office")]
#[tokio::test]
async fn abgewiesene_neuzerlegung_blendet_den_alten_stand_aus() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let datei = docs.path().join("a.pdf");
    std::fs::write(&datei, b"%PDF-1.7\nkaputt").unwrap();
    let col = CollectionName::try_new("kaputt".to_string()).unwrap();
    let db = crate::open(data.path()).await.unwrap();
    alter_stand_zur_datei(&db, &col, &datei, "altbestandkanarie").await;

    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.removed, report.skipped.len()), (1, 1), "{report:?}");
    let hits = db.search_text(&col, "altbestandkanarie", 5).await.unwrap();
    assert!(hits.hits.is_empty(), "{:?}", hits.hits);
    db.close().await.unwrap();
}

/// `B-775`: Fehlt dem Build nur der Parser, bleibt der Stand einer unveränderten Datei.
#[tokio::test]
async fn fehlender_parser_laesst_den_alten_stand_stehen() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let datei = docs.path().join("a.bin");
    std::fs::write(&datei, [0u8, 159, 146, 150, 0, 1, 2, 3]).unwrap();
    let col = CollectionName::try_new("parser".to_string()).unwrap();
    let db = crate::open(data.path()).await.unwrap();
    alter_stand_zur_datei(&db, &col, &datei, "altbestandkanarie").await;

    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.removed, report.skipped.len()), (0, 1), "{report:?}");
    assert!(
        report.skipped[0].reason.contains("früheren Zerlegung"),
        "{report:?}"
    );
    db.close().await.unwrap();
}

/// `B-757`: Eine geänderte, jetzt zu große Datei bleibt nicht mit altem Inhalt suchbar.
#[tokio::test]
async fn zu_grosse_datei_blendet_alten_stand_aus() {
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let datei = docs.path().join("a.txt");
    std::fs::write(&datei, "altkanarie").unwrap();
    let col = CollectionName::try_new("gross".to_string()).unwrap();

    let db = crate::open(data.path()).await.unwrap();
    db.ingest_path(&col, docs.path()).await.unwrap();
    std::fs::write(
        &datei,
        vec![b'x'; usize::try_from(MAX_INGEST_DOC_BYTES).unwrap() + 1],
    )
    .unwrap();
    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.removed, report.skipped.len()), (1, 1), "{report:?}");
    let hits = db.search_text(&col, "altkanarie", 5).await.unwrap().hits;
    assert!(hits.is_empty(), "{hits:?}");
    db.close().await.unwrap();
}

/// `B-757`: Ein Lesefehler kann vorübergehen; der Bestand bleibt.
#[cfg(unix)]
#[tokio::test]
async fn lesefehler_laesst_alten_stand_stehen() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    let docs = tempfile::tempdir().unwrap();
    let datei = docs.path().join("a.txt");
    std::fs::write(&datei, "altkanarie").unwrap();
    let col = CollectionName::try_new("sperre".to_string()).unwrap();

    let db = crate::open(data.path()).await.unwrap();
    db.ingest_path(&col, docs.path()).await.unwrap();
    std::fs::set_permissions(&datei, std::fs::Permissions::from_mode(0o000)).unwrap();
    let report = db.ingest_path(&col, docs.path()).await.unwrap();
    assert_eq!((report.removed, report.skipped.len()), (0, 1), "{report:?}");
    let hits = db.search_text(&col, "altkanarie", 5).await.unwrap().hits;
    assert_eq!(hits.len(), 1);
    db.close().await.unwrap();
}

/// H4: Zwei parallele `ingest_path` auf eine neue Collection kollidieren nicht.
#[tokio::test]
async fn parallel_ingest_creates_collection_once() {
    let data = tempfile::tempdir().unwrap();
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    std::fs::write(d1.path().join("a.txt"), "Alpha eins").unwrap();
    std::fs::write(d2.path().join("b.txt"), "Beta zwei").unwrap();
    let col = CollectionName::try_new("h4".to_string()).unwrap();

    let db = crate::open(data.path()).await.unwrap();
    let (r1, r2) = tokio::join!(
        db.ingest_path(&col, d1.path()),
        db.ingest_path(&col, d2.path())
    );
    assert_eq!(r1.unwrap().added, 1);
    assert_eq!(r2.unwrap().added, 1);
    db.close().await.unwrap();
}
