#![allow(clippy::unwrap_used, clippy::cast_precision_loss)]
//! `VEC-WP-21`: Der Flat-Scan allokiert im eingeschwungenen Zustand nicht.
//!
//! Eigenes Test-Binary mit genau einem Test: der Zähler ist prozessweit.

use contextra_sys::counting_alloc::CountingAlloc;
use contextra_vector::flat::{FlatIndex, FlatScratch};
use contextra_vector::types::{ChunkSlot, DistanceMetric};
use roaring::RoaringBitmap;
use std::alloc::System;

#[global_allocator]
static A: CountingAlloc<System> = CountingAlloc::new(System);

fn alloc_count() -> u64 {
    A.snapshot().allocs
}

#[test]
fn flat_search_zero_alloc_steady_state() {
    let dim = 64;
    for metric in [
        DistanceMetric::Cosine,
        DistanceMetric::Euclidean,
        DistanceMetric::DotProduct,
    ] {
        let mut index = FlatIndex::new(dim, metric).unwrap();
        for s in 0..2_000u32 {
            let v: Vec<f32> = (0..dim)
                .map(|d| (s as f32 * 0.31 + d as f32).sin())
                .collect();
            index.insert(ChunkSlot(s), &v).unwrap();
        }
        let allowed: RoaringBitmap = (0..2_000u32).step_by(3).collect();
        let query: Vec<f32> = (0..dim).map(|d| (d as f32 * 0.7).cos()).collect();
        let mut scratch = FlatScratch::default();
        let mut out = Vec::new();
        index
            .search_into(&query, 10, &allowed, &mut scratch, &mut out)
            .unwrap();
        let before = alloc_count();
        for _ in 0..20 {
            index
                .search_into(&query, 10, &allowed, &mut scratch, &mut out)
                .unwrap();
        }
        let allocs = alloc_count() - before;
        assert_eq!(out.len(), 10);
        assert_eq!(allocs, 0, "{metric:?}: {allocs} Allokationen in 20 Suchen");
    }
}
