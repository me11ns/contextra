# D-193 — Löschgarantie und Sicherungen

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-242`), Umsetzung `B-782` (P0) · **Ergänzt:** `D-101` · **SPEC:** §9.2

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
