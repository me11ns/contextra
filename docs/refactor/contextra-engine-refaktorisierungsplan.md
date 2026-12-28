> **Veraltet, nicht als Anleitung verwenden (2026-12-28).** Der Plan beschreibt einen älteren Stand. Die geprüften Teile sind auf `wt/rf-engine` umgesetzt (ungeprüft, siehe „Übergabe 2026-12-28“ in der Wurzel-`BACKLOG.md`); offene Arbeit steht nur in den Backlogs. R-00 (Löschkette) liegt auf `wt/fix-purge`. Nicht löschen: `set_hold`/`release_hold` (seit `0a7973e49` über Fassade, CLI und MCP angeschlossen), `is_sealed_since_genesis` (vom Ingest genutzt), `doc_id_for_key` (Benchmark). Prüfen mit `tools/cc/gate.sh lint` über `tools/cc/iso.sh` statt mit der Liste in Abschnitt 8.

# Refaktorisierungsplan `contextra-engine`

**Stand:** Commit `d407dcabf`, geprüft am 28.12.2026 mit Rust 1.89.0
**Ablage:** Laut `AGENTS.md` nicht als `PLAN.md` einchecken. Übernommene Punkte gehören in die jeweiligen `BACKLOG.md`. Die Kennungen `R-…` gelten nur in diesem Dokument.

**Belegklassen**

- **[V]** ausgeführt (Test, Compiler, Gegenexperiment)
- **[S]** am Code oder an den Dokumenten gelesen bzw. per Textsuche ermittelt
- **[H]** Vorschlag oder Hypothese, noch nicht belegt

## 1. Kurzfassung

1. Zwei Löschtests der Engine sind rot. Ursache ist eine strengere Snapshot-Regel im Store aus Commit `8533f604e`. Das muss vor jeder Refaktorisierung entschieden werden.
2. Die öffentliche Oberfläche ist zu breit. Aus Produktsicht brauchen mindestens 81 von 161 `pub fn` keine öffentliche Sichtbarkeit.
3. `relations/erasure.rs` wird im Produktcode nicht benutzt.
4. Sechs Dateien haben mehr als 1.000 Zeilen Produktcode. Sie lassen sich innerhalb der Crate aufteilen, ohne neue Crates, Traits oder Features.
5. Die größten Effizienzkandidaten im Lesepfad sind die Sichtbarkeitsberechnung je Suche und die einzelnen Lesezugriffe bei der Hydration. Beides ist noch nicht gemessen.

## 2. Ausgangslage

| Prüfung | Ergebnis |
|---|---|
| `clippy -p contextra-engine --all-targets -D warnings` | grün [V] |
| Zero-Panic-Gate (`--lib`) | grün [V] |
| `contextra-arch-tests` | grün [V] |
| `tools/ctx.py checks` | grün [V] |
| `cargo test -p contextra-engine` | **2 Tests rot** [V] |

Produktcode: rund 15.950 Zeilen (eigene Zählung ohne Leerzeilen, Kommentare und Testmodule).

| Datei | Zeilen | Lange Funktionen (Zeilen inkl. Kommentare) |
|---|---|---|
| `collection/purge.rs` | ~2.040 | `erase_batch_locked` 298, `purge_keys` 176, `purge_retired_inner` 157 |
| `engine.rs` | ~1.950 | `reload_one_collection_single_scan` 278 |
| `collection/mod.rs` | ~1.590 | `upsert_batch_once` 237, `upsert_once` 101 |
| `collection/resume.rs` | ~1.400 | `finish_completed` 120 |
| `apply/mod.rs` | ~1.280 | `apply_batch_inner` 345 |
| `apply/views.rs` | ~1.010 | |
| `commit/prepare.rs` | ~810 | `prepare_sealed_write_with_chunk_offset` 170, `prepare_write_with_chunk_offset` 139 |

## 3. R-00 (P0): rote Löschtests

**Betroffen**

- `erase_recovery::l07_gepinnter_snapshot_steht_als_ausnahme_im_ergebnis`
- `erase_residue::wp5b_parallel_delete_and_search_never_returns_erased_after_gated`

Beide erhalten `DurabilityOutcomeUnknown` statt `Purged`.

**Ursache [V]**

- Bei `07e284b09` (Vorgänger) sind beide grün, bei `8533f604e` beide rot.
- In `contextra-store/src/erasure/mod.rs` wirken zwei Bedingungen zusammen:
  - Siegel (um Zeile 2029): `purged` verlangt jetzt `!has_overlapping_snapshot`.
  - Abschluss (um Zeile 2184): `min_snap <= gated_seq` liefert jetzt auch dann `InvalidTransition`, wenn die Ausnahme `OverlappingSnapshotPinned` vermerkt ist.
- Werden **beide** gelockert, sind die zwei Engine-Tests grün. Dafür wird der Store-Test `seal_mit_ueberlappendem_snapshot_ergibt_kein_purged` rot. Nur die Siegel-Bedingung zu lockern, reicht nicht.

Es handelt sich also um zwei Verträge, die sich widersprechen. Der Store sagt „kein `Purged` bei offenem älterem Snapshot“, die Engine-Tests erwarten „`Purged` mit Ausnahme“.

**Entscheidung nötig**

| Option | Inhalt | Folge |
|---|---|---|
| **A (empfohlen) [H]** | Store-Regel bleibt. Die Engine wartet vor dem Siegeln befristet, bis ältere Snapshots freigegeben sind. Nach Fristablauf bleibt der Auftrag offen. | Stärkere Garantie. Der `l07`-Test muss angepasst werden. Die Frist muss auch den Fall abdecken, dass der Aufrufer selbst den Snapshot hält. |
| B | Altes Verhalten: `Purged` mit Ausnahme. | Store-Test und Kommentar mit Verweis auf `D-224` müssen geändert werden. Schwächere Garantie. |

**Vor der Umsetzung prüfen:** ob der Wiederaufnahme-Worker den offenen Auftrag nach Freigabe des Snapshots wirklich abschließt. Wird `OverlappingSnapshotPinned` durch Option A unerreichbar, vor dem Entfernen das persistierte Journalformat prüfen.

**Abnahme:** beide Engine-Tests und die Store-Tests grün, Lösch-Gate der CI grün. Die CI führt `erase_residue` aus; ihren aktuellen Status habe ich nicht abgerufen.

## 4. Toter und unverdrahteter Code

**Methode [V]:** In einer Arbeitskopie wurden alle 161 `pub fn` auf `pub(crate)` gesetzt und nur dort zurückgenommen, wo Bibliotheken, Binaries oder Benchmarks des Workspace sie brauchen (Standard-Features). Danach wurden die `dead_code`-Warnungen ausgewertet. Integrationstests nutzen einige dieser Funktionen, deshalb lässt sich die Sichtbarkeit nicht pauschal senken.

### 4.1 Sofort löschbar

Löschprobe [V]: Der Workspace baut mit `--all-targets` ohne diese Funktionen. Übrig bleibt ein ungenutzter Import (`TryAcquireError`), der mit entfernt wird. Loom-Builds wurden nicht geprüft.

| Symbol | Datei |
|---|---|
| `try_run` | `compute_pool.rs` |
| `uncheckable_count` | `collection/purge.rs` |
| `Engine::applier` | `engine.rs` |
| `Engine::erasure_gate` | `engine.rs` |

### 4.2 Nur von Tests oder Benchmarks genutzt

Je Eintrag: Test auf die produktive Variante umstellen und löschen, oder hinter `test-utils` legen.

| Symbol | Hinweis |
|---|---|
| `bulk_upsert` | vermutlich durch `upsert_batch` abgelöst [H] |
| `CollectionHandle::erase_batch` | Die Fassade hat eine gleichnamige Methode und ruft `erase_batch_with_options`. Eine reine Textsuche täuscht hier. |
| `erase_with_marks`, `erasure_marks` | |
| `purge_retired`, `purge_retired_with_marks`, `retired_current_records` | Die Fassade nutzt `purge_retired_with_keys`. |
| `col_id`, `explain`, `with_source`, `is_sealed_since_genesis`, `permits` | |

### 4.3 Geplant, noch nicht angeschlossen (behalten)

| Symbol | Planung |
|---|---|
| `set_hold`, `release_hold` | Legal Hold, `AP4` |
| `search_within`, `recall_within` | Suchfristen, `B-45f` |
| `delete_cascade`, `erase_cascade` samt `Cascade` | Relationen, `B-707` |

`with_max_concurrent_searches` wird vom Fassaden-Builder nicht angeboten. Entscheiden: anschließen oder entfernen.

### 4.4 `relations/erasure.rs` (324 Zeilen)

`RelationErasureLayer` und `RelationScanner` werden nur vom Konformanztest konstruiert [V]. Die Schicht hängt nicht an der echten Löschkette.

Empfehlung [H]: entfernen, samt `doc_id_for_key` und dem zugehörigen Test. **Vorher belegen**, dass die echte Löschkette die Relationsdaten vollständig abdeckt. Das habe ich nicht geprüft. Falls nicht, ist es eine Lücke und die Schicht muss angeschlossen werden.

## 5. Widersprüche

| Nr. | Stelle | Aussage | Tatsächlicher Stand [S] |
|---|---|---|---|
| W1 | Moduldoku `erasure/mod.rs` | kein Löschweg für Collection oder Mandant | `drop_collection` und `erase_tenant` existieren und werden von CLI und MCP genutzt |
| W2 | Kommentare in `lib.rs`, `collection/mod.rs`, `search/signals.rs` | `rayon::join` | Code nutzt `compute_pool::join` |
| W3 | `BACKLOG` von `contextra-types`, `B-105` | offen | im Code erledigt (`pub use`, `KeyVersion::try_new` lehnt 0 ab) |
| W4 | Engine-`BACKLOG`, Folgearbeit zu `B-759` | `From<bool>` entfällt noch, CLI/MCP melden „Unbekannter Löschbeleg“ | beides umgesetzt |
| W5 | `B-737f` | nennt `DeletionProofV4` | mit `8533f604e` entfernt |
| W6 | `B-50b` (P1) | braucht vorab die Messung `B-712` (P2) | Code ist schon geändert; die Vorher-Messung braucht einen alten Commit |
| W7 | `AGENTS.md`, „Entfernt in Phase 3“ | `CSG2`, `ACT7`, `StorageEngine`, `txn/buffer.rs`, `tokio` | alle noch vorhanden |
| W8 | `AGENTS.md`, `CLAUDE.md`, Dokumentköpfe | verschiedene SPEC-Versionen und Entscheidungsstände | vereinheitlichen; `D-231` existiert bereits |
| W9 | Engine-`BACKLOG` | 257 Tests grün (24.12.) | heute zwei rot |
| W10 | `B-734` | verweist auf `engine.rs:1025` | Funktion beginnt um Zeile 1663 |
| W11 | Benennung | `L-07` (Audit-Befund) und `L-7` (SPEC-Kriterium) | leicht zu verwechseln |

Außerdem ist der Kennungsbereich `B-700` bis `B-749` voll. Ohne Erweiterung bekommen neue Befunde keine Nummer.

## 6. Zielbild je Komponente

Grundsatz: erst verschieben, dann ändern, nie beides in einem Commit. Die Dateinamen sind Vorschläge [H].

### 6.1 `engine.rs`

```
engine/
  mod.rs       Engine, open/close, Katalog, Handles
  config.rs    EngineConfig
  health.rs    EngineHealth, QuiesceReport, quiesce
  workers.rs   PendingDelete- und Resume-Worker
  drop.rs      drop_collection, erase_tenant, Collection-Intents
  reload.rs    Wiederherstellung beim Öffnen
```

- `reload.rs` zunächst nur verschieben. Der Ladepfad wird mit `B-43e` ersetzt, eine Zerlegung jetzt wäre doppelte Arbeit.
- Laut Backlog liegt auf einem nicht veröffentlichten Branch (`wt/prod-engine`) ein halbfertiges `collection/drop.rs`. Vor dem Verschieben abstimmen.

### 6.2 `collection/`

```
collection/
  mod.rs       CollectionHandle, gemeinsame Typen
  query.rs     search, recall, explain
  write.rs     upsert, delete, submit
  erase.rs     Einstiegspunkte der Löschung
  purge/       marks.rs, batch.rs, retired.rs, generations.rs
  resume/      receipts.rs, intents.rs, worker.rs
```

- `upsert_once` und `upsert_batch_once` nutzen beide `SubmitBatch`. Prüfen, ob der Einzelfall als Batch mit einem Dokument gleichwertig ist (Fehlerarten, Versionsrückgabe, Bindungsprüfung). Nur dann zusammenlegen.
- `purge/` und `resume/` erst aufteilen, wenn R-00 und der offene P1 `B-737i` erledigt sind.
- `hold.rs` und `doc_locks.rs` unverändert lassen.

### 6.3 `commit/`

Klartext- und versiegelter Pfad sind doppelt angelegt (`prepare_write…`/`prepare_sealed_write…`, `prepare_manifest_without`/`prepare_sealed_manifest_without`), und die Aufrufer verzweigen jeweils selbst.

Ziel [H]: ein Vorbereitungsweg je Operation, dem die Versiegelung als Parameter übergeben wird, etwa `enum Sealing { Plain, Sealed(..) }`. Vorher die unterschiedlichen Lebenszeit- und Besitzanforderungen beider Aufrufwege prüfen. Die Kryptografie-Tests müssen unverändert grün bleiben.

### 6.4 `apply/`

- `apply_batch_inner` in eine Funktion je WAL-Operation zerlegen, der `match` bleibt als Verteiler.
- `views.rs` nach Vektor-, Text- und Collection-Sicht aufteilen.
- `freeze_at`, `freeze_delta` und `restore` werden vom Store aufgerufen. Erst mit dem 8R-Umbau entfernen.

### 6.5 `search/`

- Hydration und Sichtbarkeit optimieren (Abschnitt 7).
- `#[allow(clippy::too_many_arguments)]` an `QueryScope::assemble` durch ein Parameter-Struct ersetzen.
- `fusion`, `deadline`, `rescore`: kein Umbau vorgeschlagen.

### 6.6 `erasure/`

- Die `erase-*`-Schlüsselpräfixe und ihre Kodierung liegen verteilt in `engine.rs` und `driver.rs`. In `erasure/keys.rs` bündeln. Das Format auf der Platte bleibt unverändert, abgesichert durch Tests mit festen Bytefolgen.
- Die Engine baut die Schlüssel für Fingerprint und Generation als Zeichenketten nach, die Store-Funktionen sind `pub(crate)`. Der Store sollte `fingerprint_key` und `generation_key` exportieren (crateübergreifend, Reihenfolge nach `D-194`).

### 6.7 Übrige Module und öffentliche API

- `compute_pool`: Außerhalb der Engine ruft niemand seine Funktionen auf [V]. Modul auf `pub(crate)` setzen, sofern Tests und Typnutzung das erlauben [H].
- `lib.rs`: Sichtbarkeit schrittweise senken, Testzugriffe über `test-utils`.
- `sealed.rs`, `packer/`, `relations/index.rs`, `relations/path.rs`: nur auf Signaturebene gesehen, daher kein Umbau vorgeschlagen. Kandidat für später: `pack_recall` (155 Zeilen).

## 7. Effizienz

Ich habe keine Messungen durchgeführt. Jede Änderung braucht einen Benchmark davor und danach.

| ID | Befund [S] | Vorschlag [H] | Zu beachten |
|---|---|---|---|
| E1 | `VisTable::visible_bitmap` prüft bei jeder Suche alle Slots `0..max_slot`. | Seitenweise auswerten oder je Sicht und `CommitSeq` zwischenspeichern | Snapshot-Semantik. Sperren und ACL erst danach anwenden. Messen mit 10.000, 100.000 und 1 Mio. Slots. |
| E2 | `hydrate_once` liest jeden Treffer einzeln, das Rescoring nutzt `get_many`. | Gebündelt lesen | Erst prüfen, ob der Batch-Leser denselben `CommitSeq` garantiert. Abbruch per `should_stop` erhalten. |
| E3 | `upsert_batch` liest Manifeste je Dokument vor und nach dem Commit. | Gebündelt lesen oder Versionen aus dem Commit zurückgeben | Konfliktprüfung unverändert lassen |

Bereits im Backlog und weiterhin relevant: `B-740` (mehrfaches Lesen beim Purge), `B-724` (alte Generationen), `B-735` (Index schrumpft nicht), `B-743` (Polling), `B-718` (HNSW-Aufbau außerhalb des Rechenpools).

## 8. Reihenfolge

| Paket | Inhalt | Voraussetzung | Abnahme |
|---|---|---|---|
| **R-00** | Rote Tests (Abschnitt 3) | Entscheidung A oder B | Engine- und Store-Tests grün |
| **R-01** | W1 bis W5, W7 bis W11 korrigieren | keine | Doku-Prüfungen grün, keine Codeänderung außer Kommentaren |
| **R-02** | 4.1 löschen, 4.2 bereinigen, Sichtbarkeit senken | R-00 | alle Gates grün, Zeilenbilanz genannt |
| **R-03** | Entscheidung `relations/erasure.rs` | Abdeckung belegt | Löschtests für Relationen |
| **R-04** | Schlüsselformate zentralisieren | R-00 | Bytegleiche Schlüssel |
| **R-05** | Vorbereitungspfade zusammenführen | R-02 | Krypto- und Commit-Tests unverändert grün |
| **R-06** | `apply`, `search`, `query`/`write` aufteilen | R-02 | reine Verschiebungen |
| **R-07** | `purge`, `resume`, `engine` aufteilen | R-00, `B-737i`, Branch-Abstimmung | reine Verschiebungen |
| **R-08** | E1 bis E3, je einzeln | Benchmark-Basis | messbarer Gewinn, sonst verwerfen |
| **R-09** | Ladepfad, `freeze`/`restore`, `StorageEngine`, `tokio` | 8R (`B-713`, `B-43e`) | gemäß 8R |

Die Projektregeln erlauben nur einen großen Umbau gleichzeitig (derzeit 8R). R-05 bis R-07 sollten deshalb klein geschnitten und an ohnehin anstehende Arbeit gekoppelt werden.

**Je Commit**

```bash
cargo test -p contextra-engine --locked
cargo test -p contextra-store --locked
cargo clippy -p contextra-engine --all-targets --locked -- -D warnings
cargo clippy -p contextra-engine --lib --locked -- -F clippy::unwrap_used \
  -F clippy::expect_used -F clippy::panic -F clippy::indexing_slicing \
  -F clippy::todo -F clippy::unimplemented -F clippy::unreachable
cargo test -p contextra-arch-tests --locked
python3 tools/ctx.py checks
```

## 9. Nicht geprüft

- Loom-Tests, workspaceweite Tests und der CI-Status auf GitHub.
- Benchmarks und Laufzeitverhalten.
- Andere Feature-Kombinationen als die Standard-Features.
- `sealed.rs`, `packer/` und Teile von `relations/` wurden nicht vollständig gelesen.
- Nebenbefund außerhalb der Engine [V]: `cargo check --workspace --all-targets` scheitert an `unreachable_pub` unter anderem in Testdateien von `contextra-simd` und `contextra-vector`.
- Zwei rote Tests in `ps_loeschen` der Fassade liegen an der Testumgebung (Ausführung als root) und sind kein Befund.
