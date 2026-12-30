# Backlog: `contextra-kvcache`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-kvcache --locked`; Löschtest: `tools/cc/iso.sh cargo test -p contextra --locked --features kvcache --test kvcache_loeschen`.
- **Änderungen wirken auf:** Fassade (Feature `kvcache`).
- **Neue Kennungen:** `B-1350` bis `B-1399`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1350` | P2 | Nutzen messen: Es gibt keinen Aufrufer und keine Messung gegen den Cache einer Inferenz-Engine. Bis dahin keine Leistungsaussage. | `B-1244` | `D-248` | Ungeprüft |
| `B-1351` | P3 | Jede Inhaltsänderung entwertet alle offenen Tickets, auch fremder Collections; bei laufendem Einlesen wird kaum gespeichert. Erst bei belegtem Bedarf je Quelle verfolgen. | `B-1350` | `D-248` Nr. 6 | Statisch geprüft |
| `B-1352` | P3 | Verschlüsselung nicht übernommen: Ohne Auslagerung liegt der Schlüssel im selben Prozessspeicher wie das Chiffrat. Neu nur zusammen mit einer Auslagerung. | — | `D-248` Nr. 6 | Statisch geprüft |
| `B-1353` | P3 | Auslagerung auf Platte nicht übernommen: Die alte Fassung verschluckte Schreibfehler, und jede Datei müsste an der Löschkette teilnehmen. | — | `D-248` Nr. 4, 5 | Statisch geprüft |
| `B-1354` | P3 | Aus den Altständen nicht übernommen: Radix-Baum (die Suche ist linear über die begrenzte Eintragszahl), Attention-Verdrängung (keine Quelle für Scores), KIVI-Quantisierung (verlustbehaftet, braucht ein bekanntes Tensor-Format), Pinning und TTL, semantische Suche, Shards und Hintergrund-Worker. | `B-1350` | `D-248` Nr. 6 | Statisch geprüft |

## Wissen für Änderungen

- Ein Eintrag enthält Dokumentinhalt in Token und Zustand. Jede neue Schreib- oder Löschoperation der Engine muss `content_change` rufen; die Prüfung in `KvCache::lookup` verhindert nur das Ausliefern, nicht den Rest im Speicher.
- Abschnittsweises Löschen (`EraseTarget::Slots`) verwirft alle Einträge der Collection.
- Der Aufrufer muss alle Quellen nennen; ein ungenanntes Dokument übersteht seine Löschung.
