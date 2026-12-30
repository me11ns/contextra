# D-245 — Produktausrichtung: versioniertes Gedächtnis für Agenten und Roboter

**Status:** Angenommen 2026-12-30 (Weisung des Besitzers) · **Führend** für Produkt, Nicht-Ziele und Reihenfolge · **Ersetzt:** `D-240`, `D-244` · **Ändert:** `D-241`, `D-242`, `D-243` · **Geändert durch:** `D-248` (Module, Wellen, Historie je Sammlung), `D-247` (Verzweigung) · **SPEC:** §2, §5, §6, §7

## Kontext

Contextra entstand als Robotik- und Agentenprojekt (`chimeraDB`): Gedächtnis mit Zeitreise, Verzweigung, KV-Cache, Sandbox. `D-240` richtete es am 2026-12-29 auf einen DSGVO-Wissensserver aus. Der Besitzer will das nicht und hat die Rücknahme angewiesen.

Ein Versuch am Stand 31.10. (`evidence/2026-12-30-zeitreise-31-10/`) zeigt, dass die alte Zeitreise nur zum Teil trug: Lesen und Suchen je Sequenz funktionierten, `as_of` lieferte die neue Fassung, und ohne Pin oder nach einem Neustart verwarf die Verdichtung die Historie. Zurückholen heißt deshalb **neu und dauerhaft bauen**, nicht Dateien kopieren.

## Festlegung

### 1. Produkt

Ein **eingebettetes, versioniertes Gedächtnis** für Agenten und Roboter, offline auf dem Gerät. Es beantwortet: *Was wusste der Agent oder Roboter, als er entschied? Woher stammt das Wissen? Was wäre mit anderem Wissen passiert?*

Sensorrohdaten speichert es nicht; es verweist auf Aufzeichnungen (etwa MCAP). Dass dafür Nachfrage und Zahlungsbereitschaft bestehen, ist **unbelegt**.

### 2. Stufen

| Stufe | Inhalt | Fertig, wenn |
| --- | --- | --- |
| **1 Zeitreise** | Lesen und Suchen je Sequenz öffentlich; `as_of(Zeit)` über Zeit→Sequenz; Historie je Sammlung mit Zeitfenster und benannten Checkpoints, dauerhaft über Neustart; Verzweigung statt zerstörendem Restore | die Fälle A bis D des Versuchs sind auf `main` prüfende, grüne Tests |
| **2 Gedächtnis** | Herkunft (`Observation`, `Origin`), zeitlich gültige Graphkanten, Nachspielen von Entscheidungen, Python-Anbindung | ein Beispiel spielt eine Entscheidung mit dem damaligen Wissen nach |

Alle weiteren Fähigkeiten, auch Sandbox und KV-Cache, kommen als Module in Wellen zurück (`D-248`); ihre früheren Einstiegskriterien sind aufgehoben. Die Robotik ist ein Profil desselben Kerns (`Edge` unterstützt, `Micro` experimentell, `D-192`). Echtzeitzusagen gibt es keine.

### 3. Löschen und Historie

Historie ist Teil des Produkts (je Sammlung wählbar, Standard aus), Löschen bleibt stärker: `erase` entfernt alle Fassungen, auch in Checkpoints und Zweigen; `delete` wirkt ebenfalls in der ganzen Familie. Eine historische Abfrage meldet das Gelöschte als gelöscht und liefert nie still eine alte Fassung. Die harte Regel „nie Löscherfolg ohne Nachweis“ und die Tests zu `L-1` bis `L-9` gelten unverändert.

### 4. Speicherkern

Das Einfrieren aus `D-241` endet für das, was Stufe 1 braucht. Der Rückbau von `CSG2` bleibt. Der automatische Ausstieg auf SQLite (`D-241` Nr. 5) ist **ausgesetzt**: Ein Vergleich mit SQLite über dieselben Aufgaben (Schreiben, `as_of`, Zweig, Neustart) wird gemessen, die Wahl trifft der Besitzer. Die Dauerhaftigkeitsprüfungen aus `B-539` bleiben Bedingung für eine Version 1.0.

### 5. Angehalten

Server, Konnektoren, Personensuche, Rechteabgleich, Pilotangebot, Preise und Fachanwalt (`D-240`, `D-243`, `D-244`) ruhen. Der vorhandene Code bleibt und muss grün bleiben; entfernt wird er nur auf ausdrückliche Weisung. „DSGVO-Löschung“ ist eine Eigenschaft, kein Verkaufsziel. Die externe Prüfung von Rechten und Löschweg (`B-1226`) ruht **nicht**: Sie bleibt Bedingung für Version 1.0, ohne Auftrag an einen Fachanwalt.

Aufgehoben sind die Streichung der Robotik- und Kognitionstypen (`B-1210`) und der Profile `Micro` und `Edge` (`B-1211`).

## Widerspruch zu früheren Vorgaben

`D-240` und `D-244` nannten sich endgültig. Der Besitzer nimmt das zurück. Die Kontrollpunkte 2027-03-29 und 2027-06-27 entfallen.

## Risiken

Ein Autor, ein Jahr mit mehreren Richtungswechseln. Gegen den nächsten: Stufe 1 bis 2027-02-28; danach Gespräche mit mindestens fünf Entwicklern von Agenten oder Robotern. Vergleichbare Arbeiten (etwa eMEM auf SQLite) sind vor Stufe 2 zu prüfen.

## Abnahme

`SPEC`, Register, `README.md`, `AGENTS.md`, `docs/CLAIMS.md` und die Backlogs nennen nur diese Ausrichtung. `python3 tools/ctx.py checks` ist grün.
