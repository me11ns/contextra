//! Einfügen, Traversierung, zeitliche Abfrage und Löschen (`B-1237`).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::hint::black_box;

use contextra_graph::{Edge, GraphConfig, TemporalGraph};
use contextra_types::DocKey;
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};

const EDGES: u64 = 10_000;

fn edges() -> Vec<Edge> {
    (0..EDGES)
        .map(|i| Edge {
            label: "kennt".into(),
            members: vec![format!("e{}", i / 4), format!("e{}", i + 1)],
            directed: false,
            weight_permille: 1000,
            valid_from_ms: Some(i % 100),
            valid_to_ms: Some(i % 100 + 50),
            doc_key: DocKey::try_new(format!("d{}", i % 100).into_bytes()).unwrap(),
            chunk_index: 0,
        })
        .collect()
}

fn filled(edges: &[Edge]) -> TemporalGraph {
    let config = GraphConfig {
        max_nodes: 20_000,
        max_depth: 4,
        max_results: 1_000,
        ..GraphConfig::default()
    };
    let mut graph = TemporalGraph::new(config).unwrap();
    for edge in edges {
        let _ = graph.insert(edge.clone()).unwrap();
    }
    graph
}

fn bench(c: &mut Criterion) {
    let edges = edges();
    let graph = filled(&edges);
    let starts = BTreeSet::from(["e0".to_string()]);
    c.bench_function("graph/einfuegen_10k", |b| {
        b.iter(|| filled(black_box(&edges)));
    });
    c.bench_function("graph/traversierung", |b| {
        b.iter(|| graph.traverse(black_box(&starts), None).unwrap());
    });
    c.bench_function("graph/zeitliche_abfrage", |b| {
        b.iter(|| graph.traverse(black_box(&starts), Some(60)).unwrap());
    });
    c.bench_function("graph/pagerank", |b| {
        b.iter(|| graph.pagerank(black_box(&starts), Some(60)).unwrap());
    });
    c.bench_function("graph/loeschen_ein_dokument", |b| {
        b.iter_batched(
            || graph.clone(),
            |mut g| {
                g.remove_sources(|k| k.as_bytes() == b"d7");
                g
            },
            BatchSize::LargeInput,
        );
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
