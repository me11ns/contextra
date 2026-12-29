# D-192 — Einsatzprofile und Platzreserve

**Status:** Angenommen, neu gefasst 2026-12-29 (`D-240`, `D-241`) · **Ergänzt:** `D-176`, `D-201` · **SPEC:** §2.5, §5

## Kontext
Vier Profile von 128 MiB bis 4 GiB zielten auf Geräte, die kein Kunde betreibt. Jedes Profil vervielfacht Tests und Grenzwerte.

## Festlegung
1. **Zwei Profile:** `Standard` und `Regulated`. `Micro` und `Edge` werden aus dem Code entfernt (`B-1211`); bis dahin sind sie nicht unterstützt.
2. Überschreibungen werden in `build()` geprüft und scheitern mit benanntem Fehler statt still nachzugeben (`INV-CFG-1`).
3. Teilbudgets zusammen höchstens 88 % von `max_ram_mb`.

| Eigenschaft | `Standard` | `Regulated` |
| --- | --- | --- |
| `max_ram_mb` | 4.096 | wie `Standard` |
| `MAX_FILE_BYTES` / WAL-Segment / größter Datensatz | 64 MiB / 32 MiB / 4 MiB | gleich |
| Verschlüsselung | Vorgabe im Server, in der Bibliothek wählbar | Pflicht |
| Platzreserve zum Löschen | wählbar, mindestens 264 MiB wenn aktiv | Pflicht, mindestens 264 MiB |
| Schlüssel auf demselben Datenträger (`D-191`) | erlaubt | abgelehnt |
| Löschfrist nach dem Ausblenden | 7 Tage | 24 Stunden |
| Copy-on-Write-Dateisystem | nur mit `allow_cow_fs` | abgelehnt |

4. Der Server wählt für personenbezogene Bestände `Regulated` und nennt das Profil in seiner Zustandsanzeige.

## Abnahme
Voller Datenträger auf kleinem `ext4`: Löschen bis `Purged` gelingt in `Regulated`. Jede unzulässige Überschreibung hat einen Test.
