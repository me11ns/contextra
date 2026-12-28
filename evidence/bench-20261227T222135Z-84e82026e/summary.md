# Contextra Benchmark und Belastungstest

> **UNVOLLSTAENDIG:** Zwischenstand (Lauf noch aktiv) (ABGEBROCHEN: 0, PENDING: 62)

- Commit `84e82026e` (2026-12-27 23:18:23 +0100), Branch `main`, ungespeicherte Aenderungen: False, Cargo.lock `f72bc9bc182d`, reproduzierbar: ja
- Start 2026-12-27T22:21:35+00:00, Dauer 0.1 min, Profil `laptop`, Wiederholungen je Bench 3 (adaptiv bis 5 bei CV > 30 %) — **nicht entscheidungsfaehig: Messung n=3 < 5**
- Host: Linux-7.3.9-5-liquorix-amd64-x86_64-with-glibc2.41 | 8 CPUs | 9 GiB RAM
- CPU: AMD Ryzen 5 3500U with Radeon Vega Mobile Gfx
- Toolchain: rustc 1.89.0 (29483883e 2025-08-04)
- Messverzeichnis: `<REPO>/evidence/bench-20261227T222135Z-84e82026e/tmp`, fsync wirksam: True
- native: False, Overflow-Checks aus: False, tune: False

## Gesamt

- **PENDING**: 62
- **INFO**: 1
- **PASS**: 4

**MESSUNG UNGUELTIG ODER EINGESCHRAENKT:**
- Umgebung: Swap in Benutzung (9963 MiB, I/O=1 Seiten; --tune versucht swapoff, sonst `sudo swapoff -a`)

**Warnungen zur Messumgebung:**
- Swap in Benutzung (9963 MiB, I/O=1 Seiten; --tune versucht swapoff, sonst `sudo swapoff -a`)
- MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh)
- RLIMIT_MEMLOCK hard=8192 KiB: mlock(FailClosed) in sys_bench/Compliance-Profil scheitert wahrscheinlich (limits.conf / `ulimit -Hl unlimited`)

## Rote Schritte, Abbrueche und Luecken

Keine.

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
| setup | `cargo_fetch` | PASS | 0.9 | 0.0 | 0.0 | Abhaengigkeiten offline im Cache vorhanden |
| setup | `messumgebung` | INFO | 2.9 | 0.0 | 0.0 | UNGUELTIG-Modus (--allow-dirty-env): Swap in Benutzung (9963 MiB, I/O=1 Seiten; --tune versucht swapoff, sonst `sudo swapoff -a`); MemorySwa |
| build | `build__bench__competitive_kv` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__bench__engine_core_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__bench__erasure_chain` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__bench__ingest_e2e` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__bench__recovery_sigkill` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__crypto__crypto_benchmarks` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__infer-http__ollama_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__ingest__bm_ingest` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__simd__simd_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__block_cache_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__lsm_commit_probe_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__lsm_concurrency_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__memtable_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__redb_comparative_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__sstable_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__txn_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__store__wal_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__sys__sys_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__testkit__testkit_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__text__text_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__types__types_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__vector__distance_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__vector__hnsw_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__vector__hnsw_insert_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| build | `build__vector__sq8_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__bench__competitive_kv` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__bench__engine_core_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__bench__erasure_chain` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__bench__ingest_e2e` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__bench__recovery_sigkill` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__crypto__crypto_benchmarks` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__infer-http__ollama_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__ingest__bm_ingest` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__simd__simd_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__block_cache_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__lsm_commit_probe_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__lsm_concurrency_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__memtable_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__redb_comparative_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__sstable_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__txn_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__store__wal_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__sys__sys_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__testkit__testkit_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__text__text_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__types__types_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__vector__distance_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__vector__hnsw_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__vector__hnsw_insert_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| bench | `bench__vector__sq8_bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_build` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_cli_probe` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_synthetisch` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_bm25_de_mini` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_ann_synthetisch` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__2000` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__10000` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__30000` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_r1_measure` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_r1_measure_wal_rest` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `storebench_build` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_storebench` | PENDING | 0.0 | 0.0 | 0.0 |  |
