# D-207 — Speicherkern: Abnahmeverfahren

**Status:** Neu gefasst 2026-12-29. Der Entwurf „ein Log, ein Schlüsselindex“ (Format 9S) und die dreistufige Eskalation sind durch `D-241` ersetzt; es gilt nur noch das Verfahren unten · **SPEC:** §5.1, §10

## Kontext
Der Store-Kern (Format 8) ist gegen Prozessabsturz und Fehlerinjektion geprüft. Die Stromausfall-Festigkeit auf Blockgeräten und die Dauerhaftigkeit bei 100.000 Dokumenten sind nicht durch eine gültige Messung belegt (`B-539`).

## Verfahren
1. **Eingefrorener Stand:** Alle Prüfungen laufen auf einem sauberen Commit nach Entfernen von `CSG2`, mit dem Release-Binary, ohne Auslagerung und ohne fremde Last. Ein Lauf mit Status `INVALID` entscheidet nichts.
2. **Prüfungen und Grenzwerte** stehen in `D-241` Nr. 4. Dazu gehören als Vorbedingung grüne Store-Tests mit Fehlerinjektion sowie Loom, Miri und Sanitizer im vorhandenen Umfang.
3. **Struktureller Defekt** ist ein bestätigter Datenverlust, ein verweigertes Öffnen oder ein Restfund aus dem Zusammenspiel von WAL, Tabellen, Manifest und Dateilöschung. Der erste darf einmal behoben werden, danach laufen alle Prüfungen neu. Ein zweiter löst den Ausstieg nach `D-241` Nr. 5 aus.
4. **Belege** liegen als Rohdaten mit Commit, Gerät und Befehl unter `evidence/`.

## Abnahme
Ein Protokoll je Prüfung; `docs/CLAIMS.md` übernimmt nur Werte aus gültigen Läufen.
