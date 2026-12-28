# Contextra: Regeln für Coding-Agenten

Gemeinsame Quelle für Antigravity-CLI (liest diese Datei) und Claude Code (importiert sie in `CLAUDE.md`).

Lokale, eingebettete DSGVO-RAG- und Retrieval-Engine in Rust (Bibliothek `contextra`, Binary `contextra` mit CLI und Stdio-MCP-Server). Physical AI ist zurückgestellt, ohne Zusage (`D-224`). Code-Kommentare, Doku und Commits sind deutsch.

## Oberste Priorität: saubere Löschkette

Vollständige Löschung ohne Reste geht jeder anderen P0- und P1-Arbeit vor (`D-224`). Kriterien `L-1` bis `L-9`: `SPEC §9.2.1`; offene Befunde: [`BACKLOG.md`](BACKLOG.md) „Löschkette“.

- **Nie Löscherfolg ohne Nachweis.** Ist und Soll trennen. Die Garantiegrenze `SPEC §9.2` Nr. 7 nicht überschreiten.
- `delete` blendet nur logisch aus (`Retired`); physisch löscht erst `erase(…, Purged)`.

## Einstieg und Quellen

`python3 tools/backlog.py [crate]` zeigt, was begonnen werden kann. Dann die `BACKLOG.md` des Crates lesen; alle Aufträge des Besitzers stehen in der Wurzel-[`BACKLOG.md`](BACKLOG.md). Jeden Befund am Code prüfen, Doku nie ungeprüft übernehmen.

Bei Widerspruch gilt die niedrigere Nummer (`D-179`):

1. [`docs/SPEC.md`](docs/SPEC.md): Architektur-, Produkt- und Engineering-Vertrag.
2. [`docs/ENTSCHEIDUNGEN.md`](docs/ENTSCHEIDUNGEN.md) mit [`docs/SPEC-IMPL-8R.md`](docs/SPEC-IMPL-8R.md) (Speicherkern, einziger laufender Großumbau). Einzelne ID: `tools/cc/lookup.sh <ID>`.
3. [`capabilities.toml`](capabilities.toml): Ringe und erlaubte Kanten.
4. `BACKLOG.md` je Crate und in der Wurzel: die einzige Stelle für offene Arbeit, keine `PLAN.md`, `HANDOFF.md` oder Auditdateien.
5. Code am HEAD mit grünen Tests, [`docs/WORKSPACE_MAP.md`](docs/WORKSPACE_MAP.md) (nach Änderungen an `Cargo.toml` oder `capabilities.toml`: `python3 tools/extract/generate_workspace_map.py`).

**Entscheidungsvollmacht:** Selbst entscheiden, wenn es dem Produkt hilft, auch zu SPEC, Entscheidungen, `capabilities.toml` und Toolchain. Bedingungen: Befund am Code belegt, Grund steht in der Entscheidung, Code, SPEC, Entscheidung und Backlog ändern sich im selben Commit.

## Harte Regeln (`SPEC §4`)

- Zero-Panic im Produktionscode; `unsafe` nur in `contextra-sys` und `contextra-simd`, je Block `// SAFETY:`. Determinismus, Locks, Ringe: Clippy (`clippy.toml`) und `tests/arch` erzwingen sie.
- Fehler nie verschlucken (`let _ =`, `.ok()`, nur `warn!`). Erfolg erst nach Dauerhaftigkeit melden. Keine Stubs, die Erfolg vortäuschen, keine unbegrenzten Queues, keine blockierende I/O auf dem Executor.
- Tests nie abschwächen, ignorieren oder Grenzwerte anheben. Fehlerbehebung beginnt mit rotem Test; jedes neue Gate einmal rot laufen lassen (`R-12`).
- Benchmark-Baselines ändern sich nur mit neuer Messung, nie um ein Gate grün zu machen.
- Neue `ContextraError`-Varianten nur am Ende anhängen.
- Wenig Code: Vorhandenes erweitern, Ersetztes im selben Change löschen. Neue Traits, Features oder Crates nur auf Auftrag (Trait: zweite echte Implementierung oder genutzter Test-Ersatz). Ein großer Umbau gleichzeitig. Experimente und Übergangspfade tragen ein Ziel-Release. Wer `actor.rs` oder die Löschlogik ändert, zieht einen Teil heraus (eigener Commit ohne Verhaltensänderung). Kommentare erklären das Warum. Der Bericht nennt hinzugefügte und entfernte Zeilen mit Grund.

## Prüfen

Cargo immer über `tools/cc/iso.sh` (10 GB RAM), mit `--locked`, je Crate und mit Filter; workspaceweit nur als Abschluss-Gate. Messungen mit `ISO_ALLEIN=1`.

```sh
tools/cc/iso.sh cargo test -p <crate> --locked <filter>
tools/cc/iso.sh tools/cc/gate.sh fast|lint|arch|ci   # lint enthält das Zero-Panic-Gate
python3 tools/ctx.py checks                          # Doku- und Repo-Gates ohne Cargo
```

Vollständige Pflicht-Gates: [`.github/workflows/ci.yml`](.github/workflows/ci.yml). Weitere Werkzeuge (Kontext, Messen, Audit): `python3 tools/ctx.py` und [`tools/README.md`](tools/README.md). Berichte nur nach `target/reports/` oder `docs/kontext/`, nie einchecken.

## Orchestrierung und Git

- Die Hauptsitzung orchestriert: Aufträge nach Dateien disjunkt schneiden (in der Regel ein Crate), je Auftrag ein Worktree (`tools/cc/worktree.sh neu <kennung>`, `D-228`). Ein Auftrag nennt Ziel, Dateien, Fertig-Kriterium und Testbefehl.
- **Prüf-Token:** Mehrere schreiben parallel ohne Cargo; übersetzt und getestet wird nacheinander, nur vom Inhaber des einen Tokens. Bei gemeinsamem `CARGO_TARGET_DIR` vor dem ersten Lauf in einem anderen Worktree `git ls-files -z '*.rs' '*.toml' | xargs -0 touch`, sonst gelten fremde Artefakte als frisch.
- Löschrelevante Diffs liest die Hauptsitzung selbst gegen. Nur sie integriert (Fast-Forward nach `main`).
- Commit mit `git commit -m … -- <eigene Pfade>` (neue Dateien vorher `git add <Pfad>`); nie `git add -A`/`-u`, kein Stash. Fremde uncommittete Änderungen bleiben unberührt, dort auch kein Pull oder Rebase.
- Push nach integrierter und geprüfter Arbeit ohne Rückfrage, auch wenn fremde Änderungen offen sind; Subagenten pushen nicht. **Kein Force-Push.**
- Jeden Befund sofort ins Crate-Backlog; nach der Aufgabe die betroffenen Backlogs nachführen (`D-194`).
- Bericht trennt **Verifiziert** (Befehl, Ergebnis), **Statisch geprüft**, **Soll** und **Ungeprüft**.
