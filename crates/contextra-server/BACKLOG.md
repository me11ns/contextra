# Backlog: `contextra-server`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-server --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-server`).
- **Änderungen wirken auf:** Endnutzer.
- **Neue Kennungen:** `B-1250` bis `B-1299`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1250` | P2 | **Langsame Leser:** Frist gilt für TLS-Aufbau, Kopfzeilen, Leerlauf und Bearbeitung, nicht für das Senden der Antwort. Wer nicht liest, hält eine von `max_connections` Verbindungen bis zum Ende; genug davon sperren auch die Zustandsabfrage aus. Fertig: Schreibfrist mit Test. | — | `D-243` Nr. 1 | Statisch geprüft |
| `B-1251` | P2 | **Hängender Fristlauf bleibt `ok`:** `status` wertet Fehlschlag, Befund und beendeten Takt, nicht das Alter von `last_check_unix_s`. Fertig: Ein überfälliger Lauf ergibt `degraded`. | — | `INV-DELETE-5` | Statisch geprüft |
| `B-1252` | P3 | **Nur Mandant `SYSTEM`:** Die Konfiguration kennt keinen Mandanten; Bestände anderer Mandanten sind weder durchsuchbar noch im Fristtakt (`B-761`). | — | `D-243` Nr. 6 | Statisch geprüft |

## Wissen für Änderungen

- Ohne Anmeldung (bis `B-1201`) baut `api.rs` je Anfrage einen `Principal` mit `access.public_labels` und `require_label`. `B-1201` ersetzt genau diese Stelle.
- Nur Fassade (I-FAS-1, `tests/arch/tests/fassade.rs`). Fristlauf und `doctor` laufen über `spawn_blocking`, weil sie die Platte blockierend lesen (`schedule.rs`).
- Suchtexte und Trefferinhalte stehen in keinem Protokoll; `B-1230` verlangt dafür noch einen Test.
- `GET /v1/health` antwortet auch bei `degraded` mit 200; die Überwachung wertet die Felder `status` und `last_failure` (`B-786`).
