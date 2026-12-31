//! `D-249`, `L-4`: Auch mit eingeschalteter Historie entfernt `erase(…, Purged)` die
//! überschriebenen Fassungen eines Dokuments von der Platte.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use contextra_engine::{DocumentWrite, Engine, EngineConfig, ExpectedVersion, IngestChunk};
use contextra_ports::StorageEngine;
use contextra_store::record::{ManifestSource, RecordFlags};
use contextra_store::{HistoryPolicy, LsmConfig};
use contextra_types::{AwaitLevel, CollectionName, DocKey, TenantId};

fn key(k: &str) -> DocKey {
    DocKey::try_new(k.as_bytes().to_vec()).unwrap()
}

fn write(name: &CollectionName, k: &str, text: &str) -> DocumentWrite {
    DocumentWrite {
        collection: name.clone(),
        doc_key: key(k),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s".to_string(),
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

fn on_disk(dir: &Path, needle: &str) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if contextra_testkit::canary::read_file(&path)
                .unwrap()
                .windows(needle.len())
                .any(|w| w == needle.as_bytes())
            {
                return true;
            }
        }
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn erase_entfernt_auch_die_aufbewahrten_fassungen() {
    for flushed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig::new(LsmConfig {
            path: dir.path().to_path_buf(),
            ..LsmConfig::default()
        }))
        .await
        .unwrap();
        let name = CollectionName::try_new("default").unwrap();
        let col = engine
            .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
            .await
            .unwrap();
        engine
            .storage()
            .set_history(
                TenantId::SYSTEM,
                col.col_id(),
                Some(HistoryPolicy::default()),
            )
            .await
            .unwrap();

        col.insert(write(&name, "ziel", "kanariealt7x2"))
            .await
            .unwrap();
        let before = engine.storage().last_seq_no().await.unwrap();
        engine.storage().pin_checkpoint(before).await.unwrap();
        if flushed {
            engine.storage().flush().await.unwrap();
        }
        col.upsert(write(&name, "ziel", "kanarieneu7x2"))
            .await
            .unwrap();
        if flushed {
            engine.storage().flush().await.unwrap();
        }
        // Gegenprobe: Ohne Löschung liegt die alte Fassung noch da.
        assert!(on_disk(dir.path(), "kanariealt7x2"), "flushed={flushed}");

        let outcome = col
            .erase_batch(vec![key("ziel")], AwaitLevel::Purged)
            .await
            .unwrap();
        assert!(
            outcome.first().unwrap().outcome.is_ok(),
            "flushed={flushed}"
        );
        for needle in ["kanariealt7x2", "kanarieneu7x2"] {
            assert!(!on_disk(dir.path(), needle), "flushed={flushed}: {needle}");
        }

        engine.close().await.unwrap();
        for needle in ["kanariealt7x2", "kanarieneu7x2"] {
            assert!(!on_disk(dir.path(), needle), "geschlossen: {needle}");
        }
    }
}
