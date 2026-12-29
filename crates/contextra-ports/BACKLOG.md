# Backlog: `contextra-ports`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-ports --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-ports`).
- **Änderungen wirken auf:** `store`, `engine`, `vector`, `text`, `crypto`, `infer-http`, `mcp`, Fassade.
- **Neue Kennungen:** `B-150` bis `B-199`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-151` | P3 | `BootClock` hat noch keine Linux-Umsetzung über `contextra_sys::boot_id`/`boot_sample`. Sie gehört nach `contextra-store` (Ring 1, darf von `ports` und `sys` abhängen; `sys` hat `may_depend_on = []`, `ports` bleibt I/O-frei). Roter Test: unter Linux liefert `boot_uuid()` der Umsetzung `Some`. | — | `D-202` | Statisch geprüft |
| `B-153` | P2 | `StorageEngine` (27 `BoxFuture`-Methoden), `KvPair`, `MAX_SCAN_MERGE_ACCUMULATOR`, `FrozenViews` und `FrozenCollectionView` entfernen, sobald kein Aufrufer mehr existiert (`Single-Truth-8R` Phase 3 `C5.4`). | `B-537` | `D-194`, `D-207`, `D-211` | Soll |
| `B-154` | P3 | `SyncTextIndex` hat seit `B-405` keine Umsetzung mehr (`TextTail` implementiert ihn nicht, die Engine nutzt `search_stoppable` direkt); nur `contextra-testkit` (`assert_text_index_contract`) und der `Arc`-Blanket hängen daran. Zusammen mit beiden entfernen. | — | `D-179` | Statisch geprüft |
| `B-161` | P3 | `InMemoryMetricsSink`: Zahl der Label-Kombinationen unbegrenzt, `MetricKey::new` belegt je Aufruf neu (auch auf dem Lesepfad der Zähler). Erst messen (`B-162`), dann entscheiden. | `B-162` | — | Statisch geprüft |
| `B-162` | P3 | Kein Bench-Ziel für `KeyScope::contains` (linear über bis zu 4096 Regeln), `compute_plan_hash`, `seal_index_cache`/`open_index_cache` und `MetricsSink::record_*`. Braucht `criterion` als Dev-Abhängigkeit (ändert `Cargo.lock`). | Freigabe für `Cargo.lock` | — | Statisch geprüft |
| `B-163` | P3 | `LayerWitness::new` (`src/scanner/witness.rs`) meldet für `ScanTechnique::NeedleScan` `MeasureKind::Sample { n, total: n }`: Eine Stichprobe behauptet damit, alle Einheiten gesehen zu haben. Außerhalb liest derzeit niemand `measure_kind()`; die Gesamtzahl müsste die `ScanSession` erfassen (ergänzende Methode). | — | — | Ungeprüft |
| `B-167` | P3 | `src/lib.rs` re-exportiert rund 40 Namen und sechs Module aus `contextra-types`. Aufrufer auf `contextra_types` umstellen, dann die Re-Exporte entfernen (berührt Ring 1 bis 4). | — | `D-179` | Statisch geprüft |
| `B-165` | P3 | `EmbeddingProvider` und `TextEmbeddingEngine` (`src/embedding.rs`) überschneiden sich; auf einen Vertrag zusammenführen (berührt `engine`, `infer-http`, Fassade). | — | `D-179` | Statisch geprüft |
| `B-166` | P2 | Schwelle für HNSW: `SPEC` nennt `HNSW_MIN_VECTORS = 5.000`, die Engine arbeitet mit 20.000. Messen, dann `SPEC` oder Code angleichen. | Messung | `SPEC` Anhang A | Ungeprüft |


## Spezifikationen

### `B-151`: Linux-Umsetzung von `BootClock`

- **Stand.** Port samt `boot_uuid` (Default `None`) und `Arc<T>`-Weiterleitung ist geprüft. `contextra-sys/src/boot.rs` liest Boot-Kennung und `CLOCK_BOOTTIME`.
- **Offen.** `impl BootClock` in `contextra-store`, für den `boot_epoch` im Superblock (`SPEC` §5.3).
- **Fallstrick.** `/proc` ist in Containern nicht zwingend vorhanden; ein fehlender Pfad liefert `None` und führt **nicht** zum Abbruch des Öffnens.

### `B-153`: Alte Ports entfernen (wartet auf `B-537`)

- Betrifft `StorageEngine` (**27** Methoden, alle mit `BoxFuture`, `src/storage.rs`), `KvPair`, `MAX_SCAN_MERGE_ACCUMULATOR`, `FrozenViews`, `FrozenCollectionView`.
- **Reihenfolge.** Erst entfernen, wenn `rg 'StorageEngine' crates/ --glob '*.rs'` außerhalb dieses Crates 0 Treffer liefert. Vorher ist das Entfernen ein Bruch, kein Aufräumen.

## Wissen für Änderungen

- **Collection-Drop-Port (`AP6`):** `CommitRequest::DropCollection { tenant, name, intent_key, intent_value }` und `WalOp::DropCollection { tenant, col }` (WAL-Tag `0x08`, sicheres `Debug`) in `src/commit_applier.rs` ergänzt.
- **Crypto-Shred-Port (`AP5`, `B-573`, `L-7`):** `KeyRevocationTarget` (0 Klartext; `kind` ∈ `{2=Subject, 3=Document, 4=Hold}`, `id_hash: [u8; 16]`) sowie Default-Methoden `ErasureKernel::accept_with_keys` und `ErasureKernel::destroy_keys` in `src/erasure.rs` ergänzt (abwärtskompatibel nach `D-194`).
- **Versiegelte Vektoren/Chunks (`D-229` Teilschritt 5, `B-734`):** `WalOp::PutSealedVector` (WAL-Tag `0x07`) und `StagedOp::PutSealedChunk` in `src/commit_applier.rs` ergänzt (mit sicherem `Debug` ohne Nutzlast-Klartext; 1:1-Slotzählung mit `StagedOp::PutChunk`).
- **Index-Cache-Nutzlast (`B-43e`, `DR2-09`):** `src/index_cache_format.rs`, öffentlich `seal_index_cache`, `open_index_cache`, `CacheMiss`, `CacheReader`, `IndexCacheKind`, `INDEX_CACHE_HEADER_LEN`, `MAX_INDEX_CACHE_BYTES`. Layout: `docs/SPEC-IMPL-DR2.md` §4.0. Jeder Zähler aus den Daten geht durch `CacheReader::count`.
- Geprüft: `cargo test -p contextra-ports --locked --lib index_cache_format` (Bitfehler, Kürzungen, Größenbomben, Zufallsbytes, je Prüfung eine Rot-Probe).
- **Offen (`B-152`, Store):** Umsetzung von `IndexCache` mit dem Dateilayout aus §4.1 (Verschlüsselung, atomarer Tausch). Ohne sie wird keine Nutzlast gespeichert.

- Das Crate bleibt frei von `tokio` (`INV-LAYER-2`). Die Tokio-Umsetzung eines Ports gehört in `contextra-engine` oder `contextra`.
- `LayerWitness` wird ausschließlich über `ScanSession::finish` erzeugt (`INV-WITNESS-MINT-1`); niemals `Default`, `Deserialize` oder öffentlichen Konstruktor hinzufügen.

## Übernahme Prüfwelle 2026-12-26 (`wt/prod-ports` `5d9539dc1`)

Änderungen für `B-155` bis `B-160`, `README.md` sowie `tests/port_standards.rs` (mit behobenem Import `contextra_ports::policy::EgressDecision`) wurden additiv auf den `main`-Stand (einschließlich `AP5`/`AP6`-Erweiterungen) übernommen. Evidenz bis zum zentralen Cargo-Prüflauf (Tests, beide Clippy-Läufe, Zero-Panic): **Statisch geprüft** (noch nicht durch den Orchestrator kompiliert/getestet).

- `B-155`: Eigenes redigiertes `Debug` für `CommitRequest` (`src/commit_applier.rs`, inkl. `AP6` `DropCollection` ohne Klartextnamen/-werte).
- `B-156`: Redigiertes `Debug` mit Längen für `ContextSegment`, `EgressDecision::Redact` (`src/embedding.rs`, `src/policy.rs`).
- `B-157`: `VfsFile::read_verified`-Standardfassung (`src/vfs.rs`) liest in 64-KiB-Häppchen über Teil-Reads und `Interrupted` hinweg ohne Vorab-Allokation von `len`.
- `B-158`: `StorageEngine::scan_prefix_bounded`-Standardfassung (`src/storage.rs`) liefert bei `limit == 0` sofort leer.
- `B-159`: `HistogramState::observe` (`src/metrics.rs`) trennt `NaN`/`inf` in einen optionalen Eimer `non_finite`, ohne `sum`/`count`/`min`/`max` zu verderben.
- `B-160`: `ManualTimer` (`src/clock.rs`) übersteht vergiftete Sperren, dedupliziert Waker per `will_wake` und weckt außerhalb der Sperre.
- `B-161`..`B-163` bleiben offen in `## Offen`.

## Erledigt (Entschlackung `RF-Types`, 2026-12-28)

- `observer.rs` (`ErasureObserver`, `ErasureEvent`, `ObservedPhase`, `ObserverError`) und `id_gen.rs` (`IdGen`, `SequentialIdGen`) ohne Nutzer entfernt; `TargetKind` kommt direkt aus `contextra-types`.
- Die Ablösung von `StorageEngine` bleibt `B-153`.

