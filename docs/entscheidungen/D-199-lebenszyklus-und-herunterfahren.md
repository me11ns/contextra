# D-199 — Lebenszyklus, geordnetes Herunterfahren und schmale Fassade

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-240`, `D-243`): Beobachtungs-Warteschlange entfällt · **SPEC:** §2.2, §9.3

## Kontext
Ein Server muss auf `SIGTERM` geordnet enden: Anfragen auslaufen lassen, keine Löschung abreißen, die Verzeichnissperre freigeben. Zugleich soll die Fassade klein bleiben.

## Festlegung
1. Zustände nur vorwärts: `Running` → `Draining` → `Closed`.
2. Beim Übergang nach `Draining` lehnt der Server neue Schreib- und Löschaufträge ab, hält Verdichtung und Indexbau an und wartet mit Frist auf laufende Anfragen. Ein angenommener Löschauftrag steht dauerhaft im Journal und wird beim nächsten Start fortgesetzt.
3. `close()` beendet alle Hintergrundarbeiten, bevor `.dirlock` frei wird.
4. `Contextra` hat höchstens 20 öffentliche Methoden (`I-FAS-2`, `crates/contextra/tests/api_surface.rs`). Fachbereiche liegen in geborgten Unterobjekten wie `compliance()`.

## Abnahme
Zustandstests; `SIGTERM` während eines Löschlaufs: Nach dem Neustart ist er abgeschlossen oder offen gemeldet, nie verschwunden.
