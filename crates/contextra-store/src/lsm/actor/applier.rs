//! Applier-Task: wendet dauerhafte Batches deterministisch auf MemTable, TimeIndex und [`CommitApplier`] an (`I-5`).

use super::{
    ensure_unpoisoned, poison_once, send_reply, ApplierMsg, FlushBarrierSnapshot, FlushTrigger,
    ViewFreeze,
};
use crate::budget::{BudgetLedger, BudgetReservation};
use crate::lsm::catalog_kv::ChangedRow;
use crate::lsm::catalog_state::{sync_active_generations, ActiveGenerations, GenerationSnapshot};
use crate::lsm::guard::LsmState;
use crate::lsm::lock_order::OrderedRwLock;
use crate::memtable::MemTable;
use crate::time_index::TimeIndex;
use crate::wal::mfw5::WalCheckpoint;
use bytes::Bytes;
use contextra_ports::{CommitApplier, CommitOutcome, DurableBatch, WalOp};
use contextra_types::{CommitSeq, PoisonCauseKind, Result, TOMBSTONE_BIT};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

pub(super) struct ApplierTaskCtx {
    pub(super) state: Arc<OrderedRwLock<LsmState>>,
    pub(super) read_view: Option<crate::lsm::ops::read::ReadViewSlot>,
    pub(super) time_index: Arc<parking_lot::RwLock<TimeIndex>>,
    pub(super) applier: Arc<dyn CommitApplier>,
    pub(super) active_generations: ActiveGenerations,
    pub(super) visible_seq: Arc<AtomicU64>,
    pub(super) visible_watch_tx: watch::Sender<CommitSeq>,
    pub(super) poisoned_code: Arc<AtomicU8>,
    pub(super) flush_trigger: Option<FlushTrigger>,
    pub(super) budget: Arc<BudgetLedger>,
    pub(super) persisted_time_entries: usize,
    pub(super) deadline_clock: Arc<crate::compaction::deadline::DeadlineClock>,
}

struct FlushBarrierReq {
    cut_seq: CommitSeq,
    views: ViewFreeze,
    catalog_rows: Vec<ChangedRow>,
    generations: GenerationSnapshot,
    wal_checkpoint: WalCheckpoint,
    sealed_wal_path: Option<PathBuf>,
    reply: oneshot::Sender<Result<FlushBarrierSnapshot>>,
}

pub(super) async fn run_applier_task(mut rx: mpsc::Receiver<ApplierMsg>, mut ctx: ApplierTaskCtx) {
    // `SB-23`: Nur ein eigener Anwendungsfehler macht weitere Batches unanwendbar. Ein
    // späterer WAL-Fehler des Writers vergiftet zwar den Store, ändert aber nichts daran,
    // dass bereits übergebene Batches dauerhaft sind; sie werden angewendet und quittiert.
    let mut apply_broken = false;
    let mut bytes_since_flush: u64 = 0;
    while let Some(msg) = rx.recv().await {
        match msg {
            ApplierMsg::Shutdown { reply } => {
                send_reply(reply, Ok(()));
                break;
            }
            ApplierMsg::StageBarrier { info, reply } => {
                send_reply(reply, ensure_unpoisoned(&ctx.poisoned_code).map(|()| info));
            }
            ApplierMsg::FlushBarrier {
                cut_seq,
                views,
                catalog_rows,
                generations,
                wal_checkpoint,
                sealed_wal_path,
                reply,
            } => {
                let req = FlushBarrierReq {
                    cut_seq,
                    views,
                    catalog_rows,
                    generations,
                    wal_checkpoint,
                    sealed_wal_path,
                    reply,
                };
                handle_flush_barrier(&mut ctx, &mut bytes_since_flush, req).await;
            }
            ApplierMsg::Batch {
                batch,
                reservation,
                reply,
            } => {
                handle_commit_batch(
                    &ctx,
                    &mut apply_broken,
                    &mut bytes_since_flush,
                    batch,
                    reservation,
                    reply,
                )
                .await;
            }
        }
    }
}

/// Friert MemTable, Katalogzeilen und Sichten an `req.cut_seq` ein.
async fn handle_flush_barrier(
    ctx: &mut ApplierTaskCtx,
    bytes_since_flush: &mut u64,
    mut req: FlushBarrierReq,
) {
    if let Err(e) = ensure_unpoisoned(&ctx.poisoned_code) {
        send_reply(req.reply, Err(e));
        return;
    }

    // `B-582` (`SPEC §4 R-5`): Neue Zeitindex-Einträge vorab in eine eigene lokale Variable
    // kodieren und den Lese-Guard explizit fallen lassen, bevor `state.write().await` oder
    // `applier.freeze_at`/`freeze_delta` (fremder Code mit eigenen Sperren) laufen.
    let (time_rows, persisted_time_entries) = {
        let time_index = ctx.time_index.read();
        let entries = time_index.entries();
        let added = entries
            .get(ctx.persisted_time_entries..)
            .unwrap_or_default();
        let rows = crate::lsm::catalog_kv::time_index_rows(added);
        let total = entries.len();
        drop(time_index);
        (rows, total)
    };
    req.catalog_rows.extend(time_rows);
    ctx.persisted_time_entries = persisted_time_entries;

    let frozen_mem = freeze_memtable_with_catalog(ctx, req.catalog_rows).await;
    let frozen = match req.views {
        ViewFreeze::Full => ctx.applier.freeze_at(req.cut_seq),
        ViewFreeze::DeltaSince(since) => ctx.applier.freeze_delta(since, req.cut_seq),
    };
    // `B-599`: Alle Batches bis `cut_seq` sind sichtbar; ab jetzt darf die Compaction
    // abgelöste Generationen verwerfen.
    sync_active_generations(&ctx.active_generations, req.generations);
    let res = frozen.map(|frozen_views| FlushBarrierSnapshot {
        cut_seq: req.cut_seq,
        memtable: frozen_mem,
        frozen_views,
        wal_checkpoint: req.wal_checkpoint,
        sealed_wal_path: req.sealed_wal_path,
    });
    if res.is_ok() {
        *bytes_since_flush = 0;
    }
    send_reply(req.reply, res);
}

/// Rotiert die aktive MemTable, falls Daten oder Katalogzeilen vorliegen, und hängt
/// `catalog_rows` bis zum geglückten Flush in der eingefrorenen MemTable ein.
async fn freeze_memtable_with_catalog(
    ctx: &ApplierTaskCtx,
    catalog_rows: Vec<ChangedRow>,
) -> Option<Arc<MemTable>> {
    let frozen_mem = {
        let mut guard = ctx.state.write().await;
        if guard.memtable.size() > 0 || !catalog_rows.is_empty() {
            let old = Arc::clone(&guard.memtable);
            guard.immutable_memtables.push(Arc::clone(&old));
            guard.memtable = Arc::new(MemTable::new());
            if let Some(ref read_view) = ctx.read_view {
                crate::lsm::ops::read::publish_read_view_mems(
                    read_view,
                    &guard.memtable,
                    &guard.immutable_memtables,
                );
            }
            Some(old)
        } else {
            None
        }
    };
    // Die Zeilen liegen damit bis zum geglückten Flush in der eingefrorenen MemTable;
    // ein gescheiterter Flush nimmt sie beim nächsten Versuch wieder mit.
    if let Some(frozen) = &frozen_mem {
        let before = frozen.size();
        for row in catalog_rows {
            let seq = row.seq.as_u64();
            let (value, tag) = match row.value {
                Some(value) => (Bytes::from(value), 0),
                None => (Bytes::new(), TOMBSTONE_BIT),
            };
            frozen.put(Bytes::from(row.key), value, seq | tag, seq);
        }
        let added = frozen.size().saturating_sub(before);
        ctx.budget
            .add_memtable_bytes(u64::try_from(added).unwrap_or(u64::MAX));
    }
    frozen_mem
}

/// Wendet einen dauerhaften Batch deterministisch auf MemTable, TimeIndex und
/// [`CommitApplier`] an und publiziert `commit_seq` erst nach vollständiger Anwendung.
async fn handle_commit_batch(
    ctx: &ApplierTaskCtx,
    apply_broken: &mut bool,
    bytes_since_flush: &mut u64,
    batch: Arc<DurableBatch>,
    reservation: BudgetReservation,
    reply: oneshot::Sender<CommitOutcome>,
) {
    if *apply_broken {
        send_reply(
            reply,
            CommitOutcome::DurabilityOutcomeUnknown {
                reason: "applier state broken by an earlier batch".into(),
            },
        );
        return;
    }

    // Schritt 3a (`I-5`): MemTable & TimeIndex zuerst aktualisieren.
    // Verbucht wird unter dem Lese-Lock: Rotation (und damit die Freigabe durch den
    // Flush) kann erst danach folgen.
    let memtable_size = {
        let guard = ctx.state.read().await;
        let before = guard.memtable.size();
        apply_batch_to_memtable(&guard.memtable, &batch);
        guard.memtable.mark_born(ctx.deadline_clock.now_unix_ms());
        let after = guard.memtable.size();
        reservation.settle_to_memtable(after.saturating_sub(before) as u64);
        after
    };
    // ST-18 / B-547: MemTable-Limit oder WAL-Bytegrenze erreicht -> Flush-Schleife wecken
    // (Signale fallen zusammen).
    *bytes_since_flush = bytes_since_flush.saturating_add(batch.applied_bytes);
    if let Some(trigger) = &ctx.flush_trigger {
        if memtable_size >= trigger.limit_bytes
            || (trigger.max_wal_bytes > 0 && *bytes_since_flush >= trigger.max_wal_bytes)
        {
            trigger.notify.notify_one();
        }
    }
    if let Err(e) = ctx
        .time_index
        .write()
        .record(batch.commit_unix_ms, batch.commit_seq)
    {
        poison_once(&ctx.poisoned_code, PoisonCauseKind::ApplyInvariantViolated);
        *apply_broken = true;
        send_reply(
            reply,
            CommitOutcome::DurabilityOutcomeUnknown {
                reason: format!("TimeIndex invariant violation: {e}").into_boxed_str(),
            },
        );
        return;
    }
    // Schritt 3b (`I-5`, `D-90`): CommitApplier::apply_batch synchron aufrufen.
    if let Err(violation) = ctx.applier.apply_batch(&batch) {
        poison_once(&ctx.poisoned_code, PoisonCauseKind::ApplyInvariantViolated);
        *apply_broken = true;
        send_reply(
            reply,
            CommitOutcome::DurabilityOutcomeUnknown {
                reason: format!(
                    "apply_batch invariant violation at seq {} op {}: {}",
                    violation.seq, violation.op_index, violation.reason
                )
                .into_boxed_str(),
            },
        );
        return;
    }

    // Schritt 4 (`I-5`): erst NACH vollständiger Anwendung publizieren!
    ctx.visible_seq
        .store(batch.commit_seq.as_u64(), Ordering::Release);
    // `send_replace` publiziert auch ohne aktive Empfänger (`SPEC §6.9` Schritt 4).
    ctx.visible_watch_tx.send_replace(batch.commit_seq);
    // ST-03: `PutRecord` entsteht genau einmal je `PutChunk`, in Batch-Reihenfolge.
    let slots = batch
        .ops
        .iter()
        .filter_map(|op| match op {
            WalOp::PutRecord { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect();
    send_reply(
        reply,
        CommitOutcome::Committed(contextra_ports::CommitReceipt {
            seq: batch.commit_seq,
            slots,
        }),
    );
}

/// Wendet einen validierten [`DurableBatch`] deterministisch auf eine [`MemTable`] an.
pub(crate) fn apply_batch_to_memtable(memtable: &MemTable, batch: &DurableBatch) {
    let seq = batch.commit_seq.as_u64();
    for (op, key) in crate::record::frame_keys(&batch.ops) {
        if let Some(key) = key {
            apply_op_to_memtable(memtable, op, key, seq);
        }
    }
}

/// Wendet eine einzelne WAL-Operation bei `seq` auf die MemTable an (ohne Batch-Klon, WPS-08).
/// `key` kommt aus [`crate::record::frame_keys`].
pub(crate) fn apply_op_to_memtable(memtable: &MemTable, op: &WalOp, key: Bytes, seq: u64) {
    match op {
        WalOp::PutRecord { record_bytes, .. } => memtable.put(key, record_bytes.clone(), seq, seq),
        WalOp::PutVector { dim, values, .. } => {
            memtable.put(key, crate::record::encode_vector(*dim, values), seq, seq);
        }
        WalOp::PutSealedVector { sealed_bytes, .. } => {
            memtable.put(key, sealed_bytes.clone(), seq, seq);
        }
        WalOp::PutManifest { manifest_bytes, .. } => {
            memtable.put(key, manifest_bytes.clone(), seq, seq);
        }
        WalOp::KvPut { value, .. } => memtable.put(key, value.clone(), seq, seq),
        WalOp::KvDelete { .. } => memtable.put(key, Bytes::new(), seq | TOMBSTONE_BIT, seq),
        // `DropCollection` ändert nur den Katalog. Die Zeile `0x02` erhält ihren Grabstein mit
        // den Katalogzeilen der Flush-Barriere, zusammen mit dem Checkpoint. Ein Grabstein in
        // der MemTable käme schon mit einem Zwischen-Flush des Replays in eine SSTable, und das
        // nächste Öffnen wendete die Frames auf eine fehlende Collection an.
        WalOp::Retire { .. } | WalOp::DropCollection { .. } => {}
    }
}
