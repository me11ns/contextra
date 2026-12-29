# Backlog: `contextra-text`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-text --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-text`).
- **Änderungen wirken auf:** `engine`.
- **Neue Kennungen:** `B-400` bis `B-449`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-411` | P3 | `k1` ist auf 1,2 vereinheitlicht (SPEC an den Code angeglichen). `de_mini` unterscheidet 1,2 und 1,5 nicht (beide nDCG@10 0,9839, Recall@10 0,985, 0 von 50 Fragen verschieden): Der Korpus ist gesättigt. Offen: Messung auf einem schweren Korpus mit langen Dokumenten (GermanQuAD oder deutsche BEIR-Daten, `tools/bench/eval_germanquad.py`, hier nicht geladen), auch für `b`. | Korpus | `D-179` | Verifiziert |
| `B-412` | P2 | `Micro` ohne Postings im RAM: `TextTail` und `SegmentPostings` halten alle Listen im Speicher, ein blockweises Lesen über `KvRead` gibt es nicht. Erst mit Messung auf dem Zielprofil entscheiden. | Messung | `SPEC-IMPL-DR2` §2.4 | Statisch geprüft |
| `B-417` | P3 | `search.rs:search_stoppable`: Der Merge kostet Kandidaten × Terme; `analyze_query` lässt bis 100.000 Terme zu. Heap-Merge (Summanden weiter in Term-Reihenfolge) erst mit Messung an `tail_search_30k`. | Messung | `D-204` | Statisch geprüft |
| `B-419` | P3 | `analyzer_fingerprint` (`analyzer/fingerprint.rs`) hasht `legal_de` und `medical_de` auch bei abgeschalteten Domains. Nur Aktives zu hashen ändert den Abdruck der Voreinstellung einmal. Bewusst nicht gebaut (2026-12-29): Die Segmentkette ist am HEAD weiter offen (`segments.rs:ChainBase::from_manifest` hängt Deltas an die alte Kette, `csg2.rs:ViewAccumulator` meldet dann keinen Abdruck), also baute jeder Bestand bei jedem Öffnen neu und behielte die alten Terme in den Segmenten. Erst nach diesem Store-Fix, zusammen mit `B-421`. | Segmentkette | `B-403` | Statisch geprüft |
| `B-421` | P3 | Vokabulare (mit `B-419` zu entscheiden): Die Engine schaltet `DomainSet` nie ein, `domain-vocabs` baut sie nur ein. Viele Einträge in `data/legal_de.txt` und `medical_de.txt` wirken mechanisch kombiniert (Stamm plus Suffix, etwa `abfindunghaft`); die im Kopf genannten Quellen und Lizenzen sind nicht belegt. Vor dem Einschalten Herkunft klären, Listen bereinigen und den Nutzen auf `de_mini` und Fachfällen messen. | Messung, Herkunft | `SPEC` §2.3 | Statisch geprüft |
| `B-422` | P4 | Rest des Refaktorisierungsplans, ohne Verhaltensgewinn oder ohne Messung nicht gebaut: `TextView` (Segment plus Tail, `remap` über `String`-Listen) ins Text-Crate und `IndexCache` anschließen (`B-43e`; nach dem Store-Umbau, ein großer Umbau gleichzeitig). `from_decoded` kopiert die Listen des Cache-Decoders um (erst mit Messung an `segment_from_decoded_20k`). `TextTailLimits`/`approx_bytes`: Die Engine setzt beide Grenzen auf Maximum, Rückstau fehlt. `splitter_limit_hits` liest nur ein Test (als Metrik anschließen). `search_stoppable` die Dokumentlänge nur einmal je Slot suchen: versucht und zurückgenommen, `search_gleicht_referenz_bitgenau` wurde rot (Slot in mehreren Quellen). Modulumbenennung `analysis/`, `index/` verworfen: bricht Importe ohne Nutzen. | `engine`, Messung | `D-204` | Statisch geprüft |

## Spezifikationen

## Übergabe 2026-12-29 (`wt/text-rest`)

- **Fertig und geprüft:** `analyzer.rs` in `analyzer/{fingerprint,identifier,lexicon,paragraph}.rs` geteilt, eine Umlautregel (`morphology/stopwords.rs:faltung`). `cargo test -p contextra-text --locked` mit und ohne `--no-default-features` grün, Clippy `-D warnings` grün. `B-420` (Engine, `apply/views.rs:insert_analysis`): roter Test, Fix, `cargo test -p contextra-engine --locked --lib apply::` 34 grün.
- **Ungeprüft:** `cargo clippy -p contextra-engine --all-targets --locked -- -D warnings` (abgebrochen).
- **Offen:** `B-419` erst nach dem Store-Fix der Segmentkette; `B-421`, `B-422`.

## Übergaben an andere Crates

- **`contextra-engine`:** `analyzer_fingerprint(&cfg)` und `search_stoppable` sind verdrahtet. Offen bleibt die Prüfung/Neubau-Strategie beim Öffnen alter Textindizes (`B-43e`/`B-713`); wegen `ANALYZER_VERSION = 5` müssen sie neu gebaut werden.
- **`contextra-store` / `contextra-engine`:** Ein Bestand mit älterem Abdruck wird beim Öffnen richtig erkannt und aus den Chunk-Texten neu gebaut (`apply/mod.rs:restore`). Die alte Segmentkette bleibt aber stehen: `lsm/ops/compaction.rs:ChainBase::from_manifest` hängt nur Deltas an, `csg2.rs:ViewAccumulator` meldet für gemischte Ketten dauerhaft keinen Abdruck. Folge: Neuaufbau bei jedem Öffnen, und die Terme alter Analyse bleiben bis zur Löschung in den Segmenten. Nötig wäre eine neue Kette aus dem Vollstand nach Abweichung. Statisch geprüft, nicht gemessen.

## Wissen für Änderungen

**Engine-Verdrahtung des Index-Caches (`B-43e`, `DR2-09`, noch ohne Aufrufer):**

- Schreiben: `TextView::freeze(|_| true)`, `encode_text_cache(&meta, analyzer_fingerprint(&cfg), &postings, &doc_lengths)`, dann `IndexCache::store(name, meta, &bytes)`; `meta.fingerprint` = BLAKE3 über Store, Mandant, Collection, Generation, Modell, Dimension.
- Laden: `IndexCache::load`, dann `decode_text_cache(&meta, analyzer_fingerprint(&cfg), &bytes) -> Result<SegmentPostings, CacheMiss>` mit dem **erwarteten** Datenstand; `CacheMiss` = protokollieren und aus dem Store bauen.
- Löschen: `IndexCache::invalidate(name)` vor der Erfolgsmeldung; die Terme stehen im Klartext darin. Ablauf: `docs/SPEC-IMPL-DR2.md` §4.0.
- Neue Kante `contextra-text -> contextra-ports` (`capabilities.toml`). Geprüft: `cargo test -p contextra-text --locked --lib cache_codec`.

- **Umfang seit `B-405`:** nur Analyse (`analyzer`, `morphology`, `domain`), Postings (`tail`) und Bewertung (`search`). Synchron, ohne I/O; aus `contextra-ports` nur der Nutzlastkopf des Index-Caches; das Gate `tests/arch/tests/text_kern.rs` hält `async` und `tokio` fern. Der alte Speicherpfad (`InvertedIndex`, `Bm25Scorer`, `MemoryTextIndex`, WAND, `PL\x02`-Listen, alter Tokenizer) ist entfernt.
- **Kein Block-Max-WAND, kein BM25F** (`SPEC` §8): `df`/`avgdl` gelten nur über `allowed`, jede Posting-Liste der Anfrage wird ohnehin ganz gelesen.
- `search` nimmt `k` bis `LOCAL_MAX_SEARCH_K` (10.000), weil die Engine Fusionsfenster abfragt (`B-409`).
- Zerleger: ein DP (`fill_dp`) für ASCII und Umlaute; `tests/golden/compounds_de_umlaut.tsv` pinnt den Umlautpfad (Ist-Stand, keine linguistische Aussage). `TextTail` und `SegmentPostings` teilen `freeze_postings`, `remove_postings` und `cursor`.
- Unabhängige BM25-Referenz: `tests/bm25_referenz.rs`; Güte auf `benchmarks/data/de_mini`: `tests/de_mini_qualitaet.rs`. `tests/alloc_profiler.rs` stellt den zählenden Allokator für `tail_search.rs`.
- Kennungen (`ERR-4021`, `base_link`, `/arm/joint`) bleiben als ganzes Token und werden zusätzlich zerlegt (`B-404`; aktuell `ANALYZER_VERSION = 5`). Jede weitere Änderung der Termbildung hebt die Version an und schreibt den Golden-Abdruck in `tests/analyzer_golden.rs` neu fest.
- `search_stoppable` prüft `should_stop` alle `DEADLINE_CHECK_STRIDE` (64) Kandidaten (`D-204`).
- Ändert sich die Analyse, muss sich `analyzer_fingerprint()` ändern, sonst nutzt die Engine veraltete Textindex-Dateien.
- `domain-vocabs` (`legal_de`, `medical_de`) ist optionales Feature (`D-195`).
- Schnittstellen: `python3 tools/ctx.py kontext -c text --ebene api`. Das Fuzz-Ziel `fuzz_bm25_tokenize` prüft `analyze_query` (seit `B-405` nicht gebaut, Ungeprüft).
- Prüflauf 2026-12-26 (`0c9f74b0a`, `7a414d25f`, `f9135ac06`): `B-413` bis `B-416` und `B-418` behoben (je Ebene ein Gliederungsteil je `§`, IBAN höchstens 34 Zeichen, `k1` höchstens 1e6, kein Term ohne Posting, Tests auch ohne `domain-vocabs`). Zeilenabdeckung (`cargo llvm-cov -p contextra-text`) 96,12 % vorher, 97,46 % nachher.
- Nicht abgedeckt und so belassen: `encode_text_cache` über `MAX_INDEX_CACHE_BYTES` (bräuchte 256 MiB Testdaten); der Rest sind vor allem defensive `get`-Zweige in `compound_splitter.rs`, `trie.rs` und `domain/mod.rs` sowie die Fehlerzweige der Referenzsuche im Testmodul von `search.rs`.
