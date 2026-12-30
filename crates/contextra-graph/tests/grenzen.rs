//! Grenzen, Zeitfilter und Entfernen (`D-248` Regeln 3 und 4, `B-1237`).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use contextra_graph::{
    Edge, GraphConfig, Inserted, TemporalGraph, MAX_DEPTH_LIMIT, MAX_EDGES_LIMIT,
    MAX_ITERATIONS_LIMIT, MAX_MEMBERS, MAX_NODES_LIMIT, MAX_RESULTS_LIMIT,
};
use contextra_types::{ContextraError, DocKey};

fn edge(a: &str, b: &str, doc: &str) -> Edge {
    Edge {
        label: "kennt".into(),
        members: vec![a.into(), b.into()],
        directed: false,
        weight_permille: 1000,
        valid_from_ms: None,
        valid_to_ms: None,
        doc_key: DocKey::try_new(doc.as_bytes().to_vec()).unwrap(),
        chunk_index: 0,
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_string()).collect()
}

fn graph(config: GraphConfig, edges: &[Edge]) -> TemporalGraph {
    let mut g = TemporalGraph::new(config).unwrap();
    for e in edges {
        let _ = g.insert(e.clone()).unwrap();
    }
    g
}

fn reached(g: &TemporalGraph, start: &str, at: Option<u64>) -> Vec<String> {
    let t = g.traverse(&set(&[start]), at).unwrap();
    t.hits.into_iter().map(|h| h.entity).collect()
}

#[test]
fn konfiguration_wird_abgelehnt_statt_geklemmt() {
    assert!(GraphConfig::default().validate().is_ok());
    let d = GraphConfig::default();
    let bad = [
        GraphConfig { max_nodes: 0, ..d },
        GraphConfig {
            max_nodes: MAX_NODES_LIMIT + 1,
            ..d
        },
        GraphConfig {
            max_edges: MAX_EDGES_LIMIT + 1,
            ..d
        },
        GraphConfig {
            max_depth: MAX_DEPTH_LIMIT + 1,
            ..d
        },
        GraphConfig {
            max_results: MAX_RESULTS_LIMIT + 1,
            ..d
        },
        GraphConfig {
            pagerank_iterations: MAX_ITERATIONS_LIMIT + 1,
            ..d
        },
        GraphConfig {
            damping_permille: 1000,
            ..d
        },
    ];
    for c in bad {
        assert!(
            matches!(c.validate(), Err(ContextraError::InvalidInput(_))),
            "{c:?}"
        );
    }
}

#[test]
fn ungueltige_kanten_werden_abgelehnt() {
    let mut g = TemporalGraph::new(GraphConfig::default()).unwrap();
    let mut leer = edge("a", "b", "d");
    (leer.valid_from_ms, leer.valid_to_ms) = (Some(5), Some(5));
    let mut breit = edge("a", "b", "d");
    breit.members = (0..=MAX_MEMBERS).map(|i| i.to_string()).collect();
    for e in [edge("a", "a", "d"), edge("", "b", "d"), leer, breit] {
        assert!(g.insert(e).is_err());
    }
    assert_eq!((g.node_count(), g.edge_count()), (0, 0));
}

#[test]
fn knoten_und_kantengrenze_greifen() {
    let d = GraphConfig::default();
    let mut g = graph(GraphConfig { max_edges: 1, ..d }, &[edge("a", "b", "d")]);
    assert_eq!(g.insert(edge("a", "b", "d")).unwrap(), Inserted::Duplicate);
    assert_eq!(g.insert(edge("b", "c", "d")).unwrap(), Inserted::Full);
    assert_eq!(g.edge_count(), 1);
    assert!(g.traverse(&set(&["a"]), None).unwrap().truncated);

    let mut g = graph(GraphConfig { max_nodes: 2, ..d }, &[edge("a", "b", "d")]);
    assert_eq!(g.insert(edge("b", "c", "d")).unwrap(), Inserted::Full);
    assert_eq!(g.node_count(), 2);
    assert!(g.traverse(&set(&["a", "b", "c"]), None).is_err());
}

#[test]
fn tiefe_und_ergebnisgrenze_greifen() {
    let kette = [
        edge("a", "b", "d"),
        edge("b", "c", "d"),
        edge("c", "d", "d"),
    ];
    let d = GraphConfig::default();
    let tief = graph(GraphConfig { max_depth: 2, ..d }, &kette);
    assert_eq!(reached(&tief, "a", None), ["b", "c"]);
    let knapp = graph(
        GraphConfig {
            max_results: 1,
            ..d
        },
        &kette,
    );
    let t = knapp.traverse(&set(&["a"]), None).unwrap();
    assert_eq!((t.hits.len(), t.truncated), (1, true));
    let r = knapp.pagerank(&set(&["a"]), None).unwrap();
    assert_eq!((r.scores.len(), r.truncated), (1, true));
}

#[test]
fn laden_haelt_grenzen_und_folgt_der_richtung() {
    let d = GraphConfig::default();
    let mut gerichtet = edge("x", "a", "d");
    gerichtet.directed = true;
    let alle = [
        edge("a", "b", "d"),
        edge("b", "c", "d"),
        gerichtet,
        edge("x", "y", "d"),
    ];
    let fetch = |entity: &str, limit: usize| -> Vec<Edge> {
        let hit = alle
            .iter()
            .filter(|e| e.members.iter().any(|m| m == entity));
        hit.take(limit).cloned().collect()
    };
    let g = TemporalGraph::load(d, &set(&["a"]), fetch).unwrap();
    // Die eingehende Kante wird gehalten, aber nicht verfolgt.
    assert_eq!((g.edge_count(), g.node_count()), (3, 4));
    let g = TemporalGraph::load(GraphConfig { max_depth: 1, ..d }, &set(&["a"]), fetch).unwrap();
    assert_eq!(g.edge_count(), 2);
    let g = TemporalGraph::load(GraphConfig { max_edges: 1, ..d }, &set(&["a"]), fetch).unwrap();
    assert_eq!(g.edge_count(), 1);
    assert!(g.traverse(&set(&["a"]), None).unwrap().truncated);
}

#[test]
fn nur_zum_zeitpunkt_gueltige_kanten() {
    let mut alt = edge("a", "alt", "d");
    alt.valid_to_ms = Some(100);
    let mut neu = edge("a", "neu", "d");
    neu.valid_from_ms = Some(100);
    let g = graph(GraphConfig::default(), &[alt, neu]);
    assert_eq!(reached(&g, "a", Some(99)), ["alt"]);
    assert_eq!(reached(&g, "a", Some(100)), ["neu"]);
    assert_eq!(reached(&g, "a", None), ["alt", "neu"]);
    let rang = g.pagerank(&set(&["a"]), Some(99)).unwrap();
    let wert = |n: &str| rang.scores.iter().find(|s| s.0 == n).unwrap().1;
    assert!(wert("alt") > 0.0);
    assert_eq!(wert("neu"), 0.0);
    let summe: f64 = rang.scores.iter().map(|s| s.1).sum();
    assert!((summe - 1.0).abs() < 1e-9, "{summe}");
}

#[test]
fn hyperkante_und_richtung_im_rang() {
    let mut hyper = edge("a", "b", "d");
    hyper.members.push("c".into());
    let mut zu = edge("z", "a", "d");
    zu.directed = true;
    let g = graph(GraphConfig::default(), &[hyper, zu]);
    let rang = g.pagerank(&BTreeSet::new(), None).unwrap();
    let namen: Vec<&str> = rang.scores.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(namen, ["a", "b", "c", "z"]);
    let summe: f64 = rang.scores.iter().map(|s| s.1).sum();
    assert!((summe - 1.0).abs() < 1e-9, "{summe}");
    assert!(g
        .pagerank(&set(&["fehlt"]), None)
        .unwrap()
        .scores
        .is_empty());
}

#[test]
fn entfernen_nimmt_kanten_und_entitaeten_ganz_mit() {
    let mut g = graph(
        GraphConfig::default(),
        &[edge("a", "geheim", "weg"), edge("a", "b", "bleibt")],
    );
    assert_eq!(g.remove_sources(|k| k.as_bytes() == b"weg"), 1);
    assert_eq!((g.node_count(), g.edge_count()), (2, 1));
    assert!(!format!("{g:?}").contains("geheim"));
}
