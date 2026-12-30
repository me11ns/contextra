//! Lesen und Suchen je Sequenz (`B-749f`, `SPEC §11.2`): dieselbe Sequenz für alle Signale,
//! Rechte nach heutigem Stand, Gelöschtes verborgen, auch nach Neustart.
//!
//! Die Tests verdichten nicht; die historische Sequenz wird zusätzlich gepinnt.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::collections::BTreeSet;

use contextra_engine::{
    CollectionHandle, DocumentWrite, Engine, EraseTarget, ExpectedVersion, Principal, ScopeOpts,
    SearchQuery,
};
use contextra_ports::StorageEngine;
use contextra_store::record::MetadataScalar;
use contextra_types::{AwaitLevel, CommitSeq, ContextraError, FilterExpr, TenantId};
use support::*;

/// Ein Chunk mit Text `text` und Vektor `vector`.
fn version(doc: &str, text: &str, vector: [f32; 2]) -> DocumentWrite {
    let mut w = write(doc, text, 1, ExpectedVersion::Any);
    w.chunks[0].vector = Some(vector.to_vec());
    w.chunks[0]
        .metadata
        .insert("ort".into(), MetadataScalar::Str(text.to_string()));
    w
}

fn labelled(mut w: DocumentWrite, label: &str) -> DocumentWrite {
    w.acl_labels = [label.into()].into_iter().collect();
    w
}

fn with_label(label: &str) -> Principal {
    Principal {
        labels: BTreeSet::from([label.into()]),
        ..principal()
    }
}

async fn put(col: &CollectionHandle, w: DocumentWrite) -> CommitSeq {
    col.upsert(w).await.unwrap();
    col.snapshot_seq().unwrap()
}

async fn text_at(col: &CollectionHandle, doc: &str, p: &Principal, seq: CommitSeq) -> Vec<String> {
    let d = col.get_at(&key(doc), p, ScopeOpts::default(), seq).await;
    match d {
        Ok(d) => d.chunks.into_iter().map(|c| c.text).collect(),
        Err(ContextraError::NotFound(_)) => Vec::new(),
        Err(e) => panic!("get_at({doc}): {e}"),
    }
}

fn query(p: &Principal, text: Option<&str>, vector: Option<[f32; 2]>) -> SearchQuery {
    let mut q = SearchQuery::new(TenantId::SYSTEM, 5);
    q.principal = p.clone();
    q.text = text.map(str::to_string);
    q.vector = vector.map(|v| v.to_vec());
    q
}

/// `(Dokument, Text)` der Treffer am Stand `seq`.
async fn found(col: &CollectionHandle, q: SearchQuery, seq: CommitSeq) -> Vec<(String, String)> {
    let r = col.search_at(q, seq).await.unwrap();
    assert_eq!(r.seq, seq);
    r.hits
        .into_iter()
        .map(|h| {
            (
                String::from_utf8(h.doc_key.as_bytes().to_vec()).unwrap(),
                h.text,
            )
        })
        .collect()
}

fn hit(doc: &str, text: &str) -> (String, String) {
    (doc.to_string(), format!("{text} 0"))
}

async fn close(engine: Engine, col: CollectionHandle) {
    drop(col);
    engine.close().await.unwrap();
}

async fn fall_a(passphrase: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = || {
        let c = disk_cfg(dir.path());
        match passphrase {
            Some(p) => c.with_passphrase(p.to_string()),
            None => c,
        }
    };
    let (engine, col) = open_with(cfg()).await;
    let p = principal();
    put(&col, version("glas", "regal", [0.0, 1.0])).await;
    let s1 = put(&col, version("tasse", "tisch", [1.0, 0.0])).await;
    engine.storage().pin_checkpoint(s1.as_u64()).await.unwrap();
    put(&col, version("tasse", "spuele", [0.0, 1.0])).await;
    put(&col, version("teller", "tisch", [1.0, 0.0])).await;

    let check = |col: CollectionHandle, p: Principal| async move {
        assert_eq!(text_at(&col, "tasse", &p, s1).await, ["tisch 0"]);
        assert_eq!(texts(&col, "tasse").await.unwrap(), ["spuele 0"]);
        // Text: nur der damalige Wortlaut, kein später angelegtes Dokument.
        let q = query(&p, Some("tisch"), None);
        assert_eq!(found(&col, q, s1).await, [hit("tasse", "tisch")]);
        let q = query(&p, Some("spuele"), None);
        assert_eq!(found(&col, q, s1).await, []);
        // Vektor: die alte Fassung liegt vorn, hybrid ebenso.
        let q = query(&p, None, Some([1.0, 0.0]));
        assert_eq!(
            found(&col, q, s1).await,
            [hit("tasse", "tisch"), hit("glas", "regal")]
        );
        let q = query(&p, Some("tisch"), Some([1.0, 0.0]));
        assert_eq!(found(&col, q, s1).await[0], hit("tasse", "tisch"));
        // Metadatenfilter am selben Stand.
        let mut q = query(&p, None, Some([0.0, 1.0]));
        q.filter = Some(FilterExpr::Eq {
            field: "ort".into(),
            value: "tisch".into(),
        });
        assert_eq!(found(&col, q, s1).await, [hit("tasse", "tisch")]);
    };
    check(col.clone(), p.clone()).await;
    close(engine, col).await;
    let (engine, col) = reopen(cfg()).await;
    check(col.clone(), p).await;
    close(engine, col).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alte_fassung_lesen_und_suchen_vor_und_nach_neustart() {
    fall_a(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alte_fassung_im_verschluesselten_store() {
    fall_a(Some("zeitreise")).await;
}

/// Rechte gelten nach heutigem Stand (`INV-ACL-1`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rechteentzug_verbirgt_auch_alte_fassungen() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = open_with(disk_cfg(dir.path())).await;
    let (a, b) = (with_label("a"), with_label("b"));
    let s1 = put(&col, labelled(version("doc", "alt", [1.0, 0.0]), "a")).await;
    put(&col, labelled(version("doc", "neu", [1.0, 0.0]), "b")).await;
    for p in [&a, &principal()] {
        assert!(text_at(&col, "doc", p, s1).await.is_empty());
        let q = query(p, Some("alt"), Some([1.0, 0.0]));
        assert_eq!(found(&col, q, s1).await, []);
    }
    assert_eq!(text_at(&col, "doc", &b, s1).await, ["alt 0"]);
    close(engine, col).await;
}

/// `delete` und `erase` verbergen auch in der Historie; ein neues Dokument unter demselben
/// Schlüssel holt die gelöschte Fassung nicht zurück.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geloeschtes_bleibt_in_der_historie_verborgen() {
    for level in [None, Some(AwaitLevel::Gated), Some(AwaitLevel::Purged)] {
        let dir = tempfile::tempdir().unwrap();
        let (engine, col) = open_with(disk_cfg(dir.path())).await;
        let p = principal();
        let s1 = put(&col, version("doc", "geheim", [1.0, 0.0])).await;
        engine.storage().pin_checkpoint(s1.as_u64()).await.unwrap();
        match level {
            None => {
                col.delete(&key("doc"), ExpectedVersion::Any).await.unwrap();
            }
            Some(level) => {
                let target = EraseTarget::Document {
                    doc_key: key("doc"),
                };
                col.erase(target, level).await.unwrap();
            }
        }
        // Nach `Purged` darf der Store den Stand auch als verworfen melden (`B-599a`).
        let purged = level == Some(AwaitLevel::Purged);
        let gone = |col: CollectionHandle, p: Principal| async move {
            let got = col.get_at(&key("doc"), &p, ScopeOpts::default(), s1).await;
            match got {
                Err(ContextraError::NotFound(_)) => {}
                Err(ContextraError::SnapshotExpired { .. }) if purged => {}
                other => panic!("{level:?}: {other:?}"),
            }
            let q = query(&p, Some("geheim"), Some([1.0, 0.0]));
            match col.search_at(q, s1).await {
                Ok(r) => assert!(
                    r.hits.iter().all(|h| h.doc_key != key("doc")),
                    "{level:?}: {:?}",
                    r.hits
                ),
                Err(ContextraError::SnapshotExpired { .. }) if purged => {}
                Err(e) => panic!("{level:?}: {e}"),
            }
        };
        gone(col.clone(), p.clone()).await;
        match col.upsert(version("doc", "harmlos", [1.0, 0.0])).await {
            Ok(_) => {}
            // Nach `Purged` nimmt der Store den Schlüssel nicht wieder an.
            Err(ContextraError::Erased) if level == Some(AwaitLevel::Purged) => {}
            Err(e) => panic!("{level:?}: {e}"),
        }
        gone(col.clone(), p.clone()).await;
        close(engine, col).await;
        let (engine, col) = reopen(disk_cfg(dir.path())).await;
        gone(col.clone(), p).await;
        close(engine, col).await;
    }
}

/// Nicht vorhandene Stände sind nie der aktuelle Stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zukunft_und_verworfene_staende_sind_fehler() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = open_with(disk_cfg(dir.path())).await;
    let p = principal();
    let s0 = col.snapshot_seq().unwrap();
    let s1 = put(&col, version("doc", "alt", [1.0, 0.0])).await;
    let s2 = put(&col, version("doc", "neu", [1.0, 0.0])).await;
    assert!(text_at(&col, "doc", &p, s0).await.is_empty());
    let future = CommitSeq::from_wire(s2.as_u64() + 100);
    let got = col
        .get_at(&key("doc"), &p, ScopeOpts::default(), future)
        .await;
    assert!(
        matches!(got, Err(ContextraError::InvalidSequenceNumber(_))),
        "{got:?}"
    );
    let got = col.search_at(query(&p, Some("neu"), None), future).await;
    assert!(
        matches!(got, Err(ContextraError::InvalidSequenceNumber(_))),
        "{got:?}"
    );
    col.purge_retired().await.unwrap();
    let got = col.get_at(&key("doc"), &p, ScopeOpts::default(), s1).await;
    assert!(
        matches!(got, Err(ContextraError::SnapshotExpired { .. })),
        "{got:?}"
    );
    let got = col.search_at(query(&p, Some("alt"), None), s1).await;
    assert!(
        matches!(got, Err(ContextraError::SnapshotExpired { .. })),
        "{got:?}"
    );
    close(engine, col).await;
}

/// Ein Generationswechsel nimmt der Historie nichts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alte_fassung_ueberlebt_generationswechsel() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = open_with(disk_cfg(dir.path())).await;
    let p = principal();
    let s1 = put(&col, version("doc", "alt", [1.0, 0.0])).await;
    engine.storage().pin_checkpoint(s1.as_u64()).await.unwrap();
    put(&col, version("doc", "neu", [1.0, 0.0])).await;
    assert!(col.compact_now().await.unwrap());
    assert_eq!(text_at(&col, "doc", &p, s1).await, ["alt 0"]);
    let q = query(&p, Some("alt"), Some([1.0, 0.0]));
    assert_eq!(found(&col, q, s1).await, [hit("doc", "alt")]);
    close(engine, col).await;
}
