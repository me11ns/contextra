# D-203 — Schlüssel, Löschprüfung und Ableitungen

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-242`): signierter Nachweis, Hardware-Anker, signiertes Audit-Log, HPKE und Offline-Uhrregeln entfallen · **Ergänzt:** `D-191`, `D-193`, `D-197`, `D-229` · **SPEC:** §9

## Kontext
Schlüsselvernichtung allein ersetzt die physische Bereinigung aktiver Dateien nicht: Verschlüsselte personenbezogene Daten bleiben personenbezogene Daten. Umgekehrt erreicht die Bereinigung keine Dateisystemreste und Kopien. Beides ergänzt sich.

## Festlegung
1. **Schlüsselhierarchie:** Passphrase oder Schlüsseldatei → Hauptschlüssel → Store-DEK und Dokument-DEKs in `keys/subjects.kdb`, getrennt vom Datenlog. Widerruf mit Epochenwechsel (`D-221`, `D-229`). Eine Sicherung ohne Schlüsselmedium ist unlesbar; die Anleitung nennt das als Risiko und Nutzen.
2. **Löschprüfung in zwei Stufen:** erst strukturell über alle aktiven Schichten mit Positivkontrolle, dann Bytesuche in den Dateien. Grenzen: Dateisystemjournal, Snapshots, SSD-Reserve, Auslagerung, fremde Sicherungen.
3. **Ableitungen:** Zusammenfassungen tragen `derived_from`. Das Löschen einer Quelle löscht transitive Ableitungen mit.
4. **Aufbewahrungspflicht:** Verlangte Löschung unter Hold wird `Restricted` und nach dem Hold nachgeholt (`D-231`).
5. **Protokoll:** inhaltsfrei, zugriffsgeschützt, mit eigener Frist, exportierbar. Keine Signaturkette.
6. **Krypto-Bestand:** Argon2id mit `m = 64 MiB, t = 3, p = 4`; AES-256-GCM-SIV je Datensatz mit Schlüsselbindung; `mlock` für Schlüsselmaterial.
7. **Lieferkette:** Stückliste je Fassung, `cargo deny`, `cargo audit`.

## Abnahme
Abbruch nach jedem Schritt des Löschlaufs: 0 Treffer nach dem Fortsetzen; Prüfer findet die Positivkontrolle auch verschlüsselt; Hold führt zu `Restricted`.
