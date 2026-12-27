# Contextra Verifikations- & Audit-Bericht (`bench_verify.py`)

- Commit: `31ed557d9` | Profil: `laptop` | Suites: `static,fsync` | Dauer: `16.2 min`
- Host: Linux-7.3.9-5-liquorix-amd64-x86_64-with-glibc2.41 | 8 CPUs | 9.7 GiB RAM | Stress-Runner: `nextest` | Fast-Build: `True`

## Schritte

| Gruppe | Schritt | Status | Sek | RSS MiB | Detail |
|---|---|---|---:|---:|---|
| static | `unsafe_inventar` | FAIL | 0.1 | 0.0 | 357 unsafe in 3 Crates: simd=244, sys=89, arch-tests=24 \| verboten ausserhalb Unsafe-Inseln: arch-tests=24 |
| static | `panic_flaeche` | PASS | 0.2 | 0.0 | 1795 Panic-Stellen im Nicht-Test-Code |
| static | `bench_inventory_gate` | PASS | 0.2 | 16.6 | ok |
| static | `erasure_gates` | PASS | 2.3 | 16.9 | ok |
| static | `fmt` | FAIL | 6.3 | 93.3 | rc=1 |
| static | `deny` | PASS | 1.9 | 126.5 | ok |
| static | `audit` | PASS | 2.3 | 104.4 | ok |
| static | `clippy__contextra` | PASS | 192.0 | 638.5 | ok |
| static | `clippy__arch-tests` | PASS | 15.6 | 286.7 | ok |
| static | `clippy__bench` | PASS | 97.2 | 650.1 | ok |
| static | `clippy__cli` | PASS | 64.4 | 642.7 | ok |
| static | `clippy__crypto` | PASS | 45.5 | 419.7 | ok |
| static | `clippy__e2e` | PASS | 10.0 | 282.9 | ok |
| static | `clippy__engine` | PASS | 79.9 | 647.9 | ok |
| static | `clippy__infer-http` | PASS | 57.7 | 425.8 | ok |
| static | `clippy__ingest` | PASS | 63.5 | 459.9 | ok |
| static | `clippy__mcp` | PASS | 55.9 | 654.7 | ok |
| static | `clippy__ports` | PASS | 19.3 | 345.6 | ok |
| static | `clippy__simd` | PASS | 37.0 | 411.4 | ok |
| static | `clippy__store` | PASS | 90.7 | 897.3 | ok |
| static | `clippy__sys` | PASS | 14.0 | 314.3 | ok |
| static | `clippy__testkit` | PASS | 15.3 | 360.4 | ok |
| static | `clippy__text` | PASS | 7.5 | 293.1 | ok |
| static | `clippy__types` | PASS | 16.2 | 395.3 | ok |
| static | `clippy__vector` | PASS | 28.3 | 358.1 | ok |
| static | `clippy__storebench` | PASS | 46.4 | 473.8 | ok |

## Per-Crate Clippy (`--no-deps`)

| Crate | Status | Fehler | Sek | Detail |
|---|---|---:|---:|---|
| `contextra` | PASS | 0 | 192.0 | ok |
| `arch-tests` | PASS | 0 | 15.6 | ok |
| `bench` | PASS | 0 | 97.2 | ok |
| `cli` | PASS | 0 | 64.4 | ok |
| `crypto` | PASS | 0 | 45.5 | ok |
| `e2e` | PASS | 0 | 10.0 | ok |
| `engine` | PASS | 0 | 79.9 | ok |
| `infer-http` | PASS | 0 | 57.7 | ok |
| `ingest` | PASS | 0 | 63.5 | ok |
| `mcp` | PASS | 0 | 55.9 | ok |
| `ports` | PASS | 0 | 19.3 | ok |
| `simd` | PASS | 0 | 37.0 | ok |
| `store` | PASS | 0 | 90.7 | ok |
| `sys` | PASS | 0 | 14.0 | ok |
| `testkit` | PASS | 0 | 15.3 | ok |
| `text` | PASS | 0 | 7.5 | ok |
| `types` | PASS | 0 | 16.2 | ok |
| `vector` | PASS | 0 | 28.3 | ok |
| `storebench` | PASS | 0 | 46.4 | ok |
