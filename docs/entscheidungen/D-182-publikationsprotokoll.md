# D-182 — Publikation und Aufräumen von Segmentdateien

**Status:** Gilt, bis `CSG2` entfernt ist (`D-241` Nr. 3) · **SPEC:** §5.1

## Kontext
Ein Merge schrieb seine Ausgabe früher direkt ins Datenverzeichnis; ein gleichzeitiger Flush konnte sie löschen, obwohl das Manifest sie danach nannte. Das ist behoben und durch `crates/contextra-store/src/lsm/tests/segment_merge_tests.rs` abgesichert.

## Festlegung
1. Reihenfolge: Schreiben und `fsync` in `staging/` → `flush_mutex` → Fenster erneut prüfen → eindeutigen Namen wählen → `rename` → `sync_dir` → Manifesteintrag → alte Dateien entfernen.
2. Ein Name ist nur frei, wenn er weder im Manifest noch im Verzeichnis noch in `pending-delete.list` steht. `choose_unique_segment_name` ist die einzige Vergabestelle.
3. Aufgeräumt wird „Verzeichnis minus Manifest-Referenzen“ unter `flush_mutex`. Eine reine Liste gelöschter Dateien wurde verworfen: Nach einem Absturz fehlen Einträge.
4. Ein Löschen trifft nie eine vom Manifest genannte Datei. Fehlgeschlagenes Aufräumen wird gezählt und von `doctor` gemeldet.

## Abnahme
Die genannten Regressionstests bleiben grün, bis der letzte `CSG2`-Schreiber entfernt ist. Regel 3 und 4 gelten danach für Tabellen weiter.
