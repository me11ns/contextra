# D-249 — Historie je Sammlung im Speicherkern

**Status:** Angenommen 2026-12-31 · **Ändert:** MANIFEST v3, `D-246` (Grenze je Bereich) · **Grundlage:** `D-245` Nr. 2 und 3, `D-248`, SPEC §11.4 und §11.5 · **Auftrag:** `B-599c`

## Kontext

Ohne Pin überlebte nur die jüngste Fassung eines Schlüssels, und die Historiengrenze (`D-246`) galt für den ganzen Store: Überschreibungen in irgendeiner Sammlung ließen die Stände aller Sammlungen ablaufen.

## Festlegung

1. **Einstellung je Sammlung** (`LsmStorage::set_history`, Standard aus): Zeitfenster (1 ms bis 10 Jahre, Vorgabe 24 h) und Höchstzahl überschriebener Fassungen je Schlüssel (1 bis 1024, Vorgabe 16). Höchstens 1024 Sammlungen. Werte außerhalb werden abgelehnt, nicht gekürzt.
2. **MANIFEST-Erweiterung `0x0003`** (zwingend): Einstellung, Stand beim Einschalten, Stand der letzten Löschung und Horizont je Sammlung. `0x0002` bleibt die Grenze für alles ohne eigenen Wert. Ältere Programme lehnen den Bestand ab; ohne Historie steht die Erweiterung nicht da.
3. **Aufbewahrt wird** bei eingeschalteter Historie, was im Fenster liegt (begrenzt durch die Höchstzahl) oder unter einem Checkpoint-Pin. Flush, Verdichtung und Löschfrist benutzen dieselbe Regel (`compaction::Retention`). Einschalten wirkt nicht rückwirkend.
4. **Ein Grabstein schützt nichts:** Darunter gilt die Löschfrist trotz Fenster und Pin.
5. **Löschen gewinnt (`erase`):** In jeder Sammlung mit Historie, die der Löschbereich berührt, verfällt die **gesamte bisherige Historie dieser Sammlung**, auch fremder Schlüssel und unter Checkpoint-Pins. Andere Sammlungen behalten ihre.
6. Gehaltene Fassungen gelten nicht als überfällig. Eine Tabelle, die sie trägt, wird höchstens einmal je Löschfrist neu geschrieben; aus dem Fenster Gefallenes verschwindet deshalb spätestens eine Frist später.

## Begründung zu Nr. 5

Überschriebene Fassungen fremder Schlüssel können Gelöschtes nennen (Ableitungen, `D-219`), und der Store erkennt das an den Werten nicht. Die engere Lösung, bei der die Engine die betroffenen Schlüssel nennt, ist `B-599e`. Bis dahin geht Löschsicherheit vor Reichweite der Historie.

## Folgen

- Ein `erase` in einer Sammlung setzt ihre Zeitreise zurück: Ältere Stände melden `SnapshotExpired`.
- Wird die Historie ausgeschaltet, geht ihr Horizont in den des Stores ein.
- Engine und Fassade haben noch keine Einstellung (`B-1233`); ohne sie führt keine Sammlung Historie.

## Abnahme

`contextra-store`, `tests/core`, Filter `aufbewahrung` (einmal mit abgeschalteter Regel rot: 7 von 9, `R-12`); `contextra-engine`, `tests/aufbewahrung_loeschen.rs`.
