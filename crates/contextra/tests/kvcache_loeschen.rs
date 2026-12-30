//! Löschtest des Präfix-Caches (`D-248` Regel 4, `B-1235`): Nach Löschen, Zurückziehen oder
//! Überschreiben hält der Cache nichts mehr aus der Quelle, ohne dass ihn jemand fragt.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use contextra::kvcache::{attach, CacheConfig, Inserted, KvCache};
use contextra::{
    drop_collection, erase_tenant, AwaitLevel, CollectionHandle, CollectionName, Contextra,
    ContextraError, DocKey, DocumentWrite, EraseTarget, ExpectedVersion, IngestChunk,
    ManifestSource, RecordFlags, SourceEraseOptions,
};

const M: [u8; 32] = [9; 32];

fn name(s: &str) -> CollectionName {
    CollectionName::try_new(s.to_string()).unwrap()
}

fn key(s: &str) -> DocKey {
    DocKey::try_new(s.as_bytes().to_vec()).unwrap()
}

fn write(col: &CollectionName, k: &str, text: &str) -> DocumentWrite {
    DocumentWrite {
        collection: col.clone(),
        doc_key: key(k),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s0".to_string(),
            text: text.to_string(),
            vector: None,
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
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

async fn collection(db: &Contextra, n: &str, keys: &[&str]) -> CollectionHandle {
    let col = db.create_collection(name(n), 0, b"").await.unwrap();
    for k in keys {
        col.upsert(write(&name(n), k, &format!("inhalt {k}")))
            .await
            .unwrap();
    }
    col
}

/// Ein Eintrag je Dokument, unterschieden durch das erste Token.
async fn fill(kv: &KvCache<'_>, col: &str, k: &str, first: u32) -> [u32; 4] {
    let tokens = [first, 2, 3, 4];
    let got = kv
        .insert(
            kv.ticket(),
            M,
            &tokens,
            format!("zustand {k}").as_bytes(),
            &[(name(col), key(k))],
        )
        .await
        .unwrap();
    assert_eq!(got, Inserted::Stored);
    tokens
}

#[tokio::test]
async fn jeder_loeschweg_entfernt_die_eintraege_sofort() {
    let dir = tempfile::tempdir().unwrap();
    let db = contextra::open(dir.path()).await.unwrap();
    let col = collection(&db, "a", &["erase", "delete", "handle", "upsert", "bleibt"]).await;
    collection(&db, "b", &["x"]).await;
    let kv = attach(&db, CacheConfig::default()).unwrap();
    assert!(matches!(
        attach(&db, CacheConfig::default()),
        Err(ContextraError::Conflict(_))
    ));

    let mut tokens = BTreeMap::new();
    for (first, k) in (0..).zip(["erase", "delete", "handle", "upsert", "bleibt"]) {
        tokens.insert(k, fill(&kv, "a", k, first).await);
    }
    tokens.insert("x", fill(&kv, "b", "x", 100).await);
    assert_eq!(kv.stats().entries, 6);
    // Die Zählung steht vor jedem `lookup`: Der Eintrag ist weg, nicht nur gefiltert.
    let mut left = 6;

    db.delete_source(&name("a"), "mem://erase", SourceEraseOptions::default())
        .await
        .unwrap();
    left -= 1;
    assert_eq!(kv.stats().entries, left, "erase(Purged)");

    let soft = SourceEraseOptions {
        soft: true,
        ..SourceEraseOptions::default()
    };
    db.delete_source(&name("a"), "mem://delete", soft)
        .await
        .unwrap();
    left -= 1;
    assert_eq!(kv.stats().entries, left, "delete (Retired)");

    col.erase(
        EraseTarget::Document {
            doc_key: key("handle"),
        },
        AwaitLevel::Purged,
    )
    .await
    .unwrap();
    left -= 1;
    assert_eq!(kv.stats().entries, left, "erase am Griff");

    let before = kv.ticket();
    col.upsert(write(&name("a"), "upsert", "neue fassung"))
        .await
        .unwrap();
    left -= 1;
    assert_eq!(kv.stats().entries, left, "überschrieben");
    let late = kv
        .insert(
            before,
            M,
            &[7, 7, 7, 7],
            b"alt",
            &[(name("a"), key("upsert"))],
        )
        .await
        .unwrap();
    assert_eq!(late, Inserted::Stale);

    let gone = kv
        .insert(
            kv.ticket(),
            M,
            &[8, 8, 8, 8],
            b"z",
            &[(name("a"), key("erase"))],
        )
        .await;
    assert!(matches!(gone, Err(ContextraError::NotFound(_))), "{gone:?}");

    let stored = |k: &str| tokens.get(k).unwrap().as_slice();
    assert!(kv.lookup(M, stored("bleibt")).await.unwrap().is_some());
    for k in ["erase", "delete", "handle", "upsert"] {
        assert!(kv.lookup(M, stored(k)).await.unwrap().is_none(), "{k}");
    }

    drop_collection(&db, &name("b"), SourceEraseOptions::default())
        .await
        .unwrap();
    left -= 1;
    assert_eq!(kv.stats().entries, left, "drop_collection");

    let got = kv
        .insert(kv.ticket(), M, &[5, 5, 5, 5], b"systemprompt", &[])
        .await
        .unwrap();
    assert_eq!(got, Inserted::Stored);
    erase_tenant(&db, SourceEraseOptions::default())
        .await
        .unwrap();
    assert_eq!(
        (kv.stats().entries, kv.stats().bytes),
        (0, 0),
        "erase_tenant"
    );
}
