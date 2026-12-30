//! `as_of(Zeit)` (`B-749g`, `SPEC §11.3`): die Fassung des letzten Commits bis zur Zeit, nie die
//! aktuelle statt eines fehlenden Stands, auch nach Neustart.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use contextra_engine::{
    CollectionHandle, EngineConfig, EraseTarget, ExpectedVersion, ScopeOpts, SearchQuery,
};
use contextra_ports::StorageEngine;
use contextra_store::{LsmConfig, StoreEnv};
use contextra_testkit::ManualClock;
use contextra_types::{AwaitLevel, ContextraError, TenantId};
use support::*;

/// Start der gestellten Uhr in Unix-Millisekunden.
const T0: u64 = 1_800_000_000_000;

fn cfg(dir: &std::path::Path, clock: &Arc<ManualClock>) -> EngineConfig {
    EngineConfig::new(LsmConfig {
        path: dir.to_path_buf(),
        env: StoreEnv {
            clock: clock.clone(),
            ..StoreEnv::system()
        },
        ..LsmConfig::default()
    })
}

/// Text des Dokuments und erster Suchtreffer zur Zeit `ms`.
async fn state_at(col: &CollectionHandle, ms: u64) -> (String, String) {
    let doc = col
        .get_as_of(&key("doc"), &principal(), ScopeOpts::default(), ms)
        .await
        .unwrap();
    let mut q = SearchQuery::new(TenantId::SYSTEM, 3);
    q.text = Some("ort".into());
    q.vector = Some(vec![1.0, 0.0]);
    let found = col.search_as_of(q, ms).await.unwrap();
    (
        doc.chunks.first().unwrap().text.clone(),
        found.hits.first().unwrap().text.clone(),
    )
}

async fn check(col: &CollectionHandle) {
    // Sekunden 1, 2 und 3: je die damalige Fassung, auf die Millisekunde genau.
    for (ms, expected) in [
        (T0 + 1_000, "ort1 0"),
        (T0 + 1_999, "ort1 0"),
        (T0 + 2_000, "ort2 0"),
        (T0 + 3_000, "ort3 0"),
        (T0 + 9_000_000, "ort3 0"),
    ] {
        let got = state_at(col, ms).await;
        assert_eq!(got, (expected.to_string(), expected.to_string()), "{ms}");
    }
    // Nach dem ersten Commit des Stores, vor dem Dokument: damals gab es es nicht.
    let got = col
        .get_as_of(&key("doc"), &principal(), ScopeOpts::default(), T0)
        .await;
    assert!(matches!(got, Err(ContextraError::NotFound(_))), "{got:?}");
    // Vor dem ersten Commit: typisierter Fehler, nie der aktuelle Stand.
    let got = col
        .get_as_of(&key("doc"), &principal(), ScopeOpts::default(), T0 - 1)
        .await;
    assert!(
        matches!(got, Err(ContextraError::NoStateAtTime { .. })),
        "{got:?}"
    );
    let got = col
        .search_as_of(SearchQuery::new(TenantId::SYSTEM, 3), T0 - 1)
        .await;
    assert!(
        matches!(got, Err(ContextraError::NoStateAtTime { .. })),
        "{got:?}"
    );
}

async fn drei_fassungen(flush: bool) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(T0 * 1_000_000));
    let (engine, col) = open_with(cfg(dir.path(), &clock)).await;
    for tag in ["ort1", "ort2", "ort3"] {
        clock.advance(Duration::from_secs(1));
        col.upsert(write("doc", tag, 1, ExpectedVersion::Any))
            .await
            .unwrap();
        let seq = col.snapshot_seq().unwrap();
        engine.storage().pin_checkpoint(seq.as_u64()).await.unwrap();
        if flush {
            engine.storage().force_flush().await.unwrap();
        }
    }
    check(&col).await;
    drop(col);
    engine.close().await.unwrap();
    // Die Uhr ist nach dem Neustart weiter; die Zuordnung Zeit → Sequenz bleibt.
    clock.advance(Duration::from_secs(3_600));
    let (engine, col) = reopen(cfg(dir.path(), &clock)).await;
    check(&col).await;
    erase_keeps_time_index(&col).await;
    drop(col);
    engine.close().await.unwrap();
    let (engine, col) = reopen(cfg(dir.path(), &clock)).await;
    assert_no_newer_version(&col).await;
    drop(col);
    engine.close().await.unwrap();
}

/// Ein Löschlauf schneidet WAL und Tabellen um; die Zuordnung Zeit → Sequenz bleibt.
async fn erase_keeps_time_index(col: &CollectionHandle) {
    let times = [T0 + 1_000, T0 + 2_000, T0 + 3_000];
    let before = times.map(|ms| col.seq_as_of(ms).unwrap());
    col.upsert(write("weg", "fremd", 1, ExpectedVersion::Absent))
        .await
        .unwrap();
    let target = EraseTarget::Document {
        doc_key: key("weg"),
    };
    col.erase(target, AwaitLevel::Purged).await.unwrap();
    assert_eq!(times.map(|ms| col.seq_as_of(ms).unwrap()), before);
}

/// Der Löschlauf darf heute auch gepinnte Fassungen fremder Schlüssel verwerfen (`B-599c`).
/// Dann fehlt der Stand; nie tritt eine neuere Fassung an seine Stelle.
async fn assert_no_newer_version(col: &CollectionHandle) {
    for (ms, expected) in [(T0 + 1_000, "ort1 0"), (T0 + 2_000, "ort2 0")] {
        let got = col
            .get_as_of(&key("doc"), &principal(), ScopeOpts::default(), ms)
            .await;
        match got {
            Ok(doc) => assert_eq!(doc.chunks.first().unwrap().text, expected),
            Err(ContextraError::NotFound(_) | ContextraError::SnapshotExpired { .. }) => {}
            Err(e) => panic!("{ms}: {e}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn as_of_liefert_die_damalige_fassung_aus_dem_wal() {
    drei_fassungen(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn as_of_liefert_die_damalige_fassung_nach_dem_flush() {
    drei_fassungen(true).await;
}
