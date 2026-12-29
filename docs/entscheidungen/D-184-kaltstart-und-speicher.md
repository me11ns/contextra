# D-184 — Kaltstart und Speicherspitze

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-241`) · Umsetzung `B-43e`, `B-536` · **SPEC:** §5.2, §10.2

## Kontext
Beim Öffnen liest `load_records` alle Datensätze, um Metadaten und Taint aufzubauen. Für einen Server, der selten startet, zählt die Startzeit weniger als für das frühere Ziel eines Geräts mit Stromausfällen; der Speicherbedarf zählt voll.

## Festlegung
1. **Messen vor Bauen:** Startzeit und RSS bei 100.000 Dokumenten in der Abnahme (`D-241` Nr. 4).
2. Datensätze werden beim Öffnen gestreamt, nicht als Liste gehalten (`B-547`).
3. Indizes sind ableitbar. Ein Index-Cache entsteht nur, wenn die Abnahme die Startzeit verfehlt. Er trägt dann Stand und Fingerabdruck; fehlt oder widerspricht er, wird neu gebaut und der Store öffnet trotzdem.
4. **Nie ungefilterte Treffer (`INV-CACHE-2`):** Sichtbarkeit, Rechte, Taint und Relationen sind vor dem ersten Treffer vollständig. Nur Text- und Vektorindex dürfen im Hintergrund nachbauen, sichtbar über `DegradedSignal`.

## Abnahme
Grenzwerte aus `D-241` Nr. 4. Jede ableitbare Datei darf fehlen, ohne dass sich ein Ergebnis nach dem Aufbau unterscheidet.
