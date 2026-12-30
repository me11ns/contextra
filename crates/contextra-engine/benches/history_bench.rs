//! # Zeitreise gegen den aktuellen Stand (`B-749f`, `B-749g`, `SPEC §11`)
//!
//! `get` / `get_at` / `get_as_of` und `search` / `search_at` / `search_as_of` auf demselben
//! Bestand mit mehreren Fassungen je Dokument, im schreibenden Prozess (`frisch`) und nach
//! Schließen und erneutem Öffnen (`neustart`). Gelesen wird historisch immer die erste Fassung.
//!
//! `search_at` ist linear im Bestand; die Größen zeigen diese Steigung. Die Uhr ist gestellt,
//! damit `as_of` je Lauf dieselbe Sequenz trifft.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use contextra_engine::{
    CollectionHandle, DocumentWrite, Engine, EngineConfig, ExpectedVersion, IngestChunk, Principal,
    ScopeOpts, SearchQuery,
};
use contextra_ports::StorageEngine;
use contextra_store::record::{ManifestSource, RecordFlags};
use contextra_store::{LsmConfig, StoreEnv};
use contextra_testkit::ManualClock;
use contextra_types::{CollectionName, CommitSeq, DocKey, TenantId};
use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use tokio::runtime::Runtime;

const DIM: u32 = 32;
const VERSIONS: u32 = 4;
const SIZES: [u32; 2] = [100, 1_000];
const T0_MS: u64 = 1_800_000_000_000;
/// Zeit, zu der die erste Fassung vollständig und die zweite noch nicht geschrieben ist.
const AS_OF_MS: u64 = T0_MS + 1_000;

fn name() -> CollectionName {
    CollectionName::try_new("bench".to_string()).unwrap()
}

fn key(doc: u32) -> DocKey {
    DocKey::try_new(format!("doc-{doc:06}").into_bytes()).unwrap()
}

/// Deterministischer, nicht nuller Vektor je Dokument und Fassung.
fn vector(doc: u32, version: u32) -> Vec<f32> {
    (0..DIM)
        .map(|i| {
            let x = doc
                .wrapping_mul(31)
                .wrapping_add(version.wrapping_mul(17))
                .wrapping_add(i.wrapping_mul(7))
                % 97;
            (x as f32 + 1.0) / 97.0
        })
        .collect()
}

fn write(doc: u32, version: u32) -> DocumentWrite {
    DocumentWrite {
        collection: name(),
        doc_key: key(doc),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s".into(),
            text: format!("fassung{version} werkzeug{} regal tisch {doc}", doc % 20),
            vector: Some(vector(doc, version)),
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: format!("mem://{doc}"),
            mime: "text/plain".into(),
            pages: 1,
        },
        acl_labels: Default::default(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: b"bench".to_vec(),
        ingested_at_ms: T0_MS,
    }
}

fn config(dir: &Path, clock: &Arc<ManualClock>) -> EngineConfig {
    EngineConfig::new(LsmConfig {
        path: dir.to_path_buf(),
        env: StoreEnv {
            clock: clock.clone(),
            ..StoreEnv::system()
        },
        ..LsmConfig::default()
    })
}

/// Legt `docs` Dokumente in [`VERSIONS`] Fassungen an; liefert die Sequenz nach der ersten.
async fn fill(dir: &Path, clock: &Arc<ManualClock>, docs: u32) -> (Engine, CommitSeq) {
    let engine = Engine::open(config(dir, clock)).await.unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name(), DIM, b"bench")
        .await
        .unwrap();
    let mut first = None;
    for version in 0..VERSIONS {
        clock.advance(Duration::from_secs(1));
        for doc in 0..docs {
            col.upsert(write(doc, version)).await.unwrap();
        }
        if version == 0 {
            let seq = col.snapshot_seq().unwrap();
            // Hält die erste Fassung gegen Verdichtung.
            engine.storage().pin_checkpoint(seq.as_u64()).await.unwrap();
            first = Some(seq);
        }
    }
    (engine, first.unwrap())
}

fn query() -> SearchQuery {
    let mut q = SearchQuery::new(TenantId::SYSTEM, 10);
    q.text = Some("werkzeug3 regal".into());
    q.vector = Some(vector(3, 0));
    q
}

/// Prüft vor dem Messen, dass die historischen Wege wirklich die erste Fassung lesen.
async fn probe(col: &CollectionHandle, first: CommitSeq) {
    let principal = Principal::for_tenant(TenantId::SYSTEM);
    let opts = ScopeOpts::default();
    assert_eq!(col.seq_as_of(AS_OF_MS).unwrap(), first);
    let old = col.get_at(&key(3), &principal, opts, first).await.unwrap();
    assert!(old.chunks[0].text.starts_with("fassung0"));
    let found = col.search_as_of(query(), AS_OF_MS).await.unwrap();
    assert_eq!(found.hits.len(), 10);
    assert!(found.hits.iter().all(|h| h.text.starts_with("fassung0")));
}

fn measure(
    c: &mut Criterion,
    rt: &Runtime,
    col: &CollectionHandle,
    first: CommitSeq,
    state: &str,
    docs: u32,
) {
    rt.block_on(probe(col, first));
    let principal = Principal::for_tenant(TenantId::SYSTEM);
    let doc = key(3);
    let id = |what: &str| BenchmarkId::new(format!("{what}/{state}"), docs);

    let mut group = c.benchmark_group("history_get");
    group.bench_function(id("aktuell"), |b| {
        b.to_async(rt).iter(|| async {
            black_box(
                col.get(&doc, &principal, ScopeOpts::default())
                    .await
                    .unwrap(),
            )
        });
    });
    group.bench_function(id("get_at"), |b| {
        b.to_async(rt).iter(|| async {
            let opts = ScopeOpts::default();
            black_box(col.get_at(&doc, &principal, opts, first).await.unwrap())
        });
    });
    group.bench_function(id("get_as_of"), |b| {
        b.to_async(rt).iter(|| async {
            let opts = ScopeOpts::default();
            black_box(
                col.get_as_of(&doc, &principal, opts, AS_OF_MS)
                    .await
                    .unwrap(),
            )
        });
    });
    group.finish();

    let mut group = c.benchmark_group("history_search");
    group.sample_size(10);
    group.bench_function(id("aktuell"), |b| {
        b.to_async(rt)
            .iter(|| async { black_box(col.search(query()).await.unwrap()) });
    });
    group.bench_function(id("search_at"), |b| {
        b.to_async(rt)
            .iter(|| async { black_box(col.search_at(query(), first).await.unwrap()) });
    });
    group.bench_function(id("search_as_of"), |b| {
        b.to_async(rt)
            .iter(|| async { black_box(col.search_as_of(query(), AS_OF_MS).await.unwrap()) });
    });
    group.finish();
}

fn bench_history(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    for docs in SIZES {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0_MS * 1_000_000));
        let (engine, first) = rt.block_on(fill(dir.path(), &clock, docs));
        let col = rt
            .block_on(engine.collection(TenantId::SYSTEM, &name()))
            .unwrap();
        // Erst die Indizes fertig bauen, sonst misst die aktuelle Suche den Aufbau mit.
        rt.block_on(engine.quiesce(Duration::from_secs(60)))
            .unwrap();
        measure(c, &rt, &col, first, "frisch", docs);
        drop(col);
        rt.block_on(engine.close()).unwrap();

        let engine = rt
            .block_on(Engine::open(config(dir.path(), &clock)))
            .unwrap();
        let col = rt
            .block_on(engine.collection(TenantId::SYSTEM, &name()))
            .unwrap();
        rt.block_on(engine.quiesce(Duration::from_secs(60)))
            .unwrap();
        measure(c, &rt, &col, first, "neustart", docs);
        drop(col);
        rt.block_on(engine.close()).unwrap();
    }
}

criterion_group!(benches, bench_history);
criterion_main!(benches);
