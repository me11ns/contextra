//! Physisches Entfernen im LSM-Store: MemTable-Retain, Erase-Compaction, WAL-Schnitt,
//! PrivilegedRead und Store-Scanner (§7).
//!
//! Invarianten: Ersetzte Dateien gehen über die Pending-Delete-Liste. Der privilegierte Leser
//! ist auf den Scope seines Auftrags beschränkt. Ein Scanner ohne bestandene Positivkontrolle
//! liefert keinen Nachweis.

use crate::compaction::deadline::Staleness;
use crate::compaction::retention::{retain_memtable_versions, Retention};
use crate::erasure::filter::{CollapseMap, Decision, EraseFilter};
use crate::erasure::gate::{scope_contains, StoreGate};
use crate::erasure::journal::JournalRecord;
use crate::erasure::pending::PendingDelete;
use crate::io_seam::StoreIo;
use crate::manifest::v3::DurableFileWitness;
use crate::manifest::{history, ColRef, Drops, Manifest, ManifestEdit};
use crate::read_view::LsmState;
use crate::sstable::{BlockCache, SstableBuilder, SstableReader};
use crate::txn::SnapshotRegistry;
use crate::wal::KeyManager;
use bytes::Bytes;
use contextra_ports::erasure::{
    IoClass, KeyPattern, KeyScope, PrivilegedRead, PurgeCx, ResolvedScope, Verdict,
};
use contextra_ports::scanner::{LayerScanner, ScanSession, WitnessLayer};
use contextra_ports::{BoxFuture, ResourceTracker};
use contextra_types::{
    ContextraError, Cursor, ErasureError, ErasureId, LayerErrorKind, RequestContext, TOMBSTONE_BIT,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Gemeinsame, zyklenfreie Abhängigkeiten des Erasure-Kernels auf die Store-Interna.
#[derive(Clone)]
pub(crate) struct StoreDeps {
    pub data_dir: PathBuf,
    pub io: StoreIo,
    pub key_manager: Option<Arc<KeyManager>>,
    pub key_registry: Option<crate::key_registry::KeyRegistry>,
    pub state: Arc<crate::locking::lock_order::OrderedRwLock<LsmState>>,
    pub sstables: Arc<crate::locking::lock_order::OrderedRwLock<Vec<Arc<SstableReader>>>>,
    pub read_view: crate::read_view::ReadViewSlot,
    pub pipeline: crate::flush_barrier::FlushBarrierHandle,
    pub snapshot_registry: Arc<SnapshotRegistry>,
    pub manifest: Manifest,
    pub block_cache: Arc<BlockCache>,
    pub budget: Arc<ResourceTracker>,
    /// Wer außerhalb von `flush_mutex` Dateien schreibt, liest; das Siegel schreibt (`B-595`).
    pub rewrite_gate: Arc<crate::locking::lock_order::OrderedRwLock<()>>,
    pub flush_mutex: Arc<crate::locking::lock_order::OrderedMutex<()>>,
    pub catalog_mutex: Arc<crate::locking::lock_order::OrderedMutex<()>>,
    pub sealed_wal_paths: Arc<Mutex<Vec<PathBuf>>>,
    pub wal_anchor: Arc<parking_lot::Mutex<(u32, [u8; 16])>>,
    pub segment_counter: Arc<std::sync::atomic::AtomicU64>,
    pub quarantine_retention: std::time::Duration,
    /// Gestagete SSTs eines laufenden Generationswechsels (WPS-10).
    pub staged_ssts: Arc<crate::read_view::StagedSsts>,
    /// Spawner für abbruchsichere Commit-Abschnitte.
    pub spawner: crate::lifetime::StoreSpawner,
}

/// Wartet auf einen abbruchsicheren Commit-Abschnitt.
pub(crate) async fn finish<T>(
    handle: tokio::task::JoinHandle<Result<T, ErasureError>>,
) -> Result<T, ErasureError> {
    handle
        .await
        .map_err(|e| ErasureError::Io(format!("erasure commit task failed: {e}")))?
}

/// Ersetzt (`Some`) bzw. entfernt (`None`) `old` in Manifest und Reader-Liste und entsorgt
/// die alte Datei. `false`, wenn `old` inzwischen nicht mehr aktiv ist.
///
/// `catalog_mutex` wird bis nach der Entsorgung gehalten: Ein nachfolgender Tick sieht den
/// Tausch damit erst, wenn die alte Datei gelöscht oder in der Pending-Liste vermerkt ist.
pub(crate) async fn commit_swap(
    deps: StoreDeps,
    pending: Arc<PendingDelete>,
    old: Arc<SstableReader>,
    replacement: Option<(DurableFileWitness, Arc<SstableReader>)>,
) -> Result<bool, ErasureError> {
    let _catalog = deps.catalog_mutex.lock().await;
    let Some(pos) = deps
        .sstables
        .read()
        .await
        .iter()
        .position(|current| Arc::ptr_eq(current, &old))
    else {
        return Ok(false);
    };
    let old_path = old.file_path().to_path_buf();
    let (added, replacement) = replacement.unzip();
    let mut edit = ManifestEdit::default()
        .remove_file(&old_path)
        .map_err(ErasureError::from)?;
    if let Some(witness) = added {
        let stamp = replacement
            .as_ref()
            .map_or(0, |reader| reader.oldest_tombstone_ms());
        edit = edit.add_sst(witness, stamp);
    }
    deps.manifest
        .publish(edit)
        .await
        .map_err(ErasureError::from)?;
    {
        let mut ssts = deps.sstables.write().await;
        match replacement {
            Some(reader) => {
                if let Some(slot) = ssts.get_mut(pos) {
                    *slot = reader;
                }
            }
            None => {
                ssts.remove(pos);
            }
        }
        crate::read_view::publish_read_view_sstables(&deps.read_view, &ssts);
    }
    deps.block_cache
        .try_evict_file(old.file_id())
        .map_err(ErasureError::from)?;
    pending.remove_after_commit(&[old_path]).await?;
    Ok(true)
}

/// Synchroner Kern zu [`purge_memtables`]: entfernt alle vom `EraseFilter` verworfenen
/// Versionen aus aktiver und unveränderlichen MemTables und gibt das Speicherbudget frei (§7.1).
/// Nach der Umstellung auf `RankedRwLock` (M-4c) direkt ohne `async`-Hülle aufrufbar.
pub(crate) fn purge_memtables_sync(
    deps: &StoreDeps,
    active: &Arc<crate::memtable::MemTable>,
    immutables: &[Arc<crate::memtable::MemTable>],
    filter: &EraseFilter,
) -> (u64, u64) {
    let mut total_dropped = 0u64;
    let mut total_freed = 0u64;

    let (d, f) =
        active.retain(|k, raw_seq, tomb| filter.decide(k, raw_seq, tomb) == Decision::Drop);
    total_dropped = total_dropped.saturating_add(d);
    total_freed = total_freed.saturating_add(f);

    for mt in immutables {
        let (d, f) =
            mt.retain(|k, raw_seq, tomb| filter.decide(k, raw_seq, tomb) == Decision::Drop);
        total_dropped = total_dropped.saturating_add(d);
        total_freed = total_freed.saturating_add(f);
    }

    if total_freed > 0 {
        deps.budget.release_memory(total_freed);
        // `SB-32`: `retain` verkleinert die MemTable, der spätere Flush gibt nur den Rest frei.
        deps.pipeline.budget().release_memtable_bytes(total_freed);
    }

    (total_dropped, total_freed)
}

/// Entfernt alle vom `EraseFilter` verworfenen Versionen aus der aktiven und allen
/// unveränderlichen MemTables und gibt das Speicherbudget frei (§7.1).
pub(crate) async fn purge_memtables(deps: &StoreDeps, filter: &EraseFilter) -> (u64, u64) {
    let (active, immutables) = {
        let st = deps.state.read().await;
        (Arc::clone(&st.memtable), st.immutable_memtables.clone())
    };
    purge_memtables_sync(deps, &active, &immutables, filter)
}

fn sstable_overlaps_filter(
    sst: &SstableReader,
    scopes: &[&ResolvedScope],
    collapse: &CollapseMap,
) -> bool {
    let first = sst.first_key().as_ref();
    let last = sst.last_key().as_ref();
    if scopes
        .iter()
        .any(|scope| crate::erasure::gate::scope_touches_sstable(&scope.keys, sst))
    {
        return true;
    }
    collapse
        .range::<[u8], _>((
            std::ops::Bound::Included(first),
            std::ops::Bound::Included(last),
        ))
        .next()
        .is_some()
}

/// Job-Parameter eines Erase-Compaction-Ticks (gebündelt, `clippy::too_many_arguments`).
#[derive(Clone, Copy)]
pub(crate) struct CompactTickJob<'a> {
    pub id: ErasureId,
    pub scope: &'a ResolvedScope,
    pub filter: &'a EraseFilter,
    pub collapse: &'a CollapseMap,
    pub reserve_bytes: u64,
    pub attempt: u32,
}

/// Ergebnis der Erase-Compaction einer einzelnen SSTable.
enum CompactUnitOutcome {
    /// Keine verworfenen Einträge; Quelldatei bleibt unverändert aktiv.
    Unchanged,
    /// Konkurrierende Compaction hat die Quelldatei bereits ersetzt.
    Raced,
    /// Quelldatei war vollständig betroffen und wurde ohne Ersatz entfernt.
    Removed { bytes_freed: u64 },
    /// Quelldatei wurde durch eine bereinigte SSTable ersetzt.
    Replaced { bytes_freed: u64 },
}

/// Synchroner Kern zu [`collect_compact_candidates_for_scopes`]: filtert, sortiert
/// deterministisch nach Dateipfad und schneidet bereits abgearbeitete Cursor-Einträge ab.
fn select_compact_candidates_sync(
    all_ssts: Vec<Arc<SstableReader>>,
    scopes: &[&ResolvedScope],
    collapse: &CollapseMap,
    cursor: Option<&Cursor>,
) -> Vec<Arc<SstableReader>> {
    let mut candidates: Vec<Arc<SstableReader>> = all_ssts
        .into_iter()
        .filter(|sst| sstable_overlaps_filter(sst, scopes, collapse))
        .collect();

    // Deterministische Sortierung nach Dateipfad für Cursor-Wiederaufnahme (§7.3.2).
    candidates.sort_by(|a, b| a.file_path().cmp(b.file_path()));

    // Ungültiger Cursor: Purge beginnt von vorn; das ist idempotent und damit sicher.
    #[expect(
        clippy::disallowed_methods,
        reason = "D-93/none-is-meaning: kein lesbarer Cursor heißt Neustart des idempotenten Purge"
    )]
    let resume_after = cursor
        .and_then(|c| std::str::from_utf8(c.as_bytes()).ok())
        .map(str::to_string);

    if let Some(ref after_name) = resume_after {
        candidates.retain(|sst| {
            let name = sst
                .file_path()
                .file_name()
                .map_or(std::borrow::Cow::Borrowed(""), |n| n.to_string_lossy());
            name.as_ref() > after_name.as_str()
        });
    }

    candidates
}

/// Ermittelt die von mindestens einem Scope oder `collapse` betroffenen SSTables
/// in deterministischer Pfadreihenfolge ab `cursor` für die Cursor-Wiederaufnahme (§7.3.2, `B-590a`).
pub(crate) async fn collect_compact_candidates_for_scopes(
    deps: &StoreDeps,
    scopes: &[&ResolvedScope],
    collapse: &CollapseMap,
    cursor: Option<&Cursor>,
) -> Vec<Arc<SstableReader>> {
    // Unter `catalog_mutex`: wartet einen noch laufenden Tausch eines abgebrochenen Ticks ab.
    let all_ssts = {
        let _catalog = deps.catalog_mutex.lock().await;
        deps.sstables.read().await.clone()
    };
    select_compact_candidates_sync(all_ssts, scopes, collapse, cursor)
}

/// Kopiert alle nicht vom `EraseFilter` verworfenen Einträge von `sst` in `builder`.
/// Liefert `(kept_count, dropped_count)`.
async fn copy_filtered_sstable_entries(
    sst: &Arc<SstableReader>,
    builder: &mut SstableBuilder,
    filter: &EraseFilter,
) -> Result<(u64, u64), ErasureError> {
    let mut stream = sst.stream().await.map_err(ErasureError::from)?;
    let mut kept_count = 0u64;
    let mut dropped_count = 0u64;

    while let Some((k, v, seq, tx)) = stream.next_entry().await.map_err(ErasureError::from)? {
        let raw_seq = seq & !TOMBSTONE_BIT;
        let tomb = (seq & TOMBSTONE_BIT) != 0;
        if filter.decide(k.as_ref(), raw_seq, tomb) == Decision::Drop {
            dropped_count = dropped_count.saturating_add(1);
        } else {
            builder
                .add(k.as_ref(), v.as_ref(), seq, tx)
                .await
                .map_err(ErasureError::from)?;
            kept_count = kept_count.saturating_add(1);
        }
    }

    Ok((kept_count, dropped_count))
}

/// Bearbeitet genau eine SSTable im Rahmen eines Erase-Compaction-Ticks (§7.3.3).
async fn compact_one_sstable(
    deps: &StoreDeps,
    job: &CompactTickJob<'_>,
    cx: &PurgeCx<'_>,
    pending: &Arc<PendingDelete>,
    journal: &crate::locking::lock_order::OrderedMutex<crate::erasure::KernelState>,
    sst: &Arc<SstableReader>,
) -> Result<(String, CompactUnitOutcome), ErasureError> {
    let old_path = sst.file_path().to_path_buf();
    let old_size = sst.metadata().file_size;
    let old_name = old_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sst".to_string());

    cx.budget.acquire(IoClass::Erase, old_size).await?;
    // Die Ersatzdatei ist bis zum Tausch in keinem `MANIFEST` (`B-595`).
    let _rewrite = deps.rewrite_gate.read().await;

    let final_path = deps
        .manifest
        .allocate_sst()
        .await
        .map_err(ErasureError::from)?;
    let final_name = final_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| ErasureError::Io("Ersatz-SSTable ohne Dateinamen".to_string()))?;
    let tmp_name = crate::sstable::temp_file_name(&final_name);
    let tmp_path = deps.data_dir.join(&tmp_name);

    // Journal: TempFile vor Erstellung (§7.3.3.2)
    {
        let mut ks = journal.lock().await;
        ks.journal
            .append_batch(&[JournalRecord::TempFile {
                id: job.id,
                path: tmp_name.clone(),
            }])
            .await?;
    }

    let mut builder = SstableBuilder::create_with_vfs(
        &final_path,
        deps.key_manager.clone(),
        Arc::clone(deps.io.vfs()),
    )
    .await
    .map_err(ErasureError::from)?
    .with_max_seq_override(sst.metadata().max_seq)
    .with_max_tx_override(sst.metadata().max_tx_id);

    let (kept_count, dropped_count) =
        copy_filtered_sstable_entries(sst, &mut builder, job.filter).await?;

    if dropped_count == 0 {
        // Keine Änderung: Ausgabe verwerfen, F gilt als sauber (§7.3.3.4).
        drop(builder);
        let _rm = deps.io.remove_file(&tmp_path).await;
        return Ok((old_name, CompactUnitOutcome::Unchanged));
    }

    if kept_count == 0 {
        // Leeres Ergebnis: Ausgabe verwerfen, Manifest Remove{F} (§7.3.3.5).
        drop(builder);
        let _rm = deps.io.remove_file(&tmp_path).await;

        let committed = finish(deps.spawner.run_to_completion(commit_swap(
            deps.clone(),
            Arc::clone(pending),
            Arc::clone(sst),
            None,
        )))
        .await?;
        let outcome = if committed {
            CompactUnitOutcome::Removed {
                bytes_freed: old_size,
            }
        } else {
            CompactUnitOutcome::Raced
        };
        return Ok((old_name, outcome));
    }

    // Regulärer 1:1-Ersatz (§7.3.3.6 - 3.7).
    // `SstableBuilder::finish()` benennt atomar nach `final_path` um (inkl. File-Key-Bindung).
    let (meta, witness) = builder.finish_durable().map_err(ErasureError::from)?;
    let _rm_tmp = deps.io.remove_file(&tmp_path).await;

    let new_reader = Arc::new(
        SstableReader::open_with_vfs(
            &final_path,
            Arc::clone(&deps.block_cache),
            deps.key_manager.clone(),
            Arc::clone(deps.io.vfs()),
        )
        .await
        .map_err(ErasureError::from)?,
    );
    // Was blieb, kann noch verdecken: Der Stempel wandert mit (`B-593`).
    new_reader.set_oldest_tombstone_ms(sst.oldest_tombstone_ms());

    let committed = finish(deps.spawner.run_to_completion(commit_swap(
        deps.clone(),
        Arc::clone(pending),
        Arc::clone(sst),
        Some((witness, new_reader)),
    )))
    .await?;

    if !committed {
        // Konkurrenz mit regulärer Compaction (R3): Ausgabe löschen, nächster Durchlauf.
        // Über die dauerhafte Liste: Bliebe die Kopie liegen, sähe sie kein Scanner und
        // eine spätere Löschung ihrer Datensätze wäre unvollständig.
        pending
            .remove_after_commit(std::slice::from_ref(&final_path))
            .await?;
        return Ok((old_name, CompactUnitOutcome::Raced));
    }

    Ok((
        old_name,
        CompactUnitOutcome::Replaced {
            bytes_freed: old_size.saturating_sub(meta.file_size),
        },
    ))
}

/// Führt einen wiederaufnehmbaren Tick der Erase-Compaction über die SSTables aus (§7.3).
///
/// Liefert `(next_cursor, units_committed, bytes_freed)`.
/// `next_cursor == None` bedeutet, dass alle SSTable-Kandidaten für diesen Tick-Durchlauf fertig sind.
pub(crate) async fn erase_compact_tick(
    deps: &StoreDeps,
    job: CompactTickJob<'_>,
    cx: &PurgeCx<'_>,
    pending: &Arc<PendingDelete>,
    journal: &crate::locking::lock_order::OrderedMutex<crate::erasure::KernelState>,
) -> Result<(Option<Cursor>, u64, u64), ErasureError> {
    erase_compact_tick_for_scopes(deps, job, &[job.scope], cx, pending, journal).await
}

/// Synchrone Platz-Preflight-Prüfung vor dem ersten Erase-Compaction-Tick (§7.3.6).
fn check_compact_space_preflight_sync(
    data_dir: &Path,
    candidates: &[Arc<SstableReader>],
    reserve_bytes: u64,
) -> Result<(), ErasureError> {
    let total_candidate_bytes: u64 = candidates.iter().map(|s| s.metadata().file_size).sum();
    let required = total_candidate_bytes.saturating_add(reserve_bytes);
    if let Ok(avail) = contextra_sys::available_space(data_dir) {
        if avail < required {
            return Err(ErasureError::InsufficientSpace {
                needed: required,
                available: avail,
            });
        }
    }
    Ok(())
}

/// Berechnet synchron den nächsten Cursor nach einem Erase-Compaction-Tick.
fn next_compact_cursor_sync(
    total_candidates: usize,
    max_units: usize,
    last_cursor_name: Option<String>,
) -> Result<Option<Cursor>, ErasureError> {
    if total_candidates > max_units {
        match last_cursor_name {
            Some(name) => Ok(Some(Cursor::new(name.into_bytes())?)),
            None => Ok(None),
        }
    } else {
        Ok(None)
    }
}

/// Führt einen einzelnen Erase-Compaction-Tick über die Vereinigung aller SSTables aus,
/// die mindestens einen der übergebenen `scopes` berühren (`B-590a`).
///
/// Jede betroffene SSTable wird genau einmal umgeschrieben; `job.filter` muss dafür alle
/// zugehörigen `GatePhase::Erased`-Einträge enthalten.
pub(crate) async fn erase_compact_tick_for_scopes(
    deps: &StoreDeps,
    job: CompactTickJob<'_>,
    scopes: &[&ResolvedScope],
    cx: &PurgeCx<'_>,
    pending: &Arc<PendingDelete>,
    journal: &crate::locking::lock_order::OrderedMutex<crate::erasure::KernelState>,
) -> Result<(Option<Cursor>, u64, u64), ErasureError> {
    crate::locking::lock_order::operation(async move {
        let candidates =
            collect_compact_candidates_for_scopes(deps, scopes, job.collapse, cx.cursor.as_ref())
                .await;

        if candidates.is_empty() {
            return Ok((None, 0, 0));
        }

        // Platz-Preflight vor dem ersten Tick (§7.3.6).
        if cx.cursor.is_none() {
            check_compact_space_preflight_sync(&deps.data_dir, &candidates, job.reserve_bytes)?;
        }

        let max_units = cx.max_units.max(1);
        let mut units_committed = 0u64;
        let mut bytes_freed = 0u64;
        let mut last_cursor_name: Option<String> = None;

        for (idx, sst) in candidates.iter().enumerate() {
            if idx >= max_units {
                break;
            }
            if cx.cancel.is_cancelled() {
                return Err(ErasureError::Cancelled);
            }

            let (old_name, outcome) =
                compact_one_sstable(deps, &job, cx, pending, journal, sst).await?;
            match outcome {
                CompactUnitOutcome::Unchanged | CompactUnitOutcome::Raced => {}
                CompactUnitOutcome::Removed { bytes_freed: freed } => {
                    units_committed = units_committed.saturating_add(1);
                    bytes_freed = bytes_freed.saturating_add(freed);
                }
                CompactUnitOutcome::Replaced { bytes_freed: freed } => {
                    units_committed = units_committed.saturating_add(1);
                    bytes_freed = bytes_freed.saturating_add(freed);

                    // StoreProgress nur nach erfolgreichem Manifest-Commit (§7.3.3.9).
                    let cursor_bytes = old_name.as_bytes().to_vec();
                    if cursor_bytes.len() <= Cursor::MAX_LEN {
                        let mut ks = journal.lock().await;
                        ks.journal
                            .append_batch(&[JournalRecord::StoreProgress {
                                id: job.id,
                                phase: 2,
                                cursor: cursor_bytes,
                                units_done: units_committed,
                                bytes_freed,
                                attempt: job.attempt,
                            }])
                            .await?;
                    }
                }
            }

            last_cursor_name = Some(old_name);
        }

        let next_cursor = next_compact_cursor_sync(candidates.len(), max_units, last_cursor_name)?;
        Ok((next_cursor, units_committed, bytes_freed))
    })
    .await
}

/// Sammlungen mit Historie, die dieser Schnitt betrifft. Dort kann jede überschriebene
/// Fassung Gelöschtes nennen (Ableitungen, `D-219`); der Store kann das an den Werten nicht
/// erkennen. Deshalb verfällt ihre ganze bisherige Historie, die anderer Sammlungen bleibt.
fn affected_history(deps: &StoreDeps, erased: &[KeyScope], filter: &EraseFilter) -> Vec<ColRef> {
    let state = deps.manifest.state();
    state
        .history()
        .keys()
        .copied()
        .filter(|&col| {
            let prefix = history::key_prefix(col);
            let overlaps = |key: &[u8]| key.starts_with(&prefix) || prefix.starts_with(key);
            erased.iter().any(|scope| {
                scope.rules().iter().any(|(pattern, verdict)| {
                    *verdict == Verdict::In
                        && (overlaps(pattern.bytes())
                            || history::collection_of(pattern.bytes()) == Some(col))
                })
            }) || filter.collapses_under(&prefix)
        })
        .collect()
}

/// Führt den WAL-Schnitt aus: Memtable-Retain, erzwungene Rotation / gefilterter Flush,
/// Entfernen aller versiegelten WAL-Segmente über `PendingDelete` (§7.4).
///
/// `erased` nennt den bereinigten Bereich, dessen ausgeblendete Quellen der Katalog vergisst.
/// Ohne ihn ist es der Schnitt vor der Bereinigung: Er schreibt nur den Stand fest. `scopes`
/// sind die Bereiche aller Aufträge, für die er läuft.
pub(crate) async fn erase_wal_cut(
    deps: &StoreDeps,
    gate: &Arc<StoreGate>,
    filter: &EraseFilter,
    erased: Option<&KeyScope>,
    scopes: Vec<KeyScope>,
    pending: &Arc<PendingDelete>,
) -> Result<(u64, u64), ErasureError> {
    // Als Ganzes abbruchsicher: Rotation, Flush, Manifest-`Add` und Entsorgung ändern
    // Platte und Speicher gemeinsam.
    let owned = deps.clone();
    let gate = Arc::clone(gate);
    let filter = filter.clone();
    let erased = erased.cloned();
    let pending = Arc::clone(pending);
    finish(deps.spawner.run_to_completion(async move {
        erase_wal_cut_inner(&owned, &gate, &filter, erased, &scopes, &pending).await
    }))
    .await
}

/// Schreibt alle nicht verworfenen Einträge der unveränderlichen MemTables in eine neue SSTable.
async fn write_filtered_memtables_sst(
    deps: &StoreDeps,
    to_flush: &[Arc<crate::memtable::MemTable>],
    filter: &EraseFilter,
    cut_seq: u64,
    affected: &[ColRef],
) -> Result<Option<(DurableFileWitness, Arc<SstableReader>, Drops)>, ErasureError> {
    if to_flush.is_empty() {
        return Ok(None);
    }

    // Löschen geht einem Checkpoint-Pin vor: Auch abgelöste Werte lebender Schlüssel können
    // Gelöschtes nennen (Ableitungen, `D-219`).
    let floor_seq = deps.snapshot_registry.min_reader_seqno();
    // Sammlungen mit Historie, die nicht betroffen sind, behalten sie samt Pins (`D-249`).
    let mut retention = Retention::new(
        Some(&deps.manifest),
        floor_seq,
        floor_seq,
        deps.snapshot_registry.min_active_seqno(),
    );
    for &col in affected {
        retention.cut(col, cut_seq);
    }
    let mut key_map: BTreeMap<Bytes, Vec<(Bytes, u64, u64)>> = BTreeMap::new();
    for mt in to_flush {
        for (k, v, seq, tx) in mt.iter() {
            let raw_seq = seq & !TOMBSTONE_BIT;
            let tomb = (seq & TOMBSTONE_BIT) != 0;
            if filter.decide(k.as_ref(), raw_seq, tomb) == Decision::Keep {
                key_map.entry(k).or_default().push((v, seq, tx));
            }
        }
    }

    if key_map.is_empty() {
        return Ok(None);
    }

    let sst_path = deps
        .manifest
        .allocate_sst()
        .await
        .map_err(ErasureError::from)?;

    let mut builder = SstableBuilder::create_with_vfs(
        &sst_path,
        deps.key_manager.clone(),
        Arc::clone(deps.io.vfs()),
    )
    .await
    .map_err(ErasureError::from)?
    .with_max_seq_override(cut_seq);

    let mut drops = Drops::default();
    let mut staleness = Staleness::new(deps.sstables.read().await.clone());
    for (k, versions) in key_map {
        let (retained, dropped) = retain_memtable_versions(versions, retention.key(&k));
        drops.add(history::collection_of(&k), dropped);
        staleness.observe(
            &k,
            retained.len(),
            retained.iter().any(|(_, s, _)| s & TOMBSTONE_BIT != 0),
        );
        for (v, s, tx) in retained {
            builder
                .add(&k, &v, s, tx)
                .await
                .map_err(ErasureError::from)?;
        }
    }

    let (_metadata, witness) = builder.finish_durable().map_err(ErasureError::from)?;

    let reader = SstableReader::open_with_vfs(
        &sst_path,
        Arc::clone(&deps.block_cache),
        deps.key_manager.clone(),
        Arc::clone(deps.io.vfs()),
    )
    .await
    .map_err(ErasureError::from)?;
    let born = to_flush
        .iter()
        .map(|mt| mt.born_ms())
        .filter(|ms| *ms != 0)
        .min();
    reader.set_oldest_tombstone_ms(staleness.stamp(
        born.unwrap_or(0),
        deps.manifest.deadline_clock().now_unix_ms(),
    ));

    Ok(Some((witness, Arc::new(reader), drops)))
}

/// Synchroner In-Memory-Anteil des WAL-Schnitts nach erfolgreichem `manifest.publish`.
/// `wal_anchor` ist bereits `0 tokio` (`parking_lot::Mutex`); nach Umstellung von
/// `state`/`sstables` auf `RankedRwLock` (M-4c) direkt ohne `async`-Hülle nutzbar.
fn apply_wal_cut_in_memory_sync(
    deps: &StoreDeps,
    wal_checkpoint: (u32, [u8; 16]),
    to_flush: &[Arc<crate::memtable::MemTable>],
    reader: Option<Arc<SstableReader>>,
    st: &mut LsmState,
    ssts: &mut Vec<Arc<SstableReader>>,
) {
    *deps.wal_anchor.lock() = wal_checkpoint;
    st.immutable_memtables
        .retain(|mt| !to_flush.iter().any(|tf| Arc::ptr_eq(mt, tf)));
    if let Some(reader) = reader {
        ssts.push(reader);
        ssts.sort_by_key(|s| s.metadata().max_seq & !TOMBSTONE_BIT);
    }
    crate::read_view::publish_read_view(
        &deps.read_view,
        &st.memtable,
        &st.immutable_memtables,
        ssts,
    );
}

async fn erase_wal_cut_inner(
    deps: &StoreDeps,
    gate: &StoreGate,
    filter: &EraseFilter,
    erased: Option<KeyScope>,
    scopes: &[KeyScope],
    pending: &PendingDelete,
) -> Result<(u64, u64), ErasureError> {
    crate::locking::lock_order::operation(async move {
        let (dropped, freed) = purge_memtables(deps, filter).await;

        let _flush_lock = deps.flush_mutex.lock().await;
        // Q2: Der Schnitt entfernt WAL-Segmente bis `cut_seq`. Die Sichten dieses Bereichs
        // müssen deshalb wie bei einem normalen Flush in Segmente (Delta seit dem letzten
        // Segmentstand); gesperrte Slots ohne Nutzdaten (`D-99`). Ohne das fehlten sie nach einem
        // Absturz vor dem nächsten Flush still (`I-STO-8`).
        let chain_base = crate::segments::ChainBase::from_manifest(&deps.manifest);
        let views = chain_base.view_freeze();
        let barrier = match erased {
            Some(erased) => deps.pipeline.flush_barrier_erasing(views, erased).await,
            None => deps.pipeline.flush_barrier(views).await,
        }
        .map_err(ErasureError::from)?;

        if let Some(ref sealed) = barrier.sealed_wal_path {
            deps.sealed_wal_paths.lock().await.push(sealed.clone());
        }

        let to_flush = {
            let st = deps.state.read().await;
            st.immutable_memtables.clone()
        };

        let affected = affected_history(deps, scopes, filter);
        let written = write_filtered_memtables_sst(
            deps,
            &to_flush,
            filter,
            barrier.cut_seq.as_u64(),
            &affected,
        )
        .await?;

        let target = crate::segments::SegmentWriteTarget {
            io: &deps.io,
            data_dir: &deps.data_dir,
            segment_counter: &deps.segment_counter,
            key_manager: deps.key_manager.as_deref(),
        };
        let artifacts = crate::segments::write_fused_artifacts(
            &target,
            gate,
            pending,
            barrier.cut_seq,
            &barrier.frozen_views,
            &chain_base,
        )
        .await
        .map_err(ErasureError::from)?;

        let (added, reader, drops) = match written {
            Some((witness, reader, drops)) => (Some(witness), Some(reader), drops),
            None => (None, None, Drops::default()),
        };
        let mut edit = ManifestEdit::default()
            .history_drops(drops)
            .checkpoint(barrier.wal_checkpoint)
            .artifacts(barrier.cut_seq, &artifacts)
            .map_err(ErasureError::from)?;
        if let Some(witness) = added {
            let stamp = reader.as_ref().map_or(0, |r| r.oldest_tombstone_ms());
            edit = edit.add_sst(witness, stamp);
        }
        for col in affected {
            edit = edit.history_cut(col, barrier.cut_seq.as_u64());
        }

        {
            let _catalog = deps.catalog_mutex.lock().await;
            deps.manifest
                .publish(edit)
                .await
                .map_err(ErasureError::from)?;

            let mut st = deps.state.write().await;
            let mut ssts = deps.sstables.write().await;
            apply_wal_cut_in_memory_sync(
                deps,
                (
                    barrier.wal_checkpoint.min_replay_seg_id,
                    barrier.wal_checkpoint.anchor_tag,
                ),
                &to_flush,
                reader,
                &mut st,
                &mut ssts,
            );
        }

        let paths_to_delete: Vec<PathBuf> = deps.sealed_wal_paths.lock().await.drain(..).collect();
        if !paths_to_delete.is_empty() {
            pending.remove_after_commit(&paths_to_delete).await?;
        }

        let bytes_freed: u64 = to_flush.iter().map(|mt| mt.size() as u64).sum();
        deps.budget.release_memory(bytes_freed);
        deps.pipeline.budget().release_memtable_bytes(bytes_freed);

        // `B-571`: Ältere abgeleitete Dateien tragen noch gelöschte Daten.
        let keep = deps.manifest.state().latest_artifacts().file_names();
        crate::pending_delete::cleanup_obsolete_artifacts(
            &deps.io,
            &deps.data_dir,
            &keep,
            barrier.wal_checkpoint.min_replay_seg_id,
            pending,
        )
        .await
        .map_err(ErasureError::from)?;

        Ok((dropped, freed))
    })
    .await
}

mod privileged;
pub(crate) use privileged::*;

/// Store-interner Verifikations-Scanner für `StoreErasureKernel::store_scanners()` (§7.8, K-51).
pub(crate) struct KernelStoreScanner {
    layer: WitnessLayer,
    deps: StoreDeps,
    /// Treffer-Prädikat; Scan und Positivkontrolle nutzen dasselbe (KA-01).
    detect: fn(&contextra_ports::erasure::KeyScope, &[u8]) -> bool,
    /// Liefert die Gate-Grenze des Auftrags; ohne Gate zählt jede Version.
    gate: Option<Arc<StoreGate>>,
}

impl KernelStoreScanner {
    pub(crate) fn new(layer: WitnessLayer, deps: StoreDeps) -> Self {
        Self {
            layer,
            deps,
            detect: scope_contains,
            gate: None,
        }
    }

    pub(crate) fn with_gate(mut self, gate: Arc<StoreGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Gate-Grenze (`up_to`) des Auftrags `id`.
    fn gate_bound(&self, id: ErasureId) -> Option<u64> {
        let snapshot = match self.gate.as_ref()?.snapshot() {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(error = %err, "INV-LOCK-1: gate_bound snapshot fail-closed");
                return None;
            }
        };
        let job = snapshot.jobs.iter().find(|job| job.id == id)?;
        Some(job.up_to.0)
    }

    /// Testhilfe: ersetzt das Treffer-Prädikat, z. B. durch einen blinden Scanner.
    #[cfg(test)]
    pub(crate) fn with_detector(
        mut self,
        detect: fn(&contextra_ports::erasure::KeyScope, &[u8]) -> bool,
    ) -> Self {
        self.detect = detect;
        self
    }

    /// Positivkontrolle (KA-01): Dasselbe Treffer-Prädikat wie im Scan muss einen bekannten
    /// Schlüssel erkennen, wenn er im Scope steht. Bevorzugt ein im Scan wirklich besuchter
    /// Schlüssel (prüft Iteration und Prädikat); ist die Schicht leer, ein fester Kontrollschlüssel.
    /// Ein blinder Scanner besteht nicht, also entsteht kein Nachweis (`control_matches == 0`).
    fn positive_control(
        &self,
        session: &mut ScanSession,
        probe: Option<Vec<u8>>,
    ) -> contextra_types::Result<()> {
        let key = probe.unwrap_or_else(|| b"ctx-erasure-control-probe".to_vec());
        let probe_scope = contextra_ports::erasure::KeyScope::new(vec![(
            contextra_ports::erasure::KeyPattern::Exact(key.clone()),
            contextra_ports::erasure::Verdict::In,
        )])
        .map_err(|e| ContextraError::Internal(format!("KA-01 control scope: {e}").into()))?;
        // Die Kontrolle selbst ist eine geprüfte Einheit (leere Schicht: `scanned >= 1`).
        session.record_unit(
            *blake3::hash(b"ctx-erasure-control-probe").as_bytes(),
            false,
        );
        if (self.detect)(&probe_scope, &key) {
            session.record_control_match();
        }
        Ok(())
    }

    fn is_canary_key(key: &[u8]) -> bool {
        key.starts_with(b"t:canary:")
            || key
                .windows(b":scratch_canary_pctl:".len())
                .any(|w| w == b":scratch_canary_pctl:")
    }
}

impl LayerScanner for KernelStoreScanner {
    fn layer(&self) -> WitnessLayer {
        self.layer.clone()
    }

    fn scan_units(
        &self,
        session: &mut ScanSession,
        _ctx: &RequestContext,
        scope: &ResolvedScope,
    ) -> contextra_types::Result<()> {
        let detect = self.detect;
        // `B-737h`: Ein Tombstone hinter der Gate-Grenze trägt keine Nutzdaten und gehört nicht
        // zum Auftrag; die Bereinigung behält ihn. Alles andere im Umfang ist ein Rest.
        let up_to = self.gate_bound(scope.id);
        let residual = |key: &[u8]| !Self::is_canary_key(key) && detect(&scope.keys, key);
        let residual_version = |key: &[u8], seq: u64| {
            let late_tombstone =
                seq & TOMBSTONE_BIT != 0 && up_to.is_some_and(|bound| seq & !TOMBSTONE_BIT > bound);
            !late_tombstone && residual(key)
        };
        // Positivkontrolle (KA-01): erster tatsächlich besuchter Schlüssel der Schicht.
        let mut probe: Option<Vec<u8>> = None;
        let mut note = |key: &[u8]| {
            if probe.is_none() {
                probe = Some(key.to_vec());
            }
        };

        match self.layer {
            WitnessLayer::LsmMemtable => {
                let (active, immutables) = match self.deps.state.try_read() {
                    Ok(st) => (Arc::clone(&st.memtable), st.immutable_memtables.clone()),
                    Err(_) => {
                        return Err(ContextraError::Storage(
                            "memtable state locked during synchronous scan".into(),
                        ))
                    }
                };
                for mt in immutables.iter().chain(std::iter::once(&active)) {
                    for (k, _v, seq, _tx) in mt.iter() {
                        let mut hasher = blake3::Hasher::new();
                        hasher.update(k.as_ref());
                        hasher.update(&seq.to_le_bytes());
                        let hash = *hasher.finalize().as_bytes();
                        note(k.as_ref());
                        session.record_unit(hash, residual_version(k.as_ref(), seq));
                    }
                }
            }
            WitnessLayer::SsTableAllLevels => {
                let ssts = match self.deps.sstables.try_read() {
                    Ok(g) => g.clone(),
                    Err(_) => {
                        return Err(ContextraError::Storage(
                            "sstables locked during synchronous scan".into(),
                        ))
                    }
                };
                for sst in &ssts {
                    let maybe_overlaps =
                        crate::erasure::gate::scope_touches_sstable(&scope.keys, sst);
                    let mut hasher = blake3::Hasher::new();
                    hasher.update(sst.file_path().to_string_lossy().as_bytes());
                    hasher.update(&sst.metadata().max_seq.to_le_bytes());
                    if !maybe_overlaps {
                        session.record_unit(*hasher.finalize().as_bytes(), false);
                        continue;
                    }
                    let mut found = false;
                    sst.scan_keys_sync(|key_bytes, seq_no| {
                        hasher.update(key_bytes);
                        hasher.update(&seq_no.to_le_bytes());
                        note(key_bytes);
                        if residual_version(key_bytes, seq_no) {
                            found = true;
                        }
                        Ok(true)
                    })?;
                    session.record_unit(*hasher.finalize().as_bytes(), found);
                }
            }
            WitnessLayer::WalAllSegments => {
                let segments =
                    crate::wal::mfw5::list_mfw5_segments(&self.deps.io, &self.deps.data_dir)?;
                let (anchor_seg_id, mut prev_tag) = *self.deps.wal_anchor.lock();
                for (seg_id, wal_path) in segments {
                    if seg_id < anchor_seg_id {
                        continue;
                    }
                    prev_tag = crate::wal::mfw5::scan_segment_readonly(
                        &self.deps.io,
                        &wal_path,
                        self.deps.key_manager.as_ref(),
                        prev_tag,
                        |batch| {
                            let seq = batch.commit_seq.as_u64();
                            for (_, op_key) in crate::record::frame_keys(&batch.ops) {
                                let Some(key_owned) = op_key else {
                                    continue;
                                };
                                let key = key_owned.as_ref();
                                let mut hasher = blake3::Hasher::new();
                                hasher.update(key);
                                hasher.update(&seq.to_le_bytes());
                                note(key);
                                session.record_unit(*hasher.finalize().as_bytes(), residual(key));
                            }
                            Ok(true)
                        },
                    )?;
                }
            }
            WitnessLayer::VectorSegments | WitnessLayer::TextSegments => {
                let kind = if self.layer == WitnessLayer::VectorSegments {
                    crate::csg2::Csg2Kind::Vector
                } else {
                    crate::csg2::Csg2Kind::Text
                };
                crate::erasure::purge_segments::scan_segments_sync(&self.deps, kind, |h, key| {
                    note(key);
                    session.record_unit(h, residual(key));
                })?;
            }
            _ => return Ok(()),
        }
        self.positive_control(session, probe)
    }
}

/// Hilfsfunktion zum Bauen des `EraseFilter` aus dem aktuellen `StoreGate` und `CollapseMap`.
///
/// Bei verschachteltem `LockScope` wird ein leerer Filter (`DiscardRule::Keep`, keine
/// Collapse-Grenzen) geliefert, damit nichts fälschlich verworfen wird (fail-closed).
pub(crate) fn build_filter(gate: &StoreGate, collapse: &Arc<CollapseMap>) -> EraseFilter {
    EraseFilter::from_gate(gate, collapse)
}

/// Hilfsfunktion zur Prüfung auf nicht-relatives `data_dir` für Temp-Dateien.
pub(crate) fn collect_temp_file_paths(data_dir: &Path, records: &[JournalRecord]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for rec in records {
        if let JournalRecord::TempFile { path, .. } = rec {
            let relative = Path::new(path);
            let safe = !relative.as_os_str().is_empty()
                && !relative.is_absolute()
                && relative
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_)));
            if safe && crate::io_seam::is_legacy_temp_name(path) && seen.insert(path.clone()) {
                out.push(data_dir.join(relative));
            }
        }
    }
    out
}

#[cfg(test)]
mod ka01_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod b737h_tests;
