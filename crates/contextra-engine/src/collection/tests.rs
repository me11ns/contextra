#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use contextra_store::record::{ManifestSource, RecordFlags};
use contextra_store::LsmConfig;

use super::*;
use crate::apply::views::VectorState;
use crate::{DocumentWrite, Engine, EngineConfig, ExpectedVersion, IngestChunk, SearchQuery};

/// Die Suche (Rechenpool) stößt einen fälligen HNSW-Aufbau an;
/// früher lief der Aufruf unter `rayon::join` ohne Handle und kehrte still zurück.
#[tokio::test(flavor = "multi_thread")]
async fn suche_stoesst_hnsw_aufbau_an() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    }))
    .await
    .unwrap();
    let name = CollectionName::try_new("default".to_string()).unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 4, b"fp-v1")
        .await
        .unwrap();
    col.insert(DocumentWrite {
        collection: name,
        doc_key: DocKey::try_new(b"d".to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s".to_string(),
            text: "hallo".to_string(),
            vector: Some(vec![1.0, 0.0, 0.0, 0.0]),
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: "mem://d".to_string(),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: Default::default(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: b"fp-v1".to_vec(),
        ingested_at_ms: 1_700_000_000_000,
    })
    .await
    .unwrap();

    let view = col.applier.view(col.tenant, col.col).unwrap();
    {
        let mut st = view.state.write();
        let mut vs = VectorState::with_thresholds(64, 16);
        for i in 0..128u32 {
            let x = i as f32;
            vs.put(ChunkSlot(i), &[1.0, x, 0.5, 0.25]).unwrap();
        }
        vs.publish();
        st.vectors = vs;
    }
    view.observe_slot(ChunkSlot(127));
    assert!(!col.vector_index_idle());

    // Jede Suche stößt neu an: Belegt ein Nachbartest den `L2`-Permit des prozessweiten
    // Pools, verfällt ein einzelner Anstoß folgenlos.
    // 1200 Versuche à 50 ms = 60 s (keine Wanduhr im Testcode, `Clock`-Regel).
    let mut versuche = 0;
    while !col.vector_index_idle() {
        versuche += 1;
        assert!(versuche <= 1200, "HNSW-Aufbau nicht angestoßen");
        let mut q = SearchQuery::new(TenantId::SYSTEM, 5);
        q.vector = Some(vec![1.0, 0.0, 0.0, 0.0]);
        col.search(q).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn bulk_failure_keeps_error_class() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    }))
    .await
    .unwrap();
    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 2, b"fp-v1")
        .await
        .unwrap();
    // Ungültige Vektordimension -> ContextraError::InvalidInput bleibt erhalten.
    let bad = DocumentWrite {
        collection: name,
        doc_key: DocKey::try_new(b"bad".to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s".to_string(),
            text: "text".to_string(),
            vector: Some(vec![1.0, 2.0, 3.0]),
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: "mem://bad".to_string(),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: b"fp-v1".to_vec(),
        ingested_at_ms: 0,
    };
    let outcome = col.bulk_upsert(vec![bad]).await;
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(
        outcome.failed[0].1.class(),
        contextra_types::ErrorClass::Input
    );
}

#[tokio::test]
async fn compaction_triggers_at_retired_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    });
    cfg.erasure.compact_retired_ratio = 0.5;
    let engine = Engine::open(cfg).await.unwrap();
    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();

    for i in 0..4 {
        col.insert(DocumentWrite {
            collection: name.clone(),
            doc_key: DocKey::try_new(format!("d{i}").into_bytes()).unwrap(),
            chunks: vec![IngestChunk {
                chunk_index: 0,
                section_id: "s".to_string(),
                text: format!("inhalt {i}"),
                vector: None,
                metadata: BTreeMap::new(),
                flags: RecordFlags::new(false, 0),
            }],
            source: ManifestSource {
                uri: format!("mem://d{i}"),
                mime: "text/plain".to_string(),
                pages: 1,
            },
            acl_labels: BTreeSet::new(),
            expected_version: ExpectedVersion::Absent,
            embedding_fingerprint: Vec::new(),
            ingested_at_ms: 0,
        })
        .await
        .unwrap();
    }
    assert!(!col.compaction_due());
    assert!(!col.compact_if_due().await.unwrap());

    for i in 0..2 {
        let k = DocKey::try_new(format!("d{i}").into_bytes()).unwrap();
        col.delete(&k, ExpectedVersion::Any).await.unwrap();
    }
    assert!(col.retired_ratio() >= 0.5);
    assert!(col.compaction_due());
    assert!(col.compact_if_due().await.unwrap());
    assert!(!col.compaction_due());
}

#[tokio::test]
async fn compact_now_verdichtet_trotz_unterschrittener_schwelle() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    });
    cfg.erasure.compact_retired_ratio = 0.9;
    let engine = Engine::open(cfg).await.unwrap();
    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();
    for i in 0..4 {
        col.insert(DocumentWrite {
            collection: name.clone(),
            doc_key: DocKey::try_new(format!("d{i}").into_bytes()).unwrap(),
            chunks: vec![IngestChunk {
                chunk_index: 0,
                section_id: "s".to_string(),
                text: format!("inhalt {i}"),
                vector: None,
                metadata: BTreeMap::new(),
                flags: RecordFlags::new(false, 0),
            }],
            source: ManifestSource {
                uri: format!("mem://d{i}"),
                mime: "text/plain".to_string(),
                pages: 1,
            },
            acl_labels: BTreeSet::new(),
            expected_version: ExpectedVersion::Absent,
            embedding_fingerprint: Vec::new(),
            ingested_at_ms: 0,
        })
        .await
        .unwrap();
    }
    assert!(!col.compaction_due());
    assert!(!col.compact_if_due().await.unwrap());
    assert!(col.compact_now().await.unwrap());
}
