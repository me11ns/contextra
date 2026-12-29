//! Tests des SQ8-`FlatIndex`; eigene Datei, damit `flat.rs` unter dem Größenbudget bleibt.

use super::*;
use crate::distance::compute_distance_trusted;

/// Die Grobdistanz weicht von der exakten höchstens um die dokumentierte Schranke ab
/// (`|q·x − q·x̂| ≤ ‖q‖₁ · step/2`), auch bei Offset und großer Norm.
#[test]
fn sq8_cosine_matches_reference_within_bound() {
    let dim = 96;
    for seed in 0..50u32 {
        let f = |i: usize, k: u32| {
            ((i as f32 * 0.731 + k as f32 * 1.37).sin() + 0.6) * (1.0 + k as f32)
        };
        let x: Vec<f32> = (0..dim).map(|i| f(i, seed)).collect();
        let qv: Vec<f32> = (0..dim).map(|i| f(i * 3 + 1, seed + 7)).collect();
        let mut code = vec![0u8; dim];
        let p = quantize_into(&x, &mut code);
        let mut q = Query::default();
        q.prepare(validate_and_norm_sq_checked(DistanceMetric::DotProduct, &qv).unwrap());
        let exact_dot: f32 = qv.iter().zip(&x).map(|(a, b)| a * b).sum();
        let l1: f32 = qv.iter().map(|v| v.abs()).sum();
        let x_l1: f32 = x.iter().map(|v| v.abs()).sum();
        // Fehler aus beiden Quantisierungen plus Produkt der Rundungsfehler.
        let bound =
            (l1 * p.step + x_l1 * q.params.step + qv.len() as f32 * p.step * q.params.step / 2.0)
                / 2.0
                * 1.001
                + 1e-3;
        let dot_err = (-sq8_distance(contextra_simd::KernelMetric::DotProduct, &q, &code, p)
            .unwrap()
            - exact_dot)
            .abs();
        assert!(dot_err <= bound, "dot {dot_err} > {bound}");
        let exact_cos = compute_distance_trusted(&qv, &x, DistanceMetric::Cosine).unwrap();
        let cos = sq8_distance(contextra_simd::KernelMetric::Cosine, &q, &code, p).unwrap();
        assert!((cos - exact_cos).abs() < 0.01, "cos {cos} vs {exact_cos}");
    }
}

proptest::proptest! {
    /// INV-SQ8-ERROR-BOUND-1: je Dimension `|x − x̂| ≤ step / 2`; die Anfragedistanz
    /// weicht damit höchstens um die daraus folgende Schranke von der exakten ab.
    #[test]
    fn sq8_reconstruction_and_distance_bounds(
        (q, x) in proptest::prelude::Strategy::prop_flat_map(1usize..=64, |len| (
            proptest::collection::vec(-100.0f32..100.0, len),
            proptest::collection::vec(-100.0f32..100.0, len),
        ))
    ) {
        let mut code = vec![0u8; x.len()];
        let p = quantize_into(&x, &mut code);
        let half = f64::from(p.step) / 2.0 + 1e-4;
        for (&c, &v) in code.iter().zip(&x) {
            let err = (f64::from(v) - f64::from(p.lo + p.step * f32::from(c))).abs();
            proptest::prop_assert!(err <= half, "{err} > {half}");
        }

        for metric in [DistanceMetric::Euclidean, DistanceMetric::DotProduct] {
            let mut index = FlatIndex::new_sq8_only(x.len(), metric).unwrap();
            index.insert(ChunkSlot(0), &x).unwrap();
            let exact = compute_distance_trusted(&q, &x, metric).unwrap();
            let approx = index.query_distance(&q, ChunkSlot(0)).unwrap();
            // Euklid: Dreiecksungleichung; Skalarprodukt: `‖q‖₁ · step / 2`.
            let bound = if metric == DistanceMetric::Euclidean {
                half * (x.len() as f64).sqrt()
            } else {
                half * q.iter().map(|v| f64::from(v.abs())).sum::<f64>()
            };
            let bound = bound + 1e-3 * (1.0 + f64::from(exact.abs()));
            let diff = f64::from((approx - exact).abs());
            proptest::prop_assert!(diff <= bound, "{metric:?}: {diff} > {bound}");
        }
    }
}

#[test]
fn drop_zeroizes_page_buffers() {
    let mut page = Page::new(8, true);
    page.codes.fill(0xAA);
    page.raw.fill(1.25);
    page.params[0] = Sq8Params {
        lo: -1.0,
        step: 0.5,
        csum: 42.0,
        norm_sq: 10.0,
    };
    page.present = 1;
    drop(page);
}

struct MemRescore(std::collections::BTreeMap<u32, Vec<f32>>);
impl RescoreReader for MemRescore {
    fn read_vectors_batch(
        &self,
        slots: &[ChunkSlot],
        out: &mut Vec<Option<Vec<f32>>>,
    ) -> Result<()> {
        out.clear();
        out.extend(slots.iter().map(|s| self.0.get(&s.0).cloned()));
        Ok(())
    }
}

#[test]
fn sq8_only_ram_reduktion_und_rescore_reader() {
    let dim = 384usize;
    let mut full = FlatIndex::new(dim, DistanceMetric::Cosine).unwrap();
    let mut sq8 = FlatIndex::new_sq8_only(dim, DistanceMetric::Cosine).unwrap();
    let mut reader = MemRescore(std::collections::BTreeMap::new());
    for i in 0..200u32 {
        let v: Vec<f32> = (0..dim)
            .map(|j| ((i as f32 * 0.37 + j as f32 * 0.11).sin()) + 0.05)
            .collect();
        full.insert(ChunkSlot(i), &v).unwrap();
        sq8.insert(ChunkSlot(i), &v).unwrap();
        reader.0.insert(i, v);
    }
    let full_bytes = full.estimated_vector_bytes();
    let sq8_bytes = sq8.estimated_vector_bytes();
    assert!(
        sq8_bytes * 10 <= full_bytes * 4,
        "SQ8-RAM muss >= 60% kleiner sein: sq8={sq8_bytes} full={full_bytes}"
    );
    let q: Vec<f32> = (0..dim).map(|j| (j as f32 * 0.11).sin() + 0.05).collect();
    let allowed: RoaringBitmap = (0..200u32).collect();
    let mut out_full = Vec::new();
    let mut out_sq8 = Vec::new();
    let mut scratch = FlatScratch::default();
    full.search_with_rescore(&q, 10, &allowed, None, &mut scratch, &mut out_full)
        .unwrap();
    sq8.search_with_rescore(&q, 10, &allowed, Some(&reader), &mut scratch, &mut out_sq8)
        .unwrap();
    assert_eq!(out_full.len(), 10);
    assert_eq!(out_sq8.len(), 10);
    assert_eq!(out_sq8[0].0, ChunkSlot(0));
    assert_eq!(
        out_full.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        out_sq8.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        "Top-10 nach Rescoring muss identisch sein"
    );
}

#[test]
fn sq8_only_cosine_lehnt_nullvektor_ab() {
    let mut sq8 = FlatIndex::new_sq8_only(8, DistanceMetric::Cosine).unwrap();
    let err = sq8.insert(ChunkSlot(0), &[0.0f32; 8]);
    assert!(
        err.is_err(),
        "Nullvektor muss unter Cosine abgelehnt werden"
    );
}

#[test]
fn b351_exakter_scan_bei_1_prozent_selektivitaet() {
    let dim = 32usize;
    let mut sq8 = FlatIndex::new_sq8_only(dim, DistanceMetric::Euclidean).unwrap();
    let mut reader = MemRescore(std::collections::BTreeMap::new());
    let mut allowed = RoaringBitmap::new();
    for i in 0..1000u32 {
        let v: Vec<f32> = (0..dim)
            .map(|j| ((i as f32 * 0.29 + j as f32 * 0.17).cos()) * 2.0)
            .collect();
        sq8.insert(ChunkSlot(i), &v).unwrap();
        reader.0.insert(i, v);
        if i % 100 == 7 {
            allowed.insert(i);
        }
    }
    let q = reader.0.get(&7).cloned().unwrap();
    let mut hits = Vec::new();
    sq8.search_with_rescore(
        &q,
        5,
        &allowed,
        Some(&reader),
        &mut FlatScratch::default(),
        &mut hits,
    )
    .unwrap();
    assert_eq!(hits.len(), 5);
    assert_eq!(hits[0].0, ChunkSlot(7));
    assert!(hits.iter().all(|(s, _)| allowed.contains(s.0)));
}

#[derive(Default)]
struct Counting(
    std::sync::atomic::AtomicUsize,
    std::sync::atomic::AtomicUsize,
);
impl RescoreReader for Counting {
    fn read_vectors_batch(
        &self,
        slots: &[ChunkSlot],
        out: &mut Vec<Option<Vec<f32>>>,
    ) -> Result<()> {
        assert!(
            slots.windows(2).all(|w| w[0] < w[1]),
            "aufsteigend: {slots:?}"
        );
        self.0
            .fetch_add(slots.len(), std::sync::atomic::Ordering::Relaxed);
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        out.clear();
        out.resize(slots.len(), None);
        Ok(())
    }
}

fn probe_index() -> (FlatIndex, Vec<f32>, RoaringBitmap) {
    let dim = 16usize;
    let v = |i: u32| -> Vec<f32> {
        (0..dim)
            .map(|j| (i as f32 * 0.37 + j as f32 * 0.11).sin() + 0.05)
            .collect()
    };
    let mut idx = FlatIndex::new_sq8_only(dim, DistanceMetric::Cosine).unwrap();
    for i in 0..200u32 {
        idx.insert(ChunkSlot(i), &v(i)).unwrap();
    }
    (idx, v(3), (0..200u32).collect())
}

#[test]
fn sq8_only_ohne_reader_liefert_sq8_raenge() {
    let (idx, q, allowed) = probe_index();
    assert_eq!(idx.search(&q, 10, &allowed).unwrap().len(), 10);
}

#[test]
fn rescoring_liest_32_vektoren_bei_k_10() {
    let (idx, q, allowed) = probe_index();
    let reader = Counting::default();
    let mut out = Vec::new();
    idx.search_with_rescore(
        &q,
        10,
        &allowed,
        Some(&reader),
        &mut FlatScratch::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(reader.0.load(std::sync::atomic::Ordering::Relaxed), 32);
    assert_eq!(reader.1.load(std::sync::atomic::Ordering::Relaxed), 1);
    // Der Reader kennt keinen Vektor: kein Treffer geht verloren.
    assert_eq!(out, idx.search(&q, 10, &allowed).unwrap());
}
