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
| `B-1253` | P2 | **Rangfolge hängt an unsichtbaren Dokumenten:** BM25 rechnet Häufigkeiten über die ganze Collection (`contextra-text/src/search.rs`); die Reihenfolge sichtbarer Treffer kann so etwas über fremde Begriffe verraten. Die ausgegebene Bewertung ist rangbasiert. Fertig: bewerten, mit Test belegen oder als Garantiegrenze festhalten. | — | `INV-ACL-1` | Statisch geprüft |
| `B-1254` | P3 | **Vorhandensein von Collections:** Wer einen ganzen Store lesen darf, unterscheidet eine Collection ohne sichtbare Dokumente (200, leer) von einer fehlenden (404). `degraded_signals` gelten ebenfalls für den ganzen Store. | — | `INV-ACL-1` | Statisch geprüft |
| `B-1255` | P2 | **Gruppen großer Verzeichnisse:** Entra ID liefert ab etwa 200 Gruppen statt der Liste nur einen Verweis (`_claim_names`); die Person hat dann keine Gruppen (abgewiesen, nicht geöffnet). Verschachtelte Claims (Keycloak `realm_access.roles`) werden nicht gelesen. | `B-1220` | `D-243` Nr. 3 | Ungeprüft |
| `B-1256` | P2 | **Entzug wirkt verzögert:** Ein Token gilt bis `exp`, ein geänderter oder entzogener Schlüssel erst nach Neustart; der Rückstand ist nicht sichtbar (`SPEC §7` Nr. 4). ID- und Zugriffstoken mit passendem `aud` werden nicht unterschieden. | — | `D-243` Nr. 3 | Statisch geprüft |
| `B-1257` | P2 | **Keine Begrenzung und kein Protokoll je Zugang:** Gleichzeitigkeit ist nur gesamt begrenzt; abgewiesene und erfolgreiche Anmeldungen werden nicht gezählt. Protokoll ohne Personenbezug (`B-1230`). | — | `SPEC §7` Nr. 7 | Statisch geprüft |
| `B-1258` | P3 | **Rollen ohne Oberfläche:** Pflegen und Datenschutz haben noch keinen Endpunkt; der Server nimmt noch nichts auf, die Abweisung unbeschrifteten Ingests (`D-243` Nr. 3) fehlt daher. Mit `B-1203`, `B-1204`, `B-766`. | `B-1204` | `D-243` Nr. 3 | Soll |
| `B-1259` | P2 | **Nur gegen Test-Aussteller geprüft:** Lauf gegen Keycloak und Entra ID (Discovery, `ca_file`, Proxy, Gruppen-Claim) fehlt. | — | `B-1205` | Ungeprüft |

## Wissen für Änderungen

- Rechte kommen nur aus `auth.rs` (`Identity`): `api.rs` baut den `Principal` aus `Identity::view`. Jede neue Oberfläche (auch MCP, `B-1203`) nutzt `identify` und wird in die Matrix in `tests/anmeldung.rs` aufgenommen. Außerhalb der Rechte antwortet sie wie bei etwas, das es nicht gibt.
- `jsonwebtoken` liest und prüft die Claims, `ring` die Signatur (`oidc.rs`). Die mitgelieferten Anbieter bleiben aus (`D-243` Nr. 3). EdDSA ist nicht unterstützt.
- Nur Fassade (I-FAS-1, `tests/arch/tests/fassade.rs`). Fristlauf und `doctor` laufen über `spawn_blocking`, weil sie die Platte blockierend lesen (`schedule.rs`).
- Suchtexte und Trefferinhalte stehen in keinem Protokoll; `B-1230` verlangt dafür noch einen Test.
- `GET /v1/health` antwortet auch bei `degraded` mit 200; die Überwachung wertet die Felder `status` und `last_failure` (`B-786`).
