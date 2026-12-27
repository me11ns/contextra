# Backlog: `storebench`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p storebench --locked`, danach `cargo clippy` nur für dieses Crate (`-p storebench`).
- **Änderungen wirken auf:** niemandem.
- **Neue Kennungen:** `B-1100` bis `B-1149`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1107` | P1 | Löschkanarie (`src/canary.rs`): nur `SIGKILL`/137 zählt als Abbruch, nicht-leere Abbruchpunkte/Treffer/Fehler/fehlende Positivkontrolle lassen `canary-run` scheitern, veraltete JSON-Dateien werden gelöscht, verschlüsselte Läufe melden `NUR_KLARTEXTFREIHEIT`. Code aus `wt/prod-bench` (`a67a88906`) übernommen und `finish_trial`-Fehlererhalt ergänzt; wartet auf zentrale `cargo test`/`clippy`-Prüfung. | — | — | Statisch geprüft |
| `B-1108` | P1 | Löschnachweis über `max_of` statt Median (`src/report.rs:evaluate_rule`) und `red_findings` mit Fehlerabbruch in `storebench all` (`src/main.rs`). Code aus `wt/prod-bench` (`a67a88906`) übernommen; wartet auf zentrale `cargo test`/`clippy`-Prüfung. | — | — | Statisch geprüft |
| `B-1109` | P1 | **Behoben (Code + Tests grün):** `storebench all` hat `--allow-short`, lehnt `< 1000` Absturzzyklen (ohne `--allow-short`), `!hygiene.valid` (nach Berichtserstellung) und unbekannte Subcommands mit Fehlerabbruch ab (`src/main.rs`). `bench_tempdir()` respektiert `BENCH_DATA_DIR`, `measure_crash` nutzt `worker_command`, `worker_consistency_check` prüft `!hits.is_empty()`, `drop_caches` protokolliert `page_cache_eviction`. `bench_all.py` nutzt `--crash-cycles 1000` in `standard`/`max` und `--allow-short` in `smoke`/`laptop`/`eco`. Offen: großer Lauf `B-1105`. | — | — | Verifiziert |
| `B-1110` | P2 | `storebench all` entfernt veraltete `results.json`/`ENTSCHEIDUNG.md` vor dem Lauf und meldet bei `--stages` die tatsächlich größte gemessene Stufe (`src/main.rs`). Code aus `wt/prod-bench` (`a67a88906`) übernommen; wartet auf zentrale `cargo test`/`clippy`-Prüfung. | — | — | Statisch geprüft |
| `B-1111` | P2 | Rest der Löschweg-Lücken: `worker_erasure` flusht und verdichtet jetzt vor dem Löschen über 200 Hintergrunddokumente (`compact_now_dyn`, `wait_quiesce_dyn`, Reopen), sodass SSTables getroffen werden (erledigt). `worker_search` misst zusätzlich 1T-Vektor- und Hybrid-Latenz. Offen: `drop_collection`, `erase_tenant` und `CryptoShred` in `storebench`/Kanarie. | — | — | Verifiziert |
| `B-1106` | P2 | Löschkanarie: Für den verschlüsselten eigenen Store fehlt die Positivkontrolle (Chiffretext vor dem Löschen merken oder mit Schlüssel dekodierend suchen); Abbruch nur an 120 von rund 5.840 Punkten, kein Stromausfall. Nach Änderungen an Löschweg oder Format wiederholen. | — | `D-225` | Verifiziert |
| `B-1105` | P1 | Großer Lauf (50k/100k, `n=5`, ohne `iso.sh`-Drosselung, ohne Swap) für Suche, Recall, Kaltstart, `memory.current` und Absturztest; `sqlite-vec` fehlt weiter. | — | `F-07`, `F-15` | Ungeprüft |

## Wissen für Änderungen

- Absturztest: je Zyklus werden mindestens `--crash-min-acks` Quittungen abgewartet; sonst ist der Lauf `INVALID`.
- Kaltstart verwirft den Seitencache standardmäßig (`--warm-cache` schaltet ab). `memory.current` braucht `systemd-run --user --scope -p MemorySwapMax=0` je Worker, sonst steht „nicht gemessen“ im Bericht. `drop_caches` greift nur als Root; ohne Rechte reicht `DONTNEED`, ein Schreibfehler bricht den Lauf ab (`9bf0e7c51`).
- Löschkanarie (`D-225`): `storebench canary-run <Ordner> <Dokumente je Hälfte> <Abbruchpunkte> [own|kv]`, braucht `strace` und `unshare`. Belege und Grenzen: `evidence/2026-12-24-loeschkanarie/`.
- Vergleichswerkzeug für Speicher-Backends. Nicht Teil des Produkts, Ergebnisse nur nach `target/reports/`.
