# Backlog: `contextra-graph`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-graph --locked`; Löschtest: `tools/cc/iso.sh cargo test -p contextra --locked --features graph --test graph_loeschen`.
- **Änderungen wirken auf:** Fassade (Feature `graph`).
- **Neue Kennungen:** `B-1400` bis `B-1449`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1400` | P2 | Nutzen und Laufzeit messen (`benches/graph_bench.rs` sowie Laden über die Fassade). Jede Abfrage lädt ihren Ausschnitt neu; ein Zwischenspeicher nur bei belegtem Bedarf, er müsste am Löschen teilnehmen und braucht mehr als den einen `ContentObserver` des Kerns. Bis dahin keine Leistungsaussage. | — | `D-248` | Ungeprüft |
| `B-1401` | P3 | Das Laden hält die Lesesperre der Collection bis zu `max_edges` Kanten lang und ist nicht per Frist abbrechbar. | `B-1400` | `SPEC §2.2` | Statisch geprüft |
| `B-1402` | P3 | Verfahren aus den Altständen nicht übernommen: APPRH- und TL-HFD-Diffusion, Forward-Push, Community-Erkennung, Perkolation, Kantenverstärkung (experimentell oder früher gestrichen). | — | `D-248` Nr. 6 | Statisch geprüft |
| `B-1403` | P3 | Eigene Persistenz (CSR-Datei), Tombstones, Kaskaden-Warteschlange und Sitzungsbaum nicht übernommen: Kanten liegen in den Chunks (`D-202`), Pfadsuche und Ableitungskaskade hat der Kern. Sitzungsbaum hätte keinen Löschweg. | — | `D-248` Nr. 4, 5 | Statisch geprüft |

## Wissen für Änderungen

- Die Fassade hält keinen Graphen zwischen Abfragen. Wer das ändert, muss jeden Lösch- und Schreibweg erfassen (`ContentObserver`) und `graph_loeschen` erweitern.
- `TimeScope::known_at_ms` filtert beim Laden, `valid_at_ms` beim Laden und Traversieren.
- Liefert eine Grenze weniger, als da ist, steht `truncated` im Ergebnis. PageRank gilt nur für den geladenen Ausschnitt bis `max_depth`.
