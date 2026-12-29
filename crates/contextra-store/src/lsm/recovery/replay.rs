//! WAL-Replay in die MemTable beim Öffnen.

use super::*;

pub(super) struct WalReplayCtx<'a> {
    pub(super) config: &'a LsmConfig,
    pub(super) store_io: &'a crate::io_seam::StoreIo,
    pub(super) vfs: &'a Arc<dyn Vfs>,
    pub(super) key_manager: Option<&'a Arc<contextra_crypto::KeyManager>>,
    pub(super) manifest: &'a crate::manifest::Manifest,
    pub(super) block_cache: &'a Arc<crate::sstable::BlockCache>,
    pub(super) applier: &'a dyn CommitApplier,
    pub(super) gate: &'a crate::erasure::gate::StoreGate,
    pub(super) wal_segments: &'a [(u32, std::path::PathBuf)],
    pub(super) min_replay_seg_id: u32,
    pub(super) has_wal_checkpoint: bool,
    pub(super) manifest_applied_seq: CommitSeq,
    pub(super) confirmed_wal: WalPosition,
    pub(super) applier_from_seq: CommitSeq,
    pub(super) effective_tail_policy: crate::wal::mfw5::WalTailPolicy,
    pub(super) replay_flush_threshold: u64,
    pub(super) sealed_since_genesis: bool,
    pub(super) sst_hwm: CommitSeq,
}

pub(super) struct WalReplayState<'a> {
    pub(super) initial_state: &'a mut super::super::catalog_state::CatalogState,
    pub(super) time_index: &'a mut TimeIndex,
    pub(super) replay_memtable: &'a mut MemTable,
    pub(super) sstables_vec: &'a mut Vec<Arc<SstableReader>>,
    pub(super) open_report: &'a mut OpenReport,
    pub(super) current_tag: [u8; 16],
    pub(super) next_expected_seq: CommitSeq,
    pub(super) highest_seq: CommitSeq,
}

pub(super) struct WalReplayOutcome {
    pub(super) current_tag: [u8; 16],
    pub(super) highest_seq: CommitSeq,
    pub(super) last_seg_info: Option<(u32, std::path::PathBuf, u64, [u8; 16], bool)>,
}

/// `AP3-8`: Prüft bei `INCOMPAT_SEALED_SINCE_GENESIS`, dass ein vorhandener WAL-Header das
/// Flag für den abgeleiteten WAL-Domänenschlüssel trägt.
pub(super) fn verify_derived_wal_key_header(
    store_io: &crate::io_seam::StoreIo,
    seg_path: &std::path::Path,
) -> Result<()> {
    let file = store_io
        .vfs()
        .open(seg_path, &contextra_ports::VfsOpenOptions::read_only())?;
    let mut head = [0u8; crate::wal::mfw5::MFW5_HEADER_LEN];
    let mut filled = 0usize;
    while let Some(rest) = head.get_mut(filled..).filter(|rest| !rest.is_empty()) {
        let n = file
            .read_at(rest, filled as u64)
            .map_err(ContextraError::Io)?;
        if n == 0 {
            break;
        }
        filled = filled.saturating_add(n);
    }
    if let Ok(hdr) = crate::wal::mfw5::Mfw5Header::decode(head.get(..filled).unwrap_or_default()) {
        if !hdr.uses_derived_wal_key() {
            return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
        }
    }
    Ok(())
}

/// Vorvalidierung und Katalog-Fortschreibung eines einzelnen Replay-Batches in strenger
/// `CommitSeq`-Reihenfolge (`D-92`, `AP3-8`, `SB-31`, `ST-05`).
pub(super) fn validate_replay_batch(
    batch: &contextra_ports::DurableBatch,
    sealed_since_genesis: bool,
    initial_state: &mut super::super::catalog_state::CatalogState,
) -> Result<()> {
    // D-92: Alt-Keys im Replay strikt verweigern.
    let legacy = batch.ops.iter().any(|op| match op {
        WalOp::KvPut { key, .. } | WalOp::KvDelete { key } => {
            key.as_ref().starts_with(b"__tx_intent:")
        }
        _ => false,
    });
    if legacy {
        return Err(ContextraError::UnsupportedStoreVersion {
            found: "legacy __tx_intent key in WAL".into(),
        });
    }
    // `AP3-8`: Strict-Mode bei `INCOMPAT_SEALED_SINCE_GENESIS` — unversiegelte
    // Records, Vektoren oder Manifeste im WAL sind Integritätsverletzungen.
    if sealed_since_genesis {
        let unsealed = batch.ops.iter().any(|op| match op {
            WalOp::PutRecord { record_bytes, .. } => {
                record_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION)
            }
            WalOp::PutVector { .. } => true,
            WalOp::PutSealedVector { sealed_bytes, .. } => {
                sealed_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION)
            }
            WalOp::PutManifest { manifest_bytes, .. } => {
                manifest_bytes.first() != Some(&crate::record::SEALED_MANIFEST_VERSION)
            }
            _ => false,
        });
        if unsealed {
            return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
        }
    }
    // SB-31: ablehnen statt später bei jedem Flush zu scheitern; nichts wird verworfen.
    crate::limits::check_replayable(&batch.ops, batch.commit_seq.as_u64())?;
    // Dieselbe Mutation wie im Aktor (ST-05): ein Frame, den der Aktor zugelassen
    // hat, muss sich hier anwenden lassen; sonst ist das WAL nicht vertrauenswürdig.
    if initial_state
        .apply_batch(batch.commit_seq, &batch.ops)
        .is_err()
    {
        return Err(ContextraError::WalApplyFailed {
            seq: batch.commit_seq.as_u64(),
        });
    }
    Ok(())
}

/// Überträgt einen Replay-Batch in die `replay_memtable` und filtert bei aktivem
/// Erasure-Gate bereits freigegebene Schlüssel (`MayDrop`).
pub(super) fn apply_replay_batch_to_memtable(
    gate: &crate::erasure::gate::StoreGate,
    replay_memtable: &mut MemTable,
    batch: &contextra_ports::DurableBatch,
    gate_active: bool,
) {
    if gate_active {
        let seq_val = batch.commit_seq.as_u64();
        for (op, op_key) in crate::record::frame_keys(&batch.ops) {
            match op {
                WalOp::KvPut { key, value } => {
                    if gate.discard_rule(key.as_ref(), contextra_types::Seq(seq_val))
                        != contextra_ports::gate::DiscardRule::MayDrop
                    {
                        replay_memtable.put(key.clone(), value.clone(), seq_val, seq_val);
                    }
                }
                WalOp::KvDelete { key } => {
                    if gate.discard_rule(key.as_ref(), contextra_types::Seq(seq_val))
                        != contextra_ports::gate::DiscardRule::MayDrop
                    {
                        replay_memtable.put(
                            key.clone(),
                            Bytes::new(),
                            seq_val | TOMBSTONE_BIT,
                            seq_val,
                        );
                    }
                }
                _ => {
                    if let Some(op_key) = op_key {
                        super::super::actor::apply_op_to_memtable(
                            replay_memtable,
                            op,
                            op_key,
                            seq_val,
                        );
                    }
                }
            }
        }
    } else {
        apply_batch_to_memtable(replay_memtable, batch);
    }
    if replay_memtable.size() > 0 {
        replay_memtable.mark_born(batch.commit_unix_ms);
    }
}

/// T-APPLY-1 (`D-90`): Inkrementeller SSTable-Flush bei Budgetüberschreitung während WAL-Replay.
pub(super) fn flush_replay_memtable_sync(
    ctx: &WalReplayCtx<'_>,
    seg_id: u32,
    reader_offset: u64,
    batch_seq: CommitSeq,
    sstables_vec: &mut Vec<Arc<SstableReader>>,
    replay_memtable: &mut MemTable,
) -> Result<()> {
    // `B-588`: Das Segment ist hier schon dauerhaft. Ohne diese Grenze könnte
    // es vor den SSTables enden, ohne dass es auffällt.
    ctx.manifest.confirmed_wal().advance(WalPosition {
        seg_id,
        offset: reader_offset,
    });
    let sst_path = ctx.manifest.allocate_sst_sync()?;
    let mut staleness = crate::compaction::deadline::Staleness::new(sstables_vec.clone());
    let mut builder = SstableBuilder::create_with_vfs_sync(
        &sst_path,
        ctx.key_manager.cloned(),
        Arc::clone(ctx.vfs),
    )?
    .with_max_seq_override(batch_seq.as_u64());
    let mut previous: Option<Bytes> = None;
    for (k, v, seq, tx) in replay_memtable.iter() {
        let versions = if previous.as_ref() == Some(&k) { 2 } else { 1 };
        staleness.observe(&k, versions, seq & TOMBSTONE_BIT != 0);
        previous = Some(k.clone());
        builder.add_sync(&k, &v, seq, tx)?;
    }
    let (_metadata, witness) = builder.finish_durable().inspect_err(|err| {
        if crate::io_seam::is_replaced_sync_open(err) {
            ctx.store_io.write_stats().record_replaced_sync_open();
        }
    })?;
    let reader = SstableReader::open_with_vfs_sync(
        &sst_path,
        Arc::clone(ctx.block_cache),
        ctx.key_manager.cloned(),
        Arc::clone(ctx.vfs),
    )?;
    let stamp = staleness.stamp(
        replay_memtable.born_ms(),
        ctx.manifest.deadline_clock().now_unix_ms(),
    );
    reader.set_oldest_tombstone_ms(stamp);
    ctx.manifest
        .publish_sync(ManifestEdit::default().add_sst(witness, stamp))?;
    sstables_vec.push(Arc::new(reader));
    *replay_memtable = MemTable::new();
    Ok(())
}

/// Spielt ein einzelnes `MFW5`-Segment streaming ein und liefert seinen Endzustand für
/// den nahtlosen Anschluss des nächsten Segments bzw. des WAL-Writers.
pub(super) async fn replay_single_segment(
    ctx: &WalReplayCtx<'_>,
    st: &mut WalReplayState<'_>,
    seg_id: u32,
    seg_path: &std::path::Path,
    facts: SegmentFacts,
    is_last_written: bool,
    replay_quarantine_dir: &std::path::Path,
) -> Result<(u32, std::path::PathBuf, u64, [u8; 16], bool)> {
    let gate_active = ctx.gate.is_active();
    let open_reader = || {
        Mfw5SegmentReader::open(
            &ctx.config.env,
            seg_path,
            replay_quarantine_dir,
            ctx.key_manager,
            ctx.effective_tail_policy,
            ctx.config.durability_mode,
            st.next_expected_seq,
            st.current_tag,
        )?
        .with_facts(facts)
    };
    // `AP3-8`: Bei `INCOMPAT_SEALED_SINCE_GENESIS` muss jedes WAL-Segment den abgeleiteten
    // WAL-Domänenschlüssel (`MFW5_FLAG_DERIVED_WAL_KEY`) tragen — vor `harden_last_segment`
    // und vor jedem Replay-Frame prüfen.
    if ctx.sealed_since_genesis {
        verify_derived_wal_key_header(ctx.store_io, seg_path)?;
    }
    if is_last_written {
        harden_last_segment(open_reader, st.open_report).await?;
    }
    let mut reader = open_reader()?;

    let replay_chunk_max_bytes = usize::try_from(ctx.replay_flush_threshold / 2)
        .unwrap_or(usize::MAX)
        .clamp(1, crate::wal::mfw5::REPLAY_BATCH_MAX_BYTES);
    let mut replay_chunk = Vec::with_capacity(crate::wal::mfw5::REPLAY_BATCH_FRAMES);
    while reader.next_batch_chunk_bounded(
        crate::wal::mfw5::REPLAY_BATCH_FRAMES,
        replay_chunk_max_bytes,
        &mut replay_chunk,
    )? > 0
    {
        // 1. Vorvalidierung & Katalogzustand in strenger `CommitSeq`-Reihenfolge.
        for batch in &replay_chunk {
            validate_replay_batch(batch, ctx.sealed_since_genesis, st.initial_state)?;
        }

        // 2. Stapel-Replay auf dem `CommitApplier` (`B-547`): Frames `<= S` stecken schon
        //    in den restaurierten Sichten (`WPS-03`). Die Anwendung bleibt strikt
        //    sequenziell nach `CommitSeq`.
        if let Some(first_idx) = replay_chunk
            .iter()
            .position(|b| b.commit_seq > ctx.applier_from_seq)
        {
            if let Some(applier_slice) = replay_chunk.get(first_idx..) {
                if let Err(violation) = ctx.applier.apply_batches_replay(applier_slice) {
                    return Err(ContextraError::WalApplyFailed {
                        seq: violation.seq.as_u64(),
                    });
                }
            }
        }

        // 3. `TimeIndex`, `replay_memtable` & inkrementeller Flush je Batch.
        for batch in &replay_chunk {
            if batch.commit_seq > ctx.manifest_applied_seq
                && st
                    .time_index
                    .entries()
                    .last()
                    .is_none_or(|&(_, last_ti_seq)| batch.commit_seq > last_ti_seq)
            {
                st.time_index
                    .record(batch.commit_unix_ms, batch.commit_seq)?;
            }

            // ST-01: Frames bis `sst_hwm` liegen schon in SSTables (z. B. aus einem
            // früheren Replay-Flush). Sie laufen durch Applier und Zustandsaufbau, aber
            // nicht erneut in die MemTable; sonst entstünden bei jedem Öffnen neue SSTs.
            if batch.commit_seq <= ctx.sst_hwm {
                continue;
            }

            apply_replay_batch_to_memtable(ctx.gate, st.replay_memtable, batch, gate_active);

            if st.replay_memtable.size() as u64 >= ctx.replay_flush_threshold {
                flush_replay_memtable_sync(
                    ctx,
                    seg_id,
                    reader.offset(),
                    batch.commit_seq,
                    st.sstables_vec,
                    st.replay_memtable,
                )?;
            }
        }
    }

    let (hdr, seg_rep) = reader.finish();
    if ctx.sealed_since_genesis && !hdr.uses_derived_wal_key() {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    let legacy_encrypted = hdr.is_encrypted() && !hdr.uses_derived_wal_key();
    st.open_report.frames_replayed = st
        .open_report
        .frames_replayed
        .saturating_add(seg_rep.frames_replayed);
    st.open_report.batches_replayed = st
        .open_report
        .batches_replayed
        .saturating_add(seg_rep.batches_replayed());
    st.current_tag = seg_rep.last_tag;
    if let Some(last_s) = seg_rep.last_seq {
        if last_s > st.highest_seq {
            st.highest_seq = last_s;
        }
        st.next_expected_seq = last_s.next().unwrap_or(last_s);
    }
    let seg_info = (
        seg_id,
        seg_path.to_path_buf(),
        seg_rep.valid_end_offset,
        st.current_tag,
        legacy_encrypted,
    );
    note_wal_tail(st.open_report, seg_rep);
    Ok(seg_info)
}

/// Spielt alle noch nicht durch SSTables abgedeckten `MFW5`-Segmente streaming ein:
/// `harden_last_segment`, `AP3-8`-Header-/Batch-Prüfungen, `CommitApplier`-Replay,
/// `TimeIndex`, `replay_memtable` und inkrementelle Zwischen-Flushes (`T-APPLY-1`).
pub(super) async fn replay_wal_segments(
    ctx: WalReplayCtx<'_>,
    mut st: WalReplayState<'_>,
) -> Result<WalReplayOutcome> {
    let replay_quarantine_dir = ctx.config.path.join("wal.quarantine");
    let mut last_seg_info: Option<(u32, std::path::PathBuf, u64, [u8; 16], bool)> = None;

    let unstarted_last = match ctx.wal_segments.last() {
        Some((id, path)) => unstarted_segment(ctx.store_io, path, *id)?,
        None => None,
    };
    let unsealed_id = unsealed_segment(ctx.wal_segments, unstarted_last);
    // `B-551`: Was das `MANIFEST` in einem Segment bezeugt, muss dort noch stehen.
    let begun = ctx
        .wal_segments
        .iter()
        .rev()
        .skip(usize::from(unstarted_last.is_some()))
        .any(|(id, _)| *id == ctx.confirmed_wal.seg_id);
    if ctx.confirmed_wal.offset > 0 && !begun {
        return Err(ContextraError::wal_corruption_at(
            ctx.confirmed_wal.seg_id,
            0,
            "confirmed WAL segment is missing or empty",
        ));
    }
    // Letztes Segment mit Frames; dahinter liegt höchstens ein unbeschriebenes.
    let last_written_id = ctx
        .wal_segments
        .iter()
        .rev()
        .nth(usize::from(unstarted_last.is_some()))
        .map(|(id, _)| *id);

    for (seg_id, seg_path) in ctx.wal_segments {
        if *seg_id < ctx.min_replay_seg_id {
            continue;
        }
        // ST-25/B-08: Ein Absturz zwischen Anlegen des neuen Segments und dem ersten
        // Schreiben hinterlässt ein letztes Segment ohne Header (leer oder nur Nullen),
        // einer mitten im Header dessen Anfang (`D-183`).
        // Daraus wurde nichts bestätigt: Datei dauerhaft entfernen, der Writer legt sie neu
        // an. Nur am Ende; davor bleibt es Korruption. Reste ohne Header sind mehrdeutig und
        // folgen der `WalTailPolicy` (`B-52`).
        let is_last = ctx.wal_segments.last().map(|(id, _)| id) == Some(seg_id);
        if let Some(kind) = unstarted_last.filter(|_| is_last) {
            if kind != crate::wal::mfw5::UnstartedSegment::Blank {
                // Verworfen, nicht still: B-52 zählt den Rest mit.
                st.open_report.wal_torn_tail_total =
                    st.open_report.wal_torn_tail_total.saturating_add(1);
                tracing::warn!(
                    pfad = ?seg_path,
                    "WAL-Segment ohne gültigen Header verworfen ({kind:?})"
                );
            }
            if let Some(loss) = discard_unstarted_segment(
                ctx.store_io,
                (*seg_id, seg_path),
                kind,
                ctx.effective_tail_policy,
                &replay_quarantine_dir,
            )? {
                st.open_report.wal_tail_loss = Some(loss);
            }
            break;
        }
        let confirmed_here = ctx.confirmed_wal.seg_id == *seg_id;
        let facts = SegmentFacts {
            sealed: unsealed_id != Some(*seg_id) || *seg_id < ctx.confirmed_wal.seg_id,
            confirmed_to: if confirmed_here {
                ctx.confirmed_wal.offset
            } else {
                0
            },
            // Ohne Checkpoint ist nur der Anschluss an ein schon gelesenes Segment bekannt.
            gapless: ctx.has_wal_checkpoint || last_seg_info.is_some(),
        };
        let seg_info = replay_single_segment(
            &ctx,
            &mut st,
            *seg_id,
            seg_path,
            facts,
            last_written_id == Some(*seg_id),
            &replay_quarantine_dir,
        )
        .await?;
        last_seg_info = Some(seg_info);
    }

    Ok(WalReplayOutcome {
        current_tag: st.current_tag,
        highest_seq: st.highest_seq,
        last_seg_info,
    })
}
