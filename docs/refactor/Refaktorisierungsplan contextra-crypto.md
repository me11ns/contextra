> **Veraltet, nicht als Anleitung verwenden (2026-12-28).** Der Plan beschreibt einen älteren Stand. Die geprüften Teile sind auf `wt/rf-crypto` umgesetzt (ungeprüft, siehe „Übergabe 2026-12-28“ in der Wurzel-`BACKLOG.md`); offene Arbeit steht nur in den Backlogs. Kennungen ab `B-322` sind dort schon vergeben.

# Refaktorisierungsplan contextra-crypto

Stand: Commit `d407dcabf`, Analyse vom 28.12.2026. Alle Befunde sind **statisch geprüft** (Code gelesen, Aufrufer per Textsuche). Es wurde nichts kompiliert, getestet oder gemessen.

## Kurzfazit

Der Kern ist solide gebaut: kein `unsafe`, begrenztes Lesen, klare Schreibreihenfolge, viele Tests. Der Aufwand liegt an fünf Stellen:

1. **Planung und Code widersprechen sich beim Löschnachweis.** `DeletionProofV4` ist entfernt, `D-216` und `SPEC §9.2` verlangen ihn weiter, und der Signatur-Seed wird weiter erzeugt.
2. **Toter Code** liegt vor allem in `aead.rs`, in der KDF-Kodierung, in `KeyManager::open` und in einigen Fehlervarianten.
3. **Der v1-Pfad von `keys.hdr`** ist ein Übergangspfad ohne Ablaufdatum, obwohl `AGENTS.md` eines verlangt.
4. **Zwei Dateien tragen zu viel:** `subject_keys.rs` (1.402 Zeilen) und `crypto.rs` (1.096 Zeilen, davon rund 620 Tests).
5. **Der größte Effizienzhebel liegt an der Grenze zu `store`:** Die Entschlüsselung läuft unter einer exklusiven Sperre der Registratur.

## Entscheidungen, die zuerst fallen müssen

Diese vier Fragen bestimmen, was gelöscht werden darf.

| Nr. | Frage | Empfehlung |
| --- | --- | --- |
| E-1 | Kommt ein signierter Löschnachweis zurück? | Falls nein: `D-216` als ersetzt markieren, `SPEC §9.2` Nr. 5 und `L-7` anpassen, Seed auslaufen lassen. Falls ja: Seed behalten und `B-301` neu fassen. |
| E-2 | Gibt es echte Bestände mit `keys.hdr` v1? | Falls nein: v1 vor 1.0 komplett entfernen. Falls ja: Ziel-Release für die Entfernung festlegen. |
| E-3 | Sollen Recovery-Slot und `wipe_medium` ins Produkt? | Behalten (`D-215`, Profil `Regulated`) und in der CLI anschließen. Bis dahin als „ohne Produktweg“ kennzeichnen. |
| E-4 | Subjekt-DEK (`SPEC §9.1`) oder Dokument-DEK (`D-229`)? | `SPEC` an `D-229` angleichen. Die `SPEC` hat Vorrang, deshalb ist der Widerspruch derzeit formal gegen den Code entschieden. |

## Widersprüche zwischen Planung und Code

| Nr. | Aussage | Tatsächlicher Stand |
| --- | --- | --- |
| W-1 | `D-216` ist „Angenommen“; `SPEC §9.2` nennt `DeletionProof` v4 „als Format vorhanden“; `L-7` und `AP5` verlangen ihn. | `deletion_proof.rs` wurde mit `8533f604e` gelöscht. `KeyTable::initial` schreibt weiter einen Seed, den niemand liest. |
| W-2 | `SPEC §9.2` (Ist, Stand `31e5a2a2a`): „Kein Löschweg widerruft einen Schlüssel“. | `engine/collection/purge.rs` bildet Dokument-Ziele, `store` widerruft über `revoke_many`. Der Ist-Absatz ist veraltet. |
| W-3 | `SPEC §9.1`: Ein Subjekt-DEK verschlüsselt die Nutzdaten. | Produktiv entstehen nur `Document`- und `Hold`-DEKs. Widerrufe auf `Subject` finden deshalb keinen Schlüssel. `D-229` begründet das mit der fehlenden Subjektzuordnung in der API. |
| W-4 | Crate-Backlog: `domain_key` hat keine Aufrufer, `RecordCipher` auch nicht. | `store/wal/mfw5.rs` nutzt `domain_key(Domain::Wal)`, `store/lsm/doc_keys.rs` nutzt `RecordCipher`. |
| W-5 | Crate-Backlog nennt `deletion_proof.rs`, `sign_deletion_proof`, `proof_subject_hash`. | Nichts davon existiert. In `B-321` hängt zudem ein „Erledigt“-Vermerk zu einem anderen Thema, der Status ist unklar. |
| W-6 | `crypto.rs`: „Kein I/O, keine Locks“. | `keys_file.rs` ergänzt `KeyManager` um Datei-I/O und eine statische Sperre `WECHSEL`. |
| W-7 | `capabilities.toml`: „Egress-Verschlüsselung und HMAC“. | Egress-Verschlüsselung gibt es im Crate nicht. Argon2id, HKDF, X25519 und BLAKE3 fehlen in der Liste. |
| W-8 | `store/lsm/batch_read.rs`: Die Sperre wird „nur kurz“ gehalten. | Sie umfasst die Entschlüsselung des ganzen Stapels samt möglichem Blatt-Lesen. |
| W-9 | `AGENTS.md`: `CSG2` wurde entfernt. | `store` führt das Modul `csg2` noch und nutzt es. Das betrifft die Aufräumbarkeit von `Domain::Csg2` und der Verschlüsselung ohne AAD. |

## Toter und bedingt toter Code

„Ohne Aufrufer“ heißt: kein Produktaufrufer außerhalb des Crates und keiner innerhalb.

### Sofort entfernbar

| Element | Beleg | Aktion |
| --- | --- | --- |
| `Aad`, `KeyManager::seal`, `open_sealed`, `check_domain`, Feld `domain` | Nur `tests/aad_seal_open.rs`. `store` baut seine AAD selbst. | Löschen, Test mit entfernen. `domain_key` und `Domain::Wal` bleiben. |
| `Domain::Blob`, `Domain::Sst`, `Domain::Csg2` | Keine Verwendung. | Löschen. Die Ableitung für `wal` muss bytegleich bleiben (Golden-Test vorher anlegen). |
| `KdfParams::encode`, `decode`, `ENCODED_LEN` | Nur eigene Tests. Die beschriebene Datei `KDF` gibt es nicht. | Löschen. |
| `KeysHeader`, `KeyManager::open` | Nur Bench, Tests und ein `compile_fail`-Doctest. | Löschen. Doctest auf `unlock` umziehen, damit die `SecretString`-Garantie geprüft bleibt. |
| `CryptoError::Decryption`, `Aead`, `WalTruncationDetected`, `WalCorruption`, `wal_corruption` | Nirgends erzeugt, außer in einem Konvertierungstest. | Löschen. |
| `hkdf_expand`, `MAX_SEALS_PER_KEY`, `RECORD_HEADER_LEN`, `RECORD_OVERHEAD`, `RECORD_VERSION` als `pub` | Kein externer Nutzer. | Auf `pub(crate)` setzen, soweit Integrationstests es zulassen. |

Geschätzt fallen so rund 250 Zeilen Produktionscode samt zugehörigen Tests weg.

`KEYS_DIR` und `SUBJECTS_FILE` bleiben dagegen öffentlich: `store/erasure/inventory.rs` und `contextra/erase.rs` wiederholen die Dateinamen als Literale und sollten die Konstanten nutzen.

### Erst nach Entscheidung

| Element | Hängt an | Hinweis |
| --- | --- | --- |
| `KIND_SIGNING_SEED`, `SEED_DEK_ID` | E-1 | **Formatrelevant.** `validate` verlangt genau einen Seed. Erst Leser auf 0 oder 1 umstellen, später das Schreiben beenden. Ältere Programmstände lehnen Tabellen ohne Seed ab. Auch `DEK_CAPACITY` und das `+ 2` in `dek_count` hängen daran. |
| `KeyManager::create` | E-2 | Nur noch Tests. Hinter `test-utils` legen, solange v1-Fixtures nötig sind. |
| `KeyManager::unlock`, `change_passphrase` (v1), `migrate_v1`, `WECHSEL` | E-2 | `migrate_keys_v1` hat laut eigenem Kommentar keinen Produktweg. Bei „keine Bestände“ fallen rund 250 weitere Zeilen und ein Zweig im `store` weg. |
| `enable_recovery`, `remove_recovery`, `recover`, `Recovery`, `RecoverySecret` | E-3 | Kein Produktaufrufer. Sicherheitsfunktion, deshalb nicht als Aufräumen löschen. |
| `wipe_medium`, `emergency_wipe` | E-3 | Kein Produktaufrufer. Die Prüfung auf `keys.wipe` beim Öffnen bleibt in jedem Fall. |
| `KeyKind::Subject` | E-4 | Laut `D-229` für eine spätere Subjektzuordnung reserviert. |
| `encrypt_auto_nonce` ohne AAD | `CSG2`-Abbau | Aufrufer: `csg2.rs` und ein Zweig in `sstable/block_codec.rs`. |

## Zielbild je Komponente

Es entstehen keine neuen Crates und keine neuen Traits (Regel aus `AGENTS.md`), nur Module.

```
src/
  lib.rs            einzige öffentliche Fassade, alle Module privat
  error.rs
  secret.rs         SecretString, RecoverySecret
  zufall.rs
  prim/             reine Rechnung, kein I/O
    aead.rs         AES-GCM-SIV: detached seal/open, 32-Byte-Umhüllung
    commit.rs       BLAKE3-Commitment
    kdf.rs          KdfParams, Argon2id, HKDF, alle info-Präfixe
    bytes.rs        put/take
    subkey.rs       Schlüssel + Nonce-Zähler
  manager.rs        KeyManager
  record.rs         RecordCipher
  install.rs
  provider.rs
  format/           Plattenformate, unverändert
    header_v2.rs
    kdb_slot.rs
    key_table.rs
    header_v1.rs    nur bis E-2 umgesetzt ist
  registry/
    mod.rs          Typen, SubjectKeyStore
    open.rs         create, open, recover, load
    rotate.rs       Schreibfolge, Rotation, Anchored
    keys.rs         ensure, revoke, Abfragen
    ciphers.rs      Cipher-Cache
    wipe.rs
    directory.rs    heutiges leaves.rs
```

| Komponente | Problem heute | Maßnahme |
| --- | --- | --- |
| `lib.rs` | Zwei Wege zu denselben Typen (`pub mod` und `pub use`). | Module privat, nur Re-Exporte. `store` und `engine` im `D-194`-Dreischritt umstellen. |
| `crypto.rs` | KDF, Passphrase-Typ, AEAD, HKDF und Nonces in einer Datei. | In `kdf`, `secret`, `manager`, `subkey` teilen. Große Testblöcke in eigene Dateien. |
| `aead.rs` | Überwiegend tot; `next_nonce` liegt hier, gehört aber zum Zähler. | Nach dem Löschen bleiben `next_nonce` (nach `subkey`) und `domain_key` (nach `manager`). |
| `record_crypto.rs` | Hält einen ganzen `KeyManager`, braucht nur Cipher und Zähler. | Auf `SubKey` umstellen. |
| `keys_file.rs` | Mischt v1-Format mit gemeinsam genutzten Helfern (`read_bounded`, `ensure_not_wiping`, `unlock_failed`). | Helfer nach `format/mod.rs`, v1-Rest isolieren. |
| `keys_v2.rs`, `kdb.rs` | `wrap`/`open` und `cipher()` doppelt; `commitment` doppelt mit `record_crypto`; `kdb` importiert `put`/`take` aus `keys_v2`. | Über `prim` zusammenführen. Domänenpräfixe und Eingabereihenfolge je Format bleiben exakt gleich. |
| `kdb.rs` | Slot-Format und Schlüsseltabelle in einer Datei. | In `kdb_slot` und `key_table` teilen. |
| `subject_keys.rs` | Öffnen, Rotation, Cache, Widerruf und Vernichtung in einer Datei. | Modul `registry/` wie oben. `recover` legt heute einen Null-`KEK_pass` an: durch `Option` ersetzen, damit der Zustand typisiert ist. |
| `provider.rs` | OS-Zugriffe über `rustix` in Ring 0 (`B-321`). | Öffnen und `geteuid` nach `contextra-sys`; `rustix` entfällt hier. |
| `install.rs` | Zwei Herkunftswege (Datei und Ableitung), Vorrang liegt in `engine`. | Verhalten belassen, Ablaufdatum für die Altdatei festlegen. |
| `error.rs` | `Crypto(String)` dient als Sammelbecken. | Eigene Varianten nur dort, wo ein Aufrufer unterscheiden muss (gesperrt, Vernichtung offen). |

Bei den Längenpräfix-Kodierungen (`RecordCipher::aad`, `derive_file_key`) vorab prüfen, ob `contextra_types::codec::ByteWriter` passt. Umstellen nur mit bytegleichem Golden-Test.

## Effizienz

Die Reihenfolge ist eine Einschätzung aus dem Code. Jede Maßnahme braucht vorher und nachher eine Messung mit den vorhandenen Criterion-Benches.

| Prio | Befund | Maßnahme |
| --- | --- | --- |
| 1 | `store` hält `parking_lot::Mutex<SubjectKeyStore>` während der AEAD-Arbeit. Leser laufen nacheinander, obwohl die Lesemethoden `&self` sind. | `RwLock` im `store`. Der Widerruf nimmt die Schreibsperre und wartet damit auf laufende Leser. `Send + Sync` bestätigt erst der Compiler. |
| 2 | `RecordCipher::open` leitet für ältere Boot-Epochen je Record per HKDF einen Teilschlüssel ab und baut den AES-Schlüsselplan neu. Nach jedem Neustart trifft das alle Bestandsrecords. | Den zuletzt genutzten älteren Teilschlüssel in der Instanz zwischenspeichern. |
| 3 | `RecordCipher::new` zieht OS-Zufall und baut den Verschlüsseler auch für reine Leser. Bei einem DEK je Dokument und 1.024 Cache-Plätzen sind Fehlgriffe häufig. | Verschlüsseler erst beim ersten `seal` anlegen (`OnceLock`, Fehler sauber weiterreichen). |
| 4 | `seal` kopiert den Klartext, alloziert den Kopf und vergrößert danach den Puffer. | Einen Puffer vorab in Zielgröße anlegen und an Ort und Stelle verschlüsseln. |
| 5 | `keyed_content_hash` leitet den Teilschlüssel bei jedem Aufruf neu ab. | Einmal je Instanz ableiten. |
| 6 | `leaf_kek` sucht linear und wird beim Öffnen je Blatt aufgerufen. | Erst messen (`L-9`: Öffnungszeit mit vielen Blättern ist ungemessen). |

**Zu Prio 1:** Die `Arc<RecordCipher>` einfach aus der Sperre herauszureichen wäre falsch. Dann könnte `revoke` Erfolg melden, während noch mit dem alten Schlüssel gelesen wird.

**Nicht optimieren:** Rücklesen nach dem Schreiben, Nullen des zweiten Platzes, `fsync`-Folge und Commitment-Prüfung sind Sicherheits- und Haltbarkeitszusagen.

## Arbeitspakete

| Paket | Inhalt | Fertig, wenn |
| --- | --- | --- |
| R0 Sicherheitsnetz | Ausgangslauf von Tests und beiden Clippy-Läufen. Golden-Bytes für `keys.hdr`, `kdb`-Platz, Record-Umschlag, `derive_file_key`, `domain_key(Wal)`. | Alles grün, jeder Golden-Test einmal absichtlich rot (`R-12`). |
| R1 Doku-Wahrheit | E-1 bis E-4 entscheiden, W-1 bis W-9 korrigieren, Crate-Backlog bereinigen. | `docs_consistency.py` grün. |
| R2 Löschen | Liste „Sofort entfernbar“. | Kein Golden-Test geändert, Zeilenbilanz im Commit. |
| R3 Primitive | `prim/` einführen, Doppelungen auflösen. | Reiner Umbau, Golden-Tests unverändert. |
| R4 Aufteilen | `registry/`, `format/`, `crypto.rs`. Nur Verschieben. | Keine Logikänderung, Dateigrößen-Baseline gesenkt. |
| R5 Fassade | Module privat, Aufrufer umstellen, `rustix` verlagern. | `store`, `engine`, Arch-Tests grün. |
| R6 Effizienz | Prio 1 bis 5, je ein Commit. | Messung belegt den Gewinn; Löschmatrix im `store` grün. |
| R7 Übergangspfade | Je nach E-1 und E-2: v1 und Seed abbauen. | Alte Bestände öffnen oder werden klar abgelehnt. |

R2 bis R4 sind risikoarm und bringen den größten Teil der Lesbarkeit. R6 Prio 2 bis 5 kann nach R3 unabhängig laufen.

## Regeln für die Umsetzung

- **WIP-Limit:** `AGENTS.md` erlaubt nur einen großen Umbau gleichzeitig, derzeit `8R`. R4 und R5 sollten damit abgestimmt werden.
- **Keine `PLAN.md` im Repository.** Die Pakete gehören als Einträge in die `BACKLOG.md` des Crates. Ab `B-322` sind die Kennungen nach Textsuche frei.
- **Prüfbefehle je Paket:** `tools/cc/iso.sh cargo test -p contextra-crypto --locked`, Clippy mit `-D warnings` und das Zero-Panic-Gate; bei API-Änderungen zusätzlich `store`, `engine`, `contextra-arch-tests`.
- **Verschieben und Ändern trennen:** reine Umbauten in eigene Commits.

## Nebenbefund außerhalb des Crates

`tools/checks/file_size_ratchet.py` ist am untersuchten Stand bereits rot: `engine/collection/purge.rs` (+20 Zeilen) und `resume.rs` (+6 Zeilen).
