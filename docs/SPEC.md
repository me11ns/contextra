# Contextra – Master-Spezifikation (v12.0)

*Stand: 2026-12-30 · Code-Basis: `feba21a1d` · Entscheidungsregister: [`docs/ENTSCHEIDUNGEN.md`](ENTSCHEIDUNGEN.md) (Rev. 30) · Technik des Speicherkerns: [`docs/SPEC-IMPL-8R.md`](SPEC-IMPL-8R.md)*

*v12.0 richtet den Vertrag auf das versionierte Gedächtnis aus (`D-245`), modular aufgebaut (`D-248`), mit Verzweigung nach `D-247`. Server, Konnektoren und Verteilung ruhen (§7, §8); Versionen und Zeit stehen in §11.*

> **Evidenz-Legende (verbindlich in allen Dokumenten):**
> - **Verifiziert:** Kompiliert und durch echten Test-/Werkzeuglauf belegt.
> - **Statisch geprüft:** Direkt im Quelltext oder Git-Verlauf gelesen, nicht laufzeitgetestet.
> - **Soll:** Verbindliches Zielverhalten, noch nicht oder nicht vollständig im Code.
> - **Ungeprüft:** Nicht auf dieser Umgebung gelaufen.

> **Parameterklassen:** `[F]` ist ein Vertragswert. `[P]` ist ein begründeter Startwert, der vor der Freigabe am Referenzkorpus geprüft wird. Keine Funktion wird Vorgabe, bevor sie eine einfachere Lösung in einer Messung geschlagen hat.

---

## 1. Quellen und Rangfolge (`D-179`, `D-181`)

Bei Widerspruch gewinnt die niedrigere Rangzahl:

1. **`docs/SPEC.md`** — Architektur-, Produkt- und Engineering-Vertrag.
2. **`docs/ENTSCHEIDUNGEN.md`** mit den Dateien unter `docs/entscheidungen/`; führend sind `D-245` und `D-248`. [`docs/SPEC-IMPL-8R.md`](SPEC-IMPL-8R.md) gilt nur für den Rückbau von `CSG2`. Ältere Kennungen: [`docs/entscheidungen/00-historische-kennungen.md`](entscheidungen/00-historische-kennungen.md).
3. **`capabilities.toml`** — Ringe, Reifegrade, Unsafe-Inseln und erlaubte Kanten, erzwungen durch `tests/arch`.
4. **`BACKLOG.md`** in der Wurzel und je Crate (`D-194`): die einzige Stelle für offene Arbeit.
5. **Code am HEAD mit grünen Tests** sowie die erzeugte **`docs/WORKSPACE_MAP.md`**.
6. **Beschreibend:** `README.md` (Wurzel und je Crate), `CLAUDE.md`, `tools/README.md`.
7. **Informativ:** `docs/research/`, `docs/SPEC-IMPL-DR1.md`, `docs/SPEC-IMPL-DR2.md`, `evidence/`.

Erzeugte Berichte werden nicht eingecheckt, sondern nach `target/reports/` oder in das ignorierte `docs/kontext/` geschrieben (`D-119`).

---

## 2. Produktauftrag, Architektur und Profile (`D-245`, `D-192`)

### 2.1 Mission und Produktversprechen

**Contextra** ist ein eingebettetes, versioniertes Gedächtnis für Agenten und Roboter, offline auf dem Gerät. Es beantwortet: *Was wusste der Agent oder Roboter, als er entschied? Woher stammt das Wissen? Was wäre mit anderem Wissen passiert?* Kern ist eine Rust-Bibliothek. Die Robotik ist ein Profil desselben Kerns. Dass dafür Nachfrage und Zahlungsbereitschaft bestehen, ist **unbelegt**.

**Ist:** Bibliothek, CLI, MCP über stdio und ein ruhender Server (§7). Zeitreise ist öffentlich **nicht** nutzbar (§11.1).

1. **Weiß, was wann galt:** Lesen und Suchen an einem früheren Stand (§11, **Soll**).
2. **Belegt jede Antwort:** Treffer tragen Quelle, Stelle und Signale; gleiche Eingabe und gleicher Stand liefern gleiche Rangfolge (`R-3`).
3. **Löscht nachvollziehbar:** Löschen ist stärker als Historie, mit ehrlicher Meldung innerhalb der Garantiegrenze (§9.2).
4. **Bleibt auf dem Gerät:** kein Cloud-Zwang. Der Kern hat keinen Netzwerkport und keinen Abfluss (`INV-EGRESS-1`).
5. **Verliert nichts Bestätigtes:** Ein Commit ist ein atomarer Log-Frame (`INV-COMMIT-1`, `INV-RECOVER-1`).
6. **Läuft neben dem Sprachmodell:** Arbeitsspeicher und Suchzeit sind begrenzt (`D-201`, `D-186`).

Keine Sensorrohdaten (verwiesen wird auf Aufzeichnungen, etwa MCAP) und keine Echtzeitzusagen.

### 2.2 Vier Erweiterungsnähte (geprüft durch `tests/arch`)

1. **Persistenz (`CommitApplier`, Präfix `_ctx.`):** Jeder Zustand der Dokumente läuft als `CommitRequest` durch den einen Schreibweg (`LsmStorage::submit_commit`). Schlüssel, Holds und Löschliste haben eigene Dateien. Neue Fachfelder brauchen kein neues Format (`D-188`).
2. **Lesen und Frist (`QueryScope`, `SearchBudget`, `SearchLimiter`):** Kein Modul liest am Store vorbei. Jeder Lesezugriff pinnt einen `CommitSeq` und erhält die vorab berechnete erlaubte Menge (`D-202`).
3. **Löschen (`ErasureLayer`, `LayerScanner`, `derived_from`):** Jede Ablageschicht besteht `c1_idempotence` bis `c7_gate_respect` in `contextra-testkit`. Ableitungen tragen ihre Quellen.
4. **Fassade (`I-FAS-2`):** `Contextra` hat höchstens 20 öffentliche Methoden (`crates/contextra/tests/api_surface.rs`); Fachbereiche liegen in geborgten Unterobjekten.

### 2.3 Zielkonflikte

| Zielkonflikt | Lösung |
| --- | --- |
| **Historie gegen Löschung** | Löschen gewinnt: `erase` und `delete` wirken im Hauptstand und in allen Zweigen; Historie zeigt Gelöschtes nie (§11.5). |
| **Sicherung gegen Löschung** | Löschliste außerhalb des Datenverzeichnisses, Nachlauf vor dem ersten Lesen (`D-193`). |
| **Zusammenfassungen gegen Löschung** | `derived_from` ist Pflicht; das Löschen der Quelle löscht Ableitungen mit (`D-205`). |
| **Aufbewahrungspflicht gegen Löschung** | Hold: gesperrt statt gelöscht, danach nachgeholt (`D-231`). |
| **Offenheit gegen Rechte** | Bibliothek: Dokument ohne Label ist im Mandanten sichtbar. Server (ruhend): ohne Recht unsichtbar (`D-243`). |
| **Schlanker Kern gegen Funktionsumfang** | HTTP, Anmeldung und Konnektoren liegen in Ring 4 oder in getrennten Prozessen, nie im Kern. |

### 2.4 Freigabestufen, Module, Lieferform und Lizenz (`D-245` Nr. 2, `D-248`)

Alle Fähigkeiten kommen als getrennte Module (§3.2) in Wellen zurück. **Soll:** Keines davon ist auf `main` vorhanden.

| Welle | Inhalt | Stufe (`D-245`) |
| --- | --- | --- |
| 0 | Kern: Pins, Historiengrenze, Lesen je Sequenz, `as_of` | 1 Zeitreise |
| 1 | Historie je Sammlung; `sandbox`, `kvcache` | 1 und vorgezogen |
| 2 | `checkpoint`, `graph` | 1 und 2 |
| 3 | `branch`, `agent`, `python` | 1 und 2 |
| 4 | `cognition`, `router`, `adapt`, `infer-onnx`, `infer-candle` | 2 und später |

**Stufe 1** ist fertig, wenn die Fälle A bis D (§11.6) grüne, prüfende Tests auf `main` sind (bis 2027-02-28). **Stufe 2** ist fertig, wenn ein Beispiel eine Entscheidung mit dem damaligen Wissen nachspielt; vorher sind vergleichbare Arbeiten (etwa eMEM auf SQLite) zu prüfen. Eigene Einstiegskriterien für Sandbox und KV-Cache gibt es nicht (`D-248`). Nach Stufe 1 folgen Gespräche mit mindestens fünf Entwicklern von Agenten oder Robotern.

- **Lizenz (`D-172`):** **Ist:** `AGPL-3.0-only OR LicenseRef-Contextra-Commercial` ([`LICENSE`](../LICENSE), [`COMMERCIAL.md`](../COMMERCIAL.md)). Fassungen vor dem 2026-12-22 bleiben unter `MIT OR Apache-2.0` nutzbar.

### 2.5 Einsatzprofile (`DeploymentProfile`, `D-192`)

`Standard`, `Regulated` und `Edge` sind unterstützte Profile, `Micro` bleibt experimentell und ohne Zusage (`D-192`). **Ist:** Alle vier sind im Code wählbar; die Abnahme von `Edge` steht aus (`B-796`). Werte und Prüfregeln: `D-192`. Ungültige Kombinationen scheitern in `ContextraBuilder::build()` (`INV-CFG-1`).

---

## 3. Architektur und Ringe

Die aus `cargo metadata` erzeugte Übersicht steht in **[`docs/WORKSPACE_MAP.md`](WORKSPACE_MAP.md)**.

### 3.1 Ring-Modell (`capabilities.toml`, geprüft durch `tests/arch`)

Abhängigkeiten zeigen in denselben oder einen niedrigeren Ring (`INV-LAYER-1`). `unsafe` gibt es nur in `contextra-sys` und `contextra-simd` (`INV-UNSAFE-1`); alle anderen Crates tragen `#![forbid(unsafe_code)]`.

| Ring | Crate | Rolle |
| --- | --- | --- |
| 0 | `contextra-types` | Domänentypen, Kennungen, `ContextraError`, Profile, `SearchBudget`, Kernkonstanten |
| 0 | `contextra-ports` | Traits: `Clock`, `DeadlineTimer`, `Rng`, `Vfs`, `Embedder`, `CommitApplier`, `StorageEngine`, `ErasureKernel`, `ErasureLayer`, `LayerScanner` |
| 0 | `contextra-sys` | Unsafe-Insel: Sync-Aufrufe, `DirLock`, ausgerichtete Puffer, Dateisystemprüfung, Boot-Uhr, `mlock` |
| 0 | `contextra-simd` | Unsafe-Insel: Distanzkerne mit Laufzeitauswahl |
| 0 | `contextra-crypto` | AES-256-GCM-SIV, Argon2id, Schlüsselquellen, `keys.hdr`, `keys/subjects.kdb` |
| 0 | `contextra-vector` | Flacher SQ8-Index, HNSW, ACORN-1 |
| 0 | `contextra-text` | BM25, deutscher und englischer Analyzer, Kennungs-Tokenizer |
| 1 | `contextra-store` | WAL, Tabellen, Manifest, Block-Cache, Löschkern |
| 2 | `contextra-ingest` | Einziger Chunker, Extraktoren hinter `ingest-office` |
| 2 | `contextra-infer-http` | Embeddings über `localhost` oder Unix-Socket |
| 3 | `contextra-engine` | Collections, Vorfilter, Hybridsuche, Fusion, Packer, Löschkette, `_ctx.relations` |
| 4 | `contextra`, `contextra-cli`, `contextra-mcp` | Fassade, CLI, MCP über stdio |
| 4 | `contextra-server` | Ruhend (`D-245`). Ist: HTTP/TLS mit lesendem REST unter `/v1` und MCP unter `/mcp`, Fristtakt, Anmeldung, Rechteabbildung, Abgleich einer Dateifreigabe |
| Tooling | `contextra-testkit`, `tests/arch`, `tests/e2e`, `contextra-bench`, `storebench` | Fehlerinjektion, Gates, Abnahme, Messung |

### 3.2 Module (`D-248`, Soll)

1. Jedes Modul ist eine eigene Crate und hängt nur von `contextra-types`, `contextra-ports` und dem Nötigsten ab; der Kern hängt nie von ihr ab. Ein neuer Trait nur, wenn der Kern das Modul rufen muss.
2. Einbindung über ein gleichnamiges Feature der Fassade, **standardmäßig aus**. Ohne Feature kompiliert keine Abhängigkeit des Moduls mit (`tests/arch`, `B-955`).
3. Eigener Konfigurationstyp mit `Default`, Prüfung beim Bauen (ablehnen statt klemmen), Obergrenzen für jede Menge im Speicher und auf der Platte.
4. Wer Daten hält, nimmt an `erase` und Löschfrist teil; ohne Löschtest wird das Modul nicht übernommen.
5. Abnahme: baut allein, mit und ohne Feature; Tests grün; Eintrag in `capabilities.toml` und `docs/WORKSPACE_MAP.md`.

Ist: `graph` (`contextra-graph`, `B-1237`) hinter dem Feature `graph`, rein im Arbeitsspeicher; dauerhaft sind nur die Relationen im Kern (`D-202`), Löschtest `graph_loeschen`. Die übrigen Module sind Soll.

Nicht zurückgeholt werden `erasure`, `audit-export`, `avv-generator` und `license`. Was das Löschen braucht, etwa das Zweigregister und der Löschfächer (§11.7), liegt im Kern.

---

## 4. Engineering-Regeln (`R-1`–`R-14`) und Invarianten

### 4.1 Engineering-Regeln

- **R-1 Zero-Panic & kein stilles Verwerfen (`D-85`, `D-93`):** **Ist (Verifiziert):** Workspace-Lints und `-F`-CI-Gate verbieten `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `unreachable`, `indexing_slicing`, `await_holding_lock`, `await_holding_refcell_ref` und `string_slice` workspace-weit. **Soll vor 1.0:** Parser, Codecs, Kryptografie und Budget-Accounting nutzen strikt `checked_*`/`saturating_*`-Arithmetik (`clippy::arithmetic_side_effects`). Kein stilles Verwerfen (`Result::ok`, `unwrap_or_default` über `clippy.toml` eingeschränkt).
- **R-2 Unsafe-Inseln & Geheimnisse (`E-57`):** `#![forbid(unsafe_code)]` überall außer `contextra-sys` und `contextra-simd`. Jeder `unsafe`-Block trägt `// SAFETY:`. Schlüsseltypen implementieren weder `Clone`, `Default` noch `Serialize`, nur geschwärztes `Debug`, und `ZeroizeOnDrop`.
- **R-3 Determinismus & Cross-ISA (`D-185`):** Zeit ausschließlich über `Clock`/`BootClock`, Zufall über `Rng` (`OsRng` nur in Allowlist für Krypto/Salts). Keine `std::collections::HashMap`/`HashSet` in Entscheidungslogik; stattdessen `DetMap`/`DetSet` (fester Seed) oder `BTreeMap` (Pflicht bei ausgaberelevanter Iteration und unbegrenzten Fremdschlüsseln). **Cross-ISA (`x86_64 == aarch64`):** SQ8-Bulk-Scans akkumulieren bit-exakt in `i32`; Top-`3·k`-`f32`-Rescoring nutzt eine feste, FMA-freie `f64`-Reduktion, sodass Rankings über AVX-512, AVX2, NEON und Scalar bit-identisch sind.
- **R-4 Durable Write (`D-84`, `D-109`, `D-207`):** Die Sync-Aufrufe liegen in `contextra-sys` (`fsync`, `fdatasync`, `sync_dir` → `DirSyncStatus`, `DirLock`); die atomare Folge `write_atomic` ist Teil des `Vfs`-Ports und nutzt sie. Nach echtem `sync_*`-Fehler ist der Handle `Poisoned` — kein zweiter `fsync`-Versuch (`fsyncgate`, `D-201`). **Ist:** Segmentdateien entstehen in `staging/` und werden unter `FLUSH_MUTEX` veröffentlicht. Nach dem Wegfall von `CSG2` gilt dieselbe Folge für Tabellen: sichern, Verzeichnis sichern, erst dann im Manifest nennen (`INV-PUB-1`).
- **R-5 Lock-Ordnung (`D-112`):** Kein `.await` unter synchronem Lock. `crates/contextra-store/src/lsm/lock_order.rs` prüft die Ränge des Stores unter `debug_assertions` (`INV-LOCK-1`). Datei-I/O unter Lock ist nur unter der Manifest-Sperre erlaubt.
- **R-6 Fehlerdesign & Typ-Invarianten (`D-110`):** `size_of::<ContextraError>() <= 24` (**Verifiziert**), neue Varianten nur am Ende, vollständiges Mapping auf Fehlerklassen (`Input`, `Config`, `Io`, `Corruption`, `Capacity`, `Deadline`, `Policy`, `Internal`). Maßgeblich ist die Abbildung im Code (`D-206`): `ErasureError::Busy` → `Overloaded`, `InsufficientSpace` → `ReadOnlyDegraded`. `ErasureError::Io` trägt PII-freie strukturierte Fehlerstufen (`ErasureIoStage`) plus optionales `errno` ohne Dateipfade oder Nutzdaten. `ErasureError::Store` reicht die Ursache unverändert durch, seine Wiederholbarkeit folgt ihrer `ErrorClass`; Beschädigung und Vergiftung sind nie wiederholbar (`B-505`). JSON-Fehler tragen nie Eingabewerte. Reservierte Null-IDs werden als Typ ausgeschlossen (`EntityId(NonZeroU64)`).
- **R-7 Lieferkette (`D-203`):** Gepinnte Toolchain (`rust-toolchain.toml`, Rust 1.89.0), `--locked` überall, `cargo deny check` + `cargo audit` (0 Advisories, 0 Ban-/Lizenzverstöße) sowie automatische **CycloneDX-1.6-SBOM** (`cargo cyclonedx`) je Release-Artefakt.
- **R-8 Prüfsummen:** BLAKE3 für Dateidigests und Manifest; die übrigen Prüfsummen folgen dem jeweiligen Format in Code und `docs/SPEC-IMPL-8R.md`. Keine zusätzliche Prüfsummenart ohne belegten Fehler.
- **R-9 Build-Profile:** `[profile.release]` und `[profile.bench]` setzen `overflow-checks = true` (**Verifiziert** in `Cargo.toml`).
- **R-10 I/O-Fehlerpfade (`D-56`, `D-176`, `D-201`):** Sync-Fehler im Log ⇒ offene Commits `DurabilityOutcomeUnknown`, Store `Poisoned`, kein zweiter Versuch. `ENOSPC` ⇒ `ReadOnlyDegraded`; Lesen und `erase` bleiben möglich. Fehler beim Anwenden auf einen Index ⇒ Index gilt als veraltet und wird neu gebaut.
- **R-11 Abnahme & Stromausfall (`D-183`):** E2E-Tests (`tests/e2e --features acceptance`) gegen das Release-Binary ohne Testfeatures. Crash-Enumeration an jedem beschriebenen Byte-Offset des Logs ist Pflicht, LazyFS und `dm-log-writes` gehören zur Abnahme (`D-241`).
- **R-12 Rot-Probe:** Jedes neue Gate wird einmal absichtlich rot geprüft.
- **R-13 Dokumentations-Wahrheit:** `tools/checks/docs_consistency.py` ist Pflicht-CI-Gate.
- **R-14 Eine Definition je Konstante:** Jede Kernkonstante ist genau einmal in `contextra-types` definiert.

### 4.2 Invarianten

| Kürzel | Invariante |
| --- | --- |
| `INV-LAYER-1` | Abhängigkeiten zeigen ausschließlich in denselben oder einen niedrigeren Ring (`capabilities.toml`). |
| `INV-LAYER-2` | Ring 0 hat keine normale Abhängigkeit auf `tokio`. |
| `INV-UNSAFE-1` | `unsafe` ausschließlich in `contextra-sys` und `contextra-simd`. |
| `INV-TENANT-1` | `TenantId(0)` ist `SYSTEM` und reserviert; `TenantId` implementiert kein `Default`. |
| `INV-TENANT-2` | Mandanten sind hart getrennt (eigenes Store-Verzeichnis, eigener Schlüssel, kanonischer Decoder). |
| `INV-COMMIT-1` | Ein Commit ist genau ein atomarer Log-Frame mit monotoner `CommitSeq`. |
| `INV-COMMIT-2` | Sichtbarkeit ist monoton: Ein Slot ist bei Snapshot `s` sichtbar gdw. `ins_seq <= s < ret_seq`. |
| `INV-RECOVER-1` | Nach jedem Absturz sind alle bestätigten Commits sichtbar, kein unbestätigter halb sichtbar, Indizes konsistent. |
| `INV-RECOVER-2` | Eine entfernte Datei taucht nach Absturz nicht wieder auf (Veröffentlichung des neuen Standes vor Dateilöschung). |
| `INV-RECOVER-3` | Kaltes Neuladen nach einem Sync-Fehler liest das Log-Ende nachweislich am Seitencache vorbei; sonst bleibt der Store `Poisoned`. |
| `INV-WAL-TRUNC-1` | Bestätigte Commits werden nie abgeschnitten. |
| `INV-COMPACT-1` | Verdichtung entfernt einen Grabstein erst, wenn kein aktiver Snapshot und keine ältere Fassung ihn braucht. |
| `INV-COMPACT-2` | Wer unterhalb der Historiengrenze liest, bekommt `SnapshotExpired`. Die Grenze steht im Manifest, bevor die verdichtete Tabelle sichtbar wird, und sinkt nie (`D-246`). |
| `INV-PUB-1` | Keine Datei wird referenziert, bevor Inhalt und Verzeichniseintrag gesichert sind. |
| `INV-PUB-2` | Alte Dateien verschwinden erst nach dem Wechsel des Manifests. |
| `INV-LOG-1` | Bestätigte Log-Seiten werden nie überschrieben, Segmente nie wiederverwendet. |
| `INV-LOG-2` | Ein beschädigter bestätigter Frame wird nie still gekürzt (Restgrenze §5.1). |
| `INV-LOG-3` | `visible_seq` überholt nie den bestätigten Stand. |
| `INV-CACHE-1` | Jede Index-Datei kann fehlen, ohne dass eine Antwort falsch wird. |
| `INV-CACHE-2` | Ohne vollständige Sichtbarkeit, Rechte und Löschsperren gibt es keine Treffer, sondern `degraded_signals`. |
| `INV-IDEM-1` | Derselbe Idempotenzschlüssel erzeugt höchstens einen Commit; außerhalb des Fensters wird abgelehnt. |
| `INV-LOCK-1` | Locks werden nur mit steigendem Rang genommen. |
| `INV-LOCK-2` | Einzige Verzeichnissperre ist `.dirlock` (`flock`, `O_CLOEXEC`): ein Prozess je Store. |
| `INV-MEM-1` | Große Puffer existieren nur gegen eine Reservierung im `BudgetLedger`. |
| `INV-ENOSPC-1` | Löschen gelingt bei 100 % Füllstand, wenn die Löschreserve aktiv ist (`D-201`). |
| `INV-DURABILITY-1` | `MemoryOnly` ist mit Profil `Regulated` unvereinbar. |
| `INV-DELETE-1` | Ein Löschbeleg entsteht erst nach vollzogener Bereinigung. |
| `INV-DELETE-2` | Die Löschsperre wird bei jedem Zugriff live geprüft; `erase` wirkt sofort auch auf laufende Snapshots (`D-209`). |
| `INV-DELETE-3` | `erase(Purged)` meldet Erfolg nur nach beanstandungsfreier Prüfung mit genannter Grundlage (§9.2). |
| `INV-DELETE-4` | Nach `Purged` nennt kein gültiges Manifest eine Datei mit gelöschten Daten. |
| `INV-DELETE-5` | Zurückgezogene Daten sind in jeder Sammlung, überschriebene Fassungen in Sammlungen ohne eingeschaltete Historie (§11.4) spätestens zur Löschfrist des Profils physisch entfernt. |
| `INV-DELETE-7` | Nach einer Rücksicherung werden spätere Löschungen ausgeführt, bevor gelesen werden kann (`D-193`); Voraussetzung ist eine Löschliste, die nicht mit zurückgesetzt wird. |
| `INV-VEC-DEL-1` | Nach Vektor-Löschung mit HNSW-Reparatur zeigt kein Ghost-Pointer auf eine gelöschte ID. |
| `INV-SEARCH-1` | Alle Signale einer Anfrage lesen denselben gepinnten `CommitSeq`. |
| `INV-CUTOVER-1` | Ein Wechsel der Generation zwischen Pin und Sicht erzeugt weder leere Bereiche noch unbegrenzte Wiederholungen. |
| `INV-SEARCH-2` | Fehlt ein Signal, entsteht nie ein stilles Teilergebnis (`degraded_signals` Pflicht). |
| `INV-SEARCH-3` | Mandant, Scope, ErasureGate, Bitemporalität und Filter greifen als Pre-Scope **vor** Signalausführung und Top-`k`-Kürzung; Cache-Zustand verändert Ergebnisse nie. |
| `INV-MCP-1` | Jedes MCP-Werkzeug hat eine explizite Kategorie; Catch-all ist `CodeExecution` (fail-closed). |
| `INV-MCP-2` | `drop_collection` und `contextra_erase` lehnen ohne `confirm: true` ab (Nicht-Bool = `false`). |
| `INV-EGRESS-1` | Im Kern existiert kein Code-Pfad für Datenabfluss außerhalb von `localhost` / Unix-Socket. |
| `INV-CFG-1` | Ungültige Konfigurationskombinationen verhindern den Start fail-closed; nie stille Degradation. |
| `INV-CFG-2` | Es gibt keine Store-Konfiguration ohne Profil. |
| `INV-ACL-1` | Im Server sieht niemand ein Dokument, auch nicht seine Existenz oder Trefferzahl, ohne ein passendes Recht (`D-243`). Belegt für alle lesenden Routen unter `/v1` und die MCP-Werkzeuge (`contextra-server/tests/anmeldung.rs`); Grenzen: `B-1253`, `B-1254`. |
| `INV-SYNC-1` | Ein nicht erreichbares Quellsystem ist nie ein Löschsignal; eine bestätigte Löschung in der Quelle ist immer eines. Ein Rechteentzug wirkt auch ohne Zugriff auf die Quelle (Ausnahme Legal Hold, `B-791`). Belegt für die eingehängte Dateifreigabe (`contextra/tests/abgleich.rs`, `contextra-server/tests/abgleich.rs`); Grenzen: `D-243` Nr. 4. |

---

## 5. Speicherkern (`contextra-store`, `D-211`, `D-241`, `D-245`)

Das Einfrieren aus `D-241` endet für das, was Stufe 1 braucht (§11); sonst wird nur an Datenverlust, Löschfehlern, Sicherung mit Löschnachlauf und am Entfernen von Code gearbeitet. Der automatische Ausstieg auf SQLite ist **ausgesetzt**: Ein Vergleich über dieselben Aufgaben (Schreiben, `as_of`, Zweig, Neustart) wird gemessen, die Wahl trifft der Besitzer. Die Dauerhaftigkeitsprüfungen aus `B-539` bleiben Bedingung für Version 1.0.

### 5.1 Ist-Stand am HEAD (`STORE_FORMAT = 8`, Statisch geprüft)

- **Schreibweg:** `LsmStorage::submit_commit` schreibt je Commit einen `MFW5`-Frame, sichert Gruppen mit einem `fdatasync` und wendet sie auf MemTable und Engine-Sichten an.
- **WAL-Ende (`D-183`, `B-551`):** `MFW5` Version 2. Jeder Frame nennt die Grenze, die vor seinem Schreibvorgang mit `fsync` bestätigt war. Schaden davor, in einem abgelösten Segment oder eine Lücke zwischen Segmenten ist `WalCorruption`; Schaden in der letzten Gruppe folgt der `WalTailPolicy` und steht im `OpenReport`. **Restgrenze:** Schaden an der letzten bestätigten Gruppe, auch an einem einzelnen Frame ohne Folgeframe, ist nicht von einem abgerissenen Schreibvorgang zu unterscheiden. Er wird gemeldet, nicht verhindert; ist die Gruppe vollständig genullt, bleibt er unbemerkt. Eine beschädigte Füllung vor der letzten Gruppe beschädigt keinen Frame und wird übergangen, solange keine Frame-Marke in ihr steht (`B-589`).
- **Ablage:** Inhalte liegen doppelt vor, als SSTable V5 und als `CSG2`-Segment. `CSG2` wird entfernt (`D-241` Nr. 3, `B-1200`).
- **Vorgaben:** `WalTailPolicy::Quarantine`, Löschreserve aus, solange das Profil sie nicht verlangt.
- **Prüfstand (`B-539`):** gegen Prozessabsturz und Fehlerinjektion geprüft. Stromausfall auf Blockgeräten und 100.000 Dokumente sind nicht durch eine gültige Messung belegt.

### 5.2 Ziel (`D-211`)

`MFW5`-WAL und SSTable V5 sind die einzige Wahrheit, `MANIFEST` v3 nennt den gültigen Dateistand, Schlüssel liegen unter `keys/`. Alles andere ist ableitbar. Sichtbarkeit, Rechte, Taint und Relationen sind vor dem ersten Treffer vollständig; nur Text- und Vektorindex dürfen im Hintergrund nachbauen (`D-184`).

### 5.3 Öffnen, Fehlerzustand, Herunterfahren

Reihenfolge beim Öffnen: `.dirlock` → Dateisystemprüfung → Schlüssel → Manifest → Log nachspielen → Waisen entfernen → Löschsperren laden → offene Löschungen fortsetzen. **Soll:** Vor dem ersten Lesen folgt der Abgleich mit der Löschliste (`INV-DELETE-7`). Kann ein vorhandener Store nicht vollständig geladen werden, scheitert das Öffnen mit Grund; er erscheint nie leer. Herunterfahren: `D-199`.

### 5.4 Löschfrist im Kern (`D-227`)

Die Frist zählt ab der Wanduhrzeit des Retire-Commits, auch über Neustarts; die Fristuhr läuft nie zurück. Grabsteine und überschriebene Fassungen verschwinden durch Verdichtung nach 7 Tagen, in `Regulated` nach 24 Stunden. Ohne laufenden Prozess gibt es keine Zusage. Überschriebene Fassungen in Sammlungen mit eingeschalteter Historie sind davon nach §11.4 ausgenommen (im Speicherkern umgesetzt, `D-249`; Engine und Fassade: `B-1233`). Die alte Generation nach `CompactCutover` erfasst die Frist nicht (`B-599`).

### 5.5 Migration

Vor 1.0 ist ein Neuaufbau aus den Quellen zulässig; ältere Bestände lehnt der Store mit `UnsupportedStoreVersion` ab. Löschliste, Holds, Protokoll und Einstellungen überstehen jeden Wechsel (`D-243` Nr. 5). Ab 1.0 gilt Migrationspflicht ohne Veränderung der Quelle.

### 5.7 Lesepfad und Arbeitsspeicher (`D-196`, `D-201`)

Tabellen werden über einen S3-FIFO-Cache gelesen, nie über `mmap`. Im RAM liegen SQ8-Codes und Graphtopologie, genaue Vektoren werden nur für die besten Kandidaten gelesen. Gemessene Werte für 100.000 Dokumente fehlen (`C-04`, `C-05`).

### 5.9 Verträge des Lesepfads

Löschsperre live, Sammelfenster höchstens 250 µs ab zwei Schreibern, Schwellen in ganzzahligen Basispunkten, Profilkennung nur über `ProfileId`: `D-209`.

---

## 6. Suche und Ingest (`D-186`, `D-202`)

Jedes Signal ist einzeln abschaltbar; **reine Textsuche** ist ein vollwertiger Betriebsmodus. **Ist:** Der Ablauf unten gilt am aktuellen Stand; Suchen je Sequenz regelt §11.2, `as_of` §11.3.

### 6.1 Suchablauf (`INV-SEARCH-1..3`)

1. `k ← min(k, MAX_SEARCH_K)` (1.000 [F]).
2. **Snapshot:** ein `CommitSeq` für alle Signale; die Frist läuft ab hier.
3. **Vorfilter:** einmalige Menge erlaubter Einträge aus Sichtbarkeit, Löschsperre, Rechten, Metadaten und Bereich. Rechte-, Taint- und Löschprüfung entfallen nie aus Zeitgründen.
4. **Signale auf dem `ComputePool`** mit Fristprüfung alle 64 Kandidaten:
   - **Vektor:** bis 5.000 erlaubte Einträge exakter SQ8-Scan mit genauer Nachbewertung, darüber segmentiertes HNSW mit ACORN-1; Löschen repariert Nachbarschaften (`INV-VEC-DEL-1`). Nullvektoren und nicht endliche Werte werden abgelehnt.
   - **Text:** BM25 (`k1 = 1,2`, `b = 0,75` [F]) erschöpfend über die erlaubte Menge; `df` und `avgdl` gelten nur dort (`I-ENG-8`), damit Rangwerte nichts Fremdes verraten. Deutscher Analyzer mit Umlautfaltung, Zerlegung zusammengesetzter Wörter und Kennungs-Tokenizer. Fachwortschätze liegen hinter `domain-vocabs`; die Engine schaltet noch keine Domäne ein (`B-421`).
5. **Fusion** auf `3·k` Kandidaten: gewichtete Rangfusion (`RRF_K = 60` [F]). **Ist:** Vektor `1,0`, Text `0,65`. Umstellung nur nach Messung auf deutschen Fragen (`D-206`, `B-102`).
6. **Reranker (Soll, wählbar, ruht)** über einen lokalen Dienst.
7. **Packer (`recall`, `D-177`):** `chars_per_token = 2,5` [F], stabile Anordnung, inhaltsgebundene Marke je Block. Treffer sind immer nicht vertrauenswürdige Daten.

### 6.2 Ingest und lokale Modelle

- **Chunker:** einzige Zerlegungslogik (Ziel 150–250 Wörter [P]; Codeblöcke und Tabellen bis 2.000 Zeichen ungeteilt). Extraktoren für DOCX, PDF, RTF, LaTeX und E-Mail liegen hinter `ingest-office`.
- **Lücken:** gescannte PDF, Tabellenstruktur, Excel und PowerPoint. Ein getrennter Prozess dafür ruht (`D-245`).
- **Embeddings:** nur `localhost` oder Unix-Socket (`INV-EGRESS-1`), 5 s Verbindungs-, 30 s Anfragefrist, höchstens 3 Wiederholungen [F]. Der Modellfingerabdruck wird mit der Collection gebunden (`ModelMismatch`); Modellwechsel über eine neue Generation (`B-26`). In Vorgaben stehen nur Modelle mit kommerziell nutzbarer Lizenz.

---

## 7. Contextra Server (ruhend, `D-243`, `D-245` Nr. 5)

Server, Konnektoren, Personensuche und Rechteabgleich werden nicht weiterentwickelt. Der vorhandene Code bleibt und muss grün bleiben (`INV-ACL-1`, `INV-SYNC-1`); entfernt wird er nur auf ausdrückliche Weisung.

**Ist:** Ein Prozess besitzt die Stores; lesendes REST und MCP (§9.3); Anmeldung über OIDC und Zugriffsschlüssel mit Rechteabbildung auf Labels; TLS, Zustandsprüfung, Herunterfahren, Fristtakt; Abgleich einer eingehängten Dateifreigabe mit Zuordnungsdatei (`D-243` Nr. 4; kein sichtbarer Rückstand, `B-1256`).

---

## 8. Verteilung (ruhend, `D-243` Nr. 6)

Ein Store gehört genau einem Prozess. Weitere Verteilung ist nicht geplant.

---

## 9. Datenschutz, Kryptografie, Löschen und Schnittstellen (`D-203`, `D-242`)

### 9.1 Kryptografie (`contextra-crypto`, `contextra-sys`)

- **Schlüssel (`D-221`, `D-229`):** Passphrase oder Schlüsseldatei (`D-191`) → Hauptschlüssel → Store-DEK und ein DEK je Dokument in `keys/subjects.kdb`, getrennt vom Datenlog; höchstens 519.178 Einträge je Store. Widerruf mit Epochenwechsel. Geteilte Strukturen (Postings, Vektorcodes) liegen unter dem Store-DEK und werden physisch bereinigt.
- **Verfahren:** AES-256-GCM-SIV je Datensatz mit Schlüsselbindung; Argon2id `m = 64 MiB, t = 3, p = 4`; `mlock` nur für Schlüsselmaterial (≤ 512 KiB).
- **Wiederanlauf:** `keys.hdr` v2 trägt einen Wiederherstellungsschlüssel (`D-215`).

### 9.2 Löschen und Garantiegrenze (`D-101`, `D-197`, `D-222`)

1. **Stufen:** `Retired` (`delete`, nur ausgeblendet) → `Gated` (`erase`, sofort unsichtbar in allen Schichten samt Ableitungen) → `Purged` (physisch aus allen aktiven Dateien entfernt) oder `Restricted` (Hold). `CryptoErased` ist eine Zwischenstufe im verschlüsselten Store und nie gleich `Purged`.
2. **Nebenläufigkeit (`D-197`):** **Ist:** Eine Sperre je Dokument verhindert, dass ein paralleler `upsert` beim Löschen verloren geht (`2685016d9`); alle älteren Generationen werden gefunden (`6d0283b73`); der 100-Runden-Test `upsert_erase_100_rounds` ist umgesetzt (`3d5bcd4d0`, **Verifiziert**; RSS-Spitze bei 100.000 Chunks offen in `B-712`).
3. **Löschlauf:** Absicht und Sperre dauerhaft → Hold prüfen → Schlüssel widerrufen → nur betroffene Tabellen neu schreiben → Manifest wechseln → Altdateien entfernen und Verzeichnis sichern → prüfen → Beleg. Nach einem Abbruch setzt das Öffnen ihn fort. Einzelheiten und Ausnahmen (zweiter Dateiname, unbekannte Dateien): `D-222`.
4. **Zweistufige Löschprüfung (`D-203`):** erst strukturell und entschlüsselt über alle aktiven Schichten mit Positivkontrolle, dann als Bytesuche in den Dateien. **Ist (`D-226`):** Stufe 1 ist das Siegel des Löschkerns, Stufe 2 eine Stichprobe nach Inhaltsmarken im Klartext. `Purged` nennt seine Grundlage: `content_scan` (beide Stufen) oder `seal` (nur Stufe 1: verschlüsselter Store, wo Stufe 2 nichts aussagen kann, oder der löschende Prozess endete vor seinem Scan). Ein Fund in Stufe 2 verhindert `Purged`; konnte sie im Klartextspeicher nichts prüfen, bleibt es bei `unscanned`. **Grenze der Stufe 2 (`B-760`):** Ein Lauf ohne Fund heißt `sample_clean`. Geprüft werden Fenster zu höchstens 64 Byte aus Anfang, Mitte und Ende jedes gelöschten Textes und Vektors sowie Namen, nicht der gesamte Inhalt. Ein Rest außerhalb der Fenster (kurzer Ausschnitt, einzelner Term, andere Kodierung) fällt nicht auf. Eine Vollabdeckung ist mit begrenztem RAM nicht vorgesehen: Die Dateien werden zwar blockweise gelesen, die Suchmuster wachsen aber mit der gelöschten Menge (bei `purge` unbegrenzt), liegen nach dem Entfernen nur noch im RAM und dürfen nie persistiert werden. Hat ein `purge` geprüft, aber nicht belegt (Rest, unlesbare Datei, nicht prüfbarer Beleg), vermerkt der Store das je Tenant; da die Marken dann fehlen, meldet jeder spätere `purge` höchstens `Purging` (`not_possible:earlier_run`), bis die Aufbewahrungsfrist der Belege abläuft (`B-786`). Nach einem Abbruch sammelt die Wiederaufnahme die Marken aus den noch vorhandenen Datensätzen (höchstens 1024 Dokumente je Lauf, `B-762`). `verify-erased <Quelle>` belegt aus dem Löschbeleg (Exit `0` belegt gelöscht, `3` Quelle unbekannt, `7` vorhanden oder offen); `verify-erased --bytes <Folge>` sucht nur Bytes und belegt keine Löschung (Exit `0` kein Treffer, `7` Treffer oder wegen Verschlüsselung nicht prüfbar). Die freie Bibliotheksfunktion dafür ist `scan_bytes`.
5. **Beleg und Protokoll:** Der Beleg nennt Umfang, Stufe, Grundlage und Ausnahmen ohne Inhalte. Er ist nicht signiert und wird es nicht (`D-242`).
6. **Fristen und Hold:** Löschfrist nach §5.4, Hold nach `D-231`. Fachliche Aufbewahrungsfristen legt der Betreiber fest; Contextra berechnet sie nicht.
7. **Garantiegrenze (verbindlich für alle Produkttexte):** Die Prüfung gilt nur für aktive Dateien im `data_dir`. **Nicht erfasst** sind Dateisystemjournale, Snapshots, Reserveblöcke von SSD, Auslagerungsdateien, Speicherabbilder, Prozessspeicher bis zur Freigabe, Sicherungen, Quellsysteme sowie Chatverläufe und Caches angeschlossener Dienste. Schlüsselwiderruf mindert das Risiko bei Resten und Kopien, sofern `keys/` nicht mit den Daten in derselben Kopie liegt; er ersetzt die Bereinigung nicht.

**Ist (Statisch geprüft, `504b624ce`):** Schlüssel je Dokument und Widerruf sind im Löschweg umgesetzt. Hold und Löschen einer Collection gibt es in Fassade, CLI und MCP. Die Löschliste mit Nachlauf gibt es (`D-193`; Betrieb: [`BETRIEB-LOESCHUNG.md`](BETRIEB-LOESCHUNG.md) §4.3); **ohne konfigurierte Liste macht eine zurückgespielte Sicherung spätere Löschungen weiter rückgängig.** Es fehlen der Server-Endpunkt der Personensuche und ein eigener Fristtakt der Bibliothek.

**Personensuche (`B-766`, `D-242` Nr. 6):** `find_person` liest ohne Index jedes lebende Dokument aller Collections des Mandanten und vergleicht Text (auch über Abschnittsgrenzen), Metadaten, Quelle und Schlüssel mit Namen (Umschriften, Umlaute, Initiale, ein abweichendes Zeichen, nur Nachname), E-Mail und Kennungen. Sie liest ohne ACL-Filter und gehört deshalb nur der Rolle Datenschutz; Suchbegriffe werden weder protokolliert noch gespeichert. Das Ergebnis nennt nie Vollständigkeit, sondern Abgeschnittenes, nicht Lesbares, die Zahl ausgeblendeter Datensätze und was nie durchsucht wird. Ein Mensch bestätigt; danach Auskunft (`export_sources`), `erase_batch` oder Hold. Gemessene Trefferquote am Testsatz `crates/contextra/tests/personensuche.rs`: 21 von 25 (84 %), ein falscher Treffer unter 5 Gegenproben.

### 9.2.1 Löschkriterien

„Rest“ heißt Text, Metadaten, URI, Dokumentschlüssel, Terme oder Vektorbytes einer gelöschten Quelle, auch als ungeschlüsselter Hash, in einer aktiven Datei im `data_dir`. Ein belegter Verstoß geht jeder Funktionsarbeit vor (`D-224`). **Die Tabelle ist Soll;** offene Punkte stehen in der Wurzel-`BACKLOG.md`.

| # | Kriterium (prüfbar) |
| --- | --- |
| `L-1` | Jede Löschprüfung läuft verschlüsselt **und** unverschlüsselt. |
| `L-2` | Sie gilt im selben Prozess, nach Neustart und nach `SIGKILL` an jeder Schreib- und Entfernungsstelle: entweder `Purged` ohne Rest oder ein sichtbar offener Auftrag, der fortgesetzt wird. |
| `L-3` | Erfasst sind alle aktiven Dateien: WAL, Tabellen, `MANIFEST`, Katalog, Text- und Vektordaten, `IndexCache`, Altfassungen, Ableitungen sowie Temp-, Quarantäne-, Verlust- und `orphan`-Verzeichnisse. Die Bytesuche hat je Schicht eine Positivkontrolle. |
| `L-4` | Die Löschfrist (`INV-DELETE-5`) gilt für zurückgezogene Daten in jeder Sammlung und für Altfassungen in Sammlungen ohne eingeschaltete Historie (§11.4), über Neustarts und bei ruhendem Store (Test mit simulierter Uhr). |
| `L-5` | Nie Erfolg ohne Nachweis: Fassade, CLI und MCP melden `Purged` nur nach dem Siegel und nennen die Grundlage (`D-226`). Im Klartextspeicher ist „nicht prüfbar“ oder „Scan steht aus“ nie `Purged`; `basis=seal` nur verschlüsselt oder nach verlorenem Scan. |
| `L-6` | Verschlüsselung und Löschung sind über Bibliothek, CLI und MCP nutzbar. |
| `L-7` | Schlüsselwiderruf macht die Datensätze des Dokuments unlesbar, auch in einer vorher kopierten Datei ohne Schlüsselmedium. Er ergibt nie allein `Purged`. |
| `L-8` | `LegalHold` führt zu `Restricted`, nie zu `Purged`. Jeder Löschweg, auch `drop_collection`, erfüllt `L-1` bis `L-7` oder meldet „nicht unterstützt“. |
| `L-9` | Die E2E-Abnahme gegen das Release-Binary (`B-1003`) prüft `L-1` bis `L-8` und ist Release-Gate (A-9). |
| `L-10` | Nach Sichern, Löschen, Zurückspielen und Öffnen ist das Dokument nie lesbar (`INV-DELETE-7`). |

### 9.3 Öffentliche Schnittstellen (Rust-Fassade, CLI, MCP)

- **Rust-Fassade (`crates/contextra/src/lib.rs`):** höchstens 20 Methoden auf `Contextra` (`api_surface.rs`). Vor 1.0 keine Stabilitätszusage.
- **ACL-Labels (`D-232`):** Ein Dokument ohne Label sieht jeder Aufrufer des Mandanten, eines mit Label nur, wer mindestens eines davon führt. Die Rechte gibt der Host (`ContextraBuilder::with_acl_labels`, MCP `CONTEXTRA_MCP_ACL_LABELS`, CLI `--acl-labels`), nie ein Werkzeugargument; alle Lesewege von Fassade und MCP filtern damit, ohne Labels also fail-closed. Löschen, Nachweis und Wartung erfassen beschränkte Dokumente immer. Keine Authentifizierung und keine Verschlüsselung je Label.
- **CLI (`contextra`):** `ingest`, `search`, `delete` (blendet nur aus), `erase` (`--stage purged|crypto-erased|retired`, Standard `purged`, `crypto-erased` nur im verschlüsselten Store; `--reason <GRUND>`; `--cascade` oder `--keep-derived` für abgeleitete Dokumente; `erase --resume` setzt angenommene, offene Löschungen fort), `purge` (entfernt alle zurückgezogenen Quellen und überschriebenen Fassungen aller Collections physisch, ohne eine Frist abzuwarten; Exit `7` bei Resten), `verify-erased` (`<Quelle>` oder `--bytes <Folge>`, §9.2), `doctor` (inkl. `barrier`/`fua`/`fsync`-Probe), `wal inspect`, `wal repair`, `drop-collection`, `erase-tenant`, `hold`, `person search` (`--name`, `--email`, `--id`) und `person export <Quelle>... --out <Datei>` (§9.2; Exit `6`, wenn abgeschnitten oder etwas nicht lesbar), `mcp`. `reembed` ist angelegt, führt nichts aus und endet mit Fehler. Vollständige Exit-Codes (`D-230`, je `ErrorClass`): `0` Erfolg, `1` intern (auch I/O ohne eigene Klasse, abgelaufener Snapshot, nicht verfügbarer Befehl), `2` Eingabe oder Konfiguration, `3` nicht gefunden (`verify-erased <Quelle>`: Quelle unbekannt), `4` Konflikt, `5` überlastet, `6` degradiert, `7` Integrität, unbekannter Ausgang oder nicht belegte Löschung (Fund bei `verify-erased`; Rest oder Stufe unter dem Ziel bei `erase`, `delete`, `purge`; Kopie unter zweitem Dateinamen bei diesen und `verify-erased`; offene Löschung bei `erase --resume`, `doctor`; gelöschte Daten, die beim Schließen noch auf der Platte liegen, bei jedem Befehl mit gelungenem Auftrag; überfällig Zurückgezogenes bei `doctor`; Befund bei `wal inspect`), `8` reserviert, `9` Deadline überschritten, `10` Policy-Verletzung (`LegalHold`/`Regulated`), auch je Quelle eines Löschauftrags. Nur `0` ist Erfolg; unbekannte Codes gelten als Fehlschlag. Schlüsselquellen: `--key-file <PFAD>`, sonst genau eine der Variablen `CONTEXTRA_KEY_FILE` oder `CONTEXTRA_PASSPHRASE`; ohne Quelle liegt der Store im Klartext, die Passphrase ist nie ein Argument. Ein Store bleibt, wie er angelegt wurde. Die Löschliste (`D-193`) nennt `CONTEXTRA_DELETION_LIST`, auch für MCP.
- **MCP (`contextra-mcp`, stdio, 18 Werkzeuge, Statisch geprüft an `EXPECTED_TOOLS`):**
  - Lesen: `contextra_search`, `contextra_recall`, `contextra_get`, `contextra_collections`, `contextra_explain`, `contextra_erase_status`, `contextra_erase_dry_run`, `contextra_hold_state`.
  - Schreiben (`--allow-write`): `contextra_insert`, `contextra_upsert`, `contextra_delete`, `contextra_create_collection`, `contextra_compact`.
  - Löschen (`--allow-erase`): `contextra_erase`, `contextra_purge`, `contextra_drop_collection`, `contextra_hold_set`, `contextra_hold_release`.
- **REST (`contextra-server`, Ist):** `GET /v1/health`, `GET /v1/openapi.json` (OpenAPI 3.1), `POST /v1/search`, `POST /v1/context`, `GET /v1/collections`, `GET /v1/collections/{collection}/documents` und `…/{doc_key}`. Listen und Dokumente seitenweise; eine Antwort über `limits.max_response_bytes` wird abgewiesen, nie gekürzt. Eine Anfrage mit `Origin` außerhalb von `allowed_origins` endet mit 403.
- **MCP über HTTP (`contextra-server`, `POST /mcp`, Ist):** Fassung `2026-07-28` zustandslos, dazu `2025-11-25` und `2025-06-18` ohne Sitzung. Nur Lesewerkzeuge: `contextra_search`, `contextra_recall`, `contextra_collections`, `contextra_documents`, `contextra_get`. Anmeldung und Rechte wie REST.

---

## 10. Verifikation und Freigabe

### 10.1 Plattformen und Prüfverfahren

- **Zielrechner:** `x86_64` oder `aarch64`, ab 4 Kernen und 8 GB frei, NVMe oder SATA-SSD, `ext4` oder `XFS`.
- **Plattformen:** Linux `x86_64` und `aarch64` sind Pflicht. Windows und macOS laufen in der CI für Bibliothek und CLI, ohne Zusage.
- **Werkzeuge:** Miri für Puffer-, Codec- und Tabellenlogik, Sanitizer für Systemaufrufe und SIMD, Loom für kleine Nebenläufigkeitsmodelle, LazyFS und `dm-log-writes` für Stromausfall. Läufe nacheinander, je unter der Speichergrenze.
- **Messung:** gültig nur ohne Auslagerung, ohne fremde Last, mit sauberem Commit und mindestens 5 Wiederholungen. Der Status `INVALID` entscheidet nichts.

### 10.2 Release-Gates

**Gate Stufe 1:** Fälle A bis D (§11.6) grün, die Löschkriterien `L-1` bis `L-10` gelten auch für Historie und Zweige, CI auf `main` grün.

**Gate je Modul (§3.2):** baut allein, mit und ohne Feature; Tests grün; bei Datenhaltung ein Löschtest.

**Gate A (Version 1.0), zusätzlich:**

| # | Kriterium | Nachweis |
| --- | --- | --- |
| A-1 | Dauerhaftigkeitsprüfungen des Speicherkerns (`D-241` Nr. 4) bestanden | `B-539` |
| A-2 | Zero-Panic, Unsafe, Ringe, Determinismus, Stückliste | `gate.sh ci` |
| A-3 | Suche blockiert den Executor nicht; Vorfilter ohne Verlust gegen erschöpfende Suche | `D-198`, `D-202` |
| A-4 | Suchgüte auf deutschem Testsatz gemessen und veröffentlicht | `B-1069` |
| A-9 | `L-1` bis `L-10` grün, inkl. Rot-Probe | `B-1003` |
| A-10 | Externe Prüfung von Rechten und Löschweg, ohne offene Befunde der Priorität P0 (ohne Auftrag an einen Fachanwalt) | `B-1226` |

---

## 11. Versionen und Zeit (`D-245`, verbindlich)

### 11.1 Ist auf `main` (Statisch geprüft, `feba21a1d`; nicht laufzeitgetestet)

- **Store:** Jeder Commit hat eine `CommitSeq`. `StorageEngine::get_at_seq` liest einen Schlüssel an einer Sequenz, solange die Verdichtung die Fassung nicht entfernt hat.
- **Zeit:** `LsmStorage::resolve_time_at` bildet Wanduhrzeit auf `CommitSeq` ab (`TimeIndex`, im Katalog gespeichert). Die Engine nutzt es für `as_of` (§11.3).
- **Pins:** `pin_checkpoint` schreibt die Sequenz dauerhaft in die Datei `PINS`, die beim Öffnen geladen wird; die Verdichtung richtet sich nach dem ältesten aktiven Pin. Es gibt keine benannten Checkpoints, kein Zeitfenster und keinen Produktionsaufrufer.
- **Zurücksetzen:** `rollback_to_tx` unter den aktuellen Stand wird abgelehnt.
- **Engine:** `CollectionHandle::{snapshot_seq, get_at, search_at}` lesen und suchen an früherer Sequenz (§11.2, `tests/zeitreise.rs`), `{seq_as_of, get_as_of, search_as_of}` an einer Zeit (§11.3, `tests/as_of.rs`). Es gibt keine Verzweigung. Relationen tragen `valid_from_ms`/`valid_to_ms`.
- **Fassade:** kein Lesen oder Suchen an früherer Sequenz oder Zeit (`B-794`).
- **Versuch am Stand 31.10.** (`evidence/2026-12-30-zeitreise-31-10/`, gilt nicht für `main`): Lesen und Suchen je Sequenz trugen, `as_of` lieferte die neue Fassung, ohne Pin oder nach Neustart ging die Historie verloren.

### 11.2 Lesen und Suchen je Sequenz (Engine umgesetzt, Fassade Soll)

Die Fassade liest und sucht an einer genannten `CommitSeq`. Alle Signale, Filter und die Hydration verwenden dieselbe (`INV-SEARCH-1`). Löschsperren werden live geprüft (`INV-DELETE-2`). Ist der Stand nicht mehr vorhanden, endet die Anfrage mit Fehler; nie tritt eine andere Fassung an seine Stelle.

**Ist der Engine (`B-749f`):**

- Die Indizes im RAM halten nach einem Neustart nur lebende Stände. `search_at` sucht deshalb exakt über Manifeste, Datensätze und Vektoren des Stores an der Sequenz: Kosten linear in den heute sichtbaren Dokumenten und ihren damaligen Chunks, keine Frist, kein Relationsfilter (`CapabilityUnsupported`); Vergleich mit dem aktuellen Stand: `benches/history_bench.rs`, noch nicht gemessen. `df` und `avgdl` gelten über die damals erlaubte Menge.
- Sichtbar ist in der Historie nur, was heute für den Aufrufer sichtbar ist (Rechte, Löschsperren, live).
- Jeder Löschweg schreibt im selben Commit eine Verlaufssperre je Dokument (Schlüssel mit MAC, Wert: gelöschte Manifest-Version). Sie verbirgt ältere Fassungen auch nach neuem Schreiben unter demselben Schlüssel; die Sperre bleibt nach `drop_collection` als inhaltsfreier Eintrag liegen.
- Eine künftige Sequenz ist `InvalidSequenceNumber`, ein fehlender Datensatz `SnapshotExpired`. Ob eine verworfene Manifest-Fassung als `SnapshotExpired` statt als „damals nicht vorhanden“ erscheint, entscheidet der Verwerf-Horizont des Stores. **Belegt:** Nach `erase(Purged)` eines anderen Dokuments können ungeflushte Altfassungen fehlen und als „damals nicht vorhanden“ erscheinen (`B-749m`, `B-599c`).

### 11.3 `as_of(Zeit)` (Engine umgesetzt, Fassade Soll)

`as_of` löst die Zeit über Zeit→Sequenz auf den letzten Commit mit Zeitstempel ≤ Zeit auf und liest wie in §11.2. Die Abbildung übersteht Neustarts. Liegt die Zeit vor dem ersten bekannten Commit, ist das ein Fehler. Eine später geschriebene Fassung erscheint nie.

**Ist der Engine (`B-749g`):** Die Zeit ist die Commit-Zeit der Store-Uhr in Unix-Millisekunden, monoton geklemmt; die Zuordnung gilt je Store. Vor dem ersten Commit: `NoStateAtTime` (Klasse `NotFound`). Zwischen erstem Commit und Anlage eines Dokuments ist es `NotFound`, die Suche ist leer. Eine Zeit nach dem letzten Commit liest den jüngsten Stand.

### 11.4 Historie je Sammlung und Aufbewahrung (Speicherkern Ist, sonst Soll)

- Historie ist **je Sammlung wählbar, Standard aus**. Die Einstellung ist dauerhaft.
- **Aus:** `L-4` und `INV-DELETE-5` gelten auch für überschriebene Fassungen. Ein Pin oder Checkpoint geht der Löschfrist nicht vor.
- **Ein:** Überschriebene Fassungen bleiben nach **Zeitfenster** oder **benanntem Checkpoint** erhalten, dauerhaft über Neustart und Verdichtung; ein Pin oder Checkpoint geht hier der Löschfrist vor. Fällt eine Fassung aus beidem, gilt die Löschfrist wieder.
- Außerhalb des Aufbewahrten darf die Verdichtung Fassungen entfernen; die Abfrage meldet den Stand dann als nicht verfügbar.
- Die Ausnahme gilt nie für Zurückgezogenes oder ausdrücklich Gelöschtes. Kein bestehender Test wird angepasst.
- **Stand (`D-249`):** Der Speicherkern führt die Einstellung. Engine und Fassade bieten sie noch nicht an (`B-1233`), dort hat keine Sammlung Historie.
- Ein `erase` verwirft die bisherige Historie der betroffenen Sammlung ganz (`D-249` Nr. 5); enger wird das mit `B-599e`.
- Regeln aus dem früheren Entwurf `contextra-storage` (geprüft 2026-12-30): Die Löschsperre gilt unabhängig vom abgefragten Stand. `erase` geht Pins und Checkpoints vor, nur ein Legal Hold blockiert. Der Verwerf-Horizont ist dauerhaft. Holds der ganzen Zweigfamilie werden vor dem ersten Sperren geprüft. Eine Quittung stammt nie aus Konstanten, sondern aus der ausgeführten Prüfung.

### 11.5 Löschen geht vor Historie (Soll)

Ausdrückliches Löschen (`erase`) entfernt **alle Fassungen**, auch in Checkpoints und Zweigen; Zurückziehen (`delete`) wirkt ebenso im Hauptstand und in allen Zweigen, auch wenn es in einem Zweig ausgeführt wird, und behält seine Löschfrist. Eine historische Abfrage meldet das Gelöschte als gelöscht und liefert nie still eine alte Fassung. `L-1` bis `L-9` (§9.2.1) und die Garantiegrenze (§9.2 Nr. 7) gelten unverändert für jede aufbewahrte Fassung. Historische Abfragen zeigen auch Zurückgezogenes nie. **Ist:** Gelöschtes erscheint als `NotFound` beziehungsweise fehlt in den Treffern; die Meldung „gelöscht“ ist Soll (`B-749j`).

**Vorrang vor Pins:** Löschen und Löschfrist gehen einem Checkpoint-Pin vor.

### 11.6 Abnahme Stufe 1

Als prüfende Tests auf `main`, in Sammlungen mit eingeschalteter Historie: **A** Lesen, Suchen und `as_of` liefern nach einem Überschreiben die alte Fassung. **B** Verdichtung erhält Fassungen in Zeitfenster und Checkpoint und darf andere entfernen. **C** Nach neueren Commits führt der Weg zu einem alten Stand über einen Zweig, ohne die Hauptlinie zu ändern. **D** Nach Checkpoint, Neustart und Verdichtung ist die alte Fassung lesbar.

### 11.7 Zweige (`D-247`; Soll)

- Ein Zweig ist eine eigene Sammlung, kopiert vom Stand einer Sequenz oder eines Checkpoints; Lesen fällt nie auf die Wurzel zurück. Gemeldet wird beim Anlegen nur die Zahl ausgelassener Dokumente.
- Standard: höchstens 8 Zweige je Wurzel und Tiefe 1; konfigurierbar bis zur festen Obergrenze 64 und Tiefe 4 [P].
- `erase`, `delete`, Hold und Rechteänderungen wirken auf die ganze Familie (Wurzel und Zweige).
- Ein Store mit Zweigen lehnt ältere Programmversionen beim Öffnen ab (Formatgate).
- Zusammenführen ist Nicht-Ziel bis auf Weiteres.

---

## Anhang A: Kernkonstanten (einzige Quelle: `contextra-types`, `R-14`)

Werte für Format 9S entfallen mit `B-1210`; der Code trägt sie bis dahin noch. `Micro` (experimentell) und `Edge` bleiben (§2.5).

| Name | Wert | Status | Begründung |
| --- | --- | --- | --- |
| `STORE_FORMAT` | `8` | `[F]` | Vor 1.0 ist ein Formatbruch zulässig, danach gilt Migrationspflicht. |
| `MAX_SEARCH_K` | `1_000` | `[F]` | Öffentliche Suchgrenze. |
| `MAX_INGEST_DOC_BYTES` | `10 MiB` | `[F]` | Grenze je Rohdokument vor dem Chunker. |
| `MAX_RECORD_BYTES_BASE` | `4 MiB` | `[F]` | Größter Datensatz. |
| `MAX_FILE_BYTES_BASE` / `LOG_SEGMENT_BYTES_BASE` | `64 / 32 MiB` | `[F]` | Dateigrenzen für `INV-ENOSPC-1`. |
| `ERASE_RESERVE_MIN_BASE` | `264 MiB` | `[F]` | Löschen bei vollem Datenträger (`D-201`). |
| `IO_ALIGN` | `4_096` | `[F]` | Ausrichtung von Blöcken und Log-Gruppen. |
| `GROUP_WINDOW_US_MAX` / `GROUP_MAX_ITEMS` | `250` / `16` | `[P]` | Sammelfenster in Mikrosekunden (`D-209`). |
| `SNAPSHOT_LEASE_SECS` | `30` | `[P]` | Höchstdauer eines Lese-Snapshots. |
| `MAX_LOCKED_VAULT_BYTES` | `524_288` | `[F]` | `mlock` nur für Schlüsselmaterial. |
| `TOMBSTONE_COMPACT_DENSITY_BPS` | `2_000` | `[P]` | Grabsteindichte für vorzeitige Verdichtung. |
| `PURGE_DEADLINE_HOURS_REGULATED / BASE` | `24 / 168` | `[P]` | Frist bis zur physischen Entfernung. |
| `EXACT_SQ8_SCAN_THRESHOLD` | `5_000` | `[P]` | Grenze für den exakten Scan (`D-202`). |
| `DEADLINE_CHECK_STRIDE` | `64` | `[P]` | Fristprüfung in Suchschleifen (`D-186`). |
| `AEAD_MAX_MESSAGES_PER_SUBKEY` | `1 << 30` | `[F]` | Schwelle für den Schlüsselwechsel. |
| `RRF_K` / `BM25_K1` / `BM25_B` | `60` / `1,2` / `0,75` | `[F]` | Fusions- und BM25-Parameter. |
| `HNSW_M` / `EF_CONSTRUCTION` / `EF_SEARCH` / `RECALL_EF_FLOOR` | `16` / `200` / `64` / `128` | `[P]` | HNSW-Parameter. |
| `CHARS_PER_TOKEN` | `2,5` | `[F]` | Vorsichtige Tokenschätzung für Deutsch. |
