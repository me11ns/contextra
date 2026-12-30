# D-192 — Einsatzprofile und Platzreserve

**Status:** Angenommen, neu gefasst 2026-12-30 (Weisung des Besitzers, `D-245` Nr. 5) · **Ergänzt:** `D-176`, `D-201` · **SPEC:** §2.5, §5

## Kontext
Vier Profile vervielfachen Tests und Grenzwerte. Seit `D-245` sind Roboter und Geräte Ziel; `Edge` wird dafür gebraucht.

## Festlegung
1. **Unterstützt:** `Standard`, `Regulated` und `Edge`. **Experimentell:** `Micro` (im Code wählbar, ohne Zusage und ohne Gate). Keines wird entfernt.
2. Überschreibungen werden in `build()` geprüft und scheitern mit benanntem Fehler statt still nachzugeben (`INV-CFG-1`).
3. Teilbudgets zusammen höchstens 88 % von `max_ram_mb`.

| Eigenschaft | `Standard` | `Regulated` | `Edge` |
| --- | --- | --- | --- |
| `max_ram_mb` | 4.096 | wie `Standard` | Vorgabe wie im Code, vor der Zusage messen |
| Datei / WAL-Segment / größter Datensatz | 64 / 32 / 4 MiB | gleich | 16 / 8 / 1 MiB |
| Verschlüsselung | Vorgabe im Server, in der Bibliothek wählbar | Pflicht | wählbar |
| Platzreserve zum Löschen | wählbar, mindestens 264 MiB wenn aktiv | Pflicht, mindestens 264 MiB | wählbar, mindestens 72 MiB wenn aktiv |
| Schlüssel auf demselben Datenträger (`D-191`) | erlaubt | abgelehnt | erlaubt mit Warnung |
| Löschfrist nach dem Ausblenden | 7 Tage | 24 Stunden | 7 Tage |
| Copy-on-Write-Dateisystem | nur mit `allow_cow_fs` | abgelehnt | abgelehnt |

4. Der Server wählt für personenbezogene Bestände `Regulated` und nennt das Profil in seiner Zustandsanzeige.

**Ist:** Die Werte zu `Edge` stammen aus `contextra-types` und `contextra-store` (statisch geprüft); abgenommen ist das Profil nicht (`B-796`).

## Abnahme
Voller Datenträger auf kleinem `ext4`: Löschen bis `Purged` gelingt in `Regulated`. Jede unzulässige Überschreibung hat einen Test. `Edge`: Fälle A bis D und die Löschtests laufen auch in diesem Profil (`B-796`).
