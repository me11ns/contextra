# D-188 — Reserviertes Metadaten-Präfix statt Formatbruch

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-240`): Roboterzeit, Beobachtungen und Vertrauensstufen entfallen · **SPEC:** §2.2, §6

## Kontext
Fachfelder wie Herkunft, Ableitung oder Quellrechte brauchen einen Platz, den Anwendungen nicht überschreiben können, ohne dass jedes neue Feld das Speicherformat ändert.

## Festlegung
1. Fachfelder stehen in den Chunk-Metadaten unter dem reservierten Präfix `_ctx.`. Neue Felder in `ChunkRecord` wurden verworfen, weil jedes ein Formatbruch wäre; freie Metadaten, weil sie fälschbar sind.
2. Generische Schreibwege (`upsert`, `insert`, MCP, Ingest, Server) lehnen das Präfix mit `InvalidInput` ab. Die Konstanten liegen in `contextra-types`.
3. Fehlt ein `_ctx.`-Feld, wird nichts erfunden. Treffer bleiben nicht vertrauenswürdige Daten (`D-177`).
4. Der Metadatenindex hält je Wert eine Bitmap. Zeitstempel und andere Werte mit hoher Vielfalt gehören nicht hinein.

## Abnahme
Schreibversuche mit `_ctx.` werden an jeder Oberfläche abgelehnt.
