# D-202 — Suchablauf: Vorfilter, exakter Scan, Fusion, Reranker

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-240`): Zeitmodell, Kalibrierung und Graph entfallen · **Ergänzt:** `D-184`, `D-186` · **SPEC:** §4, §6

## Kontext
Filtern nach der Kürzung auf `k` liefert zu wenige Treffer und verrät über Zähler Fremdes. In einem Unternehmen ist die Rechtemenge oft klein; dort ist ein exakter Scan besser als ein Graphindex.

## Festlegung
1. **Vorfilter (`INV-SEARCH-3`):** Auf dem gepinnten `CommitSeq` entsteht einmal die erlaubte Menge aus Sichtbarkeit, Löschsperre, Rechten, Metadaten und Bereich. Sie gilt für Text- und Vektorsuche. Gekürzt wird erst nach Fusion und Reranking.
2. **Exakter SQ8-Scan** bis `EXACT_SQ8_SCAN_THRESHOLD` (5.000) erlaubte Einträge, darüber HNSW mit ACORN-1. Quantisierung mit einem Bit und selbstregelndes `ef` entfallen (`B-1210`).
3. **Fusion:** gewichtete Rangfusion ist Vorgabe. Eine andere Fusion ersetzt sie nur mit Messung auf deutschen Fragen (`B-1069`).
4. **Reranker:** optional über den vorhandenen HTTP-Weg zu einem lokalen Dienst, nie im Kern. Zugesagt wird er erst mit gemessenem Gewinn auf dem deutschen Testsatz.
5. **Embedding-Modelle:** nur mit kommerziell nutzbarer Lizenz (MIT, Apache-2.0) in Vorgaben und Empfehlungen. Ein Modellwechsel baut den Vektorindex in einen neuen Bereich und schaltet danach um (`B-26`).
6. Statt einer kalibrierten Wahrscheinlichkeit liefert die Schnittstelle Fundstelle, Rohwerte und den Hinweis „nichts Passendes gefunden“ bei leerem Ergebnis.

## Abnahme
Differenztest Vorfilter gegen erschöpfende Suche bei 1 % Selektivität; Rechtematrix aus `D-243`; Messung auf deutschem Testsatz vor jeder Qualitätsaussage.
