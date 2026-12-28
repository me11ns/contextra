# Contextra Benchmark und Belastungstest

> **UNVOLLSTAENDIG:** Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) (ABGEBROCHEN: 62, PENDING: 0)

> **BUILD ROT:** `build__bench__competitive_kv` (ABGEBROCHEN), `build__bench__engine_core_bench` (ABGEBROCHEN), `build__bench__erasure_chain` (ABGEBROCHEN), `build__bench__ingest_e2e` (ABGEBROCHEN), `build__bench__recovery_sigkill` (ABGEBROCHEN), `build__crypto__crypto_benchmarks` (ABGEBROCHEN), `build__infer-http__ollama_bench` (ABGEBROCHEN), `build__ingest__bm_ingest` (ABGEBROCHEN), `build__simd__simd_bench` (ABGEBROCHEN), `build__store__block_cache_bench` (ABGEBROCHEN), `build__store__lsm_commit_probe_bench` (ABGEBROCHEN), `build__store__lsm_concurrency_bench` (ABGEBROCHEN), `build__store__memtable_bench` (ABGEBROCHEN), `build__store__redb_comparative_bench` (ABGEBROCHEN), `build__store__sstable_bench` (ABGEBROCHEN), `build__store__txn_bench` (ABGEBROCHEN), `build__store__wal_bench` (ABGEBROCHEN), `build__sys__sys_bench` (ABGEBROCHEN), `build__testkit__testkit_bench` (ABGEBROCHEN), `build__text__text_bench` (ABGEBROCHEN), `build__types__types_bench` (ABGEBROCHEN), `build__vector__distance_bench` (ABGEBROCHEN), `build__vector__hnsw_bench` (ABGEBROCHEN), `build__vector__hnsw_insert_bench` (ABGEBROCHEN), `build__vector__sq8_bench` (ABGEBROCHEN), `harness_build` (ABGEBROCHEN), `storebench_build` (ABGEBROCHEN). Von diesen Zielen gibt es keine gueltigen Zahlen; die davon abhaengigen Schritte sind Luecken.

- Commit `84e82026e` (2026-12-27 23:18:23 +0100), Branch `main`, ungespeicherte Aenderungen: False, Cargo.lock `f72bc9bc182d`, reproduzierbar: ja
- Start 2026-12-27T22:22:35+00:00, Dauer 15.1 min, Profil `laptop`, Wiederholungen je Bench 3 (adaptiv bis 5 bei CV > 30 %) — **nicht entscheidungsfaehig: Messung n=3 < 5**
- Host: Linux-7.3.9-5-liquorix-amd64-x86_64-with-glibc2.41 | 8 CPUs | 9 GiB RAM
- CPU: AMD Ryzen 5 3500U with Radeon Vega Mobile Gfx
- Toolchain: rustc 1.89.0 (29483883e 2025-08-04)
- Messverzeichnis: `<REPO>/evidence/bench-20261227T222235Z-84e82026e/tmp`, fsync wirksam: True
- native: False, Overflow-Checks aus: False, tune: False

## Gesamt

- **ABGEBROCHEN**: 62
- **INFO**: 1
- **PASS**: 4

**Warnungen zur Messumgebung:**
- MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh)
- Starttemperatur 76.6 C >= 75 C (Abkuehlung empfohlen)
- Swap belegt (10016 MiB), aber ruhend (0 Seiten I/O -> kein Messabbruch)
- RLIMIT_MEMLOCK hard=8192 KiB: mlock(FailClosed) in sys_bench/Compliance-Profil scheitert wahrscheinlich (limits.conf / `ulimit -Hl unlimited`)

## Rote Schritte, Abbrueche und Luecken

| Schritt | Status | Sek | Detail | Log |
|---|---|---|---|---|
| `build__bench__competitive_kv` | ABGEBROCHEN | 903.2 | Swap-Thrashing (317243 Seiten).  | `logs/005_build__bench__competitive_kv.log` |
| `build__bench__engine_core_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__bench__erasure_chain` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__bench__ingest_e2e` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__bench__recovery_sigkill` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__crypto__crypto_benchmarks` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__infer-http__ollama_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__ingest__bm_ingest` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__simd__simd_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__block_cache_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__lsm_commit_probe_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__lsm_concurrency_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__memtable_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__redb_comparative_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__sstable_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__txn_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__store__wal_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__sys__sys_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__testkit__testkit_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__text__text_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__types__types_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__vector__distance_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__vector__hnsw_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__vector__hnsw_insert_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `build__vector__sq8_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__bench__competitive_kv` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__bench__engine_core_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__bench__erasure_chain` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__bench__ingest_e2e` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__bench__recovery_sigkill` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__crypto__crypto_benchmarks` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__infer-http__ollama_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__ingest__bm_ingest` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__simd__simd_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__block_cache_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__lsm_commit_probe_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__lsm_concurrency_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__memtable_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__redb_comparative_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__sstable_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__txn_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__store__wal_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__sys__sys_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__testkit__testkit_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__text__text_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__types__types_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__vector__distance_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__vector__hnsw_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__vector__hnsw_insert_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `bench__vector__sq8_bench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_build` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_cli_probe` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_synthetisch` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_bm25_de_mini` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_ann_synthetisch` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_scale__2000` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_scale__10000` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_scale__30000` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_r1_measure` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_r1_measure_wal_rest` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `storebench_build` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |
| `harness_storebench` | ABGEBROCHEN | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) | `` |

## Abdeckungsmatrix (schlechtester Status je Crate; `-` = kein Schritt geplant = Evidenzluecke)

| Crate | stress | loom | miri | asan | tsan | fuzz |
|---|---|---|---|---|---|---|
| bench | - | - | - | - | - | - |
| crypto | - | - | - | - | - | - |
| infer-http | - | - | - | - | - | - |
| ingest | - | - | - | - | - | - |
| simd | - | - | - | - | - | - |
| store | - | - | - | - | - | - |
| sys | - | - | - | - | - | - |
| testkit | - | - | - | - | - | - |
| text | - | - | - | - | - | - |
| types | - | - | - | - | - | - |
| vector | - | - | - | - | - | - |

## Evidenz-Vollstaendigkeit

| Gruppe | geplant | PASS/INFO | rot (FAIL/TIMEOUT/PARTIAL/UNGUELTIG/ABGEBROCHEN) | Luecke (SKIPPED) |
|---|---|---|---|---|
| setup | 5 | 5 | 0 | 0 |
| build | 25 | 0 | 25 | 0 |
| bench | 25 | 0 | 25 | 0 |
| harness | 12 | 0 | 12 | 0 |

## Nicht gemessen (aus diesem Lauf nicht ableitbar)

- Hybrid-Retrieval gegen bestes Einzelsignal (P1): kein Korpus mit echten Embeddings
- Hybrid-Recall gegen echte Embeddings (scale-100k nutzt synthetische Zufallsvektoren: Recall@10 der Vektorsuche, Hybrid-Latenz, Reopen)
- Reranking (keine ONNX-Inferenz)

## Alle Schritte

| Gruppe | Schritt | Status | Sek | CPU s | RSS MiB | Detail |
|---|---|---|---|---|---|---|
| setup | `system_deps` | PASS | 0.0 | 0.0 | 0.0 | cc, git, curl, make vorhanden |
| setup | `rust_toolchain` | PASS | 0.1 | 0.0 | 0.0 | cargo 1.89.0 (c24e10642 2025-06-23) \| Pin 1.89.0 |
| setup | `workspace_metadata` | PASS | 0.1 | 0.0 | 0.0 | 19 Workspace-Crates, 19 ausgewaehlt, target=<REPO>/target |
| setup | `cargo_fetch` | PASS | 0.5 | 0.0 | 0.0 | Abhaengigkeiten offline im Cache vorhanden |
| setup | `messumgebung` | INFO | 2.5 | 0.0 | 0.0 | MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh); Starttemperatur 76.6 C >= 75 C (Abkuehlung empfohlen); Swap belegt (10016 MiB) |
| build | `build__bench__competitive_kv` | ABGEBROCHEN | 903.2 | 0.4 | 82.8 | Swap-Thrashing (317243 Seiten).  |
| build | `build__bench__engine_core_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__bench__erasure_chain` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__bench__ingest_e2e` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__bench__recovery_sigkill` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__crypto__crypto_benchmarks` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__infer-http__ollama_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__ingest__bm_ingest` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__simd__simd_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__block_cache_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__lsm_commit_probe_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__lsm_concurrency_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__memtable_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__redb_comparative_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__sstable_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__txn_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__store__wal_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__sys__sys_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__testkit__testkit_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__text__text_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__types__types_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__vector__distance_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__vector__hnsw_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__vector__hnsw_insert_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| build | `build__vector__sq8_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__bench__competitive_kv` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__bench__engine_core_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__bench__erasure_chain` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__bench__ingest_e2e` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__bench__recovery_sigkill` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__crypto__crypto_benchmarks` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__infer-http__ollama_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__ingest__bm_ingest` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__simd__simd_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__block_cache_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__lsm_commit_probe_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__lsm_concurrency_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__memtable_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__redb_comparative_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__sstable_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__txn_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__store__wal_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__sys__sys_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__testkit__testkit_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__text__text_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__types__types_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__vector__distance_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__vector__hnsw_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__vector__hnsw_insert_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| bench | `bench__vector__sq8_bench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_build` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_cli_probe` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_synthetisch` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_bm25_de_mini` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_ann_synthetisch` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_scale__2000` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_scale__10000` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_scale__30000` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_r1_measure` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_r1_measure_wal_rest` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `storebench_build` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
| harness | `harness_storebench` | ABGEBROCHEN | 0.0 | 0.0 | 0.0 | Abbruch wegen Swap-Thrashing (Swap-Thrashing (317243 Seiten, MemAvailable=1506.2 MiB)) |
