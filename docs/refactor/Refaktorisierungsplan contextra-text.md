> **Veraltet, nicht als Anleitung verwenden (2026-12-28).** Der Plan beschreibt einen älteren Stand. Die geprüften Teile sind auf `wt/rf-text` umgesetzt (ungeprüft, siehe „Übergabe 2026-12-28“ in der Wurzel-`BACKLOG.md`); offene Arbeit steht nur in den Backlogs. `B-419` und `B-420` sind dort für andere Befunde vergeben. Drei Integrationstests (`domain_compound_integration`, `domain_vocab_quality`, `analyzer_golden`) greifen auf `morphology/` zu; `pub(crate)` erst nach deren Umstellung.

# Refaktorisierungsplan contextra-text

28\. Dez. 2026 · @kiki

## Kurzfassung

`contextra-text` ist im Kern gesund: synchron, ohne `unsafe`, alle Tests grün. Der größte Ballast liegt in den Fachvokabularen, in ungenutzter öffentlicher API und in veralteten Planungstexten.

- **Fachvokabulare:** Die Engine schaltet sie nie ein. Sie fließen trotzdem in den Analyzer-Fingerabdruck ein, und viele Einträge wirken mechanisch erzeugt.
- **Dead Code:** Etwa ein Dutzend öffentliche Symbole hat keinen Produktaufrufer. `#![deny(dead_code)]` erkennt `pub`-Elemente nicht.
- **Effizienz:** Die Analyse braucht 1.024 Allokationen für 88 Wörter.
- **Reihenfolge:** Erst löschen und Doku korrigieren, dann umbauen. Alles, was den Fingerabdruck ändert, wartet auf den Fix der Textsegmentkette in `contextra-store`.

## Ist-Zustand

Stand `d407dcabf`. Produktiv nutzt `contextra-engine` das Crate; `tools/storebench` nutzt nur den Analyzer.

| Bestandteil | Zeilen (gesamt, inkl. Kommentare) | Aufgabe |
| --- | --- | --- |
| `tail.rs` | 582 | Postings im RAM und aus Segmenten |
| `analyzer.rs` | 556 | Termbildung, Kennungen, IBAN, Paragrafen, Fingerabdruck |
| `morphology/` ohne Tests | rund 830 | Komposita-Zerleger, Trie, Umlautfaltung |
| `search.rs` | 479 | BM25 samt Referenzsuche im Testmodul |
| `cache_codec.rs` | 258 | Nutzlast für `IndexCache` (noch ohne Aufrufer) |
| `domain/` | rund 290 | Zwei Fachvokabulare |
| Wortlisten | rund 12.900 | `legal_de`, `medical_de`, `german_words` |

## Dead Code

Geprüft per Textsuche über `crates`, `tools`, `tests` und `benchmarks`. „Kein Produktaufrufer“ heißt: nur Definition, Doku oder Tests.

| Symbol | Befund | Empfehlung |
| --- | --- | --- |
| `get_german_stopwords` | Nur eigene Tests; der Analyzer führt eine zweite Liste `STOPWORDS_DE` | Löschen |
| `GermanCompoundSplitter::with_dictionary`, `extend_vocabulary`, `new_with_all_domains`, `with_max_depth`, `max_depth`, `min_component_len` | Kein Produktaufrufer | Löschen oder `pub(crate)` |
| Trait `MorphologicalTokenizer` | Nur eine Implementierung; widerspricht der Trait-Regel in `CLAUDE.md` | Durch Methoden ersetzen |
| `FlatTrie` (`pub`), `contains`, `starts_with` | Extern ungenutzt, die zwei Methoden nur in Tests | `pub(crate)`, Methoden löschen |
| `get_legal_*`, `get_medical_*`, `LEGAL_*`, `MEDICAL_*` | Zweiter und dritter Zugang zu denselben Listen, „für Abwärtskompatibilität“ der Tests | Löschen, Tests auf den Trait umstellen |
| `TextTail::from_frozen` | Nur eigene Tests; die Engine nutzt `SegmentPostings::from_decoded` | Löschen samt Tests und README-Absatz |
| `splitter_limit_hits` | Nur Tests lesen den Zähler | Als Metrik anschließen oder löschen |
| `TextTailLimits`, `approx_bytes` | Die Engine setzt beide Grenzen auf den Maximalwert | Rückstau verdrahten oder Buchführung entfernen |

**Nicht löschen:** `encode_text_cache` und `decode_text_cache` haben noch keinen Aufrufer, sind aber für `B-43e` eingeplant.

Schätzung für die Code-Löschungen: rund 250 Produktionszeilen. Dazu kommen die `ANCHOR`-Marken und der alte `STAND`-Kopf in `morphology.rs`.

## Widersprüche

Nach der Rangfolge in `CLAUDE.md` gilt die SPEC vor den übrigen Dokumenten. Bei Nr. 1 ist zu entscheiden, ob Code oder SPEC angepasst wird.

| Nr. | Aussage | Tatsächlicher Stand |
| --- | --- | --- |
| 1 | SPEC: `domain-vocabs` ist in CLI und MCP standardmäßig an | Das Feature wird gebaut, aber die Engine nutzt `DomainSet::default()` (beide aus); kein anderer Aufrufer setzt es |
| 2 | `SPEC-IMPL-DR2` §2.4, `SPEC-IMPL-8R` §8.4: `futures` und `async fn` entfernen, `wand`, `PL\x02`-Listen für `Micro` | Der Altpfad ist mit `B-405` entfernt; in `src/` kein `async`, `await`, `tokio`, `futures` |
| 3 | `GLOSSAR.md`: Volltextsuche mit WAND, Status „Ist“ | Es gibt kein WAND; SPEC schließt es aus |
| 4 | `SPEC-IMPL-DR2` §4.1: Fingerabdruck im Dateikopf als `u64` | Codec schreibt 16 Byte, die Engine kürzt auf `u64` |
| 5 | README: `from_frozen` dient dem Neuaufbau (`B-26`) | Kein Aufrufer; `B-26` bezeichnet im Engine-Backlog den Wechsel des Embedding-Modells |
| 6 | `from_frozen` ist für `CSG2`-Segmente beschrieben | `Single-Truth-8R` entfernt `CSG2` |
| 7 | Engine-Backlog nennt `contextra-text/src/tokenizer.rs` | Die Datei existiert nicht |
| 8 | Kopf der Vokabulardateien nennt amtliche und offene Terminologie als Quelle | Einträge wie `abfindunghaft` oder `patientenaktefrei` wirken mechanisch kombiniert; Herkunft und Lizenz prüfen |

## Effizienz und Design

### Analyzer

- **Allokationen:** Gemessen 1.024 je Aufruf bei 88 Wörtern und 140 Termen. `normalize_umlauts` erzeugt über `to_lowercase` und vier `replace` mehrere Zwischenstrings, auch bei bereits kleingeschriebener Eingabe. Ein Durchlauf in einen wiederverwendeten Puffer behebt das.
- **Doppelte Faltung:** `NormMap` im Zerleger bildet dieselbe Umlautregel ein zweites Mal ab.
- **Zwei DP-Pfade:** ASCII und Nicht-ASCII duplizieren die Zerlegung. Ein gemeinsamer Pfad ist nur sinnvoll, wenn `analyze_de_chunk` nicht langsamer wird.

### Suche und Postings

- `search_stoppable` fragt `doc_len` je Term und Slot ab, bei Segmenten per Binärsuche. Einmal je Slot genügt.
- `TextTail` und `SegmentPostings` duplizieren `freeze`, `remove`, `postings` und `doc_len`. Ein gemeinsamer Postings-Speicher beseitigt das.
- Beim Laden aus dem Cache werden Listen erst als `(String, Vec<(ChunkSlot, u32)>)` gebaut und dann umkopiert. `from_decoded` sollte die Daten übernehmen.
- Der Merge über Kandidaten × Terme (`B-417`) bleibt, bis eine Messung den Bedarf zeigt.

### Schnitt zur Engine

Die Engine verschmilzt Segment und Tail selbst (`TextView`): Statistik, `freeze` und `remap`, Letzteres mit Umweg über `String`-Listen. Diese Logik gehört ins Text-Crate.

⚠️ Zu prüfen: `TextView::insert_analysis` fragt nur den Tail, nicht das Segment. Käme ein Slot in beide, zählte `total_stats` ihn doppelt. Ob das beim WAL-Replay erreichbar ist, ist nicht belegt; zuerst einen Test schreiben.

### Vokabulare und Fingerabdruck

- `analyzer_fingerprint` hasht beide Vokabulare auch dann, wenn sie aus sind. Jede Änderung erzwingt so einen Neuaufbau aller Textindizes.
- Versuch an einer Kopie: Ohne Einträge aus Stamm plus Suffix fielen 4.150 von 4.648 Zeilen (Recht) und 5.019 von 6.989 (Medizin) weg.
- Danach schlugen 5 Tests fehl: drei Mindestgrößen, der Fingerabdruck und ein Medizin-Zerlegungstest. Die Filterregel ist grob, die Zahlen sind eine Obergrenze.

## Zielarchitektur

Vier Komponenten mit je einer Aufgabe, ohne neue Crates, Traits oder Features.

| Modul | Verantwortung | Inhalt |
| --- | --- | --- |
| `analysis/` | Text zu Termen | `mod.rs` (Ablauf, Konfiguration), `identifier.rs` (Kennungen, IBAN), `paragraph.rs`, `fold.rs` (die einzige Umlautregel), `fingerprint.rs` |
| `morphology/` | Komposita zerlegen | `splitter.rs`, `trie.rs`, `lexicon.rs` (Stoppwörter, Vokabulare); alles `pub(crate)` |
| `index/` | Postings halten | `postings.rs` (gemeinsamer Speicher), `tail.rs`, `segment.rs`, `view.rs` (Segment plus Tail), `cache_codec.rs` |
| `search.rs` | BM25 | unverändert; Referenzsuche wandert in eine eigene Testdatei |

**Öffentliche API:** `analyze`, `analyze_query`, `analyzer_fingerprint`, die Konfigurationstypen, `TextView` mit Cursor, `search`, `search_stoppable`, Cache-Codec und Fehlertyp. Alles andere wird intern. `PostingSource` bleibt, weil es zwei Implementierungen hat.

## Umsetzungsplan

Jede Phase ist ein eigener Commit oder eine kurze Commit-Folge. Die Kennungen sind Vorschläge aus dem Bereich `B-400` bis `B-449`.

| Phase | Arbeit | Fertig, wenn | Terme ändern sich |
| --- | --- | --- | --- |
| 0 · Absichern (`B-419`) | Baseline mit Rust 1.89 für `analyze_de_chunk`, `tail_search_30k`, `segment_from_decoded_20k`; Test zur Doppelzählung in der Engine | Werte im Backlog, Test grün oder Fehler belegt | Nein |
| 1 · Löschen (`B-420`) | Tabelle „Dead Code“ abarbeiten | Tests mit und ohne `domain-vocabs` grün, Golden unverändert | Nein |
| 2 · Doku (`B-421`) | Widersprüche 2 bis 7 korrigieren | `docs_consistency.py` grün | Nein |
| 3 · Struktur (`B-422`) | `analyzer.rs` teilen, gemeinsamer Postings-Speicher, Sichtbarkeit reduzieren | Reine Umbauten, Golden und BM25-Referenz unverändert | Nein |
| 4 · Leistung (`B-423`) | Faltung ohne Zwischenstrings, `doc_len` einmal je Slot, Laden ohne Umkopieren | Messbar weniger Allokationen, kein Bench langsamer | Nein |
| 5 · Vokabulare (`B-424`) | Entscheiden: einschalten oder abschalten; Listen bereinigen; Fingerabdruck nur über Aktives | Güte auf `de_mini` und Fachfällen gemessen, `ANALYZER_VERSION` 6 | **Ja** |
| 6 · Engine-Schnitt (`B-425`) | `TextView` ins Text-Crate, `IndexCache` anschließen (`B-43e`) | Engine-Tests und Löschmatrix grün | Nein |

**Reihenfolge und Sperren**

- Phasen 1 und 2 können sofort beginnen.
- Phase 5 erst nach dem Fix der Segmentkette in `contextra-store`: Heute bleibt nach einem Wechsel die alte Kette stehen. Folge sind Neuaufbau bei jedem Öffnen und alte Terme auf der Platte bis zur Löschung.
- Phase 5 ändert den Fingerabdruck nur einmal; Listen und Hash-Regel also zusammen ausliefern.
- Phase 6 nach `8R`, wegen der Regel „höchstens ein großer Umbau“.

**Empfehlung zu Phase 5:** Vokabulare bereinigen und erst nach gemessenem Nutzen einschalten. Bis dahin die SPEC-Aussage zur Voreinstellung korrigieren.

**Prüfbefehle je Phase**

```sh
tools/cc/iso.sh cargo test -p contextra-text --locked
tools/cc/iso.sh cargo test -p contextra-text --no-default-features --locked
tools/cc/iso.sh cargo clippy -p contextra-text --all-targets --locked -- -D warnings
```

## Grenzen der Analyse

| Prüfung | Ergebnis |
| --- | --- |
| Tests von `contextra-text` | Verifiziert: 115 grün; ohne `domain-vocabs` 98 grün |
| Toolchain | Rust 1.100.1 statt der gepinnten 1.89.0, die nicht ladbar war |
| `clippy -D warnings` | Ungeprüft: Abbruch an einem Lint in `contextra-types` unter der neueren Version |
| Allokationen | Gemessen mit eigenem Zählprogramm im Release-Build |
| Benchmarks, Fuzzing, Engine- und Workspace-Tests | Nicht ausgeführt |
| Dead Code, Widersprüche | Statisch geprüft per Textsuche; Planungsdokumente in Auszügen gelesen |

Am Repository wurde nichts geändert. Laut `CLAUDE.md` gehört offene Arbeit in `crates/contextra-text/BACKLOG.md`; die Phasen können dorthin übertragen werden.
