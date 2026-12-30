//! # Benchmark: Öffnen und historisches Lesen mit Verwerf-Horizont (`D-246`)
//!
//! - `oeffnen`: Wiederanlauf eines Stores, dessen `MANIFEST` einen Horizont über 0 trägt.
//! - `lesen_alte_sequenz`: Punktlesen aus den SSTables an einer Sequenz ab dem Horizont.
//! - `lesen_abgelaufen`: dieselbe Anfrage unterhalb des Horizonts (`SnapshotExpired`).
//!
//! Vor jeder Messung prüft der Bench, dass der Store wirklich so antwortet.
//!
//! Aufruf: `cargo bench -p contextra-store --bench history_floor_bench`

// Testcode: gleicher Lint-Satz wie `src/lib.rs` unter `cfg_attr(test, …)`;
// Produktionscode bleibt durch die Workspace-Lints (`R-1`) panikfrei.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::disallowed_methods,
    reason = "Benchmark: Wanduhr-Messung des Wiederanlaufs"
)]
use contextra_ports::StorageEngine;
use contextra_store::{LsmConfig, LsmStorage};
use contextra_types::{ContextraError, TxId};
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::runtime::Runtime;

const KEYS: u64 = 1_000;

async fn open(path: &Path) -> LsmStorage {
    let config = LsmConfig {
        path: path.to_path_buf(),
        ..Default::default()
    };
    LsmStorage::open(config).await.expect("open")
}

async fn write_all(storage: &LsmStorage, tx: u64, value: &[u8]) {
    for i in 0..KEYS {
        storage
            .put(TxId::new(tx), &i.to_be_bytes(), value)
            .await
            .expect("put");
    }
    storage.commit(TxId::new(tx)).await.expect("commit");
}

/// Legt Horizont und alte Sequenzen an: `(abgelaufen, lesbar)`.
async fn prepare(path: &Path) -> (u64, u64) {
    let storage = open(path).await;
    write_all(&storage, 1, b"erste").await;
    let expired = storage.last_seq_no().await.expect("seq");
    write_all(&storage, 2, b"zweite").await;
    let readable = storage.last_seq_no().await.expect("seq");
    // Der Flush verwirft „erste“ und hebt damit den Horizont.
    storage.flush().await.expect("flush");
    write_all(&storage, 3, b"dritte").await;
    storage.flush().await.expect("flush");
    storage.close().await.expect("close");
    (expired, readable)
}

fn bench_history_floor(c: &mut Criterion) {
    let rt = Runtime::new().expect("tokio runtime");
    // Messmedium (B-1066): nie das tmpfs `/tmp`, fail-closed ohne echtes fsync.
    let base = contextra_testkit::bench_support::bench_data_dir().expect("bench_data_dir");
    std::fs::create_dir_all(&base).expect("Messverzeichnis anlegen");
    contextra_testkit::bench_support::require_real_fsync_in(&base)
        .expect("INVALID: Messmedium ohne echtes fsync");
    let tmp = TempDir::new_in(&base).expect("TempDir im Messmedium");
    let (expired, readable) = rt.block_on(prepare(tmp.path()));

    let mut group = c.benchmark_group("history_floor");
    group.sample_size(10);

    group.bench_function("oeffnen", |b| {
        b.iter_custom(|iters| {
            let mut measured = Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                let storage = rt.block_on(open(tmp.path()));
                measured += start.elapsed();
                // Schließen liegt außerhalb der Messung.
                rt.block_on(storage.close()).expect("close");
            }
            measured
        });
    });

    let storage = rt.block_on(open(tmp.path()));
    let key = (KEYS / 2).to_be_bytes();
    let old = rt.block_on(storage.get_at_seq(&key, readable));
    assert_eq!(old.expect("lesbar").as_deref(), Some(&b"zweite"[..]));
    let gone = rt.block_on(storage.get_at_seq(&key, expired));
    assert!(matches!(gone, Err(ContextraError::SnapshotExpired { .. })));

    group.bench_function("lesen_alte_sequenz", |b| {
        b.iter(|| black_box(rt.block_on(storage.get_at_seq(&key, readable))));
    });
    group.bench_function("lesen_abgelaufen", |b| {
        b.iter(|| black_box(rt.block_on(storage.get_at_seq(&key, expired))));
    });
    group.finish();
    rt.block_on(storage.close()).expect("close");
}

criterion_group!(benches, bench_history_floor);
criterion_main!(benches);
