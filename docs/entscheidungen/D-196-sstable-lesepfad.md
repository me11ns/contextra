# D-196 — Lesepfad: Block-Cache mit S3-FIFO, kein `mmap`

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-241`): `O_DIRECT` ist keine Pflicht mehr · **Ergänzt:** `D-174` · **SPEC:** §5.7

## Kontext
`mmap` beendet den Prozess bei Lesefehlern mit `SIGBUS`, entzieht sich dem Speicherbudget und verhindert unter Windows das Löschen abgebildeter Dateien. Die Pflicht zu `O_DIRECT` stammte aus dem Schutz des gemeinsamen GPU-Speichers auf Jetson-Geräten; dieser Einsatz entfällt.

## Festlegung
1. Tabellen werden mit `pread` über einen S3-FIFO-Cache gelesen. SIEVE wurde verworfen, weil ein Vollscan heiße Blöcke verdrängt.
2. `mmap` ist nirgends Vorgabe und wird entfernt.
3. Nach großen Scans wird der Seitencache mit `POSIX_FADV_DONTNEED` freigegeben, wo das heute geschieht. Das vorhandene Lesen mit `O_DIRECT` samt gemeldetem Rückfall (`B-546`) bleibt, ist aber keine Zusage; weitere Arbeit und Vergleichsmessungen daran entfallen.
4. Bei Verschlüsselung hält der Cache das Chiffrat.

## Abnahme
Keine Datei ist abgebildet; ein Vollscan verdrängt heiße Blöcke nicht; Speichergrenze aus `D-241` Nr. 4.
