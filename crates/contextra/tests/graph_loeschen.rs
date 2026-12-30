//! Lösch- und Rechtetest des Graph-Moduls (`D-248` Regel 4, `B-1237`): Kanten sind Teil der
//! Chunks, also dürfen nach Löschen, Zurückziehen oder Überschreiben weder eine Abfrage noch
//! die Dateien sie zeigen, auch nach Neustart.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use contextra::graph::{view, GraphConfig};
use contextra::{
    drop_collection, erase_tenant, scan_bytes, AwaitLevel, ChunkRelations, CollectionName,
    Contextra, DocKey, DocumentWrite, EraseTarget, ExpectedVersion, IngestChunk, ManifestSource,
    RecordFlags, Relation, SourceEraseOptions, TimeScope,
};

fn name(s: &str) -> CollectionName {
    CollectionName::try_new(s.to_string()).unwrap()
}

fn key(s: &str) -> DocKey {
    DocKey::try_new(s.as_bytes().to_vec()).unwrap()
}

/// Ein Dokument mit genau einer Kante `from -> to`, gültig in `[ab, bis)`.
fn write(col: &str, k: &str, from: &str, to: &str, valid: (u64, u64)) -> DocumentWrite {
    let mut chunk = IngestChunk {
        chunk_index: 0,
        section_id: "s0".to_string(),
        text: format!("beleg {k}"),
        vector: None,
        metadata: BTreeMap::new(),
        flags: RecordFlags::new(false, 0),
    };
    let mut relation = Relation::new("kennt", [from, to]);
    relation.valid_from_ms = Some(valid.0);
    relation.valid_to_ms = Some(valid.1);
    ChunkRelations::default()
        .with_relation(relation)
        .attach(&mut chunk)
        .unwrap();
    DocumentWrite {
        collection: name(col),
        doc_key: key(k),
        chunks: vec![chunk],
        source: ManifestSource {
            uri: format!("mem://{k}"),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    }
}

async fn put(db: &Contextra, doc: DocumentWrite) {
    let col = db
        .create_collection(doc.collection.clone(), 0, b"")
        .await
        .unwrap();
    col.upsert(doc).await.unwrap();
}

/// Von `wurzel` aus erreichbare Entitäten zum Zeitpunkt `at`.
async fn reached(db: &Contextra, col: &str, at: u64) -> Vec<String> {
    let graph = view(db, GraphConfig::default()).unwrap();
    let time = TimeScope {
        valid_at_ms: Some(at),
        known_at_ms: None,
    };
    let starts = BTreeSet::from(["wurzel".to_string()]);
    let got = graph.traverse(&name(col), &starts, &time).await.unwrap();
    assert!(!got.truncated);
    let mut names: Vec<String> = got.hits.into_iter().map(|h| h.entity).collect();
    names.sort();
    names
}

fn on_disk(dir: &Path, marker: &str) -> bool {
    scan_bytes(dir, marker).unwrap().hits > 0
}

const MARKER: [&str; 4] = ["qqerase7x2", "qqdelete7x2", "qqhandle7x2", "qqalt7x2"];

#[tokio::test]
async fn jeder_loeschweg_entfernt_die_kanten_auch_nach_neustart() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    let [erase, delete, handle, alt] = MARKER;
    for (k, to) in [
        ("erase", erase),
        ("delete", delete),
        ("handle", handle),
        ("upsert", alt),
        ("bleibt", "bleibt"),
    ] {
        put(&db, write("a", k, "wurzel", to, (10, 20))).await;
    }
    put(&db, write("a", "kette", "bleibt", "dahinter", (10, 20))).await;
    put(&db, write("b", "x", "wurzel", "andere", (10, 20))).await;

    assert_eq!(
        reached(&db, "a", 15).await,
        ["bleibt", "dahinter", alt, delete, erase, handle]
    );
    assert!(reached(&db, "a", 9).await.is_empty());
    assert!(reached(&db, "a", 20).await.is_empty());
    assert_eq!(reached(&db, "b", 15).await, ["andere"]);
    // Gegenprobe: Der Plattenscan sieht die Kanten, solange sie da sind.
    for m in MARKER {
        assert!(on_disk(dir.path(), m), "{m}");
    }

    db.delete_source(&name("a"), "mem://erase", SourceEraseOptions::default())
        .await
        .unwrap();
    let soft = SourceEraseOptions {
        soft: true,
        ..SourceEraseOptions::default()
    };
    db.delete_source(&name("a"), "mem://delete", soft)
        .await
        .unwrap();
    assert_eq!(
        reached(&db, "a", 15).await,
        ["bleibt", "dahinter", alt, handle]
    );
    db.collection(&name("a"))
        .await
        .unwrap()
        .erase(
            EraseTarget::Document {
                doc_key: key("handle"),
            },
            AwaitLevel::Purged,
        )
        .await
        .unwrap();
    put(&db, write("a", "upsert", "wurzel", "neu", (10, 20))).await;
    assert_eq!(reached(&db, "a", 15).await, ["bleibt", "dahinter", "neu"]);

    db.close().await.unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    assert_eq!(reached(&db, "a", 15).await, ["bleibt", "dahinter", "neu"]);
    assert!(!on_disk(dir.path(), erase), "erase(Purged)");
    assert!(!on_disk(dir.path(), handle), "erase am Griff");

    drop_collection(&db, &name("b"), SourceEraseOptions::default())
        .await
        .unwrap();
    assert!(!on_disk(dir.path(), "andere"), "drop_collection");
    erase_tenant(&db, SourceEraseOptions::default())
        .await
        .unwrap();
    for gone in ["bleibt", "wurzel"] {
        assert!(!on_disk(dir.path(), gone), "erase_tenant: {gone}");
    }
}

#[tokio::test]
async fn beschraenkte_kanten_und_fremde_mandanten_bleiben_unsichtbar() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    let mut geheim = write("a", "geheim", "wurzel", "geheim", (0, 100));
    geheim.acl_labels = BTreeSet::from(["vorstand".into()]);
    put(&db, geheim).await;
    put(&db, write("a", "offen", "wurzel", "offen", (0, 100))).await;
    assert_eq!(reached(&db, "a", 1).await, ["offen"]);
    db.close().await.unwrap();

    let fremd = contextra::ContextraBuilder::new(dir.path())
        .with_tenant(contextra::TenantId(7))
        .build()
        .await
        .unwrap();
    let graph = view(&fremd, GraphConfig::default()).unwrap();
    let starts = BTreeSet::from(["wurzel".to_string()]);
    let got = graph
        .traverse(&name("a"), &starts, &TimeScope::default())
        .await;
    assert!(
        matches!(got, Err(contextra::ContextraError::NotFound(_))),
        "{got:?}"
    );
}
