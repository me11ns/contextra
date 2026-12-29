# D-241 — Speicherkern: einfrieren, einmal abnehmen, sonst SQLite

> **Vorläufig (Besitzer, 2026-12-29):** noch nicht endgültig. Erst wird mit einer unabhängigen Prüfung verglichen. Bis dahin keinen Code, Zweig oder Vertrag aufgrund von `D-240` bis `D-243` streichen (`B-1200`, `B-1210`, `B-1228` ruhen).

**Status:** Angenommen 2026-12-29 · **Ersetzt:** `D-208` (Store-Teil), `D-209` (Format-9S-Teil), `D-210`, `D-217` und die Eskalationsstufen aus `D-207`/`D-211` · **Ändert:** `D-182`, `D-184`, `D-192`, `D-196`, `D-201`, `D-223`, `D-225` · **SPEC:** §5, §10

## Kontext

Der eigene Kern verbraucht die meiste Arbeit und liefert dem Käufer keinen sichtbaren Vorteil. Drei Zielarchitekturen (`Single-Truth-8R`, `Blob-V6`, Format 9S) und ein halb fertiger Umbau stehen nebeneinander. Belege:

- Löschkanarie (`evidence/2026-12-24-loeschkanarie/README.md`): Der eigene Kern und SQLite als reiner Schlüssel-Wert-Speicher hatten beide 0 Treffer und 0 falsche `Purged`. Eine Einzellöschung schrieb im eigenen Kern 44 bis 51 MB in 4,5 bis 4,9 s, in SQLite 0,48 bis 0,61 MB in rund 50 ms. Der Lauf ist nur eingeschränkt vergleichbar: unter `strace`, vor dem Teilfix `B-590`, und der SQLite-Adapter (rund 130 Zeilen) hatte weder Belege noch Fristen noch Schlüssel.
- Die Ausschlussgründe gegen Fremdspeicher in `D-211` (`0 unsafe` in Abhängigkeiten, `O_DIRECT`, Rust 1.89) waren selbst gesetzt und nützen keinem Kunden.
- Der Umbau auf einen Kern ohne `tokio` (`wt/m4f-actor`, 105 Dateien, 21 Commits vor und 55 hinter `main`) ändert für den Nutzer nichts Messbares.

## Optionen

- **A: Umbau zu Ende führen.** Verworfen: kein Nutzen für den Käufer, hohes Risiko in genau dem Teil, der stabil werden soll.
- **B: Sofort auf SQLite wechseln.** Verworfen: Löschjournal, Belege, Holds, Schlüssel je Dokument und Commit-Vertrag der Engine hängen am eigenen Kern. Der Wechsel verschöbe die Pilotfassung, ohne dass ein Defekt ihn heute erzwingt.
- **C: Einfrieren, einmal messen, bei Fehlschlag wechseln.** Gewählt. Der Server setzt auf der Fassade auf und bemerkt einen späteren Wechsel nicht.

## Festlegung

1. **Eingefroren.** Am Speicherkern wird nur noch gearbeitet an: Datenverlust, Löschfehlern, Sicherung mit Löschnachlauf, Entfernen von Code. Keine neuen Formate, keine neuen Zugriffswege.
2. **Gestrichen:** `Blob-V6`, Format 9S, der Umbau ohne `tokio` samt Zweig `wt/m4f-actor`, das Zeilenbudget `<= 30.000`, die Portschicht `CommitSink`/`KvRead`, `RankedMutex` für alle Sperren als Pflicht. Die befristete Ausnahme `E29` in `deny.toml` wird vor dem 2027-04-30 in eine dauerhafte umgewandelt (`B-1212`), sonst wird die CI an diesem Tag rot.
3. **Eine Wahrheit bleibt das Ziel.** `CSG2` verdoppelt Daten, Verdichtung und Löschung und war Ursache der bekannten Startfehler (`B-511`). Es wird entfernt, **ohne** auf den Umbau zu warten: Die Indizes entstehen beim Öffnen aus den Tabellen; ein Index-Cache kommt nur dazu, wenn die Startzeit das Ziel verfehlt.
4. **Eine Abnahme** (`B-539`, Verfahren in `D-207`), Frist **2027-03-31**, auf dem Entwicklungsrechner mit dem Release-Binary:

| Prüfung | Bestanden, wenn |
| --- | --- |
| Dauerhaftigkeit | 10 Läufe mit 100.000 Dokumenten: laden, hart beenden, öffnen; 0 verlorene Bestätigungen, 0 verweigerte Starts |
| Stromausfall | LazyFS und `dm-log-writes` ohne verlorene oder halbe Commits |
| Löschen | 100 Einzellöschungen im Bestand von 100.000: 0 Reste, p95 höchstens 2 s; jede unterbrochene Löschung erhält nach dem Fortsetzen einen Beleg |
| Start | sauberer Start mit 100.000 Dokumenten höchstens 5 s |
| Speicher | höchstens 1 GiB RSS nach dem Laden von 100.000 Dokumenten mit 384 Dimensionen |

5. **Ausstieg.** Scheitert eine Prüfung nach **einer** Korrekturrunde oder ist die Frist ohne vollständige Messung verstrichen, wird der Kern durch SQLite als Schlüssel-Wert-Speicher hinter dem heutigen Commit-Vertrag ersetzt. Werte werden vorher durch `contextra-crypto` versiegelt, `secure_delete` und Rücksetzen des WAL gehören zum Löschweg, `D-222` bleibt der Vertrag. Es gibt dann keine zweite Korrekturrunde und keine dritte Architektur.
6. Schreibverstärkung (`AB-5`) ist nur noch Messwert, kein Gate: Der Zielrechner ist ein Server, kein Flash-Gerät.

## Folgen

`docs/SPEC-IMPL-8R.md` gilt nur noch für den Rückbau von `CSG2`. `docs/SPEC-IMPL-DR1.md` und `docs/SPEC-IMPL-DR2.md` sind Nachschlagewerke ohne Vorgabekraft und entfallen mit diesem Rückbau.

## Abnahme

Die Tabelle in Nr. 4 ist mit Rohdaten unter `evidence/` belegt oder der Ausstieg nach Nr. 5 ist beschlossen und im Backlog.
