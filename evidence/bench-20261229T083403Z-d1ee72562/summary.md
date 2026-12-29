# Contextra Benchmark und Belastungstest

> **UNVOLLSTAENDIG:** Zwischenstand (Lauf noch aktiv) (ABGEBROCHEN: 0, PENDING: 99)

- Gemessene Wurzel `<REPO>`, Commit `d1ee72562` (2026-12-29 07:50:18 +0100), Branch `main`, ungespeicherte Aenderungen: False, Cargo.lock `08ca0f1dd0a2`, reproduzierbar: ja
- Start 2026-12-29T08:34:03+00:00, Dauer 446.4 min, Profil `max`, Wiederholungen je Bench 5 (adaptiv bis 5 bei CV > 30 %)
- Host: Linux-7.3.9-5-liquorix-amd64-x86_64-with-glibc2.41 | 8 CPUs | 9 GiB RAM
- CPU: AMD Ryzen 5 3500U with Radeon Vega Mobile Gfx
- Toolchain: rustc 1.89.0 (29483883e 2025-08-04)
- Messverzeichnis: `<REPO>/evidence/bench-20261229T083403Z-d1ee72562/tmp`, fsync wirksam: True
- native: False, Overflow-Checks aus: False, tune: False

## Gesamt

- **FAIL**: 7
- **PENDING**: 99
- **INFO**: 1
- **PASS**: 50

**Warnungen zur Messumgebung:**
- MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh)
- RLIMIT_MEMLOCK hard=8192 KiB: mlock(FailClosed) in sys_bench/Compliance-Profil scheitert wahrscheinlich (limits.conf / `ulimit -Hl unlimited`)

## Rote Schritte, Abbrueche und Luecken

| Schritt | Status | Sek | Detail | Log |
|---|---|---|---|---|
| `fmt` | FAIL | 6.2 | rc=1 | `logs/031_fmt.log` |
| `deny` | FAIL | 1.7 | rc=1 | `logs/034_deny.log` |
| `audit` | FAIL | 0.2 | error: couldn't fetch advisory database: git operation failed: failed to prepare fetch | `logs/035_audit.log` |
| `stress__store` | FAIL | 10445.6 | 1108 Tests, 0 rot, 29 flaky, 58 Hang/Timeout/Crash, 7 Laeufe [nextest], Features ['fault-injection', 'test-hooks'], 5 Lauf/Laeufe mit Exit-Code != 0 (Log) | `logs/048_stress__store.log` |
| `stress__engine` | FAIL | 3600.3 | Build der Tests fehlgeschlagen: Timeout/unbekannt | `logs/049_stress__engine.log` |
| `stress__vector` | FAIL | 1696.9 | 189 Tests, 2 rot, 0 flaky, 2 Hang/Timeout/Crash, 7 Laeufe [nextest], 1 Lauf/Laeufe mit Exit-Code != 0 (Log) | `logs/050_stress__vector.log` |
| `stress__crypto` | FAIL | 1253.6 | 165 Tests, 0 rot, 1 flaky, 2 Hang/Timeout/Crash, 7 Laeufe [nextest], 1 Lauf/Laeufe mit Exit-Code != 0 (Log) | `logs/056_stress__crypto.log` |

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
| setup | `messumgebung` | INFO | 2.0 | 0.0 | 0.0 | MemorySwapMax=max (erwartet 0; Start via setup_bench_env.sh); RLIMIT_MEMLOCK hard=8192 KiB: mlock(FailClosed) in sys_bench/Compliance-Profil |
| build | `build__bench__competitive_kv` | PASS | 1671.1 | 1632.7 | 1245.8 |  |
| build | `build__bench__engine_core_bench` | PASS | 196.0 | 194.9 | 812.4 |  |
| build | `build__bench__erasure_chain` | PASS | 204.0 | 203.0 | 849.9 |  |
| build | `build__bench__ingest_e2e` | PASS | 390.5 | 389.2 | 895.5 |  |
| build | `build__bench__recovery_sigkill` | PASS | 88.2 | 87.9 | 583.6 |  |
| build | `build__crypto__crypto_benchmarks` | PASS | 164.0 | 162.5 | 559.6 |  |
| build | `build__infer-http__ollama_bench` | PASS | 197.3 | 195.6 | 570.7 |  |
| build | `build__ingest__bm_ingest` | PASS | 359.0 | 357.2 | 807.9 |  |
| build | `build__simd__simd_bench` | PASS | 113.6 | 113.1 | 539.4 |  |
| build | `build__store__block_cache_bench` | PASS | 209.2 | 208.5 | 1268.0 |  |
| build | `build__store__lsm_commit_probe_bench` | PASS | 105.4 | 105.3 | 570.6 |  |
| build | `build__store__lsm_concurrency_bench` | PASS | 111.4 | 111.3 | 585.4 |  |
| build | `build__store__memtable_bench` | PASS | 48.4 | 48.3 | 470.8 |  |
| build | `build__store__redb_comparative_bench` | PASS | 124.4 | 124.2 | 642.5 |  |
| build | `build__store__sstable_bench` | PASS | 113.9 | 113.8 | 602.6 |  |
| build | `build__store__txn_bench` | PASS | 50.2 | 50.2 | 439.3 |  |
| build | `build__store__wal_bench` | PASS | 111.3 | 111.3 | 592.4 |  |
| build | `build__sys__sys_bench` | PASS | 95.1 | 94.8 | 553.0 |  |
| build | `build__testkit__testkit_bench` | PASS | 76.9 | 76.7 | 569.9 |  |
| build | `build__text__text_bench` | PASS | 75.8 | 75.6 | 555.2 |  |
| build | `build__types__types_bench` | PASS | 76.3 | 76.2 | 553.3 |  |
| build | `build__vector__distance_bench` | PASS | 134.3 | 133.6 | 547.0 |  |
| build | `build__vector__hnsw_bench` | PASS | 56.2 | 56.0 | 371.0 |  |
| build | `build__vector__hnsw_insert_bench` | PASS | 50.9 | 50.8 | 338.0 |  |
| check | `unsafe_inventar` | PASS | 2.9 | 0.0 | 0.0 | 306 unsafe in 2 Crates (nur Inseln; Miri/ASan-Status siehe Abdeckungsmatrix): simd=229, sys=77 |
| check | `panic_flaeche` | PASS | 1.0 | 0.0 | 0.0 | 0 unwrap/expect/panic!/todo im Produktionscode (Slice-Indexierung: siehe clippy):  |
| check | `fmt` | FAIL | 6.2 | 5.9 | 98.3 | rc=1 |
| check | `clippy` | PASS | 889.1 | 878.1 | 926.4 | alle 19 Crates ohne Clippy-Fehler (--no-deps) |
| check | `check_tooling` | PASS | 0.2 | 0.0 | 0.0 | cargo-deny, cargo-audit vorhanden |
| check | `deny` | FAIL | 1.7 | 1.7 | 105.8 | rc=1 |
| check | `audit` | FAIL | 0.2 | 0.2 | 30.6 | error: couldn't fetch advisory database: git operation failed: failed to prepare fetch |
| check | `zero_panic_clippy` | PASS | 259.5 | 255.3 | 676.8 | Zero-Panic-Gate fuer alle 19 Crates gruen |
| check | `arch_gate` | PASS | 42.2 | 46.7 | 303.9 |  |
| check | `gate_erasure_gates` | PASS | 2.5 | 2.3 | 16.4 |  |
| check | `gate_no_global_faults` | PASS | 1.3 | 1.1 | 16.4 |  |
| check | `gate_bench_inventory` | PASS | 0.2 | 0.1 | 16.4 |  |
| check | `gate_toml_syntax` | PASS | 0.2 | 0.1 | 16.4 |  |
| check | `gate_docs_consistency` | PASS | 6.3 | 4.2 | 30.6 |  |
| check | `gate_workspace_map` | PASS | 0.4 | 0.3 | 30.5 |  |
| check | `gate_git_hygiene` | PASS | 0.4 | 0.3 | 16.4 |  |
| check | `gate_release_ohne_fault` | PASS | 431.2 | 428.9 | 1260.6 |  |
| check | `store_fault_injection` | PASS | 606.8 | 922.6 | 1038.0 |  |
| check | `fsync_syscall_check` | PASS | 38.3 | 0.0 | 0.0 | 11299 Sync-Syscalls, fsync/fdatasync-Median 2032.0 us (Wanduhrzeit, inklusive strace-Overhead) |
| stress | `stress__store` | FAIL | 10445.6 | 6264.0 | 2121.9 | 1108 Tests, 0 rot, 29 flaky, 58 Hang/Timeout/Crash, 7 Laeufe [nextest], Features ['fault-injection', 'test-hooks'], 5 Lauf/Laeufe mit Exit-C |
| stress | `stress__engine` | FAIL | 3600.3 | 3547.3 | 1572.4 | Build der Tests fehlgeschlagen: Timeout/unbekannt |
| stress | `stress__vector` | FAIL | 1696.9 | 1610.2 | 504.5 | 189 Tests, 2 rot, 0 flaky, 2 Hang/Timeout/Crash, 7 Laeufe [nextest], 1 Lauf/Laeufe mit Exit-Code != 0 (Log) |
| stress | `stress__simd` | PASS | 274.0 | 273.3 | 311.6 | 116 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__sys` | PASS | 146.0 | 148.2 | 331.5 | 91 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__text` | PASS | 113.4 | 112.2 | 428.0 | 112 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__types` | PASS | 136.5 | 138.7 | 474.7 | 261 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__ports` | PASS | 149.6 | 149.8 | 451.7 | 77 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__crypto` | FAIL | 1253.6 | 1374.6 | 694.5 | 165 Tests, 0 rot, 1 flaky, 2 Hang/Timeout/Crash, 7 Laeufe [nextest], 1 Lauf/Laeufe mit Exit-Code != 0 (Log) |
| stress | `stress__ingest` | PASS | 1837.6 | 1845.3 | 553.6 | 183 Tests, 0 rot, 0 flaky, 0 Hang/Timeout/Crash, 7 Laeufe [nextest] |
| stress | `stress__mcp` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__cli` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__testkit` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__infer-http` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__contextra` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__arch-tests` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__bench` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__e2e` | PENDING | 0.0 | 0.0 | 0.0 |  |
| stress | `stress__storebench` | PENDING | 0.0 | 0.0 | 0.0 |  |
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
| harness | `harness_scale__10000` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__20000x768` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__100000` | PENDING | 0.0 | 0.0 | 0.0 |  |
| harness | `harness_scale__1000000` | PENDING | 0.0 | 0.0 | 0.0 |  |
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
