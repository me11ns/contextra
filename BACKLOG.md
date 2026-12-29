# Contextra – Backlog

Offene Arbeit steht genau einmal (`D-194`): in der `BACKLOG.md` des Crates, das geändert wird. Diese Datei enthält Regeln, Roadmap, Aufträge über mehrere Crates und Verträge. Produkt und Reihenfolge legt [`D-240`](docs/entscheidungen/D-240-produkt-contextra-server.md) fest.

Was jetzt begonnen werden kann: `python3 tools/backlog.py` (ein Crate: `python3 tools/backlog.py contextra-store`).

## Regeln

1. **Auswahl:** höchste Priorität zuerst, nur Einträge ohne offene Einträge unter „Wartet auf“. Eine Kennung, die in keinem Backlog mehr steht, ist erledigt oder gestrichen.
2. **Prioritäten:** P0 Datenverlust, falscher Löscherfolg, Sicht ohne Recht. P1 Stufe 0 und 1. P2 Stufe 2 und 3. P3 erst mit zahlendem Kunden. P4 Pflege oder nur unter einer Bedingung.
3. **Vor der Arbeit** den Befund am Code prüfen. Ist er schon behoben, Zeile entfernen und enden.
4. **Erledigt:** Zeile im selben Commit entfernen, Commit-Nachricht nennt die Kennung. Teilweise erledigt: Zeile auf den Rest kürzen.
5. **Neuer Befund:** in die Datei des Crates, in dem die Ursache liegt, mit Datei, rotem Test und Evidenzklasse. Kennung: nächste freie aus dessen Bereich.
6. **Evidenz:** **Verifiziert**, **Statisch geprüft**, **Soll** oder **Ungeprüft**.
7. **Speicherkern eingefroren (`D-241`):** nur Datenverlust, Löschfehler, Sicherung und Entfernen von Code.

## Roadmap (`D-240` Nr. 7)

| Stufe | Aufträge | Fertig, wenn | Abbruch |
| --- | --- | --- | --- |
| **0 Fundament** | alle P0, `B-1215`, `B-782`, `B-1213`, `B-1210`, `B-1200` | Rechte wirken an CLI und MCP, kein Store sieht nach einem Fehler leer aus, Löschungen überstehen eine Rücksicherung, CI grün | — |
| **1 Pilotfassung** | `B-1202`, `B-1201`, `B-1203`, `B-1204`, `B-766`, `B-1069`, `B-1205` | Pilot-Gate `SPEC §10.2` grün | kein weiterer Konnektor vor dem ersten Pilotvertrag |
| **2 Bezahlte Piloten** | `B-1206`, `B-1207`, `B-1208`, `B-1209`, `B-1216`, `B-1217`, `B-1218` | drei Piloten laufen, zwei verlängern | bis 2027-03-31 weniger als 10 Gespräche und 3 schriftliche Zusagen: Funktionsarbeit hält an |
| **3 Version 1.0** | `B-539`, `B-1003`, `B-1219` | Gate A `SPEC §10.2` grün | Kernabnahme verfehlt oder nach 2027-03-31 offen: `B-1214` |

Kontrollpunkte (`D-244` Nr. 2): 2027-03-29 Gespräche und Zusagen; 2027-06-27 mindestens drei zahlende Kunden mit 10.000 €, sonst endet die Produktarbeit.

Die Kundengespräche (`B-1220`) beginnen **jetzt**, nicht erst nach Stufe 1.

## Was zur vollwertigen Unternehmensintelligenz fehlt

| Fähigkeit | Stand am Code | Weg | Auftrag | Stufe |
| --- | --- | --- | --- | --- |
| Mehrbenutzer-Server | fehlt | bauen auf verbreiteter HTTP-Bibliothek | `B-1202` | 1 |
| Anmeldung, Gruppen | fehlt | einbinden (OIDC) | `B-1201` | 1 |
| Rechte je Dokument | Labels in Kern, Fassade, MCP und CLI (`D-232`) | bauen | `B-1201` | 0, 1 |
| REST, MCP über HTTP | nur stdio | bauen, `rmcp` prüfen | `B-1203` | 1 |
| Dateifreigabe mit Lösch- und Rechteabgleich | nur einmaliges Einlesen | bauen | `B-1204` | 1 |
| Rücksicherung ohne Wiederkehr gelöschter Daten | fehlt | bauen | `B-782` | 0 |
| Auskunft und Löschung zu einer Person | fehlt | bauen | `B-766` | 1 |
| Chat-Oberfläche, Modelle | fehlt, Nicht-Ziel | an Open WebUI und andere anschließen | `B-1205` | 1 |
| Gemessene Suchgüte auf Deutsch | fehlt | messen | `B-1069` | 1 |
| Verwaltung ohne Kommandozeile | fehlt | schmale Seite bauen | `B-1206` | 2 |
| Scans, Tabellen, Excel, PowerPoint | fehlt | Docling oder Tesseract als eigener Prozess | `B-1207` | 2 |
| Reranker | fehlt | fremdes Modell über HTTP | `B-1208` | 2 |
| Microsoft 365 | fehlt | bauen (geschlossener Zusatz) | `B-1209` | 2 |
| Python-Anbindung | fehlt | aus OpenAPI erzeugen | `B-1216` | 2 |
| Kennzahlen, Protokollweitergabe | teils | Prometheus, JSON-Protokoll | `B-1217` | 2 |
| Ausfallsicherheit | fehlt | Warmstandby, kein Cluster | `B-1218` | 2, mit Vertrag |
| Signierte Auslieferung, Stückliste, Sicherheitsmeldungen | teils | vorhandene Werkzeuge | `B-1219` | 3 |

## Aufträge

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-782` | P0 | **Löschliste mit Nachlauf** (store, Fassade): dauerhafte Liste außerhalb des `data_dir`, geschrieben vor der Erfolgsmeldung; beim Öffnen werden Löschungen nachgeholt, die der Bestand nicht kennt, bevor gelesen werden kann; fehlt die Liste, verweigert `Regulated` und der Server den Start mit Grund. Holds der Liste gelten ebenso. Roter Test: sichern, löschen, zurückspielen, öffnen (`L-10`). | — | `D-193`, `D-242` Nr. 3 | Statisch geprüft |
| `B-1215` | P0 | **Nach einem Fehler gesperrter Store sieht leer aus:** Suche und Auflistung müssen einen Fehler liefern, nie eine leere Trefferliste. In Arbeit bei einem anderen Agenten; hier nur als Bedingung der Stufe 0. | — | `D-240` Nr. 7 | Ungeprüft |
| `B-1213` | P1 | **CI auf `main` grün** (Linux; `P-5`): Dateigrößen-Gate, Windows-Sperrfehler 33, Clippy unter Windows und macOS. Grenzen nicht anheben. Windows und macOS dürfen danach nur mit benanntem Grund `continue-on-error` behalten. | — | `SPEC §10.2` P-5 | Statisch geprüft |
| `B-1210` | P1 | **Gestrichenes entfernen**, je Crate ein Commit ohne Verhaltensänderung: Robotik- und Kognitionstypen, RaBitQ, `adaptive-ef`, `CommitSink`/`KvRead`, 9S-Konstanten, `MergeOperator`, `find_paths`/Hyperkanten, Rest der LLM-Generierung. Vor jedem Löschen Aufrufer zählen; `derived_from`, `supersedes` und deren Löschkaskade bleiben. Zuletzt `docs/SPEC-IMPL-DR1.md` und `docs/SPEC-IMPL-DR2.md` samt Verweisen im Code. | — | `D-240` Nr. 5, `D-241` | Soll |
| `B-1211` | P2 | Profile `Micro` und `Edge` entfernen (types, engine, store, cli). Eine alte Angabe endet mit klarer Meldung, nicht mit stillem Ersatz. | — | `D-192` | Soll |
| `B-1212` | P1 | Die Ausnahmen in `tests/arch` (`ALLOWLIST`: Test-Harness und `tokio` als Dev-Dependency) laufen am 2027-04-30 ab, dann ist die CI rot: dauerhaft zulassen oder auflösen. `E29` in `deny.toml` ist erledigt. | — | `D-241` Nr. 2 | Statisch geprüft |
| `B-1200` | P1 | **`CSG2` entfernen** (store, engine, text, vector): `B-536`, `B-537`, `B-557`. Fertig, wenn kein Produktionscode es mehr liest oder schreibt und alle Löschtests grün sind. Danach `docs/SPEC-IMPL-8R.md` löschen. | `B-537`, `B-557` | `D-241` Nr. 3 | Soll |
| `B-1202` | P1 | **Crate `contextra-server`** (Ring 4): ein Prozess als einziger Besitzer der Stores, Konfigurationsdatei, TLS, geordnetes Ende, Zustandsabfrage, eigener Takt für Löschfristen (`B-761`), Grenzen je Anfrage (`B-45f`). Zuerst nur Suche und Zustand, damit der Weg früh steht. Im selben Commit `Cargo.toml`, `capabilities.toml`, Workspace-Karte und eigene Backlogdatei. | — | `D-243` Nr. 1 | Soll |
| `B-1201` | P1 | **Anmeldung und Rechte im Server:** OIDC, Zugriffsschlüssel nur gehasht, Gruppen auf Labels, „ohne Recht unsichtbar“, vier Rollen. Rechtematrix als Test über jede Oberfläche, auch Zähler und Fehlertexte (`INV-ACL-1`); mit Rot-Probe. | `B-1202` | `D-243` Nr. 3 | Soll |
| `B-1203` | P1 | **REST `/v1` mit OpenAPI 3.1 und MCP über Streamable HTTP**, zuerst nur Lesewerkzeuge. Derselbe Suchfall liefert über beide Wege dieselben Fundstellen. Eigenbau gegen `rmcp` nach geprüftem Aufwand entscheiden. | `B-1202` | `D-243` Nr. 2 | Soll |
| `B-1204` | P1 | **Abgleich einer Dateifreigabe:** neu, geändert, umbenannt, gelöscht, Rechte geändert; dauerhafter Fortschritt; Ausfall oder leer eingehängtes Verzeichnis löscht nichts (`INV-SYNC-1`), ungewöhnlich viele Löschungen warten auf Bestätigung. Rechte zuerst aus einer Zuordnungsdatei. | `B-1202` | `D-243` Nr. 4, `SPEC §10.2` P-3 | Soll |
| `B-1205` | P1 | **Schnellstart:** Container, Beispielbestand, Anleitung deutsch und englisch, Anschluss an Open WebUI. Fertig, wenn eine fremde Person in 30 Minuten vom leeren Linux-Rechner zur ersten Fundstelle kommt; Zeit und Stolperstellen protokollieren. | `B-1201`, `B-1203`, `B-1204` | `SPEC §10.2` P-4 | Soll |
| `B-1206` | P2 | Schmale Verwaltungsseite: Quellen, Zustand, Personensuche, Löschaufträge, Holds, Protokoll. Kein Chat. | `B-1201`, `B-766` | `D-243` Nr. 5 | Soll |
| `B-1207` | P2 | Scans, Tabellen, Excel und PowerPoint über einen getrennten Prozess mit Zeit- und Speichergrenze. Zwischendateien gehören zur Löschung. | `B-1204` | `D-243` Nr. 4 | Soll |
| `B-1208` | P2 | Reranker über HTTP wie der Embedder; nur einschalten, wenn `B-1069` einen Gewinn zeigt. Fällt er aus, bleibt die Suche mit Hinweis nutzbar. | `B-1069` | `D-202` | Soll |
| `B-1209` | P2 | Konnektor für Microsoft 365 (SharePoint, OneDrive) mit Gruppen, Änderungen und Löschungen, geschlossen in getrenntem Repository. Beginn erst mit unterschriebenem Pilotvertrag, der ihn verlangt. | `B-1204`, `B-1220` | `D-240` Nr. 3 | Soll |
| `B-1216` | P2 | Python-Client aus der OpenAPI-Beschreibung und ein Retriever-Beispiel für LangChain oder LlamaIndex. | `B-1203` | `D-243` Nr. 2 | Soll |
| `B-1217` | P2 | Kennzahlen im Prometheus-Format und inhaltsfreies Protokoll als JSON Lines für das zentrale Log des Kunden. | `B-1202` | `D-242` Nr. 7 | Soll |
| `B-1218` | P3 | Warmstandby: Sicherung, Löschliste und Quellabgleich auf einem zweiten Rechner, Umschaltung von Hand; eine Löschung gilt erst nach Quittung beider Knoten als überall erledigt. Kein Cluster, kein eigenes Konsensprotokoll. | `B-782`, `B-1204`, `B-1220` | `D-243` Nr. 6 | Soll |
| `B-1219` | P2 | Auslieferung: signierte Programme und Container, CycloneDX-Stückliste, Weg für Sicherheitsmeldungen und Korrekturen, Prüfung der Aktualisierung von der vorigen Fassung. | `B-1205` | `D-243` Nr. 5, `R-7` | Soll |
| `B-1229` | P2 | **SQLite-Versuch** (eigenes Testcrate, Produktionscode unverändert): Schlüssel-Wert-Speicher hinter dem Commit-Vertrag, Löschweg mit `secure_delete` und WAL-Rücksetzung, gemessen nach `D-241` Nr. 4. Frist 2027-02-28. | — | `D-244` Nr. 3 | Soll |
| `B-1230` | P2 | **Betriebsrat-Modus:** Der Server speichert standardmäßig keine Suchanfragen mit Personenbezug, auch nicht in Protokollen und Kennzahlen. | `B-1202` | `D-244` Nr. 4 | Soll |
| `B-1214` | P4 | **Nur bei verfehlter Abnahme:** Speicherkern durch SQLite als Schlüssel-Wert-Speicher hinter dem heutigen Commit-Vertrag ersetzen. | `B-539` | `D-241` Nr. 5 | Soll |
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
| `B-1220` | P1 | **10 Gespräche** mit Systemhäusern und IT-Leitungen, **3 schriftliche Zusagen** über einen bezahlten Piloten bis 2027-03-31. Fragen: Wer bezahlt, welche Quelle zuerst, Reaktion auf 7.500 € Pilot und 18.000 € im Jahr, wie werden heute Löschanträge in KI-Werkzeugen erledigt? | — | `D-240` Nr. 8 | Soll |
| `B-1225` | P1 | **Fachanwalt** vor dem ersten bezahlten Vertrag: Schutzfähigkeit des KI-erzeugten Codes und Tragfähigkeit der Doppellizenz, Herstellerpflichten nach dem Cyber Resilience Act, Haftung, Auftragsverarbeitung bei Fernwartung, zulässige Löschaussagen; Kapitalgesellschaft und IT-Haftpflicht (`D-244` Nr. 5). | — | `D-240` Nr. 8 | Soll |
| `B-1226` | P2 | Externe Prüfung von Rechten und Löschweg vor Version 1.0. | `B-1201` | `SPEC §10.2` A-10 | Soll |
| `B-1228` | P2 | Zweig `wt/m4f-actor` (21 Commits, gestrichener Umbau): als Tag sichern, dann löschen? Vorher einzelne Fehlerkorrekturen auf `main` übernehmen. Ebenso entscheiden: `tools/extract/export_notebooklm.py` und `tools/baseline/` löschen; Wortlaut des Prüfberichts vom 2026-12-24 (im Repository nicht vorhanden) veröffentlichen? | — | `D-241` Nr. 2 | Statisch geprüft |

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
| Server und Produkt (diese Datei, bis das Crate `contextra-server` besteht) | `B-1200`…`B-1249` | Endnutzer |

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
