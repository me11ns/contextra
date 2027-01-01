# Backlog: `contextra-simd`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-simd --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-simd`).
- **Änderungen wirken auf:** `vector`.
- **Neue Kennungen:** `B-250` bis `B-299`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-250` | P1 | **Rest aus `WS-2` (DR2-03/04 umgesetzt):** (1) AVX-512-Kerne und Norm auf AVX-512-Hardware ausführen (`--features simd-avx512`, `--ignored`); Miri interpretiert die Kerne bereits (siehe Wissen), ersetzt aber weder Hardware noch Codeerzeugung. (2) NEON und `udot` auf aarch64-Hardware oder QEMU ausführen. | Hardware bzw. `qemu-aarch64` | `D-201`, `D-208`, `D-211` | Statisch geprüft |
| `B-254` | P3 | **Rest aus `D-225` F-3** (Blöcke entfernt): `simd_bench` als Kontrolle auf ruhigem Gerät fahren. | messbereites Gerät | `D-225` | Ungeprüft |
| `B-255` | P2 | `kernels/scalar.rs` (`dot_product_u8_scalar`, `euclidean_distance_sq_u8_scalar`, `cosine_similarity_parts_u8_scalar`) und die Reste in `kernels/avx2.rs` addieren `u32` jetzt mit `wrapping_add` (kein Überlauf-Panic ab 66 052 Elementen, modulo 2³² auf allen Befehlssätzen; Test `integer_kernels_wrap_identically_beyond_u32`). Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | `SPEC §4` | Statisch geprüft |
| `B-256` | P2 | `dispatch.rs`: Längenprüfung (`same_len`, `enough_bytes`) und `unsafe`-Aufruf je Kern einmalig in `KernelTable` gebündelt (`Dispatcher` und freie Funktionen delegieren über `with_active`). Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | — | Statisch geprüft |
| `B-257` | P3 | `canonical.rs:canonical_distance_f64` kürzt nun für alle Metriken (inkl. Cosine) auf `min(a.len(), b.len())` (Test `kanonische_distanz_nutzt_nur_den_gemeinsamen_anfang`). Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | — | Statisch geprüft |
| `B-259` | P2 | Einheitlicher Unsafe-Vertrag (`INV-UNSAFE-1`): alle `f32`- und Byte-Kerne (AVX2, AVX-512, NEON) klemmen selbst auf den gemeinsamen Anfang (`min`), einzige Vorbedingung ist das CPU-Merkmal (Test `every_kernel_reads_only_the_common_prefix`). Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | `INV-UNSAFE-1` | Statisch geprüft |
| `B-260` | P3 | Bench `simd_bench` um `search_path_kernels` erweitert (Ganzzahl-Batches, SQ8-Mischkerne, `cosine_similarity_parts_u8`, `validate_and_norm_sq`, kanonischer Pfad). Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | — | Statisch geprüft |
| `B-261` | P3 | Doku in `lib.rs`, `README.md` und `kernels/scalar.rs` korrigiert (Byte-Mindestlänge `4 * a.len()`, `DimensionMismatch`, LaTeX-Formeln) + Vertragstests in `tests/oeffentliche_vertraege.rs`. Übernommen aus `wt/prod-simd` (`bc46df5e2`); zentraler Cargo-Prüflauf ausstehend. | Prüflauf | — | Statisch geprüft |
| `B-262` | P2 | `OPT-SimdSys`: entfernt `normalize_inplace` (ohne Nutzer, `contextra-vector` normalisiert selbst in `distance.rs:l2_normalize_cosine`; ersetzt `B-258`), `SimdError::UnsupportedMetric` (nie erzeugt), Feature `std` samt nie gebauter `not(std)`-Zweige, Alias `SimdPathOverride`; `KernelTable` ist `pub(crate)`. Kerne, Summationsreihenfolge und `unsafe`-Blöcke unverändert. Geprüft: Clippy `-D warnings` für `contextra-simd` und `contextra-sys` mit allen Features (enthält `simd-avx512`) auf dem Host, `contextra-simd` für `aarch64`; Tests `oeffentliche_vertraege`, `edge_cases_tests`, `differential_tests`, `quantized_and_mixed_precision_tests` grün (54). Die Kerne laufen nicht auf Hardware, das bleibt `B-250`. | — | `D-225` | Verifiziert |
| `B-263` | P3 | Ohne Produktnutzer, aber behalten (Ziel 1.0): `batch_dot_u8_i8_x4` und `canonical_dot_u8_i8_i32` (SQ8-Scan, `D-208` §4.1, `B-58`); `dot_product_f32_u8`, `cosine_similarity_parts_f32_u8` (ungenutzte `u8`-Kerne, `D-225` F-3); `Dispatcher` (Testzugang je Befehlssatz). Zu 1.0 verdrahten oder per Entscheidung streichen. | `DR2-05` bis `-11` | `D-208`, `D-225` | Statisch geprüft |

## Wissen für Änderungen

- **Eine Summationsreihenfolge im Skalarkern (`B-253`):** Slice- und Byte-Pfad der `f32`-Distanzen laufen über `kernels/scalar.rs:fold4` (vier Bahnen, Baum `(0+1)+(2+3)`, Rest der Reihe nach). Eine abweichende Schleife bricht die Bit-Gleichheit; Gegenprobe: `CONTEXTRA_SIMD_SCALAR=1` mit `contextra-vector` `bytes`-Tests.

- Eine der Unsafe-Inseln (`INV-UNSAFE-1`): jeder `unsafe`-Block trägt einen `// SAFETY:`-Kommentar.
- **Einheitlicher Kernel-Vertrag (`B-255`, `B-256`, `B-259`):** Die einzige `unsafe`-Vorbedingung jedes Kernels in `KernelTable` ist das geprüfte CPU-Merkmal; jeder Kernel begrenzt seine Speicherzugriffe selbst auf den gemeinsamen Anfang (`min`). Längenprüfungen (`same_len`, `enough_bytes`) und der `unsafe`-Aufruf stehen zentral in `impl KernelTable`. Die `u8`-Ganzzahlkerne summieren einheitlich mit `wrapping_add` modulo 2³².
- Kernels prüfen bewusst nicht auf `NaN`/`Inf`, das sichert `tests/no_finite_check_in_kernels.rs`.
- **Feste Normsumme (`DR2-04`):** `validate_and_norm_sq` rechnet auf allen Befehlssätzen acht Bahnen mit festem Endbaum (Moduldoku `src/validate.rs`), Golden-Digest im Modultest. Die Reihenfolge ist die des früheren AVX2-Pfads. Auf NEON und dem Skalarpfad (vorher vier Bahnen) ändert sich die Norm in den letzten Bits; neu quantisierte Kosinus-Codes können dort von früher geschriebenen abweichen. Gespeicherte Codes bleiben lesbar.
- `dispatch.rs`: Ohne AVX-512BW bleiben die Ganzzahl-Kerne auf AVX2 (Probe `avx512_table_never_skips_an_avx2_kernel`).
- Nicht ausführbare Pfade meldet die Suite als `UNGEPRÜFT` auf stderr; `CONTEXTRA_SIMD_PFLICHT=avx512vnni,neon` macht sie zum Fehler. `avx512_hardware_is_exercised` zählt ohne Hardware als `ignored`.
- AVX-512 ohne Hardware ausführen: `RUSTFLAGS="-C target-feature=+avx2,+fma,+avx512f,+avx512bw,+avx512vnni" tools/cc/iso.sh env TMPDIR=<Ordner außerhalb des Repos> cargo +nightly miri test -p contextra-simd --locked --features simd-avx512 --lib` (Testlauf 384 s am 2027-01-01). Das eigene `TMPDIR` ist nötig, sonst scheitert der Sysroot-Bau am Workspace. Zeigervergleiche zwischen Kernen sind unter Miri ausgenommen.
- Miri kann die aarch64-Kerne interpretieren, außer `vabdq_u8` (`euclidean_distance_sq_u8_neon`) und Inline-Assembler (`udot`).
- Das Gate `tests/arch/tests/safety_kommentare.rs` prüft Funktionszeigertypen `unsafe fn(…)` nicht.
- **`unsafe` nur um Speicherzugriffe (`D-225`, seit Rust 1.87):** Wertbasierte `std::arch`-Intrinsics stehen in `#[target_feature]`-Funktionen ohne `unsafe`; Blöcke bleiben für Zeiger-Loads/-Stores, `get_unchecked` und Aufrufe von `unsafe fn`. `unused_unsafe` ist nicht mehr abgeschaltet. NEON und AVX-512 lassen sich ohne Hardware per `cargo clippy -p contextra-simd --all-features --all-targets [--target aarch64-unknown-linux-gnu]` prüfen.
