> **Veraltet, nicht als Anleitung verwenden (2026-12-28).** Der Plan beschreibt einen älteren Stand. Die geprüften Teile sind auf `wt/rf-types` umgesetzt (ungeprüft, siehe „Übergabe 2026-12-28“ in der Wurzel-`BACKLOG.md`); offene Arbeit steht nur in den Backlogs. Was bleibt und warum, steht in den Backlogs dieses Zweigs.

# Refaktorisierungsplan contextra-types und contextra-ports

28\. Dez. 2026 · @tfufu

## Kurzfazit

Beide Crates lassen sich deutlich verkleinern, ohne Produktivcode umzuschreiben. In einer Wegwerf-Kopie habe ich 21 Typen gelöscht: netto rund 880 Zeilen in 16 Dateien. Im Produktivcode brach dadurch nur eine Prüffunktion in `contextra-testkit`.

Die Reihenfolge ist: erst Backlog und Doku berichtigen, dann verwaisten Code löschen, dann doppelte Definitionen zusammenführen, zuletzt Module umbauen. Die Projektregeln stellen die Löschkette voran (`D-224`) und erlauben nur einen großen Umbau gleichzeitig (derzeit `8R`). Deshalb sind nur die ersten drei Schritte sofort sinnvoll.

| Ausgangslage (Commit `d407dca`) | `contextra-types` | `contextra-ports` |
| --- | --- | --- |
| Zeilen in `src/` gesamt | 10.500 | 6.001 |
| davon Code / Kommentar / Test (ca.) | 4.591 / 1.886 / 3.377 | 2.883 / 1.702 / 921 |
| Crate-Tests | grün | grün |

Der Gewinn liegt vor allem in Wartbarkeit und kleinerer Schnittstelle. Eine Laufzeitbeschleunigung habe ich nicht gemessen. Sie ist am ehesten beim Ablösen von `StorageEngine` zu erwarten.

## Widersprüche zwischen Planung, Doku und Code

Die Planung hinkt dem Code an mehreren Stellen nach. Diese Punkte sollten vor jedem Umbau geklärt sein.

| Nr. | Widerspruch | Beleg | Auflösung |
| --- | --- | --- | --- |
| W1 | `B-105` steht offen, ist aber umgesetzt | `engine` re-exportiert `ExpectedVersion` (`commit/mod.rs:27`) und `EraseStage` (`erasure/mod.rs:296`) aus `types` | `B-105` schließen, `B-103` kürzen |
| W2 | `GROUP_MAX_ITEMS` ist doppelt definiert, der Kommentar sagt „fehlt noch in `types`“ | `types/constants.rs` und `engine/collection/mod.rs:183` | Engine nutzt die Konstante aus `types` (`R-14`) |
| W3 | `RRF_K` ist doppelt definiert, mit zwei Typen | `u32` in `types/saos.rs`, `f64` in `engine/search/fusion.rs` | Eine Definition in `types` |
| W4 | Fusionsgewichte haben zwei Quellen. `D-206` sagt „es gilt der Code“ und nennt `FusionWeights`, das produktiv niemand nutzt | `types`: 0,5 / 0,325 / 0,175 (normiert); `engine`: Vektor 1,0, Text 0,65 | Engine als Quelle festlegen oder Typ verdrahten, Werte nicht ändern |
| W5 | `HNSW_MIN_VECTORS` weicht von der SPEC ab | SPEC Anhang A: 5.000; `engine/apply/views.rs:22`: 20.000 | Messwert belegen und SPEC anpassen, oder Code anpassen |
| W6 | SPEC §3.1 führt `contextra-graph` und `contextra-checkpoint`, beide fehlen im Workspace | `Cargo.toml`, `GLOSSAR.md` („Archiviert“); auch die Kopfdoku von `types/lib.rs` nennt sie | SPEC und Kopfdoku berichtigen |
| W7 | SPEC §3.1 verlangt die Ports `Embedder` und `GroundingValidator` | In `ports` gibt es keinen von beiden; dort heißt es `EmbeddingProvider` | SPEC angleichen |
| W8 | Übergabenotiz zu `B-156` nennt `src/lifecycle.rs` und `GroundingAssessment` | Datei und Typ existieren nicht | Notiz kürzen |
| W9 | `B-153` wartet auf `B-537` und `B-452` | `B-452` steht in keinem Backlog; nach Wurzelregel gälte es als erledigt | Verweis streichen oder neu anlegen |
| W10 | `AGENTS.md` nennt SPEC v10.2 und Register Rev. 25, `CLAUDE.md` v10.3 und Rev. 28 | beide Dateien | `AGENTS.md` nachziehen |
| W11 | `OFFENE_BEFUNDE_UND_BENCHMARKS.md` listet ungenutzte Typen wie `HybridQuery` oder `TlHfdParams` | Diese Namen gibt es im Code nicht mehr | Eintrag bereinigen |
| W12 | Kopfkommentare verweisen auf `rules/tag_taxonomy.md` und `DECISIONS.md` | Beides existiert nicht (`types/domain/mod.rs`); dazu 108 `ANCHOR`-Marken in `types` | Tote Verweise entfernen |

## Toter und ungenutzter Code

„Ungenutzt“ heißt nicht „löschbar“: Ein Teil ist für `8R`, FFI oder spätere Releases geplant. `#![deny(dead_code)]` in `types` greift bei `pub`-Elementen nicht, deshalb blieb das unbemerkt.

### Verwaist: löschen

Kein produktiver Nutzer außerhalb des eigenen Crates und keine Planung gefunden. Der Löschversuch bestätigt das.

| Gruppe | Elemente | Bemerkung |
| --- | --- | --- |
| Fehler-DTO | `ContextraErrorDto` (`error_dto.rs`) | größter Einzelposten, rund 470 Zeilen |
| Graph-Reste | `PprConfig`, `PprAlgorithm`, `AutoExtractionMode`, `WorkflowState` | bei Rückkehr von `graph` aus dem Archivzweig holen |
| Ungenutzte Hüllen | `TenantScoped`, `TenantScopeViolation`, `SagaRecord`, `DocIdWidth`, `RerankResult`, `RetrievalStrategy`, `EXPIRY_METADATA_KEY` | `TenantScoped` hat eigene Tests, schützt aber keinen Produktivpfad |
| Ports ohne Nutzer | `observer.rs` (`ErasureObserver`, `ErasureEvent`, `ObservedPhase`, `ObserverError`), `IdGen`, `SequentialIdGen`, `EgressPolicy`, `EgressDecision` | `EgressPolicy` hängt an `testkit`; `egress-guard` (1.2) vorher prüfen |
| Schon im Backlog | `MemoryLink`, `LinkRelation`, `ContextChunk::links` (`B-102`); `SyncTextIndex` (`B-154`) | nicht Teil des Löschversuchs; altes JSON mit `links` muss lesbar bleiben |

### Geplant: behalten und kennzeichnen

| Elemente | Planung | Stand |
| --- | --- | --- |
| `KvRead`, `KvCursor`, `CommitSink`, `CommitHandle`, `IndexCache`, `apply_view`, `DurableView`, `PhysicalEraseOutcome` | `B-152`, `8R` | Verträge angelegt, Umsetzung offen |
| `BackupSource`, `BootClock` | SPEC, `B-151` | keine produktive Umsetzung im Store |
| `IdempotencyKey`, `WallTrust`, `FfiStatusCode` | `D-207`, `D-203`, SPEC-IMPL | für Kern und C-ABI vorgesehen |
| `Observation`, `Origin`, `DecayFunction`, `MemoryImportance` | `D-188`, `B-47d` | Schreibpfad fehlt |
| rund 30 Konstanten in `constants.rs` | SPEC Anhang A | noch ohne Leser |

### Einzeln prüfen

- **Nur umgesetzt, nie aufgerufen:** `SegmentSynthesizer`, `LlmTextGeneratorStreaming` (beide in `infer-http`).
- **Fehlervarianten:** 18 von 61 `ContextraError`-Varianten erwähnt außerhalb von `types` kein Produktivcode (ohne `Json`, das über `#[from]` entsteht). Einige sind geplant (`CommitTimeout`, `ReadOnlyFilesystem`, `ColdReloadRequiresDirectIo`), andere wirken wie Reste (`CheckpointNotFound`, `Cluster`, `Plugin`).
- **Legacy, aber in Nutzung:** `StorageEngine` (27 Methoden) wird noch von `engine` und `store` verwendet; `B-153` ist blockiert.

## Zielbild `contextra-types`

`types` soll nur enthalten, was mehrere Crates teilen oder die SPEC ausdrücklich hier verortet. Ein Modul beantwortet dann eine Frage, und jeder Name hat genau einen Ort.

```text
src/
  lib.rs          nur Moduldeklarationen und explizite Re-Exporte
  ids/            ids.rs + types/domain/ids.rs + Newtypes aus contracts.rs
  error/          mod.rs (Enum), class.rs, detail.rs, dazu fehler_tabelle.rs
  platform.rs     FsClass, DurabilityMode, DeploymentProfile, ProfileId
  erasure/        target.rs, state.rs, policy.rs, error.rs
  search/         budget.rs, fusion.rs, result.rs, filter.rs, provenance.rs
  resources.rs    TokenBudget, ResourceBudget, ResourceTracker
  record/         observation.rs, importance.rs, metadata.rs, document.rs, graph.rs
  constants.rs    alle Kernkonstanten, auch MAX_SEARCH_K und TOMBSTONE_BIT
  codec.rs  det.rs  narrow.rs  tombstone.rs
```

| Problem heute | Änderung |
| --- | --- |
| Zwei ID-Module (`ids.rs`, `types/domain/ids.rs`) und Newtypes in `contracts.rs` | in `ids/` bündeln |
| Zwei Budget-Module (`budget.rs`, `types/budget.rs`) mit verschiedenem Zweck | `search/budget.rs` und `resources.rs` |
| Zwischenebene `types::domain` mit Glob-Re-Exporten | entfällt; alte Pfade bleiben für eine Übergangszeit als Alias |
| `error.rs` mit 1.437 Zeilen, darin auch `FsClass` | aufteilen; Reihenfolge der Varianten unverändert (`R-6`) |
| `contracts.rs` und `witness.rs` sind Sammelbecken | Inhalte nach Fachgebiet verteilen |
| Fünf veraltete Methoden (`TenantId::new`, viermal `as_u64`) und pauschale `allow(deprecated)` | Aufrufer umstellen, Methoden und `allow` entfernen |

Die Wurzel-Re-Exporte (`contextra_types::DocId` usw.) bleiben. So ändert der Modulumbau für die meisten Aufrufer nichts; außerhalb der beiden Crates gibt es nur sieben tiefe Modulpfade.

Typen mit nur einem Nutzer (etwa `FilterExpr` in `engine`) wandern vorerst nicht. Viele davon schreibt die SPEC Ring 0 zu, und ein Umzug bringt wenig.

## Zielbild `contextra-ports`

`ports` soll Traits und ihre Vertragstypen enthalten, nach Fachgebiet gruppiert, ohne Zweit-Fassade für `types`.

```text
src/
  env/        clock.rs, rng.rs, metrics.rs (Trait und Noop)
  fs/         vfs.rs
  commit/     op.rs, request.rs, applier.rs, sink.rs
  read/       kv.rs, index_cache.rs, index_cache_format.rs, backup.rs
  erasure/    kernel.rs, layer.rs, scope.rs, gate.rs, scanner/
  inference.rs
  legacy/     storage.rs, FrozenViews (mit Zielrelease zum Entfernen)
```

| Problem heute | Änderung |
| --- | --- |
| Rund 40 Re-Exporte aus `types`; außerhalb laufen 130 Bezüge in 38 Dateien darüber, 119 davon in `store` | Aufrufer auf `contextra_types` umstellen, dann Re-Exporte streichen. Ausnahme: Typen, die in Port-Signaturen stehen |
| Module `env`, `fs`, `index`, `inference`, `policy` sind nur Zweitpfade | entfernen; produktiv nutzt sie niemand |
| `InMemoryMetricsSink` und `ManualTimer` sind Testwerkzeug im Vertrags-Crate | nach `contextra-testkit`; vorher klären, woher `engine` produktiv ein `DeadlineTimer` bekommt |
| `EmbeddingProvider` und `TextEmbeddingEngine` überlappen | zu einem Trait zusammenführen |
| `VectorIndexStats` in `ports` und noch einmal in `vector` | eine Definition aus `ports` |
| `commit_applier.rs` (839 Zeilen) mischt Log-Operationen, Aufträge, Ansichten und Trait | nach `commit/` aufteilen |
| `#![allow(deprecated)]` für das ganze Crate | entfernen |

**Effizienz.** `StorageEngine` allokiert je Aufruf ein `BoxFuture`, und Standardmethoden wie `put_batch` warten Eintrag für Eintrag. Der Ersatz durch die synchronen Ports aus `B-152` ist der eigentliche Hebel und gehört zu `8R`, nicht in eine eigene Aufräumaktion. Bei Metriken (`B-161`) gilt: erst messen (`B-162`), dann ändern.

## Umsetzung in Arbeitspaketen

Jedes Paket ist ein eigener Auftrag mit eigenem Worktree, und `main` übersetzt nach jedem Commit (`D-194`: ergänzen, umstellen, entfernen).

| Paket | Inhalt | Voraussetzung | Fertig, wenn |
| --- | --- | --- | --- |
| AP0 Buchführung | W1, W6 bis W12; neue Kennungen in `B-100`ff. und `B-150`ff. | keine | `docs_consistency.py` grün |
| AP1 `types` löschen | verwaiste Gruppen samt ihrer Tests und Beispiele; `B-102` Teil 2 | Freigabe zum Entfernen öffentlicher API | `rg` findet die Namen nicht; Workspace-Check ohne neue Fehler |
| AP2 `ports` löschen | `observer`, `IdGen`, `EgressPolicy`, Zweitmodule, `SyncTextIndex` (`B-154`), `testkit` anpassen | wie AP1 | wie AP1, plus `tests/arch` grün |
| AP3 Eine Quelle | W2 bis W5, `VectorIndexStats`, Embedding-Traits | Entscheid zu W4 und W5 | je Konstante genau eine Definition; Suchergebnisse unverändert |
| AP4 Fassade abbauen | `types`-Re-Exporte in `ports`, crateweise beginnend mit `testkit`, zuletzt `store` | `store` nicht parallel in `8R`-Arbeit | keine Bezüge über `ports` mehr |
| AP5 Module umbauen | beide Zielbilder; reine Verschiebe-Commits | AP1 bis AP4, `8R` abgeschlossen | öffentliche Namen unverändert, Tests grün |
| AP6 Alten Kern entfernen | `StorageEngine`, `FrozenViews` (`B-153`), alter Scan-Pfad | `B-537` | `rg StorageEngine` ohne Treffer |

Prüfbefehle je Paket, nach `AGENTS.md`:

```sh
tools/cc/iso.sh cargo test -p contextra-types -p contextra-ports --locked
tools/cc/iso.sh cargo clippy -p <crate> --all-targets --locked -- -D warnings
tools/cc/iso.sh cargo test -p contextra-arch-tests --locked
tools/cc/iso.sh cargo check --workspace --all-targets --locked
```

Dazu kommt der Zero-Panic-Lauf aus `AGENTS.md`. Bei AP1 sinkt auch die Zahl öffentlicher Funktionen; `types` liegt heute bei 133 Zeilen mit `pub fn`, das Budget bei 150.

## Offene Entscheidungen, Risiken und Prüftiefe

- [ ] Dürfen öffentliche Typen vor 1.0 entfallen? `B-102` wartet darauf.
- [ ] Kommt `egress-guard` (1.2) mit `EgressPolicy`, oder wird er dann neu entworfen?
- [ ] W4: Ist `FusionWeights` künftig die Quelle, oder entfällt der Typ?
- [ ] W5: Gelten 5.000 oder 20.000 Vektoren?
- [ ] Bleiben ungenutzte Fehlervarianten bis 1.0 stehen?

**Risiken.** Entfernte Typen können externe Nutzer der Bibliothek treffen; das sieht eine Prüfung im Repository nicht. Gespeicherte JSON-Formen brauchen vor dem Löschen von Feldern einen Lesetest. AP4 und AP5 erzeugen Merge-Konflikte, wenn parallel an `store` gearbeitet wird.

**So wurde geprüft.** Die Nutzung stammt aus einer Textsuche über alle `.rs`-Dateien, ergänzt um den Abgleich mit SPEC und Backlogs. Der Löschversuch lief in einer Kopie mit `cargo check --workspace --all-targets`; `tests/arch` blieb grün. Er löschte zusätzlich `IdempotencyKey`, das wegen der Planung hier unter „behalten“ steht. Tests und Beispiele in `types` und `ports`, die gelöschte Namen verwenden, müssen mit entfallen.

**Grenzen.** Gebaut wurde mit Rust 1.100.1, nicht mit dem gepinnten 1.89.0. Der unveränderte Stand zeigt damit bereits `unreachable_pub`-Fehler in Test- und Bench-Code von `ingest`, `simd` und `vector`. Feature-Kombinationen (`--all-features`) sind ungeprüft. Die Zeilenzahlen sind Näherungen.
