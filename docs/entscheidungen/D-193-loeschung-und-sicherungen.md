# D-193 — Löschgarantie und Sicherungen

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-242`), umgesetzt (`B-782`) · **Ergänzt:** `D-101` · **SPEC:** §9.2

## Kontext
Wer heute das Datenverzeichnis sichert und zurückspielt, holt gelöschte Dokumente zurück, und das eingespielte Löschjournal weiß nichts davon (`B-782`). Aufsichtsbehörden erwarten, dass Löschungen nach einer Rücksicherung nachgezogen werden (`D-242`, Kontext). Hardlink-Klone halten gelöschte Inhalte über den zweiten Namen am Leben.

## Festlegung
1. **Löschliste außerhalb des Datenverzeichnisses.** Jeder angenommene Löschauftrag steht dort dauerhaft, bevor er bestätigt wird. Einträge nennen Schlüssel-Hash, Zeitpunkt und Umfang, keinen Inhalt.
2. **Abgleich beim Öffnen.** Store und Liste tragen Kennung und Stand. Ist der Store älter als die Liste, werden die fehlenden Löschungen ausgeführt, bevor gelesen werden kann.
3. **Fehlt die Liste** oder gehört sie zu einem anderen Store, öffnet der Server nicht. Der Betreiber kann das ausdrücklich übergehen; das steht im Protokoll.
4. **Sicherung** ist ein Befehl des Produkts. Bis es ihn gibt, ist die Kopie nach `close()` der einzige unterstützte Weg.
5. Hardlink-Klone sind keine Sicherung. Die Löschprüfung meldet Dateien mit mehr als einem Namen.
6. Alte Sicherungen enthalten Gelöschtes bis zu ihrem Ablauf. Löschbericht und Anleitung sagen das und verlangen eine Frist.

## Abnahme
Sichern, löschen, zurückspielen, öffnen: Das Dokument ist nie lesbar. Dasselbe ohne Liste: verweigerter Start mit Grund. Dasselbe mit Abbruch während des Nachlaufs: Fortsetzung beim nächsten Start.

## Umsetzung (2026-12-29)

- Format: `contextra-store/src/erasure/loeschliste.rs`, Version 1, je Datei eine Prüfsumme, jedes Schreiben ersetzt atomar. Einträge: Art, Zeit, Mandant, mit dem Installationsschlüssel geschlüsselte Hashes, Slotnummern, `hold_id`.
- Der Bestand merkt sich in `loeschliste.stand` Kennung, Pfad und ausgeführten Stand. Ein gebundener Bestand öffnet ohne seine Liste in keinem Profil; `Regulated` und `require_deletion_list` verlangen immer eine.
- Vermerkt wird vor der Ausführung. Unklare Ausgänge bleiben offen und werden beim nächsten Öffnen erneut ausgeführt; ein inzwischen neu angelegtes Dokument desselben Schlüssels entfiele dabei.
- Weiches `delete` wird ebenfalls vermerkt und beim Nachlauf physisch gelöscht.
- Übergehen nach Nr. 3: `recreate_deletion_list` beziehungsweise `CONTEXTRA_DELETION_LIST_RECREATE=1`, nur bei fehlender Liste.
- Ein nie gebundener Bestand legt eine fehlende Liste neu an, außer wenn eine verlangt ist: Dann braucht die Übernahme eines vorhandenen Bestands einmal das Übergehen.
