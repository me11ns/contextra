<img width="3168" height="1344" alt="CONTEXTRA Banner" src="https://github.com/user-attachments/assets/443fa9d1-7b8f-4ffe-aa61-46e85f5a414a" />

<p align="center"><b>CONTEXTRA</b></p>
<p align="center"><i>Eingebettetes, versioniertes Gedächtnis für Agenten und Roboter, offline auf dem Gerät.</i></p>

---

> **Projektstand (Stand 2026-12-30):** CONTEXTRA ist in Entwicklung vor Version 1.0. Der Store-Kern (Format 8) ist gegen Prozessabsturz und Fehlerinjektion geprüft; Stromausfall-Festigkeit auf Blockgeräten und Dauerhaftigkeit bei 100.000 Dokumenten sind noch nicht nachgewiesen (Abnahme `B-539`). <!-- claim:C-01 --> **Zeitreise ist noch nicht nutzbar.** Vertrag: [`docs/SPEC.md`](docs/SPEC.md), Entscheidungen: [`docs/ENTSCHEIDUNGEN.md`](docs/ENTSCHEIDUNGEN.md), Aussagen und Kennzahlen: [`docs/CLAIMS.md`](docs/CLAIMS.md), Arbeit: [`BACKLOG.md`](BACKLOG.md), Crate-Karte: [`docs/WORKSPACE_MAP.md`](docs/WORKSPACE_MAP.md).

---

## Was ist CONTEXTRA?

**Ziel** ([`D-245`](docs/entscheidungen/D-245-versioniertes-gedaechtnis.md)): ein Gedächtnis, das beantwortet, was ein Agent oder Roboter wusste, als er entschied, woher das Wissen stammt und was mit anderem Wissen passiert wäre. Sensorrohdaten speichert es nicht; Echtzeitzusagen gibt es nicht.

**Ist:** eine Rust-Bibliothek mit CLI und lokalem MCP-Server. Der Store führt Sequenznummern und kann Schlüssel an einer Sequenz lesen; öffentliches Suchen an früherem Stand, `as_of` und Verzweigung gibt es **nicht** ([SPEC §11](docs/SPEC.md)).

- **Lokal und offline (`INV-EGRESS-1`):** keine Cloud-Pflicht, kein Netzwerk-Port im Kern.
- **Volltext- und Vektorsuche:** BM25 mit deutschem Analyzer, Flat/SQ8, HNSW und ACORN; lokale Embeddings optional.
- **Persistenz:** `MFW5`-WAL, `SSTable V5` und `CSG2`-Segmente (`STORE_FORMAT = 8`); `CSG2` wird entfernt.

---

## Ist-Stand im Code (Verifiziert / Statisch geprüft)

- **Rust-Bibliothek (`crates/contextra`):** Öffentliche Fassade (`Contextra`, `ContextraBuilder`, `open`, `ingest_path`, `search_text`, `recall`, `compact`, `compact_now`, `delete_source`, `erase_batch`, `resume_erasures`, `purge`, `change_passphrase`, `doctor`, `close`, `verify_erased`, `wal_inspect`, `wal_repair`; begrenzt auf ≤ 20 Methoden per `I-FAS-2`, `C-02`) sowie die freie Funktion `scan_bytes` (reine Bytesuche im `data_dir`). Baut mit Default-Features und mit `--no-default-features`.
- **CLI-Binary (`contextra` aus `crates/contextra-cli`):** `ingest`, `search`, `delete`, `erase`, `purge`, `drop-collection`, `erase-tenant`, `hold`, `person search`, `person export`, `verify-erased`, `doctor`, `wal inspect`, `wal repair`, `mcp`, `--help`, `--version`.
- **Stdio-MCP-Server (`crates/contextra-mcp`):** 18 registrierte Werkzeuge in drei Rechte-Stufen (`C-03`; Standard: nur Lesen; `--allow-write`: Schreiben/Retire/Compact; `--allow-erase` + `confirm: true`: physisches Löschen und Legal Hold).
- **Server (`crates/contextra-server`), ruhend:** lesendes REST und MCP über HTTP, Anmeldung, Rechte, Abgleich einer Dateifreigabe. Noch nicht gegen Keycloak oder Entra ID erprobt (`B-1259`).
- **Ingest (`crates/contextra-ingest`):** Einziger Chunker; `fmt-text` Default, Office-/E-Mail-Parser optional.
- **Bekannte Grenzen:** Verhalten bei 100.000 Dokumenten (Speicher, Öffnungszeit) ist nicht als Gate belegt (`C-04`, `C-05`); verschlüsselt höchstens 519.178 Dokumente je Store (`D-229`); ein Store gehört genau einem Prozess. Ausgeblendete Stände unter selbst gewähltem Schlüssel sind über die Quelle nicht erreichbar (`B-773`).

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
- **Klare Grenzen:** Die Byte-Verifikation gilt ausschließlich für aktive Dateien im `data_dir`. Nicht erfasst sind Dateisystem-Journals (`ext4 jbd2`), Copy-on-Write-Snapshots (ZFS, btrfs, APFS, ReFS), SSD-/eMMC-Wear-Leveling, Swap, Core-Dumps, Prozessspeicher bis zur Freigabe, externe Backups oder Caches externer Inferenzdienste. Eine vollständige alte Sicherung enthält auch die Schlüssel von damals und bleibt damit lesbar; nur mit konfigurierter Löschliste außerhalb des Datenverzeichnisses werden spätere Löschungen nach einer Rücksicherung nachgeholt, sonst sind sie erneut auszuführen. Was der Betreiber übernehmen muss, steht in [`docs/BETRIEB-LOESCHUNG.md`](docs/BETRIEB-LOESCHUNG.md).

---

## Stufen und Module (Soll, [`D-245`](docs/entscheidungen/D-245-versioniertes-gedaechtnis.md), [`D-248`](docs/entscheidungen/D-248-modularer-aufbau.md))

1. **Zeitreise:** Lesen und Suchen je Sequenz, `as_of`, Historie je Sammlung (Standard aus), Verzweigung ([`D-247`](docs/entscheidungen/D-247-verzweigung.md), vorläufig).
2. **Gedächtnis:** Herkunft, zeitlich gültige Graphkanten, Nachspielen von Entscheidungen, Python-Anbindung.

Die Fähigkeiten kommen als getrennte Crates mit eigenem, standardmäßig ausgeschaltetem Feature zurück: Welle 1 `sandbox`, `kvcache`; Welle 2 `checkpoint`, `graph`; Welle 3 `branch`, `agent`, `python`; Welle 4 `cognition`, `router`, `adapt`, `infer-onnx`, `infer-candle`. **Keines davon ist auf `main` vorhanden.**

Profile: `Standard`, `Regulated` und `Edge` werden unterstützt (`Edge` noch nicht abgenommen), `Micro` ist experimentell. Version 1.0 setzt eine externe Prüfung von Rechten und Löschweg voraus.

---

## Dokumentation

| Datei | Zweck |
| --- | --- |
| [`docs/SPEC.md`](docs/SPEC.md) | Einzige Master-Spezifikation (v12.0) |
| [`docs/BETRIEB-LOESCHUNG.md`](docs/BETRIEB-LOESCHUNG.md) | Löschung im Betrieb: Ist-Stand, Garantiegrenze, Betreiberpflichten, Alarme |
| [`docs/SPEC-IMPL-8R.md`](docs/SPEC-IMPL-8R.md) | Anleitung für den Rückbau von `CSG2` |
| [`BACKLOG.md`](BACKLOG.md) | Roadmap, Lücken und Aufträge über mehrere Crates; übrige Arbeit je Crate |
| [`docs/WORKSPACE_MAP.md`](docs/WORKSPACE_MAP.md) | Automatisch generierte Crate-, Abhängigkeits- und Feature-Karte |
| [`docs/ENTSCHEIDUNGEN.md`](docs/ENTSCHEIDUNGEN.md) | Entscheidungsregister Rev. 30, führend `D-245`, `D-248` |
| [`docs/research/INDEX.md`](docs/research/INDEX.md) | Verzeichnis der Recherchen (informativ) |
| [`AGENTS.md`](AGENTS.md) | Arbeits- und Code-Regeln für Entwicklung und LLM-Sessions |
| [`tools/README.md`](tools/README.md) | Leitfaden für Benchmarks, Gates und Audit-Skripte |

---

## Lizenz

Doppelt lizenziert unter `AGPL-3.0-only OR LicenseRef-Contextra-Commercial`: [GNU AGPLv3](LICENSE) oder kommerzielle Lizenz nach gesonderter Vereinbarung ([`COMMERCIAL.md`](COMMERCIAL.md)).
