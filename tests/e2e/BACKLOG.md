# Backlog: `contextra-e2e`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-e2e --locked` (mit `--features acceptance`), danach `cargo clippy` nur für dieses Crate (`-p contextra-e2e`).
- **Änderungen wirken auf:** der Release-Freigabe.
- **Neue Kennungen:** `B-1000` bis `B-1049`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1005` | P2 | **Testplan `T-01` bis `T-12`** (`tests/e2e/tests/acceptance_t01_t12.rs`, unter `#![cfg(feature = "acceptance")]`): 8 automatisierte E2E-Abnahmetests gegen das Release-Binary implementiert (`t01_sofortige_lesesperre_nach_delete_und_erase_gated`, `t02_rohdatei_vektor_utf16_und_hash_forensik`, `t04_mcp_verschluesselt_erase_und_sigkill`, `t05_inventar_fremddatei_und_hardlink_exit_7`, `t06_derived_policy_cli_und_mcp`, `t09_regulated_profile_und_doctor_exit_7`, `t10_*`, `t12_exit_code_matrix_und_vmlck_haertung`; `verify-proof`, `--proof-out`, `EXIT_PROOF_INVALID = 8` und `proof_verifying_key` wurden in `8533f604e` entfernt). Offen: frischer Lauf gegen das aktuelle Release-Binary nach `e51b39812`/`d0df72781` sowie verbleibende Betriebsprüfpunkte (Uhr-Manipulation, Restore-Drill, `derived_from`-Anlage per CLI/MCP sobald exponiert). | Release-Binary-Lauf | `L-9` | Ungeprüft |
| `B-1002` | P2 | E2E-Abnahmetests für `LegalHold` → `EraseStage::Restricted` (Exit `10` / `ErasureException::LegalHold`), HPKE-Export/Import-Roundtrip und eindeutige CLI-Semantik (`delete` Retire vs. `erase --stage purged`) ergänzen. (`verify-proof` entfernt in `8533f604e`.) | `B-851` | `D-203` | Soll |
| `B-1003` | P2 | Abnahme der Löschkette, Rest: `tests/erasure.rs` ist grün (2026-12-24, fünf Tests, `D-226`). Offen: Matrix an jeder Schreib- und Entfernungsstelle (`contextra-engine/tests/erase_crash.rs`), Weg über die Fassade, verschlüsselt über MCP, Vektoren und Ableitungen. | — | `D-222`, `D-226` | Verifiziert |
| `B-1004` | P2 | `tests/erasure.rs` Laufzeit-Fix & Multi-Encoding-Forensik umgesetzt (`AP8`): Großer 12-MiB-Füllkorpus bleibt in `prepare_cli`/`prepare_encrypted`/`prepare_mcp` (echte SSTables), aber `restart_and_compact` nutzt einen kompakten 64-KiB-Nachlade-Korpus (`compact_probe_corpus`, vor den SIGKILL-Schleifen einmal angelegt → spart 20×12 MiB Neu-Ingest bei unveränderter SIGKILL-Abdeckung). `assert_absent` prüft jetzt via `raw_occurrences_multi_encoding` (Boyer-Moore-Horspool + reines Rust-SHA-256) auf UTF-8 exakt/lowercase, UTF-16LE, UTF-16BE, ungesalzenen SHA-256-Digest (32 Rohbytes) und IEEE-754-`f32`-LE-Vektorbytes inkl. Positiv-/Negativkontrolle (`b1004_multi_encoding_scanner_positivkontrolle`). Offen: Laufzeit- und Grün-Verifikation gegen das Release-Binary. | Release-Binary-Lauf | `B-1003` | Ungeprüft |

## Wissen für Änderungen

- Läuft nur mit `--features acceptance` gegen `target/release/contextra`. Ohne das Feature läuft kein Test.
- Vorher bauen: `tools/cc/iso.sh cargo build --release --locked -p contextra-cli`.
- `tests/erasure.rs` nutzt 12 MiB Füllkorpus für den initialen SSTable-Flush und einen kompakten 64-KiB-Korpus (`compact_probe_corpus`) in `restart_and_compact`; mit `--test-threads=1` im Hintergrund starten.
- `tests/acceptance_t01_t12.rs` ist über `#![cfg(feature = "acceptance")]` gegatet (kein `[[test]]`-Eintrag nötig, kompiliert ohne `--features acceptance` leer).
- Gesucht wird mit `str::contains` (UTF-8) und Boyer-Moore-Horspool (`contains_bytes`, UTF-16LE/BE, SHA-256, `f32`-LE): Eine naive Fensterschleife kostete im Debug-Testlauf über 30 CPU-Minuten.
- Verschlüsselt ist eine Bytesuche ohne Aussage; dort prüft der Test Beleg, `basis` und Suche (`D-226`).

## Abgebrochene Prüfwelle 2026-12-26

Arbeit auf Wunsch des Besitzers abgebrochen. Zweig `wt/prod-e2e` (`3673bca65`, Worktree `../contextra-wt/prod-e2e`), **nicht in `main`**. Code für tests/e2e und tests/arch geschrieben (nur rustfmt). L-4, L-8, L-9 sind unbelegt.

Nächster Schritt: Zweig auf `main` rebasen, Tests, beide Clippy-Läufe, Zero-Panic-Lauf und Rot-Proben ausführen, erst dann integrieren.

Befunde aus dieser Welle, für `main` offen:

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1006` | P2 | **Abnahme in der CI, Rest.** Job `e2e-acceptance` lief auf GitHub grün: Lauf `52364536516` (`2f094a2b7`, 2026-12-28; `acceptance_t01_t12` 7, `e2e` 7, `erasure` 6 bestanden; `erasure` allein 5970 s bei `timeout-minutes: 180`). `tests/loeschkette.rs` läuft dort erst nach der Integration; der Job braucht `cc` (auf `ubuntu-latest` vorhanden). Offen: `tools/cc/gate.sh:mode_e2e` übergibt kein `--test-threads=1`. | Koordinator (`tools/`) | `L-9`, `R-12` | Verifiziert (CI), Rest statisch |
| `B-1007` | P1 | **`L-8`, Abnahme geschrieben, ungelaufen** (`tests/loeschkette.rs`, `t07_*`, `t08_*`, verschlüsselt und im Klartext): Hold über CLI und MCP gegen `delete`, `erase` (retired, purged), `purge`, neues und fehlendes Dokument beim `ingest`, `drop-collection`, `contextra_drop_collection`, `erase-tenant`; Aufheben holt die Löschung nach; Collection- und Mandantenlöschung ohne Rest. Offen: Rust-Fassade, `SIGKILL` unter Hold, Sicherung mit neuem Schlüsselmedium (`L-7`) für `drop-collection`. Nächster Schritt: Abnahmelauf und Rot-Proben (unten). | Prüf-Token | `L-8` | Ungeprüft |
| `B-1008` | P1 | **`L-4`, Abnahme geschrieben, ungelaufen** (`tests/loeschkette.rs`, Modul `frist`, nur Linux): Die Wanduhr des unveränderten Release-Binaries stellt `uhr/uhr.c` per `LD_PRELOAD`; keine Entscheidung zu einem Testschalter nötig. Geprüft werden `doctor` je Profil (auch Uhr zurück), Fristlauf beim nächsten Aufruf, ruhender MCP-Server, Altfassungen. `t09_regulated_profile_und_doctor_exit_7` bleibt als WAL-Befund-Test, belegt das Profil aber nicht. Offen: der stündliche Takt des laufenden Servers (monotone Uhr, geprüft wird nur der Lauf beim Start), ruhender Server verschlüsselt, Ablauf der Löschbelege, Windows/macOS. Nächster Schritt: Abnahmelauf und Rot-Proben. | Prüf-Token | `L-4`, `R-11` | Ungeprüft |
| `B-1009` | P2 | **Lücken in `L-2`/`L-3`:** `SIGKILL` nach Zeitanteil statt an jeder Schreib- und Entfernungsstelle (`T-04` verlangt 6 Phasenübergänge). `SIGKILL` während `erase --resume` ist nur für die unverschlüsselte CLI-Matrix geschrieben. Ableitungen lassen sich über CLI/MCP nicht anlegen, `T-06` prüft `--cascade`/`--keep-derived` deshalb ohne Ableitung (`derived_kept == 0` ist trivial), `Reject` fehlt. CLI/MCP bieten keinen haltbaren Lese-Snapshot (`T-01`). `T-11` (Restore-Abgleich) hat keinen Produktbefehl. Nächster Schritt: Fault-Matrix in der Engine; Schnittstellen `derived_from` und Restore anfordern. | `contextra-engine`, `contextra-cli`, `contextra-mcp` | `L-2`, `L-3` | Statisch geprüft |
| `B-1010` | P2 | **Phase 1 aus Tag `sicherung/prod-e2e`, Rest:** Übernommen ist nur `src/forensik.rs` (genutzt von `loeschkette.rs`; die älteren Testdateien tragen noch eigene Scanner). Nicht übernommen: Aktualitätsprüfung des Binaries über `contextra.d`, `SIGKILL`-Matrizen rot ohne getroffene Löschung, Positivkontrollen in `T-06`, Klartext-Vorprobe in `T-04`, `T-03` (`L-7`), strengere `e2e_3`. Nächster Schritt: je Teil gegen die heutige API anpassen und die doppelten Scanner löschen. | Prüf-Token | `R-12` | Statisch geprüft |
| `B-1013` | P0 | **`purge` meldet `Purged` (Exit 0), während eine verlangte Löschung unter Legal Hold zurücksteht** (verschlüsselt und im Klartext; `verify-erased` sagt gleichzeitig `restricted`). Ursache statisch am HEAD: `purge_retired_inner` zählt `held` nur über `documents`; gesperrte Datensätze kommen als `ScannedRecord::Revoked` und fehlen dort (`contextra-engine/src/collection/purge.rs`). `t08_purge_meldet_bei_zurueckgestellter_loeschung_nie_purged` ist deshalb voraussichtlich rot und bleibt so, bis die Engine es behebt. | `contextra-engine` | `L-8`, `L-5` | Verifiziert am Binary vom 2026-12-28 05:47, am HEAD statisch |

## Abnahmelauf 2026-12-26 (`wt/cc-ap3`, Linux, Release-Binary am Stand `344568512`)

- `tests/e2e.rs`: 7 von 7 grün.
- `tests/acceptance_t01_t12.rs`: 5 grün, 3 rot (`t01`, `t06`, `t09`). `t06` und `t09` waren überholte Erwartungen (`--confirm-keep-derived` nach `B-765`; `doctor` gibt bei nicht öffenbarem Store keinen Bericht aus) und sind im Test berichtigt. Die Berichtigung ist nur übersetzt und mit Clippy geprüft, **nicht gefahren**.
- `tests/erasure.rs`: `b1003_cli_encrypted_erase_survives_sigkill` grün. `b1003_cli_erase_leaves_no_canary` rot, weil der hängende `ingest` von außen beendet wurde (quadratischer Plattenscan in `contextra-engine/src/collection/purge.rs`, Behebung beim Koordinator). Die übrigen drei Tests sind nicht gelaufen.
- Nächster Schritt: nach dem Fix auf `main` die ganze Abnahme neu fahren; Test-Binaries mit `--no-run` unter der Cargo-Sperre bauen und ohne Sperre ausführen.

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1011` | P0 | **`erase <Schlüssel>` findet selbst gewählte Dokumentschlüssel nicht** (`t01` rot). Ein über MCP angelegtes Dokument `m1` meldet bei `erase m1 --stage purged` `NotFound` (Exit 3), nur `mcp://m1` trifft. Nach MCP `contextra_erase` mit `await: gated` melden `erase m1` **und** `erase mcp://m1` `NotFound`, `erase --resume` findet nichts Offenes, `verify-erased m1` meldet `retired` mit 1 Rest; erst `purge` entfernt ihn. Ursache statisch: `resolve` in `crates/contextra/src/erase.rs` prüft den rohen Schlüssel (`ingest::doc_key(source)`, `B-763`) nicht, anders als `candidates` für `verify_erased`, und `keys_by_uri` kennt nur lebende Dokumente. | `contextra` (Fassade) | `L-2`, `B-763`, `B-778` | Verifiziert |
| `B-1012` | P2 | **`doctor --json` ohne Bericht bei nicht öffenbarem Store:** Exit 7, Grund nur auf stderr. Wer die Ausgabe maschinell liest, braucht zusätzlich `wal inspect --json`. Entscheiden, ob `doctor` den Befund selbst als JSON ausgeben soll. | `contextra-cli` | `D-230` | Verifiziert |

## Löschfrist und Legal Hold (`loeschkette.rs`, 2026-12-29)

Prüfen (`TMPDIR` auf eine echte Platte: Der Store lehnt `tmpfs` mit Exit 2 ab, dann ist jeder Test rot):

```sh
tools/cc/iso.sh cargo build --release --locked -p contextra-cli
TMPDIR="$PWD/target" tools/cc/iso.sh cargo test -p contextra-e2e --features acceptance --locked --test loeschkette
tools/cc/iso.sh cargo test -p contextra-e2e --locked            # Selbsttests des Scanners
tools/cc/iso.sh cargo clippy -p contextra-e2e --all-targets --features acceptance --locked -- -D warnings
```

Stand: nur `rustfmt`, nie übersetzt. Die Abläufe und Exit-Codes sind von Hand (Shell) am Release-Binary vom 2026-12-28 05:47 nachgestellt, also vor dem HEAD: passend bis auf `B-1013` und `contextra_erase_status` unter Hold (dort Fehler, am HEAD laut Code behoben).

Rot-Proben (offen, `R-12`), jeweils `CONTEXTRA_BIN` auf ein Hüllskript vor dem echten Binary:

| Skript verfälscht | Muss rot werden |
| --- | --- |
| entfernt `--profile <p>` | `frist::t09_doctor_*`, `frist::t09_naechster_aufruf_*`, `frist::t09_ruhender_*` |
| entfernt `LD_PRELOAD` | alle `frist::*` |
| `hold set` endet mit 0 ohne Aufruf | `t08_cli_*`, `t08_erase_*` |
| `drop-collection` gibt `{"stage":"Purged"}` ohne Aufruf aus | `t07_*` |
