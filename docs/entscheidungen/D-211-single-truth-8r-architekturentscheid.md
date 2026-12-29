# D-211 — Speicherkern: eine Wahrheit aus WAL, Tabellen und Manifest

**Status:** Angenommen 2026-12-21, eingeschränkt 2026-12-29 durch `D-241`: Umbau ohne `tokio`, `Blob-V6`, Format 9S und Zeilenbudget entfallen · **Technik:** [`docs/SPEC-IMPL-8R.md`](../SPEC-IMPL-8R.md) · **SPEC:** §5

## Kontext
Format 8 speichert Inhalte doppelt, in `SSTable V5` und in `CSG2`-Segmenten. Die bekannten Strukturfehler (Manifest zeigt auf fehlende Datei, `B-511`; vollständiges Neuschreiben beim Löschen) entstehen aus dieser Doppelung, nicht aus WAL oder Tabellen.

## Festlegung
1. `MFW5`-WAL und `SSTable V5` sind die einzige Wahrheit, `MANIFEST` v3 nennt den gültigen Dateistand (`STORE_FORMAT = 8`).
2. `CSG2` und der `ACT7`-Katalog werden entfernt. Reihenfolge und Pflichttests: `D-225` F-1. Es gibt keinen Zwischenstand ohne Löschweg.
3. Eine Datei wird erst genannt, wenn Inhalt und Verzeichniseintrag gesichert sind; das Manifest wechselt durch `rename` mit Verzeichnis-Sync.
4. Löschen schreibt nur Tabellen neu, die das Dokument enthalten.
5. Indizes sind ableitbar (`D-184`).
6. Fremdspeicher sind nicht mehr grundsätzlich ausgeschlossen: Den Fall regelt `D-241` Nr. 5.

## Abnahme
`D-241` Nr. 4 nach dem Verfahren aus `D-207`. `rg -i 'csg2|act7'` findet im Produktionscode nichts.
