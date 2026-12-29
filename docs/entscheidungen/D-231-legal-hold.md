# D-231 — Legal Hold je Dokument im Löschkern (`AP4`)

**Status:** Angenommen 2026-12-26. Umgesetzt in Store, Engine, Fassade, CLI und MCP. Die Umschlüsselung auf den `Hold-DEK` ist gestrichen (`D-242`): Die Widerrufssperre in Nr. 4 genügt. · **Ergänzt:** `D-203`, `D-222` (Nr. 11, 12), `D-229` · **SPEC:** §9.2, §9.2.1 (`L-8`) · **Backlog:** `AP4`

## Kontext

`L-8` verlangt: `LegalHold` führt zu `Restricted`, nie zu `Purged`. Zwei Eigenschaften des Stores bestimmen den Entwurf: Ein ausgeblendetes oder überschriebenes Dokument verliert seinen Stand bei der nächsten Verdichtung, und eine Lesesperre verhindert das nicht für überschattete Fassungen. Der Store-Teil hielt Holds in `erasure/holds.bin`, hatte aber keine Engine-Anbindung; überschreibende Commits, gewöhnliche Löschaufträge und die Lesesperre der Datensätze nach Neustart waren nicht abgedeckt.

## Festlegung

1. **Ein Hold bewahrt den Stand beim Setzen.** Er setzt voraus, dass noch Datensätze gespeichert sind: Auch ein nur ausgeblendetes Dokument lässt sich halten, sonst entfernte es `purge_retired` (`B-781`); erst nach der physischen Entfernung gilt `NotFound`. Solange er gilt, lehnt der Store jeden Commit ab, der das Manifest ändert (`PolicyViolation`), also `upsert` und `delete`, ebenso das Entfernen der Collection. Früher überschriebene Fassungen fallen weiter unter die Frist (`D-227`).
2. **Dauerhaft in `erasure/holds.bin`** (Version 2; PII-frei: Dokument-Hashes, Hold-Kennung, Grund und bei gesperrten Dokumenten die Datensatz- und Vektorschlüssel; im verschlüsselten Store versiegelt). Je Dokument entsteht zusätzlich ein `Hold-DEK` in `keys/subjects.kdb`.
3. **Kein Löschauftrag über ein gehaltenes Dokument.** `accept` prüft unter derselben Sperre wie das Setzen und Aufheben, ob der Plan Manifest, Löschabsicht oder gesperrte Schlüssel eines gehaltenen Dokuments nennt (auch über Präfixe und Mandant), und lehnt mit `InvalidTransition` ab. Ein Hold wird abgelehnt, solange ein nicht beendeter Auftrag das Dokument nennt.
4. **Der Widerruf von Schlüsseln trifft gehaltene Dokumente nicht.** Ein Widerrufsplan für den Dokument-DEK oder `Hold-DEK` eines gehaltenen Dokuments wird abgelehnt, die Verwaisten-Bereinigung der Dokument-DEKs zählt gehaltene Dokumente als lebend und läuft ohne lesbares Register gar nicht.
5. **Verlangte Löschung:** erst die Absicht (`erase-intent:`), dann die Sperre mit Manifest-, Datensatz- und Vektorschlüsseln. Das Dokument ist für alle Leser unsichtbar, auch nach Neustart, nichts wird entfernt; `erase` liefert `Restricted`, der Nachweis `ErasureEvidence::Restricted`, es gibt keinen Beleg. `delete` und Stufen unter `Purged` werden abgelehnt, weil sie keine nachholbare Absicht hinterlassen. `purge_retired` lässt gehaltene Dokumente samt alten Fassungen aus und meldet `Restricted`.
6. **Nachholen:** Nach dem letzten Hold bleibt das Dokument als gesperrt verzeichnet. Die Wiederaufnahme hebt die Sperre im Speicher auf, blendet aus, entfernt den Eintrag und bereinigt auf dem gewöhnlichen Weg. Ein Absturz dazwischen lässt die Sperre nach dem Neustart wieder gelten. `release_hold` der Engine stößt das sofort an. Vor dem Nachholen ist ein neuer Hold zulässig.
7. **Fail-closed:** Ist `holds.bin` nicht lesbar, scheitern `hold_state`, `set_hold`, `erase`, `purge_retired`, der Nachweis und jeder Manifest-Commit; nichts wird als gelöscht gemeldet.

## Schnittstelle für Fassade, CLI, MCP

`contextra_engine::CollectionHandle`: `set_hold(&DocKey, hold_id, reason)`, `release_hold(&DocKey, hold_id) -> HoldState`, `hold_state(&DocKey) -> HoldState { holds, restricted }` (`contextra_store::HoldState`). `compliance()` löst die Quelle wie `erase` in beide Schlüsselformen auf und reicht diese drei durch. `release_hold` meldet `DurabilityOutcomeUnknown`, wenn der Hold aufgehoben, die Löschung aber noch offen ist. `ErasureEvidence::Restricted` und `EraseStage::Restricted` sind nie Erfolg: Soll ist CLI-Exit `10` (`D-230`), nie `0`. `ErasureEvidence` ist `#[non_exhaustive]`; die bestehenden Zweige der Oberflächen brauchen für `Restricted` einen eigenen Fall. `hold_id` und `reason` sollen keine Personendaten enthalten.

## Grenzen

- **`Hold-DEK` schlüsselt nichts um** (`SPEC §9.2` Nr. 6, `D-222` Nr. 12): Die Datensätze bleiben unter dem Dokument-DEK; geschützt sind sie durch die Widerrufssperre (Nr. 4). Ein `Subject-DEK`-Löschlauf, der nur den `Subject-DEK` vernichtet, wird abgelehnt, sobald er ein gehaltenes Dokument nennt, statt die übrigen Daten des Subjekts zu löschen. Für 1.0 wird **nicht** umgeschlüsselt (entschieden 2026-12-29): Es brächte zusätzliche Schreibwege und Absturzfenster auf gerade den Daten, die unverändert bleiben müssen; die Widerrufssperre schützt sie und ist getestet. Neu zu prüfen, sobald die API Subjekte zuordnet.
- Solange eine Löschung aufgeschoben ist, stellt `compact_collection` die ganze Collection zurück.
- Ein Löschplan mit Präfix über eine Collection oder einen Mandanten mit gehaltenen Dokumenten wird ganz abgelehnt.
- Eine abgeleitete Fassung eines gehaltenen Dokuments wird mit `cascade` gelöscht, wenn sie selbst keinen Hold hat. Ein gehaltenes abgeleitetes Dokument behält bei `keep-derived` seinen Quellverweis.
- Kein Hold auf Collection oder Mandant; Mandanten über `u32::MAX` können nicht gehalten werden.
- Die Ablehnung überschreibender Commits prüft beim Einreichen; gegen ein gleichzeitiges `set_hold` schützt die Dokumentsperre der Engine, nicht der Store allein.
- `ErasureException::LegalHold` im Beleg entsteht nicht: Ein gehaltenes Dokument bekommt keinen Beleg.

## Abnahme

`crates/contextra-engine/tests/legal_hold.rs`, `crates/contextra-store/tests/fault/legal_hold.rs`, `tests/loom_gate.rs` (`loom_set_hold_vs_erase_never_purges_confirmed_hold`, `loom_release_vs_neuer_hold_auf_restricted_behaelt_die_sperre`), jeweils mit Rot-Probe.
