# D-246 — Historiengrenze dauerhaft im MANIFEST

**Status:** Angenommen 2026-12-30 · **Ändert:** MANIFEST v3 (`B-534`) · **Grundlage:** `D-245` Nr. 3, SPEC §3 · **Auftrag:** `B-599b`

## Kontext

Flush, Verdichtung und der Flush des Löschlaufs verwerfen Fassungen unterhalb des ältesten Snapshots. Der Horizont darunter stand nur je Tabelle im Speicher und war nach dem Öffnen 0. Ein historisches Lesen lieferte dann still „nicht vorhanden“ (belegt durch die Tests `history_floor_*`). Entfernte ein Löschlauf eine Tabelle ersatzlos, ging ihr Horizont schon im laufenden Prozess verloren.

## Optionen

1. **Ein Wert je Store als MANIFEST-Erweiterung.** Gewählt: kein Umbau der Einträge, atomar mit dem Tabellentausch, unabhängig davon, welche Tabellen noch leben.
2. Ein Feld je SSTable-Eintrag: genauer, ändert aber die Eintragslänge und verliert den Wert mit der entfernten Tabelle.
3. Ein Feld im SSTable-Fuß: gleicher Verlust, dazu ein neues Tabellenformat.

## Festlegung

1. Erweiterung `0x0002` (zwingend, `u64` little-endian): Unterhalb dieser Sequenz können Fassungen verworfen sein. Der Wert wächst nur. Ein neuer Store schreibt 0.
2. Er steht in **derselben Veröffentlichung** wie die Tabelle, der die Fassungen fehlen. Erst danach sieht ein Leser die neue Tabellenliste.
3. Alle Lesewege prüfen ihn: `get_at_seq`, `multi_get_at`, `BatchReader`, Scans und Cursor. Darunter gilt `SnapshotExpired`. `BatchReader` und Cursor nehmen den Stand beim Öffnen, weil ihre gezogenen Handles danach nichts verlieren.
4. **Altbestand** (ohne Erweiterung): Was er verworfen hat, ist unbekannt. Beim ersten Öffnen gilt sein letzter Stand als Horizont, auch für Stände unter vorhandenen Pins. Bei voller Platte öffnet der Store trotzdem; der Wert gilt im Speicher und wird mit der nächsten Veröffentlichung geschrieben.
5. Ein Binary von vor `D-246` lehnt neue Bestände ab (`UnsupportedStoreVersion`). Verdichtete es sie, bliebe der Horizont stehen und wäre falsch.

## Folgen

Die Grenze gilt für den ganzen Store, nicht je Schlüssel: Ein Leser darunter bekommt `SnapshotExpired`, auch wenn sein Schlüssel nie überschrieben wurde oder eine neuere Tabelle ihn beantworten könnte. Gewöhnliche Flushes und Verdichtungen lassen die Grenze nie über einen Pin steigen. Löschschnitt und überfällige Löschfrist gehen Pins vor (SPEC §11.5): Verwerfen sie dabei Fassungen, steht auch das dauerhaft in der Grenze, und ein Checkpoint darunter meldet für **alle** Schlüssel `SnapshotExpired`.

Für die Historie je Sammlung (`D-248`) reicht ein Wert je Store nicht: Überschreibungen in Sammlungen ohne Historie heben die Grenze auch für die anderen. `B-599c` muss sie deshalb je Bereich führen (neue Erweiterungskennung; `0x0002` bleibt die Obergrenze für alles ohne eigenen Wert). Umgesetzt mit `D-249`.

## Abnahme

`tests/core`, Filter `history_floor` (Verdichtung, Flush, Löschlauf, Altbestand, ohne Verwurf), sowie `history_floor_*` in `src/manifest`.
