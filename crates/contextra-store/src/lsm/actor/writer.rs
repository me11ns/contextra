//! WAL-Writer-Aktor: Hauptschleife, Gruppenbildung, Frame-Kodierung und `fsync` (`I-1`, `D-04`, `D-55`, `D-89`).

use super::segment::{write_wal_batch, WalBatchWrite};
use super::{
    decode_poison_code, ensure_unpoisoned, estimate_request_bytes, send_reply, shrink_write_buf,
    ApplierMsg, StageInfo, ViewFreeze, WalWriterActorCtx, WriterCmd, MAX_BATCH_BYTES,
    MAX_BATCH_COMMITS,
};
use crate::budget::BudgetReservation;
use crate::commit_ticket::CommitCompleter;
use crate::manifest::WalPosition;
use crate::wal::mfw5::{
    encode_frame, FrameSite, Mfw5Header, WalCheckpoint, MFW5_FLAG_DERIVED_WAL_KEY,
    MFW5_FLAG_ENCRYPTED, MFW5_FORMAT_VERSION,
};
use contextra_ports::erasure::KeyScope;
use contextra_ports::{CommitOutcome, CommitRequest, DurableBatch};
use contextra_types::{
    CatalogColId, ContextraError, DurabilityMode, PoisonCauseKind, Result, TenantId,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::oneshot;

type QueuedCommit = (CommitRequest, BudgetReservation, CommitCompleter);

type AdmittedCommit = (DurableBatch, BudgetReservation, CommitCompleter);

/// Position und Kettenzustand nach der Kodierung eines Batches.
struct EncodedBatchMeta {
    need_header: bool,
    write_offset: u64,
    frames_start: usize,
    working_offset: u64,
    working_tag: [u8; 16],
    working_counter: u32,
}

pub(super) async fn run_wal_writer_actor(mut ctx: WalWriterActorCtx) {
    let mut pending_cmd: Option<WriterCmd> = None;
    let mut draining = false;

    loop {
        let first = match pending_cmd.take() {
            Some(c) => c,
            None => {
                let cancel = ctx.spawner.cancel_token();
                let next = tokio::select! {
                    biased;
                    c = ctx.rx.recv() => c,
                    () = cancel.cancelled(), if !draining => {
                        // Keine neuen Befehle mehr; was im Kanal liegt, wird noch beantwortet.
                        draining = true;
                        ctx.rx.close();
                        continue;
                    }
                };
                match next {
                    Some(c) => c,
                    None => break,
                }
            }
        };

        match first {
            WriterCmd::Shutdown { reply } => {
                handle_shutdown(&mut ctx, reply).await;
                break;
            }
            WriterCmd::SetReadOnlyDegraded { degraded } => {
                ctx.read_only_degraded.store(degraded, Ordering::Release);
            }
            WriterCmd::SourceInfo {
                tenant,
                col,
                doc_key,
                reply,
            } => {
                let res = ensure_unpoisoned(&ctx.poisoned_code)
                    .map(|()| ctx.catalog.source(tenant, col, &doc_key));
                send_reply(reply, res);
            }
            WriterCmd::RetiredSeqs {
                tenant,
                col,
                slots,
                reply,
            } => {
                let res = ensure_unpoisoned(&ctx.poisoned_code).map(|()| {
                    slots
                        .iter()
                        .map(|&slot| ctx.catalog.retired_seq(tenant, col, slot))
                        .collect()
                });
                send_reply(reply, res);
            }
            WriterCmd::MarkSourcePurged {
                tenant,
                col,
                doc_key,
                reply,
            } => {
                let res = ensure_unpoisoned(&ctx.poisoned_code)
                    .and_then(|()| ctx.catalog.mark_purged(tenant, col, &doc_key));
                send_reply(reply, res);
            }
            WriterCmd::StageInfo { tenant, col, reply } => {
                handle_stage_info(&ctx, tenant, col, reply).await;
            }
            WriterCmd::FlushBarrier {
                views,
                erased,
                reply,
            } => {
                handle_flush_barrier(&mut ctx, views, erased, reply).await;
            }
            WriterCmd::Commit {
                req,
                reservation,
                completer,
            } => {
                if !handle_commit_group(&mut ctx, (req, reservation, completer), &mut pending_cmd)
                    .await
                {
                    return;
                }
            }
        }
    }
}

async fn handle_shutdown(ctx: &mut WalWriterActorCtx, reply: oneshot::Sender<Result<()>>) {
    ctx.poll_bg_prezero(true).await;
    if let Some((prewarm_id, handle)) = ctx.next_prewarmed.take() {
        if let Ok(Ok((file, _))) = handle.await {
            drop(file);
            if prewarm_id != ctx.seg_id || !ctx.header_written {
                let prewarm_path = ctx.data_dir.join(format!("wal_{:06}.wal", prewarm_id));
                if let Err(e) = ctx.io.vfs().remove_file(&prewarm_path) {
                    tracing::warn!(
                        error = %e,
                        "ungenutztes Pre-Warm-Segment beim Shutdown nicht entfernbar"
                    );
                }
            }
        }
    }
    let (a_tx, a_rx) = oneshot::channel();
    // Ist der Applier schon beendet, liefert `a_rx` sofort `Err` und damit `Ok(())`.
    let res = match ctx
        .apply_tx
        .send(ApplierMsg::Shutdown { reply: a_tx })
        .await
    {
        Ok(()) => a_rx.await.unwrap_or(Ok(())),
        Err(_) => Ok(()),
    };
    send_reply(reply, res);
}

async fn handle_stage_info(
    ctx: &WalWriterActorCtx,
    tenant: TenantId,
    col: CatalogColId,
    reply: oneshot::Sender<Result<StageInfo>>,
) {
    match ensure_unpoisoned(&ctx.poisoned_code).and_then(|()| ctx.stage_info(tenant, col)) {
        // Über den Applier beantworten: Er arbeitet der Reihe nach, bei der Antwort
        // ist jeder zuvor zugelassene Batch sichtbar (`visible >= last_mutation`).
        // Ist der Applier beendet, sieht der Aufrufer den geschlossenen Kanal.
        Ok(info) => {
            if ctx
                .apply_tx
                .send(ApplierMsg::StageBarrier { info, reply })
                .await
                .is_err()
            {}
        }
        Err(e) => send_reply(reply, Err(e)),
    }
}

async fn handle_flush_barrier(
    ctx: &mut WalWriterActorCtx,
    views: ViewFreeze,
    erased: Option<KeyScope>,
    reply: oneshot::Sender<Result<super::FlushBarrierSnapshot>>,
) {
    if let Err(e) = ensure_unpoisoned(&ctx.poisoned_code) {
        send_reply(reply, Err(e));
        return;
    }
    let cut_seq = ctx.next_seq.saturating_sub(1);
    if let Some(erased) = erased {
        ctx.catalog
            .forget_hidden_sources(|key| crate::erasure::gate::scope_contains(&erased, key));
    }
    let sealed = if ctx.durability_mode != DurabilityMode::MemoryOnly {
        ctx.prepare_segment_rotation().await
    } else {
        None
    };
    // Scheiterte beim Wechsel ein `fsync`, meldet der Flush keinen Erfolg.
    if let Err(e) = ensure_unpoisoned(&ctx.poisoned_code) {
        send_reply(reply, Err(e));
        return;
    }
    let catalog_rows = match ctx.catalog.take_changed_rows() {
        Ok(rows) => rows,
        Err(e) => {
            send_reply(reply, Err(e));
            return;
        }
    };
    let wal_checkpoint = WalCheckpoint {
        min_replay_seg_id: ctx.seg_id,
        min_replay_offset: if ctx.header_written {
            ctx.seg_offset
        } else {
            crate::wal::mfw5::MFW5_HEADER_LEN as u64
        },
        anchor_tag: ctx.prev_tag,
        retired_hwm_seq: cut_seq,
    };
    // Erst hier ist jeder Cutover bis `cut_seq` in jedem Dauerhaftigkeitsmodus
    // gesichert (die Rotation hat in `Buffered` gesynct).
    let generations = ctx.catalog.active_generations();
    if ctx
        .apply_tx
        .send(ApplierMsg::FlushBarrier {
            cut_seq,
            views,
            catalog_rows,
            generations,
            wal_checkpoint,
            sealed_wal_path: sealed,
            reply,
        })
        .await
        .is_err()
    {
        ctx.poison(PoisonCauseKind::WriteFailed);
    }
}

/// Verarbeitet eine Gruppe von Commits. Gibt `false` zurück, wenn der Task nach
/// `drop_after_sync` (Test-Fehlerinjektion) sofort beendet werden soll.
async fn handle_commit_group(
    ctx: &mut WalWriterActorCtx,
    first: QueuedCommit,
    pending_cmd: &mut Option<WriterCmd>,
) -> bool {
    let (group, group_bytes) = collect_commit_group(ctx, first, pending_cmd).await;

    // Eine inzwischen gescheiterte Vornullung vergiftet vor dem nächsten Commit.
    ctx.poll_bg_prezero(false).await;

    // Falls bereits vergiftet: sofort alle Anfragen mit Rejected(Poisoned) abweisen (`D-89`).
    if ctx.is_poisoned() {
        let cause = decode_poison_code(ctx.poisoned_code.load(Ordering::Acquire));
        for (_, _, completer) in group {
            completer.complete(CommitOutcome::Rejected(ContextraError::Poisoned { cause }));
        }
        return true;
    }

    // Prüfe Segmentrotation (Größe oder frame_counter == u32::MAX, `I-13`).
    if ctx.durability_mode != DurabilityMode::MemoryOnly
        && (ctx.seg_offset >= ctx.max_segment_bytes
            || u32::try_from(group.len())
                .map_or(true, |n| ctx.frame_counter.checked_add(n).is_none()))
    {
        drop(ctx.prepare_segment_rotation().await);
    }

    // Platz vor jeder Zustandsänderung sichern (`D-176`); die Schranke liegt
    // großzügig über der kodierten Frame-Größe.
    let bound = group_bytes
        .saturating_mul(2)
        .saturating_add(1024 * group.len() as u64)
        .saturating_add(crate::wal::mfw5::MFW5_WRITE_ALIGN);
    if let Err(err) = ctx.ensure_wal_space(bound).await {
        let cause = decode_poison_code(ctx.poisoned_code.load(Ordering::Acquire));
        for (_, _res, completer) in group {
            let err = match err {
                ContextraError::ReadOnlyDegraded => ContextraError::ReadOnlyDegraded,
                _ => ContextraError::Poisoned { cause },
            };
            completer.complete(CommitOutcome::Rejected(err));
        }
        return true;
    }

    // Schritt 2a: Vor dem Schreibpuffer validieren & Budget reservieren (`D-89`, `D-90`).
    let mut admitted = Vec::with_capacity(group.len());
    for (req, reservation, completer) in group {
        match ctx.admit_request(req) {
            Ok(batch) => admitted.push((batch, reservation, completer)),
            Err(err) => {
                completer.complete(CommitOutcome::Rejected(err));
            }
        }
    }
    if admitted.is_empty() {
        return true;
    }

    // Ab hier liegen die Anfragen im Schreibpuffer: nie wieder `Rejected` (`D-89` Nr. 2).
    // Kodieren von Header und allen Frames in EINEN wiederverwendeten Puffer (`I-1`).
    let (full_write, meta) = match encode_batch_frames(ctx, &admitted) {
        Ok(res) => res,
        Err(err) => {
            ctx.poison(PoisonCauseKind::WriteFailed);
            for (_, _res, completer) in admitted {
                completer.complete(CommitOutcome::DurabilityOutcomeUnknown {
                    reason: err.to_string().into_boxed_str(),
                });
            }
            return true;
        }
    };

    // Schritt 2b: genau ein `write` + `fsync` im `spawn_blocking` (`I-1`).
    if ctx.durability_mode != DurabilityMode::MemoryOnly && full_write.len() > meta.frames_start {
        match flush_wal_buffer(ctx, full_write, &admitted, meta, group_bytes).await {
            FlushStatus::Ok => {}
            FlushStatus::Failed { cause, reason } => {
                ctx.poison(cause);
                // Alle Anfragen im betroffenen Schreibpuffer erhalten DurabilityOutcomeUnknown (`D-89`).
                for (_, _res, completer) in admitted {
                    completer.complete(CommitOutcome::DurabilityOutcomeUnknown {
                        reason: reason.clone().into_boxed_str(),
                    });
                }
                drain_poisoned_channel(ctx, cause, pending_cmd);
                return true;
            }
            #[cfg(feature = "fault-injection")]
            FlushStatus::DropAfterSync => {
                // T-OUT-1: Task endet nach fsync ohne ack; Drop des CommitCompleter liefert DurabilityOutcomeUnknown.
                drop(admitted);
                return false;
            }
        }
    } else {
        ctx.write_buf = full_write;
    }

    // Schritt 2c: an Applier-Task in strenger CommitSeq-Reihenfolge übergeben (`I-5`).
    for (batch, reservation, completer) in admitted {
        let batch = Arc::new(batch);
        if ctx
            .apply_tx
            .send(ApplierMsg::Batch {
                batch,
                reservation,
                completer,
            })
            .await
            .is_err()
        {
            ctx.poison(PoisonCauseKind::WriteFailed);
        }
    }
    true
}

/// Group-Commit-Drain (`D-04`, `D-55`) + adaptive Gruppenbildung (`S-05`, `D-208 §4.5`).
async fn collect_commit_group(
    ctx: &mut WalWriterActorCtx,
    first: QueuedCommit,
    pending_cmd: &mut Option<WriterCmd>,
) -> (Vec<QueuedCommit>, u64) {
    let mut group = Vec::with_capacity(16);
    let mut group_bytes = estimate_request_bytes(&first.0);
    group.push(first);

    drain_ready_commits(ctx, &mut group, &mut group_bytes, pending_cmd);
    if pending_cmd.is_none() && group.len() < MAX_BATCH_COMMITS && group_bytes < MAX_BATCH_BYTES {
        let in_flight = ctx.in_flight_commits.load(Ordering::Acquire);
        let delay_us = ctx.batch_policy.delay_us(in_flight, false);
        if delay_us > 0 {
            if let Ok(Some(cmd)) =
                tokio::time::timeout(std::time::Duration::from_micros(delay_us), ctx.rx.recv())
                    .await
            {
                match cmd {
                    WriterCmd::Commit {
                        req,
                        reservation,
                        completer,
                    } => {
                        group_bytes = group_bytes.saturating_add(estimate_request_bytes(&req));
                        group.push((req, reservation, completer));
                        drain_ready_commits(ctx, &mut group, &mut group_bytes, pending_cmd);
                    }
                    other => *pending_cmd = Some(other),
                }
            }
        }
    }
    (group, group_bytes)
}

fn drain_ready_commits(
    ctx: &mut WalWriterActorCtx,
    group: &mut Vec<QueuedCommit>,
    group_bytes: &mut u64,
    pending_cmd: &mut Option<WriterCmd>,
) {
    while group.len() < MAX_BATCH_COMMITS && *group_bytes < MAX_BATCH_BYTES {
        match ctx.rx.try_recv() {
            Ok(WriterCmd::Commit {
                req,
                reservation,
                completer,
            }) => {
                *group_bytes = group_bytes.saturating_add(estimate_request_bytes(&req));
                group.push((req, reservation, completer));
            }
            Ok(other) => {
                *pending_cmd = Some(other);
                break;
            }
            Err(_) => break,
        }
    }
}

fn encode_batch_frames(
    ctx: &mut WalWriterActorCtx,
    admitted: &[AdmittedCommit],
) -> Result<(Vec<u8>, EncodedBatchMeta)> {
    let need_header = ctx.durability_mode != DurabilityMode::MemoryOnly && !ctx.header_written;
    // Jeder dauerhafte Schreibvorgang beginnt auf einer neuen Seite; die Lücke ist
    // vorab genullt und wird nicht geschrieben (`B-584`).
    let write_offset = match ctx.durability_mode {
        _ if need_header => 0,
        DurabilityMode::Synced => ctx
            .seg_offset
            .next_multiple_of(crate::wal::mfw5::MFW5_WRITE_ALIGN),
        _ => ctx.seg_offset,
    };
    let mut working_offset = if need_header {
        crate::wal::mfw5::MFW5_HEADER_LEN as u64
    } else {
        write_offset
    };
    let mut working_tag = ctx.prev_tag;
    let mut working_counter = ctx.frame_counter;
    let first_seq_for_hdr = admitted
        .first()
        .map(|(b, _, _)| b.commit_seq)
        .unwrap_or(ctx.next_seq);

    let mut full_write = std::mem::take(&mut ctx.write_buf);
    full_write.clear();
    if need_header {
        let hdr = Mfw5Header {
            version: MFW5_FORMAT_VERSION,
            flags: if ctx.wal_key.is_some() {
                MFW5_FLAG_ENCRYPTED | MFW5_FLAG_DERIVED_WAL_KEY
            } else {
                0
            },
            first_seq: first_seq_for_hdr,
            seg_id: ctx.seg_id,
        };
        full_write.extend_from_slice(&hdr.encode());
    }
    let frames_start = full_write.len();

    for (batch, _, _) in admitted {
        let (frame, next_tag) = encode_frame(
            batch,
            FrameSite {
                seg_id: ctx.seg_id,
                offset: working_offset,
                durable_to: ctx.durable_to,
                prev_tag: &working_tag,
            },
            &ctx.boot_random,
            working_counter,
            ctx.wal_key.as_ref(),
        )?;
        working_offset = working_offset.saturating_add(frame.len() as u64);
        working_tag = next_tag;
        working_counter = working_counter.saturating_add(1);
        full_write.extend_from_slice(&frame);
    }

    Ok((
        full_write,
        EncodedBatchMeta {
            need_header,
            write_offset,
            frames_start,
            working_offset,
            working_tag,
            working_counter,
        },
    ))
}

enum FlushStatus {
    Ok,
    Failed {
        cause: PoisonCauseKind,
        reason: String,
    },
    #[cfg(feature = "fault-injection")]
    DropAfterSync,
}

async fn flush_wal_buffer(
    ctx: &mut WalWriterActorCtx,
    full_write: Vec<u8>,
    admitted: &[AdmittedCommit],
    meta: EncodedBatchMeta,
    group_bytes: u64,
) -> FlushStatus {
    #[cfg(feature = "fault-injection")]
    let append_fault_kind = ctx
        .faults
        .on_append(admitted.iter().map(|(b, _, _)| b.commit_seq.as_u64()))
        .await;
    #[cfg(not(feature = "fault-injection"))]
    let append_fault_kind: Option<std::io::ErrorKind> = None;
    #[cfg(not(feature = "fault-injection"))]
    let _ = admitted;

    #[cfg(feature = "fault-injection")]
    let torn_write = ctx.faults.take_torn_write();
    #[cfg(not(feature = "fault-injection"))]
    let torn_write: Option<usize> = None;

    #[cfg(feature = "fault-injection")]
    ctx.faults.on_append_sync().await;

    #[cfg(feature = "fault-injection")]
    let injected_sync_errno = ctx.faults.take_sync_failure();
    #[cfg(not(feature = "fault-injection"))]
    let injected_sync_errno: Option<i32> = None;

    // S-05: Fertige Hintergrund-Vornullung übernehmen (oder bei Bedarf abwarten),
    // bevor `write_wal_batch` auf einen Inline-Prezero zurückfällt.
    let write_end = meta
        .write_offset
        .saturating_add(u64::try_from(full_write.len()).unwrap_or(u64::MAX));
    ctx.poll_bg_prezero(write_end > ctx.preallocated_len).await;

    let seg_path = ctx.seg_path.clone();
    let vfs = ctx.io.clone();
    let cached_file = ctx.seg_file.take();
    let do_sync = ctx.durability_mode == DurabilityMode::Synced;
    let sync_start_ns = ctx.clock.monotonic_nanos();

    type WalIo =
        std::result::Result<(Arc<dyn contextra_ports::VfsFile>, u64), (PoisonCauseKind, String)>;
    let (io_res, returned_buf): (WalIo, Option<Vec<u8>>) = if ctx.is_poisoned() {
        (
            Err((
                decode_poison_code(ctx.poisoned_code.load(Ordering::Acquire)),
                "store poisoned before WAL append".to_string(),
            )),
            Some(full_write),
        )
    } else if let Some(kind) = append_fault_kind {
        (
            Err((
                PoisonCauseKind::WriteFailed,
                format!("injected WAL append failure: {kind:?}"),
            )),
            Some(full_write),
        )
    } else {
        let preallocated_len = ctx.preallocated_len;
        let max_segment_bytes = ctx.max_segment_bytes;
        let synced_prealloc = ctx.synced_prealloc;
        let need_header = meta.need_header;
        let write_offset = meta.write_offset;
        tokio::task::spawn_blocking(move || {
            let res = write_wal_batch(
                &vfs,
                &seg_path,
                cached_file,
                &full_write,
                write_offset,
                WalBatchWrite {
                    do_sync,
                    need_header,
                    preallocated_len,
                    synced_prealloc,
                    max_segment_bytes,
                    torn_write,
                    injected_sync_errno,
                },
            );
            (res, Some(full_write))
        })
        .await
        .unwrap_or_else(|e| {
            (
                Err((
                    PoisonCauseKind::WriteFailed,
                    format!("WAL blocking task panicked: {e}"),
                )),
                None,
            )
        })
    };
    if let Err(reason) = apply_wal_flush_outcome(
        ctx,
        io_res,
        returned_buf,
        meta,
        do_sync,
        sync_start_ns,
        group_bytes,
    ) {
        return FlushStatus::Failed {
            cause: reason.0,
            reason: reason.1,
        };
    }
    ctx.maybe_spawn_bg_prezero();
    ctx.maybe_spawn_prewarm();

    #[cfg(feature = "fault-injection")]
    if ctx.faults.take_drop_after_sync() {
        return FlushStatus::DropAfterSync;
    }
    FlushStatus::Ok
}

/// Übernimmt Ergebnis und Puffer eines abgeschlossenen `write_wal_batch`-Laufs (`0 tokio`).
fn apply_wal_flush_outcome(
    ctx: &mut WalWriterActorCtx,
    io_res: std::result::Result<
        (Arc<dyn contextra_ports::VfsFile>, u64),
        (PoisonCauseKind, String),
    >,
    returned_buf: Option<Vec<u8>>,
    meta: EncodedBatchMeta,
    do_sync: bool,
    sync_start_ns: u64,
    group_bytes: u64,
) -> std::result::Result<(), (PoisonCauseKind, String)> {
    if let Some(mut buf) = returned_buf {
        shrink_write_buf(&mut buf);
        ctx.write_buf = buf;
    }
    let (file, new_prealloc) = io_res?;
    ctx.seg_file = Some(file);
    ctx.preallocated_len = new_prealloc;
    if do_sync {
        ctx.synced_prealloc = new_prealloc;
    }

    if meta.need_header {
        ctx.header_written = true;
    }
    if do_sync {
        let elapsed_us = ctx.clock.monotonic_nanos().saturating_sub(sync_start_ns) / 1_000;
        ctx.batch_policy.record_sync_us(elapsed_us);
    }
    ctx.io.write_stats().record_commit_payload(group_bytes);
    ctx.seg_offset = meta.working_offset;
    if do_sync {
        ctx.durable_to = meta.working_offset;
        ctx.confirmed_wal.advance(WalPosition {
            seg_id: ctx.seg_id,
            offset: meta.working_offset,
        });
    }
    ctx.prev_tag = meta.working_tag;
    ctx.frame_counter = meta.working_counter;
    Ok(())
}

/// Beantwortet alle noch im Eingangskanal liegenden Kommandos nach einem Schreibfehler
/// sofort mit `Poisoned`. Ein `Shutdown` beendet den Drain und geht über die Hauptschleife,
/// die vor der Antwort auf den Applier wartet (`B-514`).
fn drain_poisoned_channel(
    ctx: &mut WalWriterActorCtx,
    cause: PoisonCauseKind,
    pending_cmd: &mut Option<WriterCmd>,
) {
    match pending_cmd.take() {
        Some(WriterCmd::Commit { completer, .. }) => {
            completer.complete(CommitOutcome::Rejected(ContextraError::Poisoned { cause }));
        }
        other => *pending_cmd = other,
    }
    while !matches!(pending_cmd, Some(WriterCmd::Shutdown { .. })) {
        let Ok(cmd) = ctx.rx.try_recv() else {
            break;
        };
        match cmd {
            WriterCmd::Commit { completer, .. } => {
                completer.complete(CommitOutcome::Rejected(ContextraError::Poisoned { cause }));
            }
            WriterCmd::FlushBarrier { reply, .. } => {
                send_reply(reply, Err(ContextraError::Poisoned { cause }));
            }
            WriterCmd::Shutdown { reply } => {
                *pending_cmd = Some(WriterCmd::Shutdown { reply });
            }
            WriterCmd::SetReadOnlyDegraded { .. } => {}
            WriterCmd::StageInfo { reply, .. } => {
                send_reply(reply, Err(ContextraError::Poisoned { cause }));
            }
            WriterCmd::RetiredSeqs { reply, .. } => {
                send_reply(reply, Err(ContextraError::Poisoned { cause }));
            }
            WriterCmd::SourceInfo { reply, .. } => {
                send_reply(reply, Err(ContextraError::Poisoned { cause }));
            }
            WriterCmd::MarkSourcePurged { reply, .. } => {
                send_reply(reply, Err(ContextraError::Poisoned { cause }));
            }
        }
    }
}
