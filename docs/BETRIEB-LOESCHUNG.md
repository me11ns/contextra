# Betriebsanleitung Löschung

> Beschreibend (Rang 6). Verbindlich sind [`SPEC §9.2`](SPEC.md) und `§9.2.1`; offene Arbeit steht in [`BACKLOG.md`](../BACKLOG.md). Diese Anleitung ist keine Rechtsberatung und sagt **keine DSGVO-Konformität** zu. Ein externes Audit liegt nicht vor.
>
> **Stand 2026-12-29, vor 1.0.** Die Löschkriterien `L-1` bis `L-10` sind nicht vollständig nachgewiesen. „Ist“ heißt: am Code nachgelesen (Datei:Zeile), nicht in jedem Fall ausgeführt. Zeilennummern stammen vom 2026-12-24 und können verschoben sein.

## 1. Was eine Löschung heute tut (Ist)

| Aufruf | Wirkung | Beleg |
| --- | --- | --- |
| `contextra erase <QUELLE>` (`--stage purged`, Standard), `Contextra::delete_source`, `Contextra::erase_batch`, MCP `contextra_erase` | Entfernt die Quelle aus den aktiven Dateien im `data_dir` und durchsucht bei Klartextspeicher stichprobenartig nach ihr | `crates/contextra/src/erase.rs:1-8` |
| `erase --stage crypto-erased` | Nur im verschlüsselten Store: widerruft die Schlüssel der Dokumente. Ersetzt `purged` nicht; Kopien mit altem Schlüsselstand bleiben lesbar | `crates/contextra-cli/src/commands.rs`, `erase` |
| `contextra drop-collection`, `contextra erase-tenant`, MCP `contextra_drop_collection` | Löscht eine ganze Sammlung oder alle Sammlungen eines Mandanten; ohne Plattenprüfung und ohne eigenen Löschbeleg (`B-737f`) | `crates/contextra-mcp/src/tools_crud.rs` |
| `contextra hold`, MCP `contextra_hold_set` | Sperrt ein Dokument gegen Löschung und Fristlauf (`D-231`); gelöscht wird nach dem Aufheben | `crates/contextra-cli/src/lib.rs` |
| `contextra delete <QUELLE>`, `erase --stage retired`, MCP `contextra_delete` | Nur Ausblenden; die Bytes bleiben bis zu einem Löschlauf oder `purge` | `crates/contextra/src/erase.rs:65-66` |
| `contextra purge`, `Contextra::purge` | Entfernt alle zurückgezogenen Quellen und überschriebenen Fassungen | `crates/contextra/src/lib.rs:381-386`, `crates/contextra-cli/src/commands.rs:259` |
| `erase --resume`, `Contextra::resume_erasures` | Setzt angenommene, offene Löschungen fort; ein geöffneter Prozess tut das auch selbst | `crates/contextra-engine/src/engine.rs:379` |
| `contextra verify-erased <QUELLE>` | Prüft Löschbeleg und Bestand: Exit `0` belegt, `3` unbekannt, `7` vorhanden oder offen | `crates/contextra-cli/src/commands.rs:322-326` |

Die MCP-Löschwerkzeuge sind über `contextra mcp --allow-write --allow-erase` (`crates/contextra-cli/src/mcp.rs:49`) und ebenso über das Binary `contextra-mcp-server --allow-write --allow-erase` (`crates/contextra-mcp/src/bin/contextra-mcp-server.rs`, `B-811`) einschaltbar; beide öffnen den Store mit `with_erase_reserve(true)` und unterstützen `--data-dir` (mit `CONTEXTRA_DATA_DIR`-Fallback). `contextra_erase` nutzt standardmäßig `await = "purged"` (`#A1`).

**Was ein Nachweis sagt:**

- `basis=content_scan`: Siegel des Löschkerns und Stichprobe auf der Platte. `disk_check=sample_clean` heißt nur: Fenster von höchstens 64 Byte aus Anfang, Mitte und Ende wurden nicht gefunden (`crates/contextra/src/erase.rs:40-55`, `B-760`).
- `basis=seal`: nur das Siegel. Das ist im verschlüsselten Store der Regelfall, ebenso nach einem Abbruch vor der Bytesuche (`D-226`).
- `verify-erased --bytes <FOLGE>` (`scan_bytes`) ist eine reine Bytesuche und **kein** Löschnachweis.
- `exceptions` nennt, was das Siegel nicht abdeckt, etwa Hardlinks. „unbekannt“ heißt nicht „keine“.
- `OverlappingSnapshotPinned` steht nie neben `Purged`: Ein Leser von vor der Sperre liest länger als 2 s. Die Stufe bleibt `Purging`, die Löschung läuft nach seinem Ende von selbst weiter (`D-222` Nr. 14).

## 2. Was sie nicht tut (Ist)

- **Ohne Löschliste kein Schutz vor zurückgespielten Sicherungen** (Abschnitt 4.3).
- **Kein signierter Löschbeleg.** Bewusst gestrichen (`D-242`): Der Betreiber würde sich selbst bestätigen.
- **Kein Abgleich mit der Quelle.** Eine im Dateiserver gelöschte Datei bleibt in Contextra, bis sie hier gelöscht wird (Soll, `B-1204`).
- **Keine Suche nach Personen** (Abschnitt 4.2) und kein Export.
- **Nicht durchgehend absturzgeprüft.** Offene Aufträge werden fortgesetzt, aber die Abnahme gegen das Release-Binary mit `SIGKILL` ist noch nicht vollständig grün (`B-1003`, `B-1004`).

## 3. Garantiegrenze (`SPEC §9.2` Nr. 7)

Die Byte-Prüfung gilt **ausschließlich für aktive Dateien im `data_dir`**. Nicht erfasst sind Dateisystem-Journale, Copy-on-Write-Snapshots, SSD-/eMMC-Reserveblöcke (Wear-Leveling/FTL), Swap, Core-Dumps, Prozessspeicher bis zur Freigabe, externe Sicherungen und Checkpoints sowie Caches externer Inferenzdienste. Auch im `data_dir` ist die Prüfung eine Stichprobe (Abschnitt 1).

### 3.1 Restrisiko: Metadaten- und Chiffretextlängen-Leakage

Auch bei aktivierter Verschlüsselung im Ruhezustand bleiben Metadaten außerhalb der verschlüsselten Payloads im `data_dir` beobachtbar: Dateianzahl, Dateigrößen, Zeitstempel, Verzeichnisstruktur, Segment- und Datei-Wachstum sowie Chiffretextlängen können Rückschlüsse auf Dokumentgrößen, Bestandsvolumen oder Löschaktivitäten zulassen. Ebenso enthalten Löschbelege und das Löschjournal zwar keinen Klartext, aber pseudonymisierte Metadaten (Auftrags-IDs, Zeitstempel, Ausnahmen, schlüsselbezogene Einträge; vgl. `B-764`). Das `data_dir` muss daher durch enge Dateisystemrechte (`0700`), Zugriffsbeschränkung auf Host-Ebene und Festplattenverschlüsselung (FDE) vor unbefugter Einsicht geschützt werden.

## 4. Pflichten des Betreibers

### 4.1 Fristlauf einplanen

Die Bibliothek hat keinen eigenen Takt für zurückgezogene Quellen. Die Frist (7 Tage, `PurgeDeadline::Regulated` 24 h) hält sie nur ein, wenn `PurgeSchedule::run_if_due` mindestens im Abstand der halben Frist aufgerufen wird; die Uhr muss die des Stores sein (`crates/contextra/src/purge_schedule.rs:1-11`, `B-761`).

- Eigene Anwendung: Scheduler mit `PurgeSchedule` betreiben.
- `contextra mcp` und `contextra-mcp-server` rufen ihn selbst, solange sie laufen (`crates/contextra-mcp/src/server.rs:112-122`).
- CLI: nur `ingest`, `search`, `delete` und `erase` prüfen die Frist beiläufig (`crates/contextra-cli/src/commands.rs:47,90,110,134,224`). Ohne Dauerprozess `contextra purge` zeitgesteuert starten, mit Abstand zur Frist.
- CLI und MCP rechnen mit 7 Tagen, mit `--profile regulated` mit 24 Stunden.
- Läuft kein Prozess, gibt es keine Zusage; der nächste Aufruf holt nach.

Unabhängig davon verdichtet ein geöffneter Store eigene Grabsteine und Altfassungen zur Frist. Das ersetzt den Fristlauf nicht; bekannte Reste: `B-599`, `B-761`.

### 4.2 Zuordnung Person → Quelle

Gelöscht wird nach Quelle oder Dokumentschlüssel. Welche Quellen eine Person betreffen, schlägt `contextra person search --name "Voller Name" [--email …] [--id …]` vor (`B-766`, `SPEC §9.2`), ohne Vollständigkeitszusage: Ein Mensch prüft jeden Treffer und nimmt Quellen hinzu, die die Suche nicht finden kann (Umschreibungen, Scans ohne Text). Danach `person export <QUELLE>... --collection <NAME> --out <DATEI>` für die Auskunft, `erase` oder `hold set`. Die Auskunft enthält Klartext und ist vom Betreiber zu schützen und zu löschen; die Suchbegriffe stehen im Shell-Verlauf. Ein Dokument mit eigenem Schlüssel findet `verify-erased` nur über diesen Schlüssel, nicht über die Quelle (`B-763`). Die Originaldateien außerhalb des `data_dir` löscht Contextra nicht.

### 4.3 Sicherungen, Schlüssel, Wiederherstellung

- `keys.hdr` und `keys/subjects.kdb` liegen **im** `data_dir`. Eine Kopie des Verzeichnisses enthält sie mit; wer die Passphrase oder Schlüsseldatei hat, liest auch später gelöschte Daten aus der Kopie.
- Schlüsseldatei oder Passphrase getrennt von den Sicherungen aufbewahren. Eine Schlüsseldatei im `data_dir` wird abgelehnt; dasselbe Gerät löst in CLI und MCP nur eine Warnung aus (`crates/contextra-crypto/src/provider.rs:180-194`, `crates/contextra-mcp/src/key_source.rs:83-86`). Ohne Schlüsselquelle speichert Contextra im Klartext.
- Der Schlüsselwiderruf wirkt nicht auf Sicherungen, die `keys/` von damals enthalten. Die Trennung macht eine alte Sicherung **nicht** unlesbar. Eine Aufbewahrungs- und Löschregel für Sicherungen ist nötig.
- **Löschliste einrichten** (`D-193`): Bibliothek `with_deletion_list`, CLI und MCP `CONTEXTRA_DELETION_LIST=<Datei außerhalb des data_dir>`. Der Server nennt sie je `[[store]]` als `deletion_list` und startet ohne sie nicht. Einmal angegeben, merkt sich der Bestand den Pfad. `Regulated` öffnet ohne Liste nicht. Jede Löschung und jeder Hold steht dort, bevor er bestätigt wird; beim Öffnen wird nachgeholt, was ein zurückgespielter Bestand nicht kennt.
- **Die Liste nie mit dem `data_dir` sichern oder zurücksetzen.** Eine mit zurückgesetzte, ältere Liste ist nicht erkennbar. Sie auf einem anderen Datenträger halten und selbst gegen Verlust sichern; eingespielt wird immer die neueste. Sie enthält keine Inhalte (Hashes, Zeiten, `hold_id`; also keine Personendaten in `hold_id`).
- **Fehlt oder beschädigt:** Der Store öffnet nicht und nennt den Grund. Ist die Liste endgültig verloren, beginnt `CONTEXTRA_DELETION_LIST_RECREATE=1` ausdrücklich eine neue; frühere Löschungen sind dann nach jeder Wiederherstellung von Hand erneut auszuführen und mit `verify-erased` zu prüfen.
- Löschungen vor dem Einrichten der Liste stehen nicht darin. Einen vorhandenen Bestand übernimmt `Regulated` nur mit einmal gesetztem `CONTEXTRA_DELETION_LIST_RECREATE=1`.
- **Sichern** (`D-229`): das ganze `data_dir` samt `keys/`, bei geschlossenem Store. **Zurückspielen** nur als Ganzes; Daten und Schlüsseldateien verschiedener Stände nie mischen. Schlüsseldateien nicht zusätzlich einzeln kopieren. Aufbewahrungsdauer der Sicherungen höchstens so lang wie die zugesagte Löschfrist. Ohne Sicherung macht der Verlust von `keys/subjects.kdb` den ganzen Store unlesbar.

### 4.4 System

- **Swap, Core-Dumps, Ruhezustand:** abschalten oder verschlüsseln. Besonders geschützt sind nur Seiten des Schlüsseltresors (`crates/contextra-sys/src/vault.rs:4`), nicht Klartexte und Indizes im Prozessspeicher.
- **Copy-on-Write (btrfs, ZFS, APFS, ReFS):** Ohne Profil oder mit `Standard` öffnet die Fassade solche Dateisysteme. Die Profile `Micro`, `Edge` und `Regulated` lehnen sie mit `UnsupportedFilesystem` ab (`D-201`), also auch das Standard-Dateisystem von macOS (APFS): dort ein HFS+-Volume verwenden. Snapshots selbst verwalten.
- **Festplattenverschlüsselung (FDE)** für Daten-, Swap- und Sicherungsträger. Sie schützt gegen Verlust des Geräts, entfernt aber nichts.
- **Hardlinks:** keine Hardlink-Sicherungen (etwa `cp -al`) des `data_dir`. Entfernt wird nur der eigene Name; das steht als Ausnahme im Beleg (`crates/contextra-store/src/erasure/mod.rs:1479-1484`). `erase`, `delete`, `purge`, `erase --resume` und `verify-erased` enden dann mit `7` (`D-230`); `verify-erased` bleibt für diese Quelle bei `7`.

### 4.5 Externe Inferenzdienste

Ist ein Embedder konfiguriert, erhält er Textabschnitte und Suchanfragen. Contextra löscht dort nichts: Logs und Caches des Dienstes sind gesondert zu regeln. Entfernte Endpunkte brauchen in der CLI `CONTEXTRA_ALLOW_REMOTE_ENDPOINT`.

### 4.6 Abgeleitete Dokumente (`DerivedPolicy`)

Vorgabe ist `Reject`: Die Löschung wird abgewiesen, solange Ableitungen bestehen. `Cascade` (`--cascade`) löscht sie mit, `Keep` (`--keep-derived`) behält sie, ohne gesonderte Bestätigung (`B-765`). `Keep` nur, wenn die Ableitung keinen Personenbezug trägt oder eine eigene Rechtsgrundlage hat; das prüft der Betreiber. Erkannt werden nur Ableitungen, die als solche (`derived_from`) eingetragen sind (`crates/contextra-engine/src/collection/relations.rs:469`). Eine ohne diesen Eintrag gespeicherte Zusammenfassung bleibt liegen.

### 4.7 Rollenabgrenzung und rechtliche Rahmenbedingungen (keine Rechtsberatung)

Die folgenden Hinweise dienen der technischen und organisatorischen Einordnung beim Betrieb und ersetzen keine Rechtsberatung:

- **Rollenabgrenzung (reine On-Premise-Software):** Contextra ist eine lokal eingebettete Bibliothek bzw. On-Premise-Software ohne Telemetrie, ohne Fernwartung, ohne Cloud-Steuerungsebene und ohne Key-Escrow. Der Hersteller erhält keinen Zugriff auf Daten, Schlüssel oder Systeme des Betreibers und handelt nicht als Auftragsverarbeiter. Rechtsgrundlagen, Betroffenenrechte, Aufbewahrungs- und Löschkonzept liegen vollständig beim Betreiber (sowie ggf. bei von ihm angebundenen externen Inferenzdiensten, Abschnitt 4.5).
- **§ 35 Abs. 1 BDSG unanwendbar:** Bei regulärem digitalem RAG- und Datenbankbetrieb (elektronische, automatisierte Datenverarbeitung) greift die Ausnahme des § 35 Abs. 1 BDSG („nicht automatisierte Datenverarbeitung“ bzw. unverhältnismäßig hoher Aufwand aufgrund der besonderen Art der Speicherung) grundsätzlich **nicht**. Ein Verzicht auf die physische Löschung im `data_dir` lässt sich nicht auf § 35 Abs. 1 BDSG stützen.
- **Gesetzliche Aufbewahrungsfristen (BEG IV):** Seit dem Vierten Bürokratieentlastungsgesetz (BEG IV) beträgt die handels- und steuerrechtliche Aufbewahrungsfrist für **Buchungsbelege** grundsätzlich **8 Jahre** (statt zuvor 10 Jahre; § 257 HGB, § 147 AO; andere Unterlagen wie Jahresabschlüsse und Handelsbücher weiterhin 10 Jahre, Geschäftsbriefe 6 Jahre). Contextra ist kein Archiv. Ein Hold sperrt einzelne Dokumente gegen Löschung, ersetzt aber keine revisionssichere Aufbewahrung; aufbewahrungspflichtige Unterlagen gehören in ein geeignetes Archivsystem.
- **EU AI Act — Log-Aufbewahrung (6 Monate):** Die Pflicht zur mindestens **6-monatigen Aufbewahrung** automatisch erzeugter Logs (Art. 12, Art. 19, Art. 26 Abs. 6 Verordnung (EU) 2024/1689) gilt **nur für Hochrisiko-KI-Systeme** (ab dem **02.12.2027**). Allgemeine RAG-Einsätze außerhalb des Hochrisiko-Bereichs fallen nicht automatisch darunter; die Einstufung des Gesamtsystems obliegt dem Betreiber.

## 5. Alarme

| Signal | Bedeutung und Reaktion |
| --- | --- |
| Exit `7` von `erase`, `purge`, `verify-erased` | Reste, offen oder nicht belegt: Löschung **nicht** als erledigt melden |
| `stage` `purging` trotz `occurrences` 0, `disk_check` `not_possible:…` (Klartextspeicher) | Nach einer Quelle konnte nicht gesucht werden (Text geteilt, zu kurz oder unbestätigt). Nicht als erledigt melden; `verify-erased` je Quelle zeigt den Beleg (`B-862`) |
| `stage` nicht `purged` (auch leer), `disk_check` nicht `sample_clean`, `basis=seal` | Ergebnis und Grundlage prüfen und mit festhalten |
| `contextra doctor`: `open_erasures`, `pending_documents`, `outstanding_files`, `stuck_documents` ungleich 0 | Offene Löschung; `erase --resume`. `stuck_documents` braucht Eingriff |
| `contextra doctor`: `oldest_retired_at_ms` älter als die Frist, `retired_age_unknown` über 0 | Fristlauf fehlt. `doctor` endet dann mit `7` (`D-230`, `crates/contextra-cli/src/commands.rs`, `doctor_exit`) |
| MCP `contextra_erase_status`: `purge_error` | Fristlauf des Servers gescheitert |
| Log „Löschfrist überschritten: …“ (CLI), „Löschfrist: Bereinigung gescheitert“ (MCP) | wie oben |

`contextra doctor` öffnet den Store und kann nicht neben einem laufenden Server arbeiten (Verzeichnissperre, Exit `4`).

## 6. Soll (nicht zugesagt, nicht verfügbar)

Löschabgleich mit der Quelle (`B-1204`), Personensuche am Server (`B-766`), Server mit eigenem Fristtakt (`B-1202`). Stand: [`BACKLOG.md`](../BACKLOG.md).
