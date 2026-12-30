# D-242 — Löschniveau: was Pflicht ist, was hilft und was Überbau war

**Status:** Angenommen 2026-12-29 · **Ersetzt:** `D-216` · **Ändert:** `D-193`, `D-203`, `D-224`, `D-229` · **SPEC:** §9.1, §9.2, §9.2.1 · **Geändert durch:** `D-245` (Löschen geht vor Historie, Löschung ist Eigenschaft statt Verkaufsziel), `D-247` und `D-248` (Historie je Sammlung, Zweige)

Technische Einordnung, keine Rechtsberatung. Ein Fachanwalt ist nicht beauftragt. Eine externe Prüfung von Rechten und Löschweg ist Bedingung für Version 1.0 (`B-1226`).

## Kontext

Der Auftrag lautet: gültige und konforme Löschung, kein Hochsicherheitssystem. Die DSGVO verlangt Löschung „ohne unangemessene Verzögerung“ (Art. 17), Rechenschaft (Art. 5 Abs. 2) und risikogerechte Technik (Art. 25, 32). Eine Pflicht zu signierten Löschzertifikaten, Hardware-Ankern oder forensischer Vernichtung wurde in den geprüften Quellen nicht gefunden.

Was Aufsichtsbehörden bemängeln, ist etwas anderes: Der [Bericht des EDPB zur koordinierten Prüfung des Löschrechts](https://www.edpb.europa.eu/system/files/2026-02/edpb_cef-report_2025_right-to-erasure_en.pdf) (angenommen 2026-02-10, 32 Behörden, 764 Verantwortliche; Abschnitt 4.2.6 selbst gelesen) nennt fehlende Verfahren für Sicherungen. Organisationen sollen Löschanträge nachhalten und auf wiederhergestellten Systemen soweit möglich erneut ausführen, die Löschung prüfen und zeigen können. Genau das fehlt Contextra (`B-782`).

## Festlegung

### Pflicht für jede ausgelieferte Fassung

1. Löschung aus Suche und Anzeige sofort, aus allen aktiven Dateien samt Altfassungen, Indizes und Ableitungen innerhalb der Frist.
2. Nie ein falscher Erfolg. Offene oder nicht prüfbare Löschungen werden so gemeldet.
3. **Löschliste mit Nachlauf:** Jede Löschung steht dauerhaft außerhalb des Datenverzeichnisses. Nach einer Rücksicherung werden spätere Löschungen ausgeführt, bevor gelesen werden kann.
4. **Löschabgleich mit der Quelle:** Was im Quellsystem gelöscht oder gesperrt wurde, folgt mit dem nächsten Abgleich.
5. Legal Hold und Einschränkung wirken auf allen Wegen.
6. **Personensuche:** Name und weitere Merkmale führen zu einer Trefferliste, die ein Mensch bestätigt; daraus entstehen Auskunft, Löschung oder Hold. Contextra behauptet nie, alle Stellen gefunden zu haben.
7. Inhaltsfreies Protokoll: Auftrag, Zeitpunkt, Umfang, Ergebnis, Grundlage, Ausnahmen, mit Aufbewahrungsfrist.
8. Der Server führt Fristen selbst aus. Heute verlangt die Bibliothek einen fremden Takt (`B-761`).

### Hilfreich, vorhanden, bleibt

Verschlüsselung im Ruhezustand, Schlüssel je Dokument (`D-229`) als Ergänzung für Dateisystemreste und Kopien, Stichprobe auf Klartextreste (`D-226`), 24-Stunden-Frist als Einstellung, Vorlage für ein Löschkonzept nach DIN EN ISO/IEC 27555.

### Überbau, gestrichen

| Gestrichen | Grund |
| --- | --- |
| Signierter `DeletionProof` v4, `verify-proof`, Signaturschlüssel | Der Unterzeichner ist der Betreiber selbst; die Signatur beweist nichts, was das Protokoll nicht zeigt. Der Code ist seit `8533f604e` entfernt. |
| TPM- und RPMB-Anker, signierte Zeit, Sperren bei unbestätigter Uhr | Schutz gegen den eigenen Betreiber und für Geräte ohne Uhr |
| Verkettetes Audit-Log mit Signatur | Protokoll mit Zugriffsschutz genügt; Unternehmen leiten es in ihr zentrales Log |
| Schlüssel je betroffener Person, Umschlüsselung bei Hold | Dokumente nennen mehrere Personen; Dokumentschlüssel und Widerrufssperre genügen |
| HPKE-Export | Export läuft über die Schnittstelle, Transportschutz über TLS |
| Zusage „0 Reste nach `SIGKILL` an jeder Schreibstelle“ als Werbung | bleibt Test, wird keine Aussage |

### Reihenfolge

Die Löschkette verliert den Vorrang vor allem anderen. Vorrang haben Rechte, Löschliste mit Nachlauf und Löschabgleich, zusammen mit dem Server. Bestehende Tests zu `L-1` bis `L-9` bleiben und dürfen nicht schwächer werden; neue Härtung entsteht nur für einen belegten Fehler.

## Historie und Zweige (`D-247`, `D-248`, Soll)

Je Sammlung wählbare Historie (Standard aus) ist die einzige Ausnahme von der Löschfrist für überschriebene Fassungen. `erase` und `delete` wirken im Hauptstand und in allen Zweigen; historische Abfragen zeigen Gelöschtes nie.

## Grenzen

Contextra löscht seinen eigenen Bestand. Quellsysteme, Sicherungen des Betreibers, Chatverläufe und Protokolle angeschlossener KI-Werkzeuge bleiben in dessen Verantwortung; die Anleitung nennt sie.

## Abnahme

Rücksicherungstest: Bestand sichern, Dokument löschen, Sicherung einspielen, öffnen: Das Dokument ist vor dem ersten Lesen entfernt; fehlt die Löschliste, verweigert der Server den Dienst mit Grund. Quellabgleich und Personensuche haben je einen Test am Server.
