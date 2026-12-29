# Contextra Benchmark und Belastungstest

> **UNVOLLSTAENDIG:** Zwischenstand (Lauf noch aktiv) (ABGEBROCHEN: 0, PENDING: 260)

- Gemessene Wurzel `<REPO>`, Commit `d1ee72562` (2026-12-29 07:50:18 +0100), Branch `main`, ungespeicherte Aenderungen: False, Cargo.lock `08ca0f1dd0a2`, reproduzierbar: ja
- Start 2026-12-29T08:33:03+00:00, Dauer 0.1 min, Profil `laptop`, Wiederholungen je Bench 3 (adaptiv bis 5 bei CV > 30 %) — **nicht entscheidungsfaehig: Messung n=3 < 5**
- Host: Linux-7.3.9-5-liquorix-amd64-x86_64-with-glibc2.41 | 8 CPUs | 9 GiB RAM
- CPU: AMD Ryzen 5 3500U with Radeon Vega Mobile Gfx
- Toolchain: rustc 1.89.0 (29483883e 2025-08-04)
- Messverzeichnis: `<REPO>/evidence/bench-20261229T083303Z-d1ee72562/tmp`, fsync wirksam: True
- native: False, Overflow-Checks aus: False, tune: False

## Gesamt

- **PENDING**: 260
- **INFO**: 1
- **PASS**: 4

**Warnungen zur Messumgebung:**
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
| setup | `workspace_metadata` | PASS | 0.2 | 0.0 | 0.0 | 19 Workspace-Crates, 19 ausgewaehlt, target=<REPO>/target |
| setup | `cargo_fetch` | PASS | 0.9 | 0.0 | 0.0 | Abhaengigkeiten offline im Cache vorhanden |
| setup | `messumgebung` | INFO | 2.7 | 0.0 | 0.0 | MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh); RLIMIT_MEMLOCK hard=8192 KiB: mlock(FailClosed) in sys_bench/Compliance-Profil |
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
| check | `unsafe_inventar` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `panic_flaeche` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `fmt` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `clippy` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `check_tooling` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `deny` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `audit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `zero_panic_clippy` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `arch_gate` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_erasure_gates` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_no_global_faults` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_bench_inventory` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_toml_syntax` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_docs_consistency` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_workspace_map` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_git_hygiene` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `gate_release_ohne_fault` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `store_fault_injection` | PENDING | 0.0 | 0.0 | 0.0 |  |
| check | `fsync_syscall_check` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__store` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__store__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__store` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__engine` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__engine__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__engine` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__vector` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__vector__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__vector` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__simd` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__simd__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__simd` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__sys` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__sys__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__sys` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__text` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__text__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__text` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__types` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__types__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__types` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__ports` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ports__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__ports` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__crypto` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__crypto__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__crypto` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__ingest` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__ingest__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__ingest` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__mcp` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__par_4` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__t1_5` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__mcp__t2n_6` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__mcp` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__cli` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__cli__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__cli__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__cli__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__cli` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__testkit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__testkit__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__testkit__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__testkit__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__testkit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__infer-http` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__infer-http__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__infer-http__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__infer-http__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__infer-http` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__contextra` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__contextra__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__contextra__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__contextra__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__contextra` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__arch-tests` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__arch-tests__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__arch-tests__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__arch-tests__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__arch-tests` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__bench__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__bench__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__bench__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__e2e` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__e2e__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__e2e__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__e2e__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__e2e` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_build__storebench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__storebench__par_1` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__storebench__t1_2` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__storebench__t2n_3` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress_doc__storebench` | PENDING | 0.0 | 0.0 | 0.0 |  |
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
| deep | `loom__engine` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `loom__store` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `loom__testkit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `loom__vector` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `nightly_tooling` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__simd__sb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__simd__tb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__store__sb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__store__tb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__sys__sb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `miri__sys__tb` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__asan__simd` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__asan__store` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__asan__sys` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__asan__vector` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__tsan__engine` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__tsan__store` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `san__tsan__vector` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz_tooling` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__crypto__decrypt_fuzz` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_detect` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_docx` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_email` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_pdf` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_pipeline` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_safe_archive` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_safe_xml` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__ingest__fuzz_text` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__mcp__fuzz_jsonrpc_parsing` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__mcp__fuzz_prompt_injection_guard` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_compaction_interleave` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_csg2_decode` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_inspect_frame_slice` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_manifest_load` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_memtable_concurrent` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_recovery_arbitrary_state` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_sstable_binary_search` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_sstable_block_footer` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_tenant_codec` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__fuzz_wal_replay` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__wal_mutation_chaos` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__store__wal_roundtrip` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__text__fuzz_bm25_tokenize` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__types__fuzz_byte_reader` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `fuzz__vector__hnsw_insert_search` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `loom_gate` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `power_loss__p6_full_single_op` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `power_loss__p6_full_batch` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `power_loss__p6_full_segment_rollover` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `power_loss__p6_full_group_commit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `power_loss__p6_full_aead` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `e2e_release_build` | PENDING | 0.0 | 0.0 | 0.0 |  |
| deep | `e2e_acceptance` | PENDING | 0.0 | 0.0 | 0.0 |  |
