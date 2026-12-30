# Contextra – Backlog

Offene Arbeit steht genau einmal (`D-194`): in der `BACKLOG.md` des Crates, das geändert wird. Diese Datei enthält Regeln, Roadmap, Aufträge über mehrere Crates und Verträge. Produkt und Reihenfolge legt [`D-245`](docs/entscheidungen/D-245-versioniertes-gedaechtnis.md) fest: ein eingebettetes, versioniertes Gedächtnis für Agenten und Roboter.

Was jetzt begonnen werden kann: `python3 tools/backlog.py` (ein Crate: `python3 tools/backlog.py contextra-store`).

## Regeln

1. **Auswahl:** höchste Priorität zuerst, nur Einträge ohne offene Einträge unter „Wartet auf“. Eine Kennung, die in keinem Backlog mehr steht, ist erledigt oder gestrichen.
2. **Prioritäten:** P0 Datenverlust, falscher Löscherfolg, Sicht ohne Recht. P1 Stufe 1 und was sie blockiert. P2 Stufe 2 und Pflege mit Nutzen. P3 Stufe 3 und 4 oder Restgrenzen. P4 Pflege oder nur unter einer Bedingung.
3. **Vor der Arbeit** den Befund am Code prüfen. Ist er schon behoben, Zeile entfernen und enden.
4. **Erledigt:** Zeile im selben Commit entfernen, Commit-Nachricht nennt die Kennung. Teilweise erledigt: Zeile auf den Rest kürzen.
5. **Neuer Befund:** in die Datei des Crates, in dem die Ursache liegt, mit Datei, rotem Test und Evidenzklasse. Kennung: nächste freie aus dessen Bereich.
6. **Evidenz:** **Verifiziert**, **Statisch geprüft**, **Soll** oder **Ungeprüft**.
7. **Speicherkern (`D-241`, geändert durch `D-245` Nr. 4):** aufgetaut nur für das, was Stufe 1 braucht; sonst nur Datenverlust, Löschfehler, Sicherung und Entfernen von Code.

## Roadmap (`D-245` Nr. 2)

| Stufe | Aufträge | Fertig, wenn |
| --- | --- | --- |
| **1 Zeitreise** | `B-599a`, `B-599b`, `B-599c`, `B-749f`, `B-749g`, `B-749h`, `B-749i`, `B-749j`, `B-794`; Vergleich `B-1229` | die Fälle A bis D aus `evidence/2026-12-30-zeitreise-31-10/` sind auf `main` prüfende, grüne Tests; Termin 2027-02-28 |
| **2 Gedächtnis** | noch keine: Herkunft (`Observation`, `Origin`), zeitlich gültige Graphkanten, Nachspielen von Entscheidungen, Python-Anbindung; vorher vergleichbare Arbeiten prüfen | ein Beispiel spielt eine Entscheidung mit dem damaligen Wissen nach |
| **3 Sandbox** | noch keine: begrenzte Ausführung auf einem Zweig | Beginn erst, wenn Stufe 2 fertig ist, `B-1231` erledigt ist und ein Anwendungsfall benannt ist |
| **4 KV-Cache** | noch keine: Präfix-Wiederverwendung an einer Inferenz-Engine | Beginn erst, wenn Stufe 2 fertig ist und eine Messung Gewinn gegenüber dem Cache der Engine zeigt |

Offene P0 gehen jeder Stufe vor, auch im ruhenden Server-Code.

## Aufträge

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1213` | P1 | **CI auf `main` grün** (Linux; `P-5`): Dateigrößen-Gate, Windows-Sperrfehler 33, Clippy unter Windows und macOS. Grenzen nicht anheben. Windows und macOS dürfen danach nur mit benanntem Grund `continue-on-error` behalten. | — | `SPEC §10.2` P-5 | Statisch geprüft |
| `B-1212` | P1 | Die Ausnahmen in `tests/arch` (`ALLOWLIST`: Test-Harness und `tokio` als Dev-Dependency) laufen am 2027-04-30 ab, dann ist die CI rot: dauerhaft zulassen oder auflösen. `E29` in `deny.toml` ist erledigt. | — | `D-241` Nr. 2 | Statisch geprüft |
| `B-1200` | P1 | **`CSG2` entfernen** (store, engine, text, vector): `B-536`, `B-537`, `B-557`. Fertig, wenn kein Produktionscode es mehr liest oder schreibt und alle Löschtests grün sind. Danach `docs/SPEC-IMPL-8R.md` löschen. | `B-537`, `B-557` | `D-241` Nr. 3 | Soll |
| `B-1229` | P2 | **Vergleichsmessung gegen SQLite** (`D-245` Nr. 4) über dieselben Aufgaben: Schreiben, `as_of`, Zweig, Neustart; dazu Löschen aller Fassungen. Kein automatischer Ausstieg, die Wahl trifft der Besitzer. Dateien: `tools/storebench/src/**`; Produktionscode unverändert. Vorhanden: SQLite-Backend und Löschkanarie. Vor dem Messen im Löschweg beheben: `VACUUM` je Löschung, FTS5 ohne `secure-delete`, ungeprüftes `wal_checkpoint`. Rot: ein Test `zeitreise_beide_backends_gleich` verlangt für beide Backends dieselben Antworten zu Fall A bis D. Test: `tools/cc/iso.sh cargo test -p storebench --locked zeitreise`. Die Aufgabe Zweig folgt dem Entwurf `B-749i`. | `B-749g`, `B-749h`, `B-749i` | `D-245` Nr. 4 | Soll |
| `B-1221` | P4 | Doku aufräumen: `docs/OFFENE_BEFUNDE_UND_BENCHMARKS.md`, `docs/agents/` und Glossareinträge zu gestrichenen Zielen prüfen, offene Befunde ins Crate-Backlog, Rest löschen. | — | `D-194` | Soll |
| `B-33` | P4 | Windows und macOS für Bibliothek und CLI in der CI, ohne Zusage; Fuzzing und Sanitizer wöchentlich. | `B-1213` | `R-11` | Ungeprüft |
| `B-38` | P4 | `tools/cc/gate.sh` über `tools/cc/iso.sh` leiten, sobald der Speicherbedarf der Workspace-Läufe gemessen ist. | — | `D-194` | Soll |
| `B-49` | P4 | Colab-Lauf (`colab_bench.py`: `kompat`, `bench`) einmal vollständig grün, Befunde in die Crate-Backlogs. Anleitung: `tools/bench/README.md`. | — | `D-194` | Ungeprüft |

## Löschkette

Niveau und Reihenfolge: `D-242`. Kriterien `L-1` bis `L-10`: `SPEC §9.2.1`. Neue Härtung nur für einen belegten Fehler; vorhandene Tests werden nicht schwächer.

**Beim Ändern beachten:** Reihenfolge Lesesperre dauerhaft → Hold prüfen → Schlüssel widerrufen → `MANIFEST`-Epoche → alten Schlüsselplatz überschreiben → physisch bereinigen → Siegel → `Completed` → Beleg. Schlüsselwiderruf allein ist nie `Purged`. Ein Entfernen ohne gesichertes Verzeichnis verhindert `Completed`. Jede neue Dateiart wird in `crates/contextra-store/src/erasure/inventory.rs` angemeldet.

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-783` | P1 | **Grenze von 519.178 Dokumenten je verschlüsseltem Store am Schreibweg nachweisen:** Fehler kommt über Store und Fassade an, nichts wird geschrieben. Belegt ist nur der Schlüsselspeicher (`contextra-crypto/tests/subject_keys_leaves.rs`). | — | `D-229` Nr. 4 | Statisch geprüft |
| `B-769` | P3 | Windows: `erase` und `verify-erased` bei geöffneter Datenbank behoben (`4c34c5d51`), Windows-Lauf fehlt; `contextra-cli/tests/erase_batch.rs` schreibt Text nach `.dirlock` und scheitert dort voraussichtlich. | `B-1213` | CI zu `2b8b1bdb8` | Statisch geprüft |
| `B-771` | P3 | Weitere Windows-Tests behoben (bis `d2015065d`), Windows-Lauf fehlt; Miri an `parking_lot_core 0.9.12`. | `B-1213` | CI zu `2b8b1bdb8` | Statisch geprüft |
| `B-772` | P1 | Verschlüsselte Store-Tests laufen auf einem übernommenen Bestand (`tests/support/bestand.rs`) und decken den strengen neuen Store nicht ab: auf versiegeltes Schreiben umstellen. | — | `D-229` | Statisch geprüft |
| `B-1222` | P1 | **Fehlende Löschtests:** Siegelbedingungen `all_zero_remaining`, `!missing_or_disabled` und `sealed_since_genesis` (`contextra-store/src/erasure/seal.rs`); `EIO` und `ENOSPC` an jeder Operation; Hold gleichzeitig mit `erase`; `drop_collection` und `erase_tenant` mit Absturz, auch verschlüsselt; Bitfehler in einer Tabelle, dann löschen. | — | `L-3`, `L-9` | Statisch geprüft |
| `B-1223` | P2 | **Scheintests ersetzen oder löschen:** `chaos_matrix.rs`, `layer_conformance_selftest.rs`, `erasure_ports.rs`, `loom_gate.rs` (ungenutzter Hold-Weg), `commit_flusher_window_single_writer.rs`. Rot-Proben zu `B-749c`, `B-737i`, `B-749e` und `t08_purge_…` nachholen. | — | `R-12` | Statisch geprüft |
| `B-1224` | P2 | Prüfstand für echte Plattenfehler mit root laufen lassen (Anleitung `tools/README.md`), zuerst nur `^eio-schreiben-regulaer`. Nur eigene Abbilddateien. | — | `R-11` | Ungeprüft |

## Nur der Besitzer kann das

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1231` | P3 | **Gespräche mit mindestens fünf Entwicklern** von Agenten oder Robotern, nach Stufe 1 und vor Beginn von Stufe 3. Nachfrage und Zahlungsbereitschaft sind unbelegt. | `B-794` | `D-245` Risiken | Soll |
| `B-1228` | P2 | Zweig `wt/m4f-actor` (21 Commits, gestrichener Umbau): als Tag sichern, dann löschen? Vorher einzelne Fehlerkorrekturen auf `main` übernehmen. Ebenso entscheiden: `tools/extract/export_notebooklm.py` und `tools/baseline/` löschen; Wortlaut des Prüfberichts vom 2026-12-24 (im Repository nicht vorhanden) veröffentlichen? | — | `D-241` Nr. 2 | Statisch geprüft |

## Ruht (`D-245`)

Nicht beginnen. Der vorhandene Code bleibt und muss grün bleiben; entfernt wird er nur auf ausdrückliche Weisung. Ruhende Aufträge der Crates stehen dort unter derselben Überschrift.

- `B-1205` Schnellstart des Servers mit Anschluss an Open WebUI.
- `B-1206` Verwaltungsseite.
- `B-1207` Scans, Tabellen und Office über getrennten Prozess.
- `B-1208` Reranker über HTTP.
- `B-1209` Konnektor für Microsoft 365.
- `B-1216` Python-Client aus der OpenAPI-Beschreibung des Servers (die Python-Anbindung der Stufe 2 ist etwas anderes).
- `B-1217` Kennzahlen und Protokollweitergabe.
- `B-1218` Warmstandby.
- `B-1219` Auslieferung für Kunden (signierte Container, Stückliste).
- `B-1230` Betriebsrat-Modus.
- `B-1214` Ausstieg auf SQLite: ausgesetzt, `B-1229` misst nur.
- `B-1220` Kundengespräche und Zusagen, Preise (ersetzt durch `B-1231`).
- `B-1225` Fachanwalt vor bezahltem Vertrag.
- `B-1226` Externe Prüfung von Rechten und Löschweg.

Aufgehoben, nicht ruhend: `B-1210` (Streichung der Robotik- und Kognitionstypen) und `B-1211` (Profile `Micro` und `Edge` entfernen).

## Parallel arbeiten

Worktrees, Cargo über `iso.sh`, Commit und Push: [`AGENTS.md`](AGENTS.md). Zusätzlich:

1. Ein Agent bearbeitet in der Regel genau ein Crate. Braucht er etwas aus einem anderen, trägt er dort eine Zeile ein.
2. Die Verträge unten legen Schnittstellen vorab fest. Wer abweicht, ändert zuerst den Vertrag.
3. Öffentliche Schnittstellen in drei Schritten ändern: Neues ergänzen, Aufrufer umstellen, Altes entfernen. `main` übersetzt nach jedem Commit.

## Crates

| Backlog | Neue Kennungen | Änderungen wirken auf |
| --- | --- | --- |
| [`contextra-types`](crates/contextra-types/BACKLOG.md) | `B-100`…`B-149` | allen anderen Crates (öffentliche Typen) |
| [`contextra-ports`](crates/contextra-ports/BACKLOG.md) | `B-150`…`B-199` | `store`, `engine`, `vector`, `text`, `crypto`, `infer-http`, `mcp`, Fassade |
| [`contextra-sys`](crates/contextra-sys/BACKLOG.md) | `B-200`…`B-249` | `store`, `vector` |
| [`contextra-simd`](crates/contextra-simd/BACKLOG.md) | `B-250`…`B-299` | `vector` |
| [`contextra-crypto`](crates/contextra-crypto/BACKLOG.md) | `B-300`…`B-349` | `store`, `engine` |
| [`contextra-vector`](crates/contextra-vector/BACKLOG.md) | `B-350`…`B-399` | `engine` |
| [`contextra-text`](crates/contextra-text/BACKLOG.md) | `B-400`…`B-449` | `engine` |
| [`contextra-store`](crates/contextra-store/BACKLOG.md) | `B-500`…`B-599` | `engine`, Fassade, `bench` |
| [`contextra-ingest`](crates/contextra-ingest/BACKLOG.md) | `B-600`…`B-649` | Fassade |
| [`contextra-infer-http`](crates/contextra-infer-http/BACKLOG.md) | `B-650`…`B-699` | Fassade |
| [`contextra-engine`](crates/contextra-engine/BACKLOG.md) | `B-700`…`B-749` | Fassade, `bench` |
| [`contextra`](crates/contextra/BACKLOG.md) | `B-750`…`B-799` | `cli`, `mcp`, `storebench`, später `contextra-server` |
| [`contextra-mcp`](crates/contextra-mcp/BACKLOG.md) | `B-800`…`B-849` | `cli` |
| [`contextra-cli`](crates/contextra-cli/BACKLOG.md) | `B-850`…`B-899` | Endnutzer, `e2e` |
| [`contextra-testkit`](crates/contextra-testkit/BACKLOG.md) | `B-900`…`B-949` | Tests von `store`, `engine` und anderen (nur `dev-dependencies`) |
| [`contextra-arch-tests`](tests/arch/BACKLOG.md) | `B-950`…`B-999` | allen Crates (Gate) |
| [`contextra-e2e`](tests/e2e/BACKLOG.md) | `B-1000`…`B-1049` | der Release-Freigabe |
| [`contextra-bench`](benchmarks/contextra-bench/BACKLOG.md) | `B-1050`…`B-1099` | niemandem |
| [`storebench`](tools/storebench/BACKLOG.md) | `B-1100`…`B-1149` | niemandem |
| [`contextra-server`](crates/contextra-server/BACKLOG.md) | `B-1250`…`B-1299` | Endnutzer |
| Server und Produkt, über mehrere Crates (diese Datei) | `B-1200`…`B-1249` | Endnutzer |

## Verträge über mehrere Crates

| Vorhaben | Reihenfolge | Vertrag | Grundlage |
| --- | --- | --- | --- |
| `B-39` WAL-Reparatur | cli | Gilt für das `MFW5`-WAL. | `D-171`, `D-211` |
| `B-43` Kaltstart | bench (`B-1063`) → engine (`B-43e`) → store (`B-536`) | Erst messen; Index-Cache nur bei Verfehlen von `D-241` Nr. 4. | `D-184`, `D-241` |
| `B-44` deterministisches Hashing | vector → arch | `DetMap` und `DetSet` mit festem Seed; Gate `tests/arch/tests/zufalls_hasher.rs`. | `D-185` |
| `B-45` Frist | vector → engine → contextra → mcp, server | `SearchBudget { start_ns, deadline_ns, signal_deadline_ns, cancel }`, `DegradedSignal`, `DeadlineTimer`. Kooperative Prüfung über `should_stop`; wer ein Permit hält, hält es bis zum echten Ende. | `D-186`, `D-198` |
| `B-50` Profile und voller Datenträger | types, engine, store → contextra | `Standard` und `Regulated`; `BudgetLedger`; Löschen bleibt bei `ENOSPC` möglich; Ablehnung von Copy-on-Write in `Regulated`. | `D-192`, `D-201` |
| `B-58` gleiche Ergebnisse auf allen Prozessoren | simd, vector | SQ8 summiert exakt in `i32`; Nachbewertung mit `canonical_distance_f64` ohne FMA; Gleichstand nach `(distance.total_cmp, slot)`. | `D-185` |
| Rechte | engine → contextra → mcp, cli, server | Labels wirken als Vorfilter vor der Suche. Bibliothek: ohne Label sichtbar im Mandanten. Server: ohne Recht unsichtbar. Löschen und Prüfen nach Quelle erfassen auch beschränkte Dokumente. | `D-243` Nr. 3 |
| Löschliste | store → contextra → server | Ein eigenes, versioniertes Format außerhalb des `data_dir`, das jeden Formatwechsel des Stores übersteht. | `D-193`, `D-243` Nr. 5 |
