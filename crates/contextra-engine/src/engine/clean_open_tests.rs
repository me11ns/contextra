use super::*;
use crate::collection::SearchQuery;
use crate::commit::{DocumentWrite, ExpectedVersion, IngestChunk};
use contextra_store::record::{ManifestSource, MetadataScalar, RecordFlags};
use contextra_types::{DocKey, FilterExpr};
use std::collections::{BTreeMap, BTreeSet};

fn doc_key(doc: &str) -> DocKey {
    DocKey::try_new(doc.as_bytes().to_vec()).unwrap()
}

/// Dokument mit genau einem Chunk ohne Vektor (Collection-Dimension 0).
fn text_doc(col: &str, doc: &str, text: &str, tag: Option<&str>) -> DocumentWrite {
    let metadata = tag.map_or_else(BTreeMap::new, |t| {
        BTreeMap::from([("tag".to_string(), MetadataScalar::Str(t.to_string()))])
    });
    DocumentWrite {
        collection: CollectionName::try_new(col).unwrap(),
        doc_key: doc_key(doc),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "sec-0".to_string(),
            text: text.to_string(),
            vector: None,
            metadata,
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: format!("mem://{doc}"),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    }
}

fn tag_eq(value: &str) -> FilterExpr {
    FilterExpr::Eq {
        field: "tag".to_string(),
        value: serde_json::json!(value),
    }
}

/// Während des Text-Nachzugs geschriebene Dokumente dürfen nicht verloren gehen und
/// gelöschte nicht wiederkehren.
#[tokio::test]
async fn text_nachzug_behaelt_zwischenzeitliche_schreibvorgaenge() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    let tenant = TenantId(1);
    let col = engine
        .create_collection(tenant, CollectionName::try_new("race").unwrap(), 0, b"")
        .await
        .unwrap();
    col.upsert(text_doc("race", "alt", "apfel eins", None))
        .await
        .unwrap();
    col.upsert(text_doc("race", "weg", "apfel zwei", None))
        .await
        .unwrap();
    let view = engine.applier.view(tenant, col.col_id()).unwrap();
    // Zustand direkt nach einem Öffnen mit Neuaufbau: noch keine Textsicht.
    view.state.write().text = TextView::default();
    let (_, pending) = reload_one_collection_single_scan(
        &engine.storage,
        &engine.applier,
        tenant,
        col.col_id(),
        true,
    )
    .await
    .unwrap();

    col.upsert(text_doc("race", "neu", "apfel drei", None))
        .await
        .unwrap();
    col.delete(&doc_key("weg"), ExpectedVersion::Any)
        .await
        .unwrap();
    let (view, live_text) = pending.unwrap();
    merge_text_rebuild(&view, live_text).unwrap();

    let mut query = SearchQuery::new(tenant, 10);
    query.text = Some("apfel".to_string());
    let found: BTreeSet<DocKey> = col
        .search(query)
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.doc_key)
        .collect();
    assert_eq!(found, BTreeSet::from([doc_key("alt"), doc_key("neu")]));
    engine.close().await.unwrap();
}

#[tokio::test]
async fn text_nachzug_ist_in_health_sichtbar_und_quiesce_meldet_ihn() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    let tenant = TenantId(1);
    let col = engine
        .create_collection(tenant, CollectionName::try_new("q").unwrap(), 0, b"")
        .await
        .unwrap();
    let view = engine.applier.view(tenant, col.col_id()).unwrap();
    let guard = view.state.read();
    let task = engine.text_rebuild.spawn(
        crate::compute_pool::default_pool(),
        Arc::clone(&view),
        vec![(ChunkSlot(99), "birne".into())],
    );
    let health = engine.health();
    assert!(
        health.text_index_rebuilding && health.degraded,
        "{health:?}"
    );
    drop(guard);
    task.await.unwrap();

    // Ein noch offener Nachzug steht im Bericht, die Frist ist kein Fehler.
    engine.text_rebuild.pending.send_modify(|n| *n += 1);
    let report = engine.quiesce(Duration::from_millis(20)).await.unwrap();
    assert_eq!(report.text_rebuilds_pending, 1);
    assert!(!report.is_quiescent());
    engine.text_rebuild.pending.send_modify(|n| *n -= 1);

    let report = engine.quiesce(Duration::from_secs(10)).await.unwrap();
    assert!(report.is_quiescent(), "{report:?}");
    assert!(!engine.health().degraded);
    engine.close().await.unwrap();
}

/// `B-720`: Ein belegtes `L2`-Permit verzögert den Nachzug, verwirft ihn aber nicht.
#[tokio::test]
async fn text_nachzug_wartet_auf_das_l2_permit() {
    use crate::compute_pool::ComputePoolConfig;

    // Eigener Pool, damit der Test keine anderen aushungert.
    let pool: &'static ComputePool = Box::leak(Box::new(
        ComputePool::new(ComputePoolConfig::micro()).unwrap(),
    ));
    let (release, gate) = std::sync::mpsc::channel::<()>();
    assert!(pool.try_spawn_background(move || gate.recv().unwrap()));

    let rebuild = Arc::new(TextRebuild::default());
    let view = Arc::new(CollectionView::new(
        TenantId(1),
        contextra_types::CatalogColId(1),
        contextra_types::GenerationId(0),
    ));
    let task = rebuild.spawn(
        Some(pool),
        Arc::clone(&view),
        vec![(ChunkSlot(1), "birne".into())],
    );
    assert_eq!(rebuild.pending(), 1);
    release.send(()).unwrap();
    task.await.unwrap();

    assert_eq!((rebuild.pending(), rebuild.failures()), (0, 0));
    assert_eq!(view.state.read().text.freeze(|_| true).1.len(), 1);
}

#[tokio::test]
async fn security_index_rebuilding_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    let tenant = TenantId(1);
    let col = engine
        .create_collection(tenant, CollectionName::try_new("f01").unwrap(), 0, b"")
        .await
        .unwrap();

    col.upsert(text_doc("f01", "doc-1", "sicherer inhalt", None))
        .await
        .unwrap();

    let view = engine.applier.view(tenant, col.col_id()).unwrap();
    view.set_security_index_ready(false);

    let mut q = SearchQuery::new(tenant, 5);
    q.text = Some("sicherer".to_string());
    let resp = col.search(q).await.unwrap();
    assert!(resp.hits.is_empty(), "fail-closed muss hits=[] liefern");
    assert!(resp.degraded);
    assert!(resp.security_index_rebuilding);

    view.set_security_index_ready(true);
    let mut q2 = SearchQuery::new(tenant, 5);
    q2.text = Some("sicherer".to_string());
    let resp2 = col.search(q2).await.unwrap();
    assert!(!resp2.security_index_rebuilding);
    assert_eq!(resp2.hits.len(), 1);

    engine.close().await.unwrap();
}

/// `B-739`: Das Öffnen liest weder Vektoren noch endet es vor dem letzten Datensatz.
#[tokio::test]
async fn oeffnen_liest_keinen_vektorschluessel() {
    let dir = tempfile::tempdir().unwrap();
    let tenant = TenantId(1);
    let name = CollectionName::try_new("v").unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    let col = engine
        .create_collection(tenant, name.clone(), 2, b"fp")
        .await
        .unwrap();
    for doc in ["a", "b", "c"] {
        let mut write = text_doc("v", doc, "birne", None);
        write.embedding_fingerprint = b"fp".to_vec();
        write.chunks[0].vector = Some(vec![1.0, 0.0]);
        col.insert(write).await.unwrap();
    }
    drop(col);
    engine.close().await.unwrap();

    VECTOR_KEYS_LOADED.with(|n| n.set(0));
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    assert_eq!(VECTOR_KEYS_LOADED.with(std::cell::Cell::get), 0);
    engine.text_rebuild.wait().await;
    let col = engine.collection(tenant, &name).await.unwrap();
    let mut q = SearchQuery::new(tenant, 5);
    q.text = Some("birne".to_string());
    assert_eq!(col.search(q).await.unwrap().hits.len(), 3);
    drop(col);
    engine.close().await.unwrap();
}

#[tokio::test]
async fn single_scan_rebuilds_mandatory_sync_and_excludes_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()))
        .await
        .unwrap();
    let tenant = TenantId(1);
    let col = engine
        .create_collection(tenant, CollectionName::try_new("f01b").unwrap(), 0, b"")
        .await
        .unwrap();

    col.upsert(text_doc(
        "f01b",
        "live-doc",
        "sichtbarer eintrag",
        Some("aktiv"),
    ))
    .await
    .unwrap();
    col.upsert(text_doc(
        "f01b",
        "del-doc",
        "geloeschter eintrag",
        Some("geloescht"),
    ))
    .await
    .unwrap();

    // Logisch löschen (`Retired`).
    col.delete(&doc_key("del-doc"), ExpectedVersion::Any)
        .await
        .unwrap();

    let (scans, pending_text) = reload_one_collection_single_scan(
        &engine.storage,
        &engine.applier,
        tenant,
        col.col_id(),
        true,
    )
    .await
    .unwrap();

    assert_eq!(scans, 1, "genau ein BorrowingScan erwartet");
    assert!(
        pending_text.is_some(),
        "RankingAsync-Text bleibt für den asynchronen Nachzug"
    );

    let view = engine.applier.view(tenant, col.col_id()).unwrap();
    assert!(view.is_security_index_ready());

    let allowed = {
        let st = view.state.read();
        let all = view.vis.visible_bitmap(
            engine.applier.applied_seq(),
            view.next_slot.load(Ordering::Acquire),
        );
        let live_match = st.metadata.eval(&tag_eq("aktiv"), &all, &|| false).unwrap();
        let del_match = st
            .metadata
            .eval(&tag_eq("geloescht"), &all, &|| false)
            .unwrap();
        (live_match.len(), del_match.len(), st.manifests.len())
    };
    assert_eq!(
        allowed.0, 1,
        "lebender Datensatz im MandatorySync-MetadataIndex"
    );
    assert_eq!(
        allowed.1, 0,
        "gelöschter Datensatz darf nicht im MandatorySync-MetadataIndex auftauchen"
    );
    assert_eq!(allowed.2, 1, "nur das lebende Manifest geladen");

    engine.close().await.unwrap();
}
