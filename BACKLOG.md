# Contextra – Backlog

Offene Arbeit steht genau einmal (`D-194`): in der `BACKLOG.md` des Crates, das geändert wird. Diese Datei enthält Regeln, Roadmap, Aufträge über mehrere Crates und Verträge. Produkt und Reihenfolge legt [`D-245`](docs/entscheidungen/D-245-versioniertes-gedaechtnis.md) fest: ein eingebettetes, versioniertes Gedächtnis für Agenten und Roboter; den Modulaufbau legt [`D-248`](docs/entscheidungen/D-248-modularer-aufbau.md) fest.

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
| **1 Zeitreise** | `B-1233`, `B-749m`, `B-749h`, `B-749j`, `B-794`, Zweige (`D-247`); Vergleich `B-1229` | die Fälle A bis D aus `evidence/2026-12-30-zeitreise-31-10/` sind auf `main` prüfende, grüne Tests; Termin 2027-02-28 |
| **2 Gedächtnis** | Herkunft (`Observation`, `Origin`), `B-1237`, `B-1238`, `B-1239`; vorher vergleichbare Arbeiten prüfen | ein Beispiel spielt eine Entscheidung mit dem damaligen Wissen nach |

Offene P0 gehen jeder Stufe vor, auch im ruhenden Server-Code.

## Module (`D-248`)

**Quellen (geprüft 2026-12-30, statisch an Stichproben, nichts gebaut):** Für `checkpoint`, `graph`, `agent`, `sandbox`, `kvcache`, `python`, `cognition`, `router` und `adapt` ist Commit `e1db00ae7` in der Git-Historie die erste Quelle, vor den Verzeichnissen; `infer-onnx` aus 31.10., `infer-candle` aus `e1db00ae7` oder 10.11. Vor der Übernahme beheben: Audit-Nachlesen und Ereignisquelle im Agenten verlieren still Einträge; die Plattenauslagerung im KV-Cache verschluckt Fehler; Sitzungsbaum, DLQ, Audit und Konsolidierung haben keinen ausreichenden Löschweg, der Graph setzt nur Tombstones.

Regeln für jedes Modul: `SPEC §3.2`. Quellen sind Teilequellen, keine Vorlage zum Kopieren; Tests zurückgeholten Codes werden nie abgeschwächt. Pfade: „10.11“ ist `/home/freddy/Projekte/contextra-stand-10-11`, „31.10.“ ist `/home/freddy/Projekte/contextra-31-10-26`, „Tag“ ist `archive/graph-adapt-checkpoint-20261221`. Sobald eine Crate angelegt ist, zieht ihr Auftrag in deren `BACKLOG.md` um. Testbefehl, wo nicht genannt: `tools/cc/iso.sh cargo test -p <crate> --locked`, mit und ohne Feature der Fassade.

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1233` | P1 | **Welle 1, Aufbewahrung je Sammlung:** Einstellung dauerhaft je Collection, Standard aus, Zeitfenster mit Obergrenze; Store-Teil ist `B-599c`. Quelle: neu gebaut (31.10. trug ohne Pin nicht). Rot: `aufbewahrung_je_sammlung`: zwei Sammlungen, überschreiben, Uhr über die Löschfrist: mit Historie bleibt die alte Fassung nach Neustart lesbar, ohne Historie ist sie trotz Checkpoint von der Platte. Löschtest: `erase(Purged)` in der Historien-Sammlung ohne Rest aller Fassungen. Test: `tools/cc/iso.sh cargo test -p contextra-engine --locked --test aufbewahrung`. | `B-599c`, `B-749h` | `SPEC §11.4` | Soll |
| `B-1234` | P3 | **Welle 1, `sandbox`** (Rest): Das Modul steht (`contextra-sandbox`, Feature `sandbox`). Offen ist vor einer Reifestufe über `alpha` nur die Messung der nicht unterbrechbaren Kompilierung. | `B-1300` | `D-248` | Verifiziert |
| `B-1235` | P3 | **Welle 1, `kvcache`** (Rest): Das Modul steht (`contextra-kvcache`, Feature `kvcache`, Löschtest `kvcache_loeschen`). Offen ist vor einer Reifestufe über `alpha` die Messung des Nutzens. | `B-1350` | `D-248` | Verifiziert |
| `B-1236` | P2 | **Welle 2, `checkpoint`** (`contextra-checkpoint`): benannte Stände anlegen, auflisten, entfernen, mit Obergrenze; Schutz im Kern ist `B-749h`. Quelle: Tag `crates/contextra-checkpoint`; `hardlink_cloner` nur, wenn Klone am Löschen teilnehmen. Rot: Checkpoint übersteht Neustart. Löschtest: `erase(Purged)` lässt in keinem Checkpoint eine Fassung zurück; ohne Historie hält ein Checkpoint nichts über die Löschfrist. | `B-749h`, `B-749j`, `B-1233` | `D-248`, `SPEC §11.4` | Soll |
| `B-1237` | P3 | **Welle 2, `graph`** (Rest): Das Modul steht (`contextra-graph`, Feature `graph`, Löschtest `graph_loeschen`). Offen ist vor einer Reifestufe über `alpha` die Messung. | `B-1400` | `D-248`, `D-202` | Verifiziert |
| `B-1245` | P2 | **Welle 3, `branch`** (`contextra-branch`): `fork` und `drop_branch` nach `D-247`, Grenzen 8 und Tiefe 1, Meldung der Zahl ausgelassener Dokumente. Quelle: neu gebaut. Rot: `verzweigung.rs`, Fall C (`D-247`, Abnahme); Abbruch beim Kopieren hinterlässt nach dem Öffnen nichts; Zweig- und DEK-Grenze. Löschtest: `zweig_loeschen` an Wurzel und Zweig, auch nach `SIGKILL`. | `B-749l`, `B-599d`, `B-749j` | `D-247` | Soll |
| `B-1238` | P2 | **Welle 3, `agent`** (`contextra-agent`): Entscheidungen protokollieren und mit dem damaligen Wissen nachspielen. Quelle: 10.11 `crates/contextra-agent`, ohne Abhängigkeit von `router`. Abhängig von `types`, `ports`, `checkpoint`, `graph` über Ports. Rot: nach neuerem Wissen liefert das Nachspielen dieselben Treffer wie damals. Löschtest: nach `erase(Purged)` enthält kein Protokoll Text, Schlüssel oder Hash der Quelle; das Nachspielen meldet „gelöscht“. | `B-1236`, `B-1237` | `D-248` | Soll |
| `B-1239` | P2 | **Welle 3, `python`** (`contextra-py`): Anbindung über die Fassade, keine eigene Datenhaltung. Quelle: 10.11 `crates/contextra-py`. Rot: der Python-Test `test_bindings.py` liest mit `as_of` den damaligen Stand und sieht nach `erase` nichts. Test: `tools/cc/iso.sh cargo test -p contextra-py --locked`, dann `pytest` über die Python-Tests der Crate. | `B-794` | `D-248` | Soll |
| `B-1240` | P3 | **Welle 4, `cognition`** (`contextra-cognition`): Konsolidierung mit Pflicht `derived_from`, begrenzte Warteschlange. Quelle: 10.11 `crates/contextra-cognition`. Rot: Zusammenfassung nennt ihre Quellen. Löschtest: `erase(Purged)` der Quelle entfernt jede Ableitung von der Platte, auch bei laufender Konsolidierung. | `B-1237` | `D-248`, `D-205` | Soll |
| `B-1242` | P3 | **Welle 4, `adapt`** (`contextra-adapt`): Regler und Bandit-Verfahren, deterministisch, experimentelle Verfahren je hinter eigenem Feature mit Test. Quelle: Tag `crates/contextra-adapt`, ergänzend 10.11. Keine Dokumentdaten im Zustand. Rot: gleiche Eingaben und gleicher `Rng` liefern auf allen Zielen gleiche Werte. | — | `D-248`, `R-3` | Soll |
| `B-1241` | P3 | **Welle 4, `router`** (`contextra-router`): Modellwahl, nur `localhost` oder Unix-Socket (`INV-EGRESS-1`). Quelle: 10.11 `crates/contextra-router`. Abhängig von `types`, `ports`, `adapt`. Rot: ein fernes Ziel wird beim Bauen abgelehnt. Löschtest: gespeicherter Zustand enthält weder Anfragetext noch Hash davon, sonst `erase`-Test. | `B-1242` | `D-248` | Soll |
| `B-1243` | P3 | **Welle 4, `infer-onnx`** (`contextra-infer-onnx`): lokale Embeddings und Reranking, Modell aus Datei, kein Nachladen aus dem Netz als Vorgabe. Quelle: 10.11 `crates/contextra-infer-onnx`; hält keine Daten. Rot: beschädigte Modelldatei endet typisiert (`model_security.rs`); Test mit kleinem Embedding-Modell oder Fake. | — | `D-248`, `INV-EGRESS-1` | Soll |
| `B-1244` | P3 | **Welle 4, `infer-candle`** (`contextra-infer-candle`): lokale GGUF-Inferenz. Quelle: 10.11 `crates/contextra-infer-candle`. Abhängigkeiten auf `types`, `ports`, `crypto` begrenzen. Rot: beschädigte GGUF-Datei endet typisiert (`gguf_loader_test.rs`), ohne großes Modell. Löschtest für die KV-Brücke: nach `erase` kein Zustand mit dem Inhalt. | — | `D-248` | Soll |

## Aufträge

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1213` | P1 | **CI auf `main` grün** (Linux; `P-5`): Dateigrößen-Gate, Windows-Sperrfehler 33, Clippy unter Windows und macOS. Grenzen nicht anheben. Windows und macOS dürfen danach nur mit benanntem Grund `continue-on-error` behalten. | — | `SPEC §10.2` P-5 | Statisch geprüft |
| `B-1212` | P1 | Die Ausnahmen in `tests/arch` (`ALLOWLIST`: Test-Harness und `tokio` als Dev-Dependency) laufen am 2027-04-30 ab, dann ist die CI rot: dauerhaft zulassen oder auflösen. `E29` in `deny.toml` ist erledigt. | — | `D-241` Nr. 2 | Statisch geprüft |
| `B-1200` | P1 | **`CSG2` entfernen** (store, engine, text, vector): `B-536`, `B-537`, `B-557`. Fertig, wenn kein Produktionscode es mehr liest oder schreibt und alle Löschtests grün sind. Danach `docs/SPEC-IMPL-8R.md` löschen. | `B-537`, `B-557` | `D-241` Nr. 3 | Soll |
| `B-1229` | P2 | **Vergleichsmessung gegen SQLite** (`D-245` Nr. 4) über dieselben Aufgaben: Schreiben, `as_of`, Zweig, Neustart; dazu Löschen aller Fassungen. Kein automatischer Ausstieg, die Wahl trifft der Besitzer. Dateien: `tools/storebench/src/**`; Produktionscode unverändert. Vorhanden: SQLite-Backend und Löschkanarie. Vor dem Messen im Löschweg beheben: `VACUUM` je Löschung, FTS5 ohne `secure-delete`, ungeprüftes `wal_checkpoint`. Rot: ein Test `zeitreise_beide_backends_gleich` verlangt für beide Backends dieselben Antworten zu Fall A bis D. Test: `tools/cc/iso.sh cargo test -p storebench --locked zeitreise`. Die Aufgabe Zweig folgt `D-247`. | `B-749g`, `B-749h` | `D-245` Nr. 4 | Soll |
| `B-1221` | P4 | Doku aufräumen: `docs/OFFENE_BEFUNDE_UND_BENCHMARKS.md`, `docs/agents/` und Glossareinträge zu gestrichenen Zielen prüfen, offene Befunde ins Crate-Backlog, Rest löschen. | — | `D-194` | Soll |
| `B-33` | P4 | Windows und macOS für Bibliothek und CLI in der CI, ohne Zusage; Fuzzing und Sanitizer wöchentlich. | `B-1213` | `R-11` | Ungeprüft |
| `B-38` | P4 | `tools/cc/gate.sh` über `tools/cc/iso.sh` leiten, sobald der Speicherbedarf der Workspace-Läufe gemessen ist. | — | `D-194` | Soll |
| `B-49` | P4 | Colab-Lauf (`colab_bench.py`: `kompat`, `bench`) einmal vollständig grün, Befunde in die Crate-Backlogs. Anleitung: `tools/bench/README.md`. | — | `D-194` | Ungeprüft |

## Befunde 2026-12-31 (Gates, CI, Arbeitsweise)

Neue Kennungen: `B-1450` bis `B-1459`.

**Stand beim Abschluss (2026-12-31):** `main` ist gepusht. Seit dem Graph-Modul (`B-1237`) integriert: Historie je Sammlung im Store (`B-599c`, `D-249`) und CI-Reparaturen (Abnahme, Dateigrößen-Ratsche, AGPL-Ausnahmen für `graph` und `kvcache` in `deny.toml`, Windows und macOS). Nächste Arbeit: `B-1450`, `B-749h`, `B-1233`.

**Was schiefgelaufen ist, damit es sich nicht wiederholt:**

1. „Verifiziert“ nur nach lokalen Gates gemeldet und gepusht; die GitHub-CI war seit Tagen rot (`B-1452`).
2. Abnahme ohne Zeitlimit gestartet; ein Test lief rund zwei Stunden, bemerkt erst durch Nachfrage des Besitzers.
3. Ursachen geraten (Optimierungsstufe, `RESERVE`), bevor profiliert wurde.
4. Messläufe mit Zeitlimit abgebrochen, während sie noch übersetzten (290 s); die Schlüsse daraus waren falsch.
5. Volle Suiten und CI-Läufe (rund 75 min) nacheinander abgewartet: viel Wandzeit je Ergebnis.
6. Mit einem roten Test integriert; eine `R-12`-Sabotage (`None::<&Manifest>` in `retention.rs`) blieb uncommittet liegen und schaltete die Historie ab (behoben vor der Integration).

**Schwachstellen:** `B-599e` (`erase` verwirft die Historie der ganzen Sammlung), `B-1233` (Historie über Engine und Fassade nicht einschaltbar), `B-749o` (Löschtest einmal rot), `B-749n` (`u64::MAX` gegen `D-94`), `B-1451` bis `B-1453`. Windows und macOS sind lokal nicht prüfbar.

**Nicht angefasst:** Worktrees `abgleich` (über 1000 offene Änderungen), `messwerkzeug` (4 offene Dateien, 1 Commit vor `main`), `m4f-actor` (21 Commits vor `main`). In `../acta`, `../chimeraDB`, `../ruxy` ist die Adressänderung auf `me11ns` uncommittet; die Entscheidung liegt beim Besitzer.


| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1450` | P1 | **CI auf `main` bis zu Ende bestätigen.** Lauf 53018787748 auf `9a195b525`: alles grün außer „Ignorierte Tests“ (`B-749n`, nicht blockierend); „Workspace Tests (macos-latest)“ lief beim Abschluss noch (Neustart nach Runner-Mangel). Prüfen: `gh run view 53018787748`. | — | Sichtung 2026-12-31 | Ungeprüft |
| `B-1451` | P1 | **Stromausfall-Gate `aead` hat wenig Luft:** 2038 s von 2400 s. Ursache: seit `B-584` (4-KiB-Seiten) prüft `full` gut 12 000 Byte-Positionen je Variante. Bei erneutem Zeitlimit auf mehrere CI-Jobs aufteilen (Positionen modulo Anzahl, Vereinigung nachweisen); Positionen nicht auslassen, Limit nicht anheben. Datei: `crates/contextra-store/tests/core/crash_prefix_enumeration.rs`, `.github/workflows/ci.yml`. | — | `D-183` | Verifiziert |
| `B-1452` | P1 | **Lokale Gates decken die CI nicht ab.** `gate.sh ci` führt keine Tests, kein `cargo deny`, keine Abnahme (außer mit `e2e`), kein Stromausfall-Gate und nur Linux aus. Die CI war dadurch tagelang unbemerkt rot (Abnahme, Ratsche, Lizenzen, Windows, macOS). Ziel: ein Befehl, der die auf Linux möglichen Pflichtjobs ausführt, und eine Pflicht, vor „verifiziert“ `gh run list --branch main` zu lesen (Regel steht in `AGENTS.md`). | — | `R-12` | Verifiziert |
| `B-1453` | P2 | **`RESERVE` (276 MB) bremst Tests, die Bestände kopieren oder byteweise durchsuchen.** Behoben in Abnahme-Scanner und `p6`; andere Stellen ungeprüft. Ziel: Testkonfigurationen setzen `erase_reserve_bytes: 0`, wo die Reserve nicht Prüfgegenstand ist. | — | `D-176` | Statisch geprüft |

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
| `B-1226` | P2 | **Externe Prüfung von Rechten und Löschweg** vor Version 1.0 (Gate A-10), ohne Auftrag an einen Fachanwalt. | `B-794`, `B-1003` | `D-245` Nr. 5 | Soll |
| `B-1231` | P3 | **Gespräche mit mindestens fünf Entwicklern** von Agenten oder Robotern, nach Stufe 1. Nachfrage und Zahlungsbereitschaft sind unbelegt. | `B-794` | `D-245` Risiken | Soll |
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
| [`contextra-sandbox`](crates/contextra-sandbox/BACKLOG.md) | `B-1300`…`B-1349` | Fassade |
| [`contextra-kvcache`](crates/contextra-kvcache/BACKLOG.md) | `B-1350`…`B-1399` | Fassade |
| [`contextra-graph`](crates/contextra-graph/BACKLOG.md) | `B-1400`…`B-1449` | Fassade |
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
