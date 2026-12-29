# D-209 — Verträge des Lesepfads

**Status:** Neu gefasst 2026-12-29 (`D-241`): Die Verträge für Format 9S entfallen · **SPEC:** §5.9, §9.2

## Kontext
Vier Regeln aus dem Entwurf gelten unabhängig vom Format weiter.

## Festlegung
1. **Löschsperre live (`INV-DELETE-2`):** Sie wird bei jedem Zugriff geprüft, nicht in einen Snapshot eingefroren. Sonst lieferten laufende Snapshots Gelöschtes weiter aus.
2. **Sammelfenster** für Commits höchstens 250 µs und nur bei mindestens zwei gleichzeitigen Schreibern; ein einzelner Schreiber wartet nicht.
3. **Entscheidungsschwellen** sind ganzzahlige Basispunkte, keine Gleitkommazahlen (`D-185`).
4. **Profilkennung** wird nur über `ProfileId` geschrieben und gelesen, nie über `as u32`.
5. Zeilenangaben in Dokumenten gelten für den genannten Commit; verbindlich ist das Symbol.

## Abnahme
Test: `erase` während eines offenen Snapshots macht das Dokument in diesem Snapshot sofort unsichtbar.
