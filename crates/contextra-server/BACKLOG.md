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
| `B-1254` | P3 | **Vorhandensein von Collections:** Wer einen ganzen Store lesen darf, unterscheidet bei Suche und Kontext eine Collection ohne sichtbare Dokumente (200, leer) von einer fehlenden (404); Listen und Dokumentabruf tun das nicht. `degraded_signals` gelten ebenfalls für den ganzen Store. | — | `INV-ACL-1` | Statisch geprüft |
| `B-1255` | P2 | **Gruppen großer Verzeichnisse:** Entra ID liefert ab etwa 200 Gruppen statt der Liste nur einen Verweis (`_claim_names`); die Person hat dann keine Gruppen (abgewiesen, nicht geöffnet). Verschachtelte Claims (Keycloak `realm_access.roles`) werden nicht gelesen. | `B-1220` | `D-243` Nr. 3 | Ungeprüft |
| `B-1256` | P2 | **Entzug wirkt verzögert:** Ein Token gilt bis `exp`, ein geänderter oder entzogener Schlüssel erst nach Neustart; der Rückstand ist nicht sichtbar (`SPEC §7` Nr. 4). ID- und Zugriffstoken mit passendem `aud` werden nicht unterschieden. | — | `D-243` Nr. 3 | Statisch geprüft |
| `B-1257` | P2 | **Keine Begrenzung und kein Protokoll je Zugang:** Gleichzeitigkeit ist nur gesamt begrenzt; abgewiesene und erfolgreiche Anmeldungen werden nicht gezählt. Protokoll ohne Personenbezug (`B-1230`). | — | `SPEC §7` Nr. 7 | Statisch geprüft |
| `B-1258` | P3 | **Rollen ohne Oberfläche:** Pflegen und Datenschutz haben noch keinen Endpunkt. Aufgenommen wird nur über den Quellabgleich (`B-1204`), der Unzugeordnetes abweist. Mit `B-766`. | `B-766` | `D-243` Nr. 3 | Soll |
| `B-1259` | P2 | **Nur gegen Test-Aussteller geprüft:** Lauf gegen Keycloak und Entra ID (Discovery, `ca_file`, Proxy, Gruppen-Claim) fehlt. | — | `B-1205` | Ungeprüft |
| `B-1260` | P1 | **Schreiben und Löschen hinter abbrechbaren Anfragen:** `net.rs` und die Frist in `api.rs` verwerfen den Behandler bei Verbindungsende oder Zeitablauf. Lesen ist damit abbrechbar; eine Löschung darf es nicht sein (`D-225`). Fertig, bevor REST oder MCP schreiben: eigene, begrenzte Aufgabe, auf die das Ende wartet, mit Test. | `B-766` | `D-225`, `D-243` Nr. 2 | Statisch geprüft |
| `B-1261` | P2 | **KI-Werkzeug im Namen der Person:** `/mcp` nimmt nur `Authorization: Bearer`; OAuth nach MCP (Protected Resource Metadata, `WWW-Authenticate` mit `resource_metadata`) fehlt. Ein fester Schlüssel in Open WebUI gibt allen Nutzern dessen Rechte; er darf nur freigegebene Labels tragen (`D-243` Nr. 3), der Server erzwingt das nicht. Zu prüfen: Weiterreichen des Nutzertokens durch Open WebUI. | `B-1205` | `D-243` Nr. 3 | Ungeprüft |
| `B-1262` | P3 | **Listen kosten den ganzen Bestand:** Jede Seite von `/v1/collections` und `…/documents` liest alle Manifeste (`ops::visible`), der Dokumentabruf alle Abschnitte. Begrenzt ist die Gleichzeitigkeit, nicht die Arbeit je Anfrage. | `B-1069` | `D-198` | Statisch geprüft |
| `B-1263` | P3 | **Beschreibung nur deutsch:** `openapi.json` und Werkzeugbeschreibungen; `D-243` Nr. 5 verlangt auch Englisch. | `B-1205` | `D-243` Nr. 5 | Soll |
| `B-1264` | P3 | **Kleine Abweichungen der Lesewege:** Ein ganz als verdächtig markiertes Dokument steht in der Liste, sein Abruf meldet 404. `RecallContext` reicht `security_index_rebuilding` nicht durch; der Server fragt bei leerem Ergebnis mit einer Suche nach (`ops::context`). | — | `D-243` Nr. 2 | Statisch geprüft |
| `B-1265` | P1 | **Abgleich nur gegen lokale Verzeichnisse geprüft:** Lauf gegen echte SMB- und NFS-Einhängungen fehlt (Abbruch, `ESTALE`, träge ausgehängte Unterfreigaben, Groß-/Kleinschreibung und Unicode-Form der Regelpfade: eine nicht mehr passende engere Regel lässt die weitere gelten, sichtbar nur als `unused_rules`). Eine ausgefallene Unterfreigabe unter der Markierung sieht leer aus; unter den Schwellen löscht sie. | — | `INV-SYNC-1` | Ungeprüft |
| `B-1266` | P2 | **Hängender oder langer Abgleich:** Ein blockierendes Lesen auf einer harten NFS-Einhängung hält auch das geordnete Ende auf; ein überfälliger Lauf bleibt `ok` (wie `B-1251`). Jeder Lauf liest und hasht alle Dateien. Die Plattenprüfung läuft je 64 Dokumente. Ein Wechsel von `root` lässt den alten Bestand unberührt, auch seine Rechte. | `B-1265` | `D-243` Nr. 4 | Statisch geprüft |
| `B-1267` | P3 | **Rechte aus den ACLs der Freigabe** statt aus der Zuordnungsdatei. | `B-1265` | `D-243` Nr. 4 | Soll |

## Wissen für Änderungen

- Quellabgleich (`B-1204`): Takt, Rechtedatei, Zustand und Bestätigung in `source.rs`; die Schutzregeln in `contextra/src/sync.rs`. Zustand und Protokoll nennen nie Pfade oder Meldungen der Engine, nur Klassen und Regelnummern.
- Rechte kommen nur aus `auth.rs` (`Identity`): `api.rs` baut den `Principal` aus `Identity::view`. Neue lesende Vorgänge kommen nach `ops.rs`, damit REST (`api.rs`, `REST` und `openapi.json`) und MCP (`mcp.rs`) sie gleich bedienen; jede Oberfläche wird in die Matrix in `tests/anmeldung.rs` aufgenommen. Außerhalb der Rechte antwortet sie wie bei etwas, das es nicht gibt.
- `jsonwebtoken` liest und prüft die Claims, `ring` die Signatur (`oidc.rs`). Die mitgelieferten Anbieter bleiben aus (`D-243` Nr. 3). EdDSA ist nicht unterstützt.
- Nur Fassade (I-FAS-1, `tests/arch/tests/fassade.rs`). Fristlauf und `doctor` laufen über `spawn_blocking`, weil sie die Platte blockierend lesen (`schedule.rs`).
- Suchtexte und Trefferinhalte stehen in keinem Protokoll; `B-1230` verlangt dafür noch einen Test.
- `GET /v1/health` antwortet auch bei `degraded` mit 200; die Überwachung wertet die Felder `status` und `last_failure` (`B-786`).
