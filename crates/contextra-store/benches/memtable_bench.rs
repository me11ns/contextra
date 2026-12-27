//! # Benchmark: MemTable-Operationen
//!
//! Misst Einfuege- und Suchzeiten in der In-Memory-MemTable.

// Testcode: gleicher Lint-Satz wie `src/lib.rs` unter `cfg_attr(test, …)`;
// Produktionscode bleibt durch die Workspace-Lints (`R-1`) panikfrei.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
use bytes::Bytes;
use contextra_store::memtable::MemTable;
use criterion::{black_box, criterion_group, criterion_main, BatchSize, Criterion};
use std::sync::Arc;
use std::thread;

fn bench_concurrent_puts(c: &mut Criterion) {
    let mut group = c.benchmark_group("MemTable Concurrent Puts");
    let num_threads = 8;
    let puts_per_thread = 1000;
    let val = Bytes::from_static(b"val");

    let thread_inputs = Arc::new(
        (0..num_threads)
            .map(|t| {
                (0..puts_per_thread)
                    .map(|i| {
                        let mut key = b"__col:hr:\x00".to_vec();
                        key.push(0u8);
                        key.extend_from_slice(format!("doc-{t}-{i}").as_bytes());
                        let seq = (t * puts_per_thread + i + 1) as u64;
                        (Bytes::from(key), val.clone(), seq, (t + 1) as u64)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>(),
    );

    group.bench_function("new_full_key_xxh3_sharding", |b| {
        b.iter_batched(
            || Arc::new(MemTable::new()),
            |mt| {
                let handles: Vec<_> = (0..num_threads)
                    .map(|t| {
                        let mt = Arc::clone(&mt);
                        let inputs = Arc::clone(&thread_inputs);
                        thread::spawn(move || {
                            for (key, value, seq, tx_id) in &inputs[t] {
                                mt.put(key.clone(), value.clone(), *seq, *tx_id);
                            }
                        })
                    })
                    .collect();
                for h in handles {
                    h.join().unwrap();
                }
                black_box(mt)
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

fn bench_get(c: &mut Criterion) {
    let mut group = c.benchmark_group("MemTable Get");
    let count = 8_000usize;
    let mt = MemTable::new();
    let val = Bytes::from_static(b"val");
    let mut hit_keys = Vec::with_capacity(count);
    let mut miss_keys = Vec::with_capacity(count);

    for i in 0..count {
        let mut key = b"__col:hr:\x00\x00".to_vec();
        key.extend_from_slice(format!("doc-{i:06}").as_bytes());
        mt.put(Bytes::from(key.clone()), val.clone(), i as u64 + 1, 1);
        hit_keys.push(key);
        let mut miss = b"__col:hr:\x00\x00".to_vec();
        miss.extend_from_slice(format!("miss-{i:06}").as_bytes());
        miss_keys.push(miss);
    }

    let mut hit_idx = 0usize;
    group.bench_function("point_get_hit", |b| {
        b.iter(|| {
            let key = &hit_keys[hit_idx % hit_keys.len()];
            hit_idx = hit_idx.wrapping_add(1);
            black_box(mt.get(black_box(key)))
        });
    });

    let mut miss_idx = 0usize;
    group.bench_function("point_get_miss", |b| {
        b.iter(|| {
            let key = &miss_keys[miss_idx % miss_keys.len()];
            miss_idx = miss_idx.wrapping_add(1);
            black_box(mt.get(black_box(key)))
        });
    });

    group.finish();
}

criterion_group!(benches, bench_concurrent_puts, bench_get);
criterion_main!(benches);
