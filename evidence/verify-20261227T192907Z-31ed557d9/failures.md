# Fehlerauszuege (`bench_verify.py`)

## `unsafe_inventar` (FAIL)

357 unsafe in 3 Crates: simd=244, sys=89, arch-tests=24 | verboten ausserhalb Unsafe-Inseln: arch-tests=24

## `fmt` (FAIL)

rc=1

```
$ cargo fmt --all -- --check
Diff in <REPO>/tools/storebench/src/canary.rs:727:
     let mut total = 0u64;
     let mut hash = 0xcbf2_9ce4_8422_2325_u64;
     for path in files {
-        let rel = path
-            .strip_prefix(root)
-            .map_err(internal)?
-            .to_string_lossy();
+        let rel = path.strip_prefix(root).map_err(internal)?.to_string_lossy();
         for b in rel.as_bytes() {
             hash ^= u64::from(*b);
             hash = hash.wrapping_mul(0x0100_0000_01b3);
Diff in <REPO>/tools/storebench/src/canary.rs:1077:
             },
         )?];
         let (bytes_after, fp_after) = dir_fingerprint(&case.root.join("db"))?;
-        let ciphertext_changed = encrypted.then_some(bytes_after != bytes_before || fp_after != fp_before);
+        let ciphertext_changed =
+            encrypted.then_some(bytes_after != bytes_before || fp_after != fp_before);
         let mut sites_hit = BTreeSet::new();
         eprintln!(
             "[kanarie] {label}: {} Abbruchpunkte aus {points_total}, {} Schreibstellen",
Diff in <REPO>/tools/storebench/src/measure.rs:899:
     lat_1t.sort_unstable();
 
     // Zusätzliche Vektor- und Hybrid-Suchmessung (1 Thread), falls `dim > 0`.
-    let (vec_p50_1t_ms, vec_p95_1t_ms, vec_p99_1t_ms, hybrid_p50_1t_ms, hybrid_p95_1t_ms, hybrid_p99_1t_ms) =
-        if dim > 0 {
-            let query_vecs: Vec<Vec<f32>> = (0..gold.len())
-                .map(|i| generate_chunk(seed ^ 0x51ed, i, total_chunks.max(10), dim).vector)
-                .collect();
-            let mut lat_vec = Vec::with_capacity(gold.len());
-            let mut lat_hyb = Vec::with_capacity(gold.len());
-            for (q, vec) in gold.iter().zip(query_vecs.iter()) {
-                let t0 = Instant::now();
-                let _ = be.search_dyn(None, Some(vec), 10)?;
-                lat_vec.push(u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX));
+    let (
+        vec_p50_1t_ms,
+        vec_p95_1t_ms,
+        vec_p99_1t_ms,
+        hybrid_p50_1t_ms,
+        hybrid_p95_1t_ms,
+        hybrid_p99_1t_ms,
+    ) = if dim > 0 {
+        let query_vecs: Vec<Vec<f32>> = (0..gold.len())
+            .map(|i| generate_chunk(seed ^ 0x51ed, i, total_chunks.max(10), dim).vector)
+            .collect();
+        let mut lat_vec = Vec::with_capacity(gold.len());
+        let mut lat_hyb = Vec::with_capacity(gold.len());
+        for (q, vec) in gold.iter().zip(query_vecs.iter()) {
+            let t0 = Instant::now();
+            let _ = be.search_dyn(None, Some(vec), 10)?;
+            lat_vec.push(u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX));
 
-                let t1 = Instant::now();
-                let _ = be.search_dyn(Some(&q.query), Some(vec), 10)?;
-                lat_hyb.push(u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX));
-            }
-            lat_vec.sort_unstable();
-            lat_hyb.sort_unstable();
-            (
-                Some(percentile_ms(&lat_vec, 0.50)),
-                Some(percentile_ms(&lat_vec, 0.95)),
-                Some(percentile_ms(&lat_vec, 0.99)),
-                Some(percentile_ms(&lat_hyb, 0.50)),
-                Some(percentile_ms(&lat_hyb, 0.95)),
-                Some(percentile_ms(&lat_hyb, 0.99)),
-            )
-        } else {
-            (None, None, None, None, None, None)
-        };
+            let t1 = Instant::now();
+            let _ = be.search_dyn(Some(&q.query), Some(vec), 10)?;
+            lat_hyb.push(u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX));
+        }
+        lat_vec.sort_unstable();
+        lat_hyb.sort_unstable();
+        (
+            Some(percentile_ms(&lat_vec, 0.50)),
+            Some(percentile_ms(&lat_vec, 0.95)),
+            Some(percentile_ms(&lat_vec, 0.99)),
+            Some(percentile_ms(&lat_hyb, 0.50)),
+            Some(percentile_ms(&lat_hyb, 0.95)),
+            Some(percentile_ms(&lat_hyb, 0.99)),
+        )
+    } else {
+        (None, None, None, None, None, None)
+    };
 
     // 8-Thread-Messung
     let gold_arc = Arc::new(gold);
```

