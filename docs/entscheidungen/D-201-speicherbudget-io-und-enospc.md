# D-201 — Speicherbudget, voller Datenträger und Sync-Fehler

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-241`): Flash- und Robotikziele entfallen · **Ergänzt:** `D-176`, `D-183`, `D-192` · **SPEC:** §4, §5

## Kontext
Drei Fehlerarten treffen auch einen Server: zu viel Arbeitsspeicher, ein voller Datenträger beim Löschen und ein Schreibfehler, den Linux nur einmal meldet.

## Festlegung
1. **Speicher:** Vektoren liegen im RAM als SQ8, die genauen Werte auf der Platte und werden nur für die besten Kandidaten gelesen. Ein zentrales Budget begrenzt Cache, Schreibpuffer, Verdichtung und Indizes.
2. **Voller Datenträger (`INV-ENOSPC-1`):** Dateien werden bei `MAX_FILE_BYTES` geteilt. Die Löschreserve reicht, um die größte Datei neu zu schreiben, und ist physisch belegt.
3. **Dateisysteme:** `ext4` (`data=ordered`) und `XFS` sind unterstützt. Netzlaufwerke, `FUSE`, `tmpfs`, `overlayfs` und `ext4 data=journal` lehnt der Store ab; Copy-on-Write nur nach `D-192`. Die Container-Anleitung verlangt deshalb ein eingebundenes Datenverzeichnis.
4. **Sync-Fehler:** Nie auf demselben Handle wiederholen. Der Store ist `Poisoned`, bis er kalt neu geladen wurde.
5. **Schlüssel im RAM:** `mlock` nur für Schlüsselmaterial, höchstens 512 KiB.
6. **Ein Schreibweg:** ein atomarer Log-Frame je Commit mit `CommitSeq` und Dokumentversion. Merge-Operatoren ohne Nutzer werden entfernt (`B-1210`).

## Abnahme
`ENOSPC`-Test auf kleinem `ext4`, `EIO`-Test mit anschließendem kaltem Neuladen, Speichergrenze aus `D-241` Nr. 4.
