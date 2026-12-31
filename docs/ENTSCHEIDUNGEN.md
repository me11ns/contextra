# Contextra – Entscheidungsregister Rev. 30 (synchronisiert mit SPEC v12.0)

Eine Datei je Entscheidung unter `docs/entscheidungen/`. Kennung suchen: `tools/cc/lookup.sh D-245`. **Führend ist [`D-245`](entscheidungen/D-245-versioniertes-gedaechtnis.md)** (Produkt, Nicht-Ziele, Reihenfolge). Die Spalte „Stand“ der älteren Zeilen nennt das Ergebnis der Prüfung vom 2026-12-29, nachgeführt für `D-245`.

| Kennung | Entscheidung | Stand |
| --- | --- | --- |
| [`D-180`](entscheidungen/D-180-physical-ai.md) | Dual-Purpose-Architektur: DSGVO-RAG und Physical AI auf einem Kern | ersetzt durch `D-240` |
| [`D-181`](entscheidungen/D-181-entscheidungsregister.md) | Entscheidungsregister als Einzeldokumente | gilt |
| [`D-182`](entscheidungen/D-182-publikationsprotokoll.md) | Publikation und Aufräumen von Segmentdateien, bis `CSG2` entfernt ist | befristet |
| [`D-183`](entscheidungen/D-183-stromausfall-gate.md) | Stromausfall-Gate mit Verlustprüfung | gilt |
| [`D-184`](entscheidungen/D-184-kaltstart-und-speicher.md) | Kaltstart und Speicherspitze | geändert |
| [`D-185`](entscheidungen/D-185-deterministisches-hashing.md) | Deterministisches Hashing | gilt |
| [`D-186`](entscheidungen/D-186-frist-und-anytime.md) | Frist und Anytime-Antwort an Lese-APIs | geändert |
| [`D-187`](entscheidungen/D-187-beobachtungs-warteschlange.md) | Nicht blockierende Beobachtungs-Warteschlange | ersetzt durch `D-240` |
| [`D-188`](entscheidungen/D-188-herkunft-zeit-vertrauen.md) | Reserviertes Metadaten-Präfix `_ctx.` statt Formatbruch | geändert |
| [`D-189`](entscheidungen/D-189-schutz-vor-automatischer-loeschung.md) | `RetentionPin` und eindeutige Pin-Begriffe | ersetzt durch `D-231` |
| [`D-190`](entscheidungen/D-190-c-abi.md) | C-ABI als dritte Unsafe-Insel | ersetzt durch `D-243` |
| [`D-191`](entscheidungen/D-191-schluesselquelle.md) | Austauschbare Schlüsselquelle für unbeaufsichtigten Start | geändert |
| [`D-192`](entscheidungen/D-192-einsatzprofile.md) | Zwei Einsatzprofile (`Standard`, `Regulated`) und Platzreserve | geändert |
| [`D-193`](entscheidungen/D-193-loeschung-und-sicherungen.md) | Löschliste mit Nachlauf nach Rücksicherung | geändert, vorrangig |
| [`D-194`](entscheidungen/D-194-backlog-je-crate.md) | Backlog je Crate | gilt |
| [`D-195`](entscheidungen/D-195-freigabe-in-zwei-stufen.md) | Gestufte Freigabe 1.0, 1.1, 1.2 | ersetzt durch `D-240` |
| [`D-196`](entscheidungen/D-196-sstable-lesepfad.md) | Lesepfad: Block-Cache mit S3-FIFO, kein `mmap` | geändert |
| [`D-197`](entscheidungen/D-197-loeschen-nebenlaeufig-und-vollstaendig.md) | Löschen: nebenläufig sicher und vollständig ohne Vollscan | gilt |
| [`D-198`](entscheidungen/D-198-suche-nicht-auf-dem-executor.md) | Suche rechnet nicht auf dem Tokio-Executor | gilt |
| [`D-199`](entscheidungen/D-199-lebenszyklus-und-herunterfahren.md) | Lebenszyklus, geordnetes Herunterfahren, schmale Fassade | geändert |
| [`D-200`](entscheidungen/D-200-dual-purpose-epag-wiederherstellung.md) | Vertikale Verschmelzung, Vier Nähte und EPAG-Wiederherstellung historischer Algorithmen | ersetzt durch `D-240` |
| [`D-201`](entscheidungen/D-201-speicherbudget-io-und-enospc.md) | Speicherbudget, voller Datenträger, Sync-Fehler | geändert |
| [`D-202`](entscheidungen/D-202-retrieval-pipeline-und-zeitmodell.md) | Suchablauf: Vorfilter, exakter Scan, Fusion, Reranker | geändert |
| [`D-203`](entscheidungen/D-203-eu-compliance-subject-dek-und-audit.md) | Schlüssel, Löschprüfung und Ableitungen | geändert |
| [`D-204`](entscheidungen/D-204-adaptive-regelung-und-ffi-haertung.md) | Korrigierte Adaptive Regelung, Thread-Topologie, P0-Coalescing und gehärtete C-ABI | ersetzt durch `D-240` |
| [`D-205`](entscheidungen/D-205-relationen-in-der-engine.md) | Ableitungskaskade in der Engine | geändert |
| [`D-206`](entscheidungen/D-206-types-spec-angleichung.md) | Angleichung SPEC und `contextra-types` (DocId, Fehlerklassen, Fusionsgewichte, StepFloor) | gilt |
| [`D-207`](entscheidungen/D-207-store-kern.md) | Abnahmeverfahren des Speicherkerns | geändert |
| [`D-208`](entscheidungen/D-208-wurzelkorrektur-und-implementierungsspezifikation.md) | Messkampagne und Umsetzungsplan P01–P20 | ersetzt durch `D-241` |
| [`D-209`](entscheidungen/D-209-lesepfad-vertraege-format-9s.md) | Verträge des Lesepfads | geändert |
| [`D-210`](entscheidungen/D-210-tiefenaudit-konsolidierung.md) | Konsolidierung Tiefenaudit | ersetzt durch `D-241` |
| [`D-211`](entscheidungen/D-211-single-truth-8r-architekturentscheid.md) | Speicherkern: eine Wahrheit aus WAL, Tabellen und Manifest | geändert |
| [`D-215`](entscheidungen/D-215-recovery-slot-und-schluesseltresor.md) | `keys.hdr` v2 (256 B) mit asymmetrischem Recovery-Slot; dauerhafte Geheimnisse in `vault::LockedRegion`, Kante `crypto` → `sys` | gilt |
| [`D-216`](entscheidungen/D-216-signaturschluessel-loeschnachweis.md) | Signaturschlüssel des `DeletionProof` v4: eigener Seed je Store in `subjects.kdb`; Prüfer verlangt erwarteten Schlüssel und `store_id` | ersetzt durch `D-242` |
| [`D-217`](entscheidungen/D-217-vfs-statt-vfs9.md) | Kein `Vfs9` unter `Single-Truth-8R`: `Vfs` wird erweitert, `Vfs9` bleibt Teil des Fallbacks Format 9S | ersetzt durch `D-241` |
| [`D-219`](entscheidungen/D-219-quellverweis-nach-purged.md) | `Purged` mit `Keep` ersetzt den Quellschlüssel in behaltenen Ableitungen durch deren eigene Quellen; alte Fassungen werden mitgelöscht | gilt |
| [`D-220`](entscheidungen/D-220-pdf-objektstroeme.md) | PDF-Objektströme: Einträge im Ladefilter begrenzen; harte Speichergrenze nur im getrennten Prozess (nicht gebaut) | gilt |
| [`D-221`](entscheidungen/D-221-subjects-kdb-zweistufig.md) | `subjects.kdb` wächst zweistufig (Wurzel mit Blatt-KEKs, Blattdateien) statt über Hash-Shards; rund 519.000 Einträge | gilt |
| [`D-222`](entscheidungen/D-222-loeschkette-vertrag.md) | Vertrag der Löschkette: `Purged` umfasst Katalog und Dateiinventar, Ausnahmen stehen im Beleg, feste Reihenfolge mit Schlüsselwiderruf | gilt |
| [`D-223`](entscheidungen/D-223-exp1-ergebnis-und-schreibverstaerkung.md) | Ergebnis von `EXP-1` (Schreibverstärkung) | Messprotokoll |
| [`D-224`](entscheidungen/D-224-loeschkette-vor-physical-ai.md) | Löschung ist Release-Bedingung, Physical AI entfällt | geändert |
| [`D-225`](entscheidungen/D-225-eigenbau-nur-bei-gleichwertiger-loeschung.md) | Eigenbau nur bei gleichwertiger Löschung; Entfernungen | geändert |
| [`D-226`](entscheidungen/D-226-purged-aus-dem-siegel.md) | `Purged` nennt seine Grundlage; verschlüsselt und nach verlorenem Scan belegt allein das Siegel des Löschkerns (`basis=seal`) | gilt |
| [`D-227`](entscheidungen/D-227-loeschfrist-ab-retire-commit.md) | Die Löschfrist zählt ab dem Retire-Commit (Katalog + Zeitindex, kein neues Format); Fristlauf und CLI richten sich nach dem Alter | gilt |
| [`D-228`](entscheidungen/D-228-worktree-je-auftrag.md) | Jeder Implementierungsauftrag läuft in einem eigenen Git-Worktree; Integration nur durch den Orchestrator als Fast-Forward | gilt |
| [`D-229`](entscheidungen/D-229-dek-je-dokument.md) | Ein DEK je Dokument; höchstens 519.178 Dokumente je Store | gilt, präzisiert |
| [`D-230`](entscheidungen/D-230-exit-codes.md) | Exit-Codes folgen der Fehlerklasse; `erase`/`delete` melden Erfolg nur bei erreichter Zielstufe | gilt |
| [`D-231`](entscheidungen/D-231-legal-hold.md) | Legal Hold je Dokument: gesperrt statt gelöscht, danach nachgeholt | gilt, präzisiert |
| [`D-232`](entscheidungen/D-232-acl-labels-an-den-oberflaechen.md) | ACL-Labels an Fassade und MCP: Host vergibt die Leserechte, neue Fassungen behalten Labels, Löschen und Nachweis sehen alles; keine Authentifizierung | gilt |
| [`D-240`](entscheidungen/D-240-produkt-contextra-server.md) | **Produkt: Contextra Server** — Zielkunde, Erlös, Nicht-Ziele, Stufen mit Abbruchregeln | ersetzt durch `D-245` |
| [`D-241`](entscheidungen/D-241-speicherkern-einfrieren.md) | Speicherkern einfrieren, einmal abnehmen, sonst SQLite | geändert durch `D-245` |
| [`D-242`](entscheidungen/D-242-loeschniveau.md) | Löschniveau: Pflicht, hilfreich, Überbau | geändert durch `D-245` |
| [`D-243`](entscheidungen/D-243-server-schnittstellen-verteilung.md) | Server, Schnittstellen, Rechte, Quellen, Kompatibilität, Verteilung | geändert durch `D-245`, Server ruht |
| [`D-244`](entscheidungen/D-244-ergaenzungen-zweitpruefung.md) | `D-240` bis `D-243` endgültig; Kontrollpunkte, SQLite-Versuch, Betriebsrat-Modus | ersetzt durch `D-245` |
| [`D-245`](entscheidungen/D-245-versioniertes-gedaechtnis.md) | **Produkt: versioniertes Gedächtnis für Agenten und Roboter** — Stufen, Löschen vor Historie, Speicherkern für Stufe 1 offen | führend; ergänzt durch `D-247`, `D-248` |
| [`D-246`](entscheidungen/D-246-historiengrenze.md) | Historiengrenze dauerhaft im MANIFEST (Erweiterung `0x0002`) | gilt |
| [`D-247`](entscheidungen/D-247-verzweigung.md) | Verzweigung als eigene, kopierte Sammlung; Löschen familienweit; Formatgate | gilt |
| [`D-248`](entscheidungen/D-248-modularer-aufbau.md) | Modularer Aufbau, Rückholung der Fähigkeiten, Historie je Sammlung | gilt |
| [`D-249`](entscheidungen/D-249-aufbewahrung.md) | Historie je Sammlung im Speicherkern: Fenster, Pins, Grenze je Sammlung, Löschen gewinnt | gilt |

Ältere Kennungen (`D-01`…`D-179`, `E-xx`, `W-xx`, `PA-xx`): [`00-historische-kennungen.md`](entscheidungen/00-historische-kennungen.md). Ihre Herleitungstexte sind entfernt, der verbindliche Wortlaut steht in der SPEC.

**Regeln (`D-181`):**
- Kennungen werden nie wiederverwendet. D-232 ist für die ACL-Labels vergeben. D-218 und D-233 bis D-239 bleiben unbenutzt. Die nächste freie ist D-250.
- Ersetzte Entscheidungen behalten eine Kurzfassung. Jede andere Datei beschreibt den geltenden Stand und wird bei Änderungen umgeschrieben. Eine neue Kennung gibt es nur für ein neues Thema.
- Wer an Contextra arbeitet, entscheidet selbst, wenn es dem Produkt hilft. SPEC, Entscheidung, Code und Backlog ändern sich im selben Commit.
- Bei Widerspruch gilt die SPEC, danach die neuere Entscheidung.
- Jede Entscheidung nennt Kontext, Optionen oder Begründung, Festlegung und Abnahme. Umsetzungsschritte stehen im Backlog des jeweiligen Crates (`D-194`).
