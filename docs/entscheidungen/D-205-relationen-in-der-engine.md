# D-205 — Ableitungskaskade in der Engine

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-240`): Pfadsuche und Wissensgraph entfallen · **Ergänzt:** `D-197` · **SPEC:** §6, §9.2

## Kontext
Aus Dokumenten entstehen Zusammenfassungen und Auszüge. Wird die Quelle gelöscht, müssen sie mit. Dafür genügt eine Herkunftsliste; ein Graph mit Pfadsuche hat keinen Nutzer.

## Festlegung
1. `derived_from` und Relationen stehen validiert unter `_ctx.relations` in den Metadaten des Chunks. Sie werden mit ihm geschrieben, ersetzt und gelöscht.
2. `RelationIndex` ist eine ableitbare RAM-Sicht und nimmt am Löschvertrag der Schichten teil.
3. `delete_cascade` und `erase_cascade` erfassen transitive Ableitungen, `erase_cascade` auch ausgeblendete. Die Wurzel kommt zuletzt; nach Abbruch genügt Wiederholen.
4. `find_paths` und Hyperkanten werden entfernt (`B-1210`). Relationen, die nur der Pfadsuche dienen, ebenso.

## Abnahme
`crates/contextra-engine/tests/relations.rs`: Neustart, Verdichtung, Ersetzen, physisches Löschen der Kaskade.
