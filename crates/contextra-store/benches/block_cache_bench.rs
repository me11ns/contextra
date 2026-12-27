//! # Benchmark: Block-Cache Durchsatz
//!
//! Misst Trefferquote und Latenz des LRU-Block-Caches unter nebenlaeufigem Zugriff.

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
use contextra_store::sstable::BlockCache;
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::sync::{Arc, Barrier};
use std::thread;

fn bench_block_cache_multi_threaded(c: &mut Criterion) {
    let num_shards = 64;
    // Kapazität je Shard in Byte. Die heiße Menge muss ganz hineinpassen, sonst misst die
    // Gruppe Fehlschläge.
    let cache = Arc::new(BlockCache::new_with_shards(64 * 1024, num_shards));

    // Populate a hot set of 1024 cached blocks across shards
    let file_id = 42u64;
    let num_blocks = 1024u64;
    for i in 0..num_blocks {
        let offset = i * 4096;
        let payload = Bytes::from(format!("block_data_payload_for_bench_{}", i));
        cache.insert(file_id, offset, payload);
    }
    assert!(
        (0..num_blocks).all(|i| cache.get(file_id, i * 4096).is_some()),
        "heiße Menge liegt nicht vollständig im Cache"
    );

    let mut group = c.benchmark_group("BlockCache_MultiThreaded_HotSet");

    for &num_threads in &[8usize, 16usize, 32usize] {
        group.bench_function(format!("readers_{}_threads", num_threads), |b| {
            b.iter(|| {
                let barrier = Barrier::new(num_threads);
                let total_bytes: usize = thread::scope(|s| {
                    let handles: Vec<_> = (0..num_threads)
                        .map(|t| {
                            let cache_ref = &cache;
                            let barrier_ref = &barrier;
                            s.spawn(move || {
                                barrier_ref.wait();
                                let mut hits = 0usize;
                                // Jeder OS-Thread führt 100 Lesezugriffe auf der heißen Menge aus.
                                for i in 0..100u64 {
                                    let block_idx = (t as u64 * 31 + i) % num_blocks;
                                    let offset = block_idx * 4096;
                                    if let Some(val) = cache_ref.get(file_id, offset) {
                                        hits += val.len();
                                    }
                                }
                                hits
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().expect("Leser-Thread"))
                        .sum()
                });
                black_box(total_bytes)
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_block_cache_multi_threaded);
criterion_main!(benches);
