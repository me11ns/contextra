<img width="3168" height="1344" alt="CONTEXTRA Banner" src="https://github.com/user-attachments/assets/443fa9d1-7b8f-4ffe-aa61-46e85f5a414a" />

<p align="center"><b>CONTEXTRA</b></p>
<p align="center"><i>Selbst betriebenes Unternehmenswissen für KI-Werkzeuge: deutsche Suche, Rechte und nachvollziehbare Löschung auf dem eigenen Rechner.</i></p>

---

> **Projektstand (Stand 2026-12-29):** CONTEXTRA befindet sich in aktiver Entwicklung vor Version 1.0. Der Store-Kern (Format 8) ist gegen Prozessabsturz und Fehlerinjektion geprüft; Stromausfall-Festigkeit auf Blockgeräten und Dauerhaftigkeit bei 100.000 Dokumenten sind noch nicht nachgewiesen (Abnahme `B-539`). <!-- claim:C-01 --> **Einen Server gibt es noch nicht**, nur Bibliothek, Kommandozeile und MCP über stdio. Die verbindliche Master-Spezifikation steht in [`docs/SPEC.md`](docs/SPEC.md), das Entscheidungsregister in [`docs/ENTSCHEIDUNGEN.md`](docs/ENTSCHEIDUNGEN.md), externe Aussagen und Kennzahlen in [`docs/CLAIMS.md`](docs/CLAIMS.md), die priorisierte Arbeitsliste in [`BACKLOG.md`](BACKLOG.md) und die automatisch generierte Crate-Karte in [`docs/WORKSPACE_MAP.md`](docs/WORKSPACE_MAP.md). Nachfolgend wird strikt zwischen **Ist-Stand im Code** und **Soll** getrennt.

---

## Was ist CONTEXTRA?

**Ziel** ist Contextra Server ([`D-240`](docs/entscheidungen/D-240-produkt-contextra-server.md)): ein Programm oder Container, der Unternehmensquellen liest, deren Rechte übernimmt, Suchanfragen von Menschen und KI-Werkzeugen mit Fundstelle beantwortet und Löschungen aus der Quelle nachzieht. Gedacht für Unternehmen mit 50 bis 1.000 Beschäftigten in Deutschland, Österreich und der Schweiz und für die Systemhäuser, die sie betreuen. Kein eigener Chat und kein Modellbetrieb: Contextra wird an vorhandene Oberflächen angeschlossen.

**Ist:** der Kern dafür als Rust-Bibliothek, CLI und lokaler MCP-Server. Was eine Löschung heute tut und was der Betreiber übernehmen muss, steht in [`docs/BETRIEB-LOESCHUNG.md`](docs/BETRIEB-LOESCHUNG.md). Contextra unterstützt die Umsetzung von Löschpflichten; eine Konformität wird nicht zugesagt.

Kernmerkmale:
- **Vollständig lokal & offline (`INV-EGRESS-1`):** Keine Cloud-Pflicht, kein offener Netzwerk-Port im Kern.
- **Deutsche & mehrsprachige Volltextsuche (`contextra-text`):** BM25 + `search_stoppable` mit deutschem Analyzer (`ß`→`ss`, Umlaute, Komposita-Zerlegung) und optionalem Feature `domain-vocabs`.
- **Vektorsuche (`contextra-vector`, `contextra-simd`, `contextra-infer-http`):** Flat/SQ8, HNSW und ACORN; lokale Embeddings (z. B. Ollama) optional, ohne Embedder arbeitet BM25-only degradiert weiter.
- **Gegen Prozessabsturz und Fehlerinjektion geprüfte Persistenz (`contextra-store`):** Eigener Speicher mit atomaren Commits und Fehlerinjektions-Tests (`C-01`, `C-06`). **Ist:** LSM mit `MFW5`-WAL, `SSTable V5` und `CSG2`-Segmenten (`STORE_FORMAT = 8`). **Soll:** `CSG2` entfällt ([`D-241`](docs/entscheidungen/D-241-speicherkern-einfrieren.md)).
- **Löschen:** physische Entfernung aus aktiven Dateien im `data_dir`, `contextra verify-erased`, Schlüssel je Dokument im verschlüsselten Store (`--stage crypto-erased`) und Legal Hold (`contextra hold`). Kein signierter Löschbeleg. **Es fehlt** der Schutz vor zurückgespielten Sicherungen (`B-782`). Alles nur innerhalb der Garantiegrenze.

---

## Ist-Stand im Code (Verifiziert / Statisch geprüft)

- **Rust-Bibliothek (`crates/contextra`):** Öffentliche Fassade (`Contextra`, `ContextraBuilder`, `open`, `ingest_path`, `search_text`, `recall`, `compact`, `compact_now`, `delete_source`, `erase_batch`, `resume_erasures`, `purge`, `change_passphrase`, `doctor`, `close`, `verify_erased`, `wal_inspect`, `wal_repair`; begrenzt auf ≤ 20 Methoden per `I-FAS-2`, `C-02`) sowie die freie Funktion `scan_bytes` (reine Bytesuche im `data_dir`). Baut mit Default-Features und mit `--no-default-features`.
- **CLI-Binary (`contextra` aus `crates/contextra-cli`):** `ingest`, `search`, `delete`, `erase`, `purge`, `drop-collection`, `erase-tenant`, `hold`, `person search`, `person export`, `verify-erased`, `doctor`, `wal inspect`, `wal repair`, `mcp`, `--help`, `--version`.
- **Stdio-MCP-Server (`crates/contextra-mcp`):** 18 registrierte Werkzeuge in drei Rechte-Stufen (`C-03`; Standard: nur Lesen; `--allow-write`: Schreiben/Retire/Compact; `--allow-erase` + `confirm: true`: physisches Löschen und Legal Hold).
- **Server (`crates/contextra-server`):** Binary `contextra-server <konfiguration.toml>` als einziger Besitzer der Stores; `GET /v1/health`, `POST /v1/search`, TLS, Löschfristen im eigenen Takt. Anmeldung über OIDC oder Zugriffsschlüssel (`contextra-server schluessel`), Gruppen auf Labels, ohne Recht unsichtbar; ohne Anmeldung nur auf ausdrückliche Einstellung und nur auf Loopback. Noch nicht gegen Keycloak oder Entra ID erprobt (`B-1259`).
- **Ingest (`crates/contextra-ingest`):** Einziger Chunker; `fmt-text` Default, Office-/E-Mail-Parser optional.
- **Bekannte Grenzen:** Verhalten bei 100.000 Dokumenten (Speicher, Öffnungszeit) ist nicht als Gate belegt (`C-04`, `C-05`); verschlüsselt höchstens 519.178 Dokumente je Store (`D-229`); ein Store gehört genau einem Prozess. Rechte je Dokument wirken im Kern, an CLI und MCP noch nicht durchgehend (`B-773`).

### Schnellstart (Build & Tests)

```sh
# Toolchain: Rust 1.89.0 (rust-toolchain.toml)
cargo check --workspace --all-targets --locked
cargo test -p contextra --locked
cargo test -p contextra-store --features fault-injection --test fault --locked
```

---

## Ehrliches Löschen & Garantiegrenze (`SPEC §9.2`, `D-101`, `D-203`)

- **`delete` (Bibliothek, CLI, MCP `contextra_delete`):** Logisches Ausblenden (Retire) ab `CommitSeq`; die Bytes bleiben auf der Platte. Weder `delete` noch eine Verdichtung (`compact`) entfernen sie verlässlich, das sichern nur `erase(…, Purged)` und `purge` zu.
- **Physische Bereinigung (`Purged`, Zielverhalten; offene Befunde in [`BACKLOG.md`](BACKLOG.md)):** `contextra erase` (Standard `--stage purged`), `Contextra::delete_source` und `Contextra::erase_batch` sollen Dokumente samt Vorversionen aus aktiven MemTables, SSTables, WAL- sowie Vektor-/Text-Segmenten im `data_dir` entfernen. Ein Erfolg ist nur die gemeldete Stufe `purged`; die Plattenprüfung dabei ist eine Stichprobe und sagt im verschlüsselten Store nichts aus. Zurückgezogene Quellen verschwinden nur dann fristgerecht, wenn ein Prozess den Fristlauf ausführt ([Anleitung](docs/BETRIEB-LOESCHUNG.md)).
- **Nachweis ohne Klartext:** `contextra erase <quelle> --report bericht.json` schreibt einen Bericht ohne Quellen und ohne Hashes (Position, Stufe, Zähler, Zeitstempel). Er ist nicht signiert. `contextra verify-erased <quelle> --data-dir <pfad> --json` prüft Löschbeleg und Bestand und nennt die Grundlage (`Exit 0` belegt gelöscht, `3` unbekannt, `7` vorhanden oder offen). `contextra verify-erased --bytes <folge>` sucht nur nach einer Bytefolge und belegt keine Löschung (`Exit 0` kein Treffer, `7` Treffer oder wegen Verschlüsselung nicht prüfbar). Unterbrochene Löschungen setzt `contextra erase --resume` fort; die Abnahme mit `SIGKILL` gegen das Release-Binary ist noch nicht vollständig grün (`B-1003`, `B-1004`).
- **Klare Grenzen:** Die Byte-Verifikation gilt ausschließlich für aktive Dateien im `data_dir`. Nicht erfasst sind Dateisystem-Journals (`ext4 jbd2`), Copy-on-Write-Snapshots (ZFS, btrfs, APFS, ReFS), SSD-/eMMC-Wear-Leveling, Swap, Core-Dumps, Prozessspeicher bis zur Freigabe, externe Backups oder Caches externer Inferenzdienste. Eine vollständige alte Sicherung enthält auch die Schlüssel von damals und bleibt damit lesbar; nach einer Rücksicherung sind spätere Löschungen erneut auszuführen. Dies ist keine Rechtsberatung.

---

## Weg zur Version 1.0 (Soll, [`D-240`](docs/entscheidungen/D-240-produkt-contextra-server.md))

1. **Fundament:** Rechte an allen Oberflächen, Löschungen überstehen eine Rücksicherung, Altlasten entfernt.
2. **Pilotfassung:** Server mit REST und MCP über HTTP, Anmeldung über OIDC, Abgleich einer Dateifreigabe samt Löschungen und Rechten.
3. **Bezahlte Piloten:** Verwaltungsseite, Scans und Tabellen, Microsoft 365 nach Bedarf.
4. **Version 1.0:** Speicherkern abgenommen, Rechte und Löschweg extern geprüft.

Aufträge und Abbruchregeln: [`BACKLOG.md`](BACKLOG.md). Nicht geplant sind Robotik, C-Schnittstelle, eigener Chat, Cluster mit gemeinsamem Schreibzustand und selbstlernende Regelung.

---

## Dokumentation

| Datei | Zweck |
| --- | --- |
| [`docs/SPEC.md`](docs/SPEC.md) | Einzige Master-Spezifikation (v11.0) |
| [`docs/BETRIEB-LOESCHUNG.md`](docs/BETRIEB-LOESCHUNG.md) | Löschung im Betrieb: Ist-Stand, Garantiegrenze, Betreiberpflichten, Alarme |
| [`docs/SPEC-IMPL-8R.md`](docs/SPEC-IMPL-8R.md) | Anleitung für den Rückbau von `CSG2` |
| [`BACKLOG.md`](BACKLOG.md) | Roadmap, Lücken und Aufträge über mehrere Crates; übrige Arbeit je Crate |
| [`docs/WORKSPACE_MAP.md`](docs/WORKSPACE_MAP.md) | Automatisch generierte Crate-, Abhängigkeits- und Feature-Karte |
| [`docs/ENTSCHEIDUNGEN.md`](docs/ENTSCHEIDUNGEN.md) | Entscheidungsregister Rev. 29, führend `D-240` bis `D-243` |
| [`docs/research/INDEX.md`](docs/research/INDEX.md) | Verzeichnis der Recherchen (informativ) |
| [`AGENTS.md`](AGENTS.md) | Arbeits- und Code-Regeln für Entwicklung und LLM-Sessions |
| [`tools/README.md`](tools/README.md) | Leitfaden für Benchmarks, Gates und Audit-Skripte |

---

## Lizenz

Doppelt lizenziert unter `AGPL-3.0-only OR LicenseRef-Contextra-Commercial`: [GNU AGPLv3](LICENSE) oder kommerzielle Lizenz nach gesonderter Vereinbarung ([`COMMERCIAL.md`](COMMERCIAL.md)).
