# Backlog: `contextra-mcp`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-mcp --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-mcp`).
- **Änderungen wirken auf:** `cli`.
- **Neue Kennungen:** `B-800` bis `B-849`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-45g` | P3 | Zeitlimit der Werkzeuge an die Frist der Fassade (`search_within`/`recall_within`) binden (`DEADLINE_CHECK_STRIDE = 64`). Heute gibt das Zeitlimit nur den Aufrufer frei, die Suche läuft weiter. | `B-45f` | `D-186`, `D-204` | Statisch geprüft |
| `B-801` | P3 | `contextra_consolidate` (1.1) ergänzen und sicherstellen, dass keine redundante `contextra_forget`-Doppelung zu `contextra_erase` entsteht (`SPEC §9.3`, `INV-MCP-1/2`). | `B-711` | `D-200`, `D-203` | Soll |
| `B-810` | P2 | `contextra_purge` ist umgesetzt und getestet (`--allow-erase` + `confirm: true`). Offen: Das abschließende Inventar in `SPEC §9.3` nennt das Werkzeug noch nicht; der Orchestrator ergänzt es unter „Löschen“. | Koordinator (`docs/SPEC.md`) | `SPEC §9.3`, `INV-MCP-2` | Verifiziert |
| `B-822` | P2 | IDs in Protokollen nur noch als MAC (`pseudonym.rs`), Audit-Datei und Schlüssel 0600: erledigt 2026-12-26. Rest (a) Altzeilen: Audit-Logs früherer Versionen nennen IDs im Klartext; der Start zählt sie und warnt, schreibt sie nicht um. (b) Nullen des Schlüssels nur mit `black_box`, weil `zeroize` als Kante `Cargo.lock` änderte. (c) keyed BLAKE3 statt HMAC-SHA256 (Kante zu `contextra-crypto` nicht erlaubt). (d) `collection` steht im Klartext; der Puffer `doc_id` im Aufrufer ist nicht genullt. (e) Schlüssel unter Nicht-Unix nicht erzeugbar, `escalate` mit Log startet dort nicht. | Phase 2 | Freigabe Besitzer 2026-12-26 | Statisch geprüft |
| `B-823` | P3 | `contextra_search` nutzt `CollectionHandle::search` und verliert `text_index_rebuilding`, das nur die Fassade nachträgt; braucht öffentlichen Zugriff in `contextra`. | `contextra` | Review 2026-12-26 | Statisch geprüft |
| `B-824` | P3 | Kein Bench und keine zählbare Größe für die heißen Pfade (`PromptInjectionGuard::detect` je Ergebniszeichenkette, Dispatch). Der Guard läuft zudem synchron auf dem Executor. | — | Review 2026-12-26 | Statisch geprüft |
| `B-825` | P3 | `SIGTERM`/`SIGINT` (`run_stdio_until`, auch in `contextra mcp` CLI angebunden) und nicht-UTF-8-Werte von `CONTEXTRA_MCP_*`: erledigt 2026-12-26. Rest: `backfill_pending` ruft das Binary nie auf (ohne produktiven Embedding-Provider wirkungslos); `get`/`explain`/`delete` begrenzen IDs auf 256 Bytes, `erase` auf 4096. | Phase 2 | Review 2026-12-26 | Statisch geprüft |

## Spezifikationen

### `B-45g`: Kooperative Fristweitergabe

- **Zieldateien:** `src/server_tools.rs`, `src/tools_recall.rs`.
- **Umsetzung:** `max_execution_ms` (Default `5000`) direkt als `Duration` an `search_within` / `recall_within` durchreichen und `deadline_hit`/`degraded_signals` im JSON-Tool-Result ausgeben.

## Wissen für Änderungen

- **Profilabhängige Löschfrist (`B-812`, erledigt).** `McpServer` führt `purge_deadline: PurgeDeadline` (Default `PurgeDeadline::Base`, konfigurierbar über `with_purge_deadline`), genutzt in `run_purge_schedule` und `run_purge_schedule_until`. Die CLI reicht `PurgeDeadline::for_profile(profile)` (`Regulated` = 24 h) durch.
- **Injection-Schutz beim Start (`B-805`, erledigt).** Eine benannte, aber nicht lesbare oder ungültige `CONTEXTRA_MCP_INJECTION_CONFIG` (auch unbekannte Felder) oder `CONTEXTRA_MCP_PATTERNS_FILE` bricht `McpServer::with_write_permission` mit `InvalidInput` ab; die Musterdatei gilt auch neben einer Konfigurationsdatei. Nur dieser Konstruktor liest die Umgebung, `with_sandbox` nimmt die Standardmuster. `PromptInjectionGuard::from_env` liefert `Result`. Tests: `src/prompt_injection/env_tests.rs` (rot geprüft mit verschluckten Fehlern). Suite und beide Clippy (`--no-deps`) grün am 2026-12-23.
- **Rest-Probe (`B-804`).** `contextra_erase_meldet_bei_rest_nie_purged` legt den Rest in `time_index.bin`: `segment-loss/` duldet seit `B-583` nur leere Vermerke, dort verweigert der Store schon das Siegel (`DurabilityOutcomeUnknown`).
- `sandbox.rs` `TOOL_REGISTRY` (Kategorie `DatabaseRead|Write|Erase|CodeExecution`, `INV-MCP-1`) ist Single Source of Truth für `tools/list`.
- `contextra_recall` (`tools_recall.rs`): die `install.key`-Rahmung erzeugt ausschließlich `CollectionHandle::recall`; `content_provenance = retrieved_untrusted_data` bleibt Pflicht.
- `contextra_erase` erfordert `--allow-erase` und `confirm: true` (`INV-MCP-2`).

### Löschwerkzeuge (Befunde L-01 bis L-14, Stand 2026-12-22)

- **L-06:** `contextra_erase` meldet `state: null` und `purged: false`, sobald ein Dokument scheitert.
- **L-07, L-10:** `reason` geht in den Auftrag; `derived` (`reject` als Standard, `cascade`, `keep`) entscheidet über abgeleitete Dokumente; `exceptions` nennt die Ausnahmen aus dem Siegel. `contextra_delete` nennt `derived_documents`, die sichtbar bleiben.
- Test: `src/tests.rs::contextra_erase_meldet_teilerfolg_und_ausnahmen_ehrlich`. Übrige L-Punkte: `contextra-engine` und `contextra-store`.

## Stand 2026-12-26 (`B-815` bis `B-822`, `B-826` erledigt)

- **Verifiziert** (`cargo test -p contextra-mcp --locked`, je Befund Rot-Probe durch Zurücknehmen der Änderung): `B-815` bis `B-822` wie in der Prüfwelle übernommen.
- **`B-826` (neu, behoben):** `contextra_erase` meldete `ok: true` für Collection und Mandant bei jeder Stufe (auch `purging`), und je Dokument trotz Rest. Jetzt gilt `ok` nur mit erreichter `await`-Stufe, ohne Sperre, Rest oder Hardlink (`level_reached`, `held_stage` in `tools_erase.rs`); `contextra_drop_collection` und `contextra_purge` ebenso. Unter `LegalHold` melden alle Antworten samt `contextra_erase_status` `restricted`, nie `purged`.
- **Hold-Werkzeuge** (setzen, aufheben, auflisten) fehlen; die Engine-API entsteht parallel.

## Stand 2026-12-28 (Tranche 1C, `contextra-mcp` ↔ `contextra-cli`)

- **Verifiziert** (`clippy -p contextra-mcp -p contextra-cli --all-targets --locked -- -D warnings`, `cargo test -p contextra-mcp --locked` 157/157 + 6 + 1 + 66, `cargo test -p contextra-cli --locked` 43/43 + 12 + 1 + 11 + 7 + 1):
  - `src/runtime_helpers.rs` (237 L, re-exportiert in `src/lib.rs`): bündelt `APP_DIR`/`LEGACY_DIR`/`DATA_DIR_VAR`/`Platform`/`DataDirError`/`default_data_dir`/`resolve_data_dir`, `shutdown_signal`, `EXIT_FINDING`/`close_conflict_message` sowie Lösch-Label-Helfer (`disk_check_label`, `stage_label`, `has_legal_hold`, `held_stage`, `shown_stage`, `exception_labels`, `report_exceptions`).
  - `src/validation.rs::validate_collection_name`: delegiert nach expliziter Prüfung von `\0`, `:`, `/` an `contextra_types::CollectionName::try_new` (1..=64 ASCII, kein führendes `_`/`__`; Test `validate_collection_name_delegates_to_collection_name_rules`).

## Stand 2026-12-28 (OPT-Fassade, ohne Cargo, nur statisch geprüft)

- **`B-827` (behoben, Test noch nicht gelaufen):** `contextra_erase_status` brach bei einem Dokument unter Sperre (`ErasureEvidence::Restricted`) mit „unbekannter Löschbeleg“ ab. Jetzt `state: "restricted"`, `purged: false`. Test: `tests.rs::d231_hold_zyklus_set_restricted_state_release_purged`.
- `runtime_helpers::{open_store, serve_until_closed, ServeError}` sind Öffnen und Lauf von `contextra mcp` und `contextra-mcp-server`; neue Abbau- oder Abschlussschritte nur dort. Kein Wechsel auf `rmcp`: Transport und Dispatch bleiben eigen.
- Parse-Fehler, Zeilengrenze und EOF während `erase` prüfen Tests über `run_io` bzw. `serve_io_until_closed` (`src/tests.rs`); sie ersetzen zwei Tests, die ihre Antwort selbst bauten.
- Nachholen (`backfill_pending`) fehlt in `contextra-mcp-server` ohne Wirkung: Im Release baut es keinen Embedding-Provider (nur `mock` unter `test-utils`).
- Löschfreigabe prüfen nur `require_erase_enabled`/`require_confirmed_erase`; `query`-Grenzen nur `validation::query_arg`.
- `LlmConfig`, `create_llm_text_generator` und `MockLlmGenerator` haben keinen Aufrufer außerhalb ihrer Tests und bleiben: `D-225` führt das als offen, Stufe 2 ist für 1.2 geplant.
- **`B-828` (behoben, Tests noch nicht gelaufen):** `contextra-mcp-server` wertet `CONTEXTRA_PROFILE` wie `contextra mcp` aus (`runtime_helpers::resolve_profile`, `open_store`, `serve_until_closed`); ein unbekannter oder nicht lesbarer Wert bricht den Start ab. Tests: `b828_profil_der_umgebung_bestimmt_die_loeschfrist` (Binary) und `mcp_test.rs::b828_ungueltiges_profil_bricht_den_start_ab`.
- **Embedding-Fingerprint im zweiten Binary (kein Anschluss nötig):** Im Release hat es keinen Provider und schreibt keine Vektoren (`vector` wird abgewiesen). Die Engine vergleicht bei jedem Schreiben mit Vektoren den gebundenen Fingerprint und meldet `ModelMismatch` (`contextra-engine/src/collection/mod.rs`, `upsert_once`). Unter `test-utils` bindet `mock` `mock:768` und scheitert an fremden Collections.

