# Backlog: `contextra-server`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-server --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-server`).
- **Änderungen wirken auf:** Endnutzer.
- **Neue Kennungen:** `B-1250` bis `B-1299`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1265` | P1 | **Abgleich nur gegen lokale Verzeichnisse geprüft:** Lauf gegen echte SMB- und NFS-Einhängungen fehlt (Abbruch, `ESTALE`, träge ausgehängte Unterfreigaben, Groß-/Kleinschreibung und Unicode-Form der Regelpfade: eine nicht mehr passende engere Regel lässt die weitere gelten, sichtbar nur als `unused_rules`). Eine ausgefallene Unterfreigabe unter der Markierung sieht leer aus; unter den Schwellen löscht sie. | — | `INV-SYNC-1` | Ungeprüft |

## Ruht (`D-245`)

Der Server ruht; der Code bleibt und muss grün bleiben. Neue P0 (Datenverlust, falscher Löscherfolg, Sicht ohne Recht) werden trotzdem oben eingetragen. Wortlaut der Aufträge: Git-Historie.

- `B-1250` Langsame Leser.
- `B-1251` Hängender Fristlauf bleibt `ok`.
- `B-1252` Nur Mandant `SYSTEM`.
- `B-1253` Rangfolge hängt an unsichtbaren Dokumenten.
- `B-1254` Vorhandensein von Collections.
- `B-1255` Gruppen großer Verzeichnisse.
- `B-1256` Entzug wirkt verzögert.
- `B-1257` Keine Begrenzung und kein Protokoll je Zugang.
- `B-1258` Rollen ohne Oberfläche.
- `B-1259` Nur gegen Test-Aussteller geprüft.
- `B-1260` Schreiben und Löschen hinter abbrechbaren Anfragen.
- `B-1261` KI-Werkzeug im Namen der Person.
- `B-1262` Listen kosten den ganzen Bestand.
- `B-1263` Beschreibung nur deutsch.
- `B-1264` Kleine Abweichungen der Lesewege.
- `B-1266` Hängender oder langer Abgleich.
- `B-1267` Rechte aus den ACLs der Freigabe.

## Wissen für Änderungen

- Quellabgleich (`B-1204`): Takt, Rechtedatei, Zustand und Bestätigung in `source.rs`; die Schutzregeln in `contextra/src/sync.rs`. Zustand und Protokoll nennen nie Pfade oder Meldungen der Engine, nur Klassen und Regelnummern.
- Rechte kommen nur aus `auth.rs` (`Identity`): `api.rs` baut den `Principal` aus `Identity::view`. Neue lesende Vorgänge kommen nach `ops.rs`, damit REST (`api.rs`, `REST` und `openapi.json`) und MCP (`mcp.rs`) sie gleich bedienen; jede Oberfläche wird in die Matrix in `tests/anmeldung.rs` aufgenommen. Außerhalb der Rechte antwortet sie wie bei etwas, das es nicht gibt.
- `jsonwebtoken` liest und prüft die Claims, `ring` die Signatur (`oidc.rs`). Die mitgelieferten Anbieter bleiben aus (`D-243` Nr. 3). EdDSA ist nicht unterstützt.
- Nur Fassade (I-FAS-1, `tests/arch/tests/fassade.rs`). Fristlauf und `doctor` laufen über `spawn_blocking`, weil sie die Platte blockierend lesen (`schedule.rs`).
- Suchtexte und Trefferinhalte stehen in keinem Protokoll; Ein Test dafür fehlt.
- `GET /v1/health` antwortet auch bei `degraded` mit 200; die Überwachung wertet die Felder `status` und `last_failure` (`B-786`).
