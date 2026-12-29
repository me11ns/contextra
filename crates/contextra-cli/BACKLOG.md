# Backlog: `contextra-cli`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-cli --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-cli`).
- **Änderungen wirken auf:** Endnutzer, `e2e`.
- **Neue Kennungen:** `B-850` bis `B-899`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-851` | P2 | Rest von CLI-Löschbefehl und Nachweis (`SPEC §9.3`): `export`/`import` (HPKE, 1.0). Erledigt (`AP7`): `delete` = logisches Retire (`Retired`), `--stage crypto-erased` (+ `crypto_erased`), `erase_exit` = `EXIT_POLICY` (`10`) bei `Restricted`, globales `--profile` / `CONTEXTRA_PROFILE`. (`verify-proof`, `EXIT_PROOF_INVALID = 8`, `--proof-out`, `store_id`/`proof_verifying_key` in `doctor` wurden in `8533f604e` als Eigennachweis entfernt.) | `B-301`, `B-302` | `D-203` | Soll |
| `B-852` | P2 | `contextra doctor` um Linux-Hardware-Prüfungen (`/proc/mounts` `barrier=1`/`data=ordered`, `/sys/block/<dev>/queue/fua`, NVMe-VWC, `fsync`-Latenzprobe `< 20 µs`, RTC-/NTS-Prüfung in `Regulated`) erweitern. | `B-203` | `D-201`, `D-203` | Soll |
| `B-857` | P3 | Schlüssel auf unverschlüsseltem Bestand meldet der Store als `UnsupportedStoreVersion` „verschlüsselter Store ohne keys.hdr“ (`contextra-store/src/lsm/recovery.rs:preflight`), was in die Irre führt. CLI/MCP ergänzen nur einen Hinweis (`contextra-mcp/src/key_source.rs:explain_open_error`). | `store` | Audit F4 | Statisch geprüft |
| `B-872` | P2 | CLI-Teil erledigt: `verify-erased` zeigt unter `LegalHold` `stage=restricted` und endet mit `10`. (`verify-proof` wurde in `8533f604e` entfernt.) | `contextra` | `L-7`, `L-8` | Statisch geprüft |
| `B-874` | P2 | `erase --resume`: Ein durch `LegalHold` gesperrter offener Auftrag zählt nur als Rückstand (Exit `7`, nie Erfolg), nicht als `10` (`D-230`). `ErasureBacklog` unterscheidet gesperrte Aufträge nicht. | `contextra-engine`, Hold-API | `D-230` | Statisch geprüft |
| `B-875` | P3 | Audit 2026-12-28 (Tranche 1C + `encode_hex` erledigt): `resolve_data_dir`/`default_data_dir`, `shutdown_signal`, `EXIT_FINDING`/`close_conflict_message` und Lösch-Label-Helfer in `contextra-mcp/src/runtime_helpers.rs` dedupliziert; `parse_reason` (`b226079ef`) und `encode_hex` (`contextra::encode_hex`) auf `contextra-types` umgestellt. Offen: Entscheiden, ob manuelles CLI-Parsing (`src/lib.rs:407–920`) durch `clap` ersetzt wird. Verifiziert: `clippy --all-targets -D warnings`, `cli`-Suite grün. | — | Audit 2026-12-28 | Verifiziert |
| `B-39c` | P4 | Unterkommando `wal repair`. | — | `D-171` | Soll |
| `B-32` | P4 | Unterkommando `reembed`. | `B-26` | `D-171` | Soll |

## Spezifikationen

### `B-851`: Eindeutige CLI-Semantik & Exit-Codes (`SPEC §9.3`)

- **Zieldateien:** `src/lib.rs`, `src/commands.rs`, `src/error.rs`.
- **Verbindliche Exit-Codes:** Tabelle in `SPEC §9.3` und `README.md` (`0–7, 9, 10`; `D-230`, `B-861` erledigt 2026-12-24; `Restricted` → `EXIT_POLICY = 10` erledigt; `EXIT_PROOF_INVALID = 8`, `verify-proof` und `--proof-out` wurden in `8533f604e` entfernt); offen ist `export`/`import`.
- **Erledigt (`AP7`):** `delete` löscht nur noch logisch (`Retired`), `--stage` akzeptiert `crypto-erased` und `crypto_erased`, globales `--profile micro|edge|standard|regulated` + `CONTEXTRA_PROFILE` steuert `builder.with_profile`, `enforce_deadline`, `doctor_exit` (24 h in `Regulated`) und `McpServer::with_purge_deadline`.

### `B-39c`: `wal repair`

- Gilt für das `MFW5`-WAL in `Single-Truth-8R` (`D-211`) und entfällt nur dann ersatzlos, wenn der bedingte Fallback `O2` (`Format 9S` ohne `WalTailPolicy`) greift. Priorität P4 bleibt unverändert.

## Wissen für Änderungen

- Keine Fachlogik: Das Crate übersetzt Argumente in Aufrufe der Fassade `contextra`.
- Kein Bench-Ziel: Das Crate hat keinen eigenen heißen Pfad (Formatierung höchstens `-k` Treffer); gemessen wird in Fassade und Engine.
- Kein `println!`/`eprintln!`: Ausgabe über `emit`/`complain` in `main.rs`.
- Exit-Codes sind Vertrag (`D-110`, `D-230`, `tests/e2e/README.md`); Befehle, Codes und Variablen stehen in `README.md` und ändern sich mit dem Code.
- Feature `ingest-office` (Default an): `contextra` und `contextra-mcp` werden mit `default-features = false` eingebunden, sonst bliebe die Abwahl wirkungslos.
- Löschberichte (`--report`) nennen Quellen nur nach Position, ohne Klartext und Hash (`D-222` Nr. 8).

### Löschbefehle (Befunde L-01 bis L-14, Stand 2026-12-22)

- **L-02:** `erase --resume` setzt angenommene Löschungen fort; `doctor` nennt den Rückstand und endet mit Exit 7, solange etwas offen oder Zurückgezogenes überfällig ist (`D-230`).
- **L-04:** `verify-erased <QUELLE> [--collection]`: Exit 0 nur mit Beleg, 3 unbekannt, 7 vorhanden oder offen. `verify-erased --bytes <FOLGE>` sucht nur Bytes. Exit 3 heißt sonst Konfigurationsfehler (`D-110`), das gehört in die README aus `B-850`.
- **L-06:** Im Bericht ist `stage` `null`, sobald eine Quelle scheitert.
- **L-07, L-10:** `erase --reason`, `--cascade`, `--keep-derived`; Ausnahmen aus dem Siegel stehen im Bericht.
- **Prozessabbruch:** `tests/erase_batch.rs::kill_waehrend_des_loeschens_wird_fortgesetzt` beendet das Binary ohne Testfeatures mit SIGKILL und prüft nach `erase --resume`, dass keine Quelle halb gelöscht ist. **Stand 2026-12-24 (`65995cb71`):** `erase_batch` 6/7 grün (inkl. `rest_meldet_nie_purged_und_bericht_ohne_quelle`, jetzt mit Rest unter `keys/.subjects.kdb.0.0.tmp` wegen `B-583`); `kill_waehrend_des_loeschens_wird_fortgesetzt` in Runde 5 rot wegen `B-585` (`Katalogzeilen weichen von ACT8 ab`, siehe Store-Backlog).
- Übrige L-Punkte: `contextra-engine` und `contextra-store`.

## Stand 2026-12-26 (`B-863` bis `B-871`, `B-873` erledigt)

- **Verifiziert** (`cargo test -p contextra-cli -p contextra-mcp --locked`, je Befund Rot-Probe durch Zurücknehmen der Änderung): `B-863` bis `B-870` und `B-873` wie in der Prüfwelle übernommen; Tests in `tests/output_safety.rs`, `tests/mcp_signal.rs` und den Modultests.
- **`B-871` (entschieden):** `doctor` und `search` legen wie die Löschbefehle keinen Store an. Fehlender Pfad: Exit `3`; nicht erreichbarer Pfad (unter einer Datei): Exit `1`, wie `e2e` es verlangt. `ingest` und `mcp` legen weiter an.
- **Laufzeit:** `tests/erase_batch.rs` braucht im Debug-Build rund 11 Minuten, `tests/ops_commands.rs` rund 6.

## Stand 2026-12-29 (OPT-Fassade, `cargo test -p contextra-cli` grün)

- `drop-collection`, `erase-tenant` und `purge` schließen über `finish_scope_erase` ab (ein Exit-Code-Weg). `contextra mcp` läuft über `McpServer::serve_until_closed`. Befehle, Optionen, Codes und Ausgaben sind unverändert.


## CI-Stand 2026-12-29 (Zweig `wt/ci-plattform`)

Ursachen je Job (Läufe 52426006213 auf `003ca279d`, 52464498142 auf `b25a13aec`):

| Job | Ursache | Stand |
|---|---|---|
| Format, Hygiene & Erasure Gates | Dateigrößen-Ratsche: `contextra-cli/src/lib.rs` und Dateien in Store und Engine (`python3 tools/checks/file_size_ratchet.py`) | CLI behoben (Tests nach `src/tests.rs`); **Store und Engine offen**, Job bleibt rot |
| Clippy macOS/Windows | `tests/output_safety.rs`: unbenutzter Import und `verify` | schon auf `main` behoben; Windows grün, macOS in 52464498142 abgebrochen, ungeprüft |
| Windows-Tests, `erase_batch` | Test schrieb den Rest in die gesperrte `.dirlock` (`os error 33`) | behoben (`quarantine.seen`); unter Linux geprüft, Windows ungeprüft |
| Windows-Tests, `output_safety:194` | Pfad unter einer Datei galt als `NotFound` | schon auf `main` behoben (`require_data_dir`), Windows ungeprüft |
| Windows-Tests, `contextra-mcp-server` `resolve_data_dir_…` | Test ohne `LOCALAPPDATA` | behoben; unter Linux geprüft, Windows ungeprüft |
| Windows-Tests, `ps_loeschen:36` | las leere gesperrte Sperrdateien | schon auf `main` behoben, Windows ungeprüft |
| Windows-Tests, `contextra-store` `loeschfrist.rs:494` | `b599_frist_…_compact_cutover`: `Ok(())` statt `Conflict` | **offen** (Store-Backlog) |
| Ignorierte Tests (nicht blockierend) | `v0_red_d94`: `u64::MAX` in Store und Engine | **offen** (Store- und Engine-Backlog) |

Nächster Schritt: Windows- und macOS-Jobs des nächsten Laufs auf `main` lesen (`gh api --allow-escape-sequences repos/{owner}/{repo}/actions/jobs/<id>/logs`).
