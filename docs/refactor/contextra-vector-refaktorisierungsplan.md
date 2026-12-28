> **Veraltet, nicht als Anleitung verwenden (2026-12-28).** Der Plan beschreibt einen älteren Stand. Die geprüften Teile sind auf `wt/rf-vector` umgesetzt (ungeprüft, siehe „Übergabe 2026-12-28“ in der Wurzel-`BACKLOG.md`); offene Arbeit steht nur in den Backlogs. `B-383` bis `B-389` gibt es in keinem Backlog. Nicht als toter Code löschen: `f32_to_usize` (`adaptive-ef`), `ram_entry_point` (Teil des Cache-Formats), `FilteredIndex` (zweite Implementierung ist die exakte Vergleichssuche der Tests). `raw_vector` erst entfernen, wenn `compact_zeroize` die SQ8-Codes mit Positivkontrolle prüft: Das ist ein Löschnachweis.

# Refaktorisierungsplan `contextra-vector`

Stand: 2026-12-28, Basis-Commit `d407dcabf`. Entspricht `B-383` bis `B-389` im Crate-`BACKLOG.md`.

## Befunde

| Befund | Beleg | Aufgabe |
| --- | --- | --- |
| Testbau und `clippy --all-targets` sind rot (`unreachable_pub`) | ausgeführt | `B-383` |
| `B-350` wartet laut Backlog auf `B-717`, die Engine nutzt aber schon `store_raw = false` | `apply/views.rs` | `B-350` |
| Benchmark misst mit `store_raw: true`, also nicht den Produktionsmodus | `ann_benchmarks.rs` | `B-387` |
| Ungenutzte Typen, Funktionen und Fehlervarianten | Compiler-Probe und Textsuche | `B-384`, `B-385` |
| Verweise auf das nicht vorhandene Modul `compat` | `error.rs`, `types.rs` | `B-384` |
| Loom-Test des Crates läuft nicht in der CI (lokal 2/2 grün) | `ci.yml` | `B-388` |
| `adaptive-ef`: Löschzähler wird in Produktion nie erhöht | Code gelesen, nicht ausgeführt | `B-389` |

**Nicht geprüft:** Recall, RAM-Verbrauch und Laufzeit. Die Tests liefen im Debug-Profil mit abgeschaltetem Lint `unreachable_pub` und waren grün. Ignorierte Tests liefen nicht. Vor jedem Löschen die Aufrufer erneut prüfen.

## Zielbild

Ein Produktionspfad: `VectorWriter`/`VectorReader` über SQ8-`FlatIndex` (besitzt die Codes), unveränderliche Segmente (besitzen nur Topologie), Nachbewertung über `RescoreReader`. Keine zweite Vektorhaltung, keine zweite Quantisierung.

| Komponente | Soll-Zuständigkeit | Änderung |
| --- | --- | --- |
| `flat` | Codes, exakter Scan, Ranking | `flat/{pages,sq8,search,rescore}.rs`; `raw`/`store_raw` entfällt |
| `hnsw` | Topologie, Aufbau, Traversierung | nur `VectorData::Shared`; crate-intern |
| `segmented_hnsw` | Segmente, Merge-Planung | übernimmt `BuildJob` und `carry_segments` aus `index.rs` |
| `index` | Fassade Writer/Reader | `index/{config,view,writer,calibrate,request}.rs` |
| `distance` | Validierung, kanonische Distanz | ungenutzte Wrapper raus, SIMD nur über `contextra-simd` |
| `codec`, `cache_codec` | Nutzlast des `IndexCache` | bleibt; Fuzz-Ziel `B-382` |
| `publish`, `stop`, `build_pool`, `error` | wie heute | nur ungenutzte Fehlervarianten entfernen |
| `quantize`, `acorn` | entfallen | ACORN-Suche bleibt in `hnsw/acorn_filtered.rs` |
| `quantize_rabitq`, `adaptive_ef` | Opt-in, Ziel 1.2 (`D-200`) | unverändert; `B-354`, `B-389` |

## W0: Gates (zuerst)

`B-383`: `pub` in Testmodulen auf `pub(crate)` setzen, danach beide `clippy`-Läufe und Tests. `B-388`.

## W1: Toter Code (`B-384`, ein Commit je Punkt)

Vor jedem Löschen Aufrufer in `engine`, Benches, Fuzz und Tests prüfen.
- Verweise auf nicht vorhandenes `crate::compat` / `ports-compat` in `error.rs` und `types.rs`; der Pfad `src/compat/erasure.rs` in `tools/checks/erasure_gates.py` (außerhalb des Crates, Koordinator).
- `VectorIndexStats`, `TOMBSTONE_BIT`, `casting::f32_to_usize`, `CosineSimilarityPartsU8`, `HnswConfig::max_elements`.
- `VectorError::{Poisoned, GraphRepairFailed, NodeNotFound, Concurrency, NotFound, Limit}`: in `vector` und `engine` ohne Treffer.
- `committed_tx`/`tx_id` (Aufrufer übergeben immer 1), `validation_error` samt veraltetem Test-`new`, `ram_entry_point` (Doppel von `entry_point`, Gleichheit vorher im Test belegen).
- 43 eingecheckte Dateien unter `target-vec/` mit `git rm -r`.
- `proptest_distance_quantize` läuft doppelt (`[[test]]` und `integration.rs`): `[[test]]` streichen.

## W2: Parallelpfade (`B-385`)

- `ScalarQuantizer` samt `quantize/` (rund 1.200 Zeilen mit Tests) und `sq8_bench`; vorher prüfen, welche Tests ihn als Orakel nutzen, und deren Zusage auf `flat` übertragen.
- `FilteredIndex`/`AcornError`: Trait mit nur einer Implementierung; Tests auf `search_acorn_into` umstellen. `D-186` nennt das Trait, also Entscheidung im selben Commit nachziehen.
- `HnswIndex`, `HnswConfig`, `hnsw`, `distance` auf `pub(crate)`, soweit Benches es zulassen (`hnsw_bench`, `distance_bench` nutzen Teile). Klasse A verlangt einen kopierbaren Baustein: die öffentliche Fassade bleibt `VectorWriter`/`VectorReader`/`VectorIndex`.
- `lib.rs`: `extern crate self` und `#[path]` auf `tests/support` entfernen, wenn kein Unit-Test sie mehr braucht; Lint-Block mit `[workspace.lints]` abgleichen.

## W3: `f32` entfernen (`B-387`, `B-350`, `B-356`)

Die Blocker sind erfüllt: `engine` setzt `store_raw = false` (`apply/views.rs`), `DR2-07` und `B-545` sind erledigt.
1. Baseline: Recall@10 und RAM im SQ8-Modus, echte Embeddings.
2. Tests und Benches auf SQ8 mit `RescoreReader` umstellen.
3. `store_raw`, `Page::raw`, `VectorData::F32`, `raw_vector`, den `raw`-Zweig in `compact_into` und `insert_unbounded` streichen; `calibrate_ef` und `BuildJob` prüfen.
Gate: Recall-Verlust höchstens 0,01 mit Nachbewertung, `tests/sq8_only.rs`, `recall_gate`, `compact_zeroize`, `EXP-4`-Digests unverändert.

## W4: Struktur (`B-386`, Verschiebungen getrennt von Änderungen)

- Teilung nach Tabelle; `file_size_baseline.txt` dabei senken.
- Danach messen: Segmente sind nach Veröffentlichung unveränderlich. `write_mutex`, `layout_lock` und die `RwLock`s um Knoten und Arena können durch Builder (`&mut`) und eingefrorenes Segment ersetzt werden. `remap_slots` arbeitet schon auf einer Kopie. Vorher Zeroize-Zusage (`INV-VEC-ZEROIZE-1`) und Batch-Aufbau prüfen. Nur übernehmen, wenn `hnsw_bench` und `hnsw_alloc` nicht schlechter werden.

## WIP-Grenze

W0 und W1 sind klein und laufen neben `8R`. W3 und W4 sind große Umbauten und warten nach der WIP-Regel auf ihren Platz.

## Widersprüche außerhalb des Crates

`docs/OFFENE_BEFUNDE_UND_BENCHMARKS.md`: F-07 sagt, die Produktion halte `f32` und SQ8 doppelt, und an anderer Stelle, `SegmentedHnswCell` sei nicht verdrahtet; beides passt nicht zum Code (`SegmentedHnswCell` gibt es nicht mehr). Wurzel-`BACKLOG.md`, `DR2-06`: „`store_raw` steht noch auf `true`" gilt nur für den Bibliotheksstandard.
