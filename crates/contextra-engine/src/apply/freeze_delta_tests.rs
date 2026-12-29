use super::*;
use contextra_types::ChunkSlot;

fn batch(seq: u64, ops: Vec<WalOp>) -> DurableBatch {
    DurableBatch {
        commit_seq: CommitSeq::from_wire(seq),
        commit_unix_ms: seq,
        ops,
        applied_bytes: 0,
    }
}

fn put(slot: u32) -> Vec<WalOp> {
    vec![
        WalOp::PutRecord {
            tenant: TenantId::SYSTEM,
            col: CatalogColId(1),
            gen: GenerationId(0),
            slot: ChunkSlot(slot),
            record_bytes: test_record_bytes(),
        },
        WalOp::PutVector {
            tenant: TenantId::SYSTEM,
            col: CatalogColId(1),
            slot: ChunkSlot(slot),
            dim: 2,
            values: vec![slot as f32, 1.0],
        },
    ]
}

fn manifest_op(gen: u64, slots: &[u32]) -> WalOp {
    let m = DocumentManifest {
        content_hash: [1; 32],
        chunk_count: u32::try_from(slots.len()).unwrap(),
        chunk_slots: slots.iter().map(|&s| ChunkSlot(s)).collect(),
        gen: GenerationId(gen),
        source: contextra_store::record::ManifestSource {
            uri: "file:///d".to_owned(),
            mime: "text/plain".to_owned(),
            pages: 1,
        },
        acl_labels: Default::default(),
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
        version: 1,
    };
    WalOp::PutManifest {
        tenant: TenantId::SYSTEM,
        col: CatalogColId(1),
        expected_version: None,
        doc_key: DocKey::try_new(b"d".to_vec()).unwrap(),
        manifest_bytes: Bytes::from(m.encode().unwrap()),
    }
}

/// WPS-10/SB-24: Ein `CompactCutover`-Frame (umgeschlüsselte Manifeste in `g+1`) überträgt
/// Sichtbarkeit, Vektoren und Text der referenzierten Slots in die neue Sicht.
#[test]
fn cutover_frame_rekeys_view() {
    let a = EngineApplier::new();
    for s in 0..3 {
        a.apply_batch(&batch(u64::from(s) + 1, put(s))).unwrap();
    }
    a.apply_batch(&batch(4, vec![manifest_op(0, &[0, 2])]))
        .unwrap();
    a.apply_batch(&batch(5, vec![manifest_op(1, &[0, 1])]))
        .unwrap();

    let v = a.view(TenantId::SYSTEM, CatalogColId(1)).unwrap();
    assert_eq!(v.gen, GenerationId(1));
    assert_eq!(v.next_slot.load(Ordering::Acquire), 2);
    let seq = CommitSeq::from_wire(5);
    assert!(v.vis.visible(ChunkSlot(0), seq));
    assert!(v.vis.visible(ChunkSlot(1), seq));
    assert!(!v.vis.visible(ChunkSlot(2), seq));
    let st = v.state.read();
    assert!(st.has_vector.contains(0) && st.has_vector.contains(1));
    assert_eq!(st.vectors.len(), 2);
    assert!(st.no_acl.contains(1));
    assert_eq!(st.manifests.len(), 1);
}

/// WPS-04: `freeze_delta(s, seq)` liefert nur Nutzdaten neuer Slots und Sichtbarkeit
/// neu eingefügter oder zurückgezogener Slots.
#[test]
fn freeze_delta_contains_only_changes_since() {
    let a = EngineApplier::new();
    a.apply_batch(&batch(1, put(0))).unwrap();
    a.apply_batch(&batch(2, put(1))).unwrap();
    a.apply_batch(&batch(
        3,
        vec![WalOp::Retire {
            tenant: TenantId::SYSTEM,
            col: CatalogColId(1),
            gen: GenerationId(0),
            slot: ChunkSlot(0),
        }],
    ))
    .unwrap();

    let d = a
        .freeze_delta(CommitSeq::from_wire(2), CommitSeq::from_wire(3))
        .unwrap();
    let c = &d.collections[0];
    assert!(c.vectors.is_empty(), "kein neuer Slot in (2,3]");
    assert_eq!(
        c.vis_entries,
        vec![(
            ChunkSlot(0),
            CommitSeq::from_wire(1),
            Some(CommitSeq::from_wire(3))
        )]
    );
    assert_eq!(c.next_slot, 2);

    let d = a
        .freeze_delta(CommitSeq::from_wire(1), CommitSeq::from_wire(3))
        .unwrap();
    let c = &d.collections[0];
    assert_eq!(c.vis_entries.len(), 2);

    // `B-717`: Vektoren liegen nur im Store, `freeze` trägt keine in ein Segment.
    let full_at_2 = a.freeze_at(CommitSeq::from_wire(2)).unwrap();
    assert!(full_at_2.collections[0].vectors.is_empty());
    assert_eq!(full_at_2.collections[0].doc_lengths.len(), 2);

    let full = a.freeze_at(CommitSeq::from_wire(3)).unwrap();
    assert!(full.collections[0].vectors.is_empty());
    let slots: Vec<_> = full.collections[0]
        .doc_lengths
        .iter()
        .map(|d| d.0)
        .collect();
    assert_eq!(slots, vec![ChunkSlot(1)]);
    assert!(a
        .freeze_delta(CommitSeq::from_wire(3), CommitSeq::from_wire(4))
        .is_err());
}

proptest::proptest! {
    #[test]
    fn prop_freeze_at_and_delta_match_vis_table(
        ops in proptest::collection::vec(proptest::bool::ANY, 1..24)
    ) {
        use std::collections::BTreeSet;
        let a = EngineApplier::new();
        let mut next_slot = 0u32;
        let mut live_slots: Vec<u32> = Vec::new();
        let mut seq = 0u64;

        for do_insert in ops {
            seq += 1;
            if do_insert || live_slots.is_empty() {
                let slot = next_slot;
                next_slot += 1;
                a.apply_batch(&batch(seq, put(slot))).unwrap();
                live_slots.push(slot);
            } else {
                let slot = live_slots.remove(0);
                a.apply_batch(&batch(
                    seq,
                    vec![WalOp::Retire {
                        tenant: TenantId::SYSTEM,
                        col: CatalogColId(1),
                        gen: GenerationId(0),
                        slot: ChunkSlot(slot),
                    }],
                ))
                .unwrap();
            }
        }

        let view = a.view(TenantId::SYSTEM, CatalogColId(1)).unwrap();
        for s in 1..=seq {
            let cs = CommitSeq::from_wire(s);
            let frozen = a.freeze_at(cs).unwrap();
            let frozen_slots: BTreeSet<u32> = frozen.collections[0]
                .doc_lengths
                .iter()
                .map(|(slot, _)| slot.as_u32())
                .collect();
            let vis_slots: BTreeSet<u32> = (0..next_slot)
                .filter(|&slot| view.vis.visible(ChunkSlot(slot), cs))
                .collect();
            proptest::prop_assert_eq!(frozen_slots, vis_slots);
        }

        // Für `freeze_delta(a, b)`: neue Segmenteinträge sind genau die in `(a, b]` eingefügten,
        // bei `b` noch sichtbaren Slots — also `freeze_at(b) \ freeze_at(a)` bei reinen
        // Einfügungen bzw. alle in `freeze_at(b)` mit `ins > a`.
        for s_a in 1..seq {
            for s_b in (s_a + 1)..=seq {
                let ca = CommitSeq::from_wire(s_a);
                let cb = CommitSeq::from_wire(s_b);
                let delta = a.freeze_delta(ca, cb).unwrap();
                let delta_slots: BTreeSet<u32> = delta.collections[0]
                    .doc_lengths
                    .iter()
                    .map(|(slot, _)| slot.as_u32())
                    .collect();
                let expected_slots: BTreeSet<u32> = (0..next_slot)
                    .filter(|&slot| {
                        let cs = ChunkSlot(slot);
                        view.vis.visible(cs, cb)
                            && view.vis.ins(cs).is_some_and(|ins| ins > ca)
                    })
                    .collect();
                proptest::prop_assert_eq!(delta_slots, expected_slots);
            }
        }
    }
}

#[test]
fn p4_restore_uses_segment_postings_on_fp_match_and_falls_back_on_mismatch() {
    let a = EngineApplier::new();
    a.apply_batch(&batch(1, put(0))).unwrap();
    let mut frozen = a.freeze_at(CommitSeq::from_wire(1)).unwrap();
    assert_eq!(
        frozen.collections[0].text_analyzer_fp,
        Some(views::current_analyzer_fp())
    );

    // 1. Passender Fingerabdruck: Textsicht wird direkt aus Segmenten wiederhergestellt.
    let restored = EngineApplier::new();
    restored.restore(&frozen).unwrap();
    let v_ok = restored.view(TenantId::SYSTEM, CatalogColId(1)).unwrap();
    assert!(v_ok.state.read().text.is_restored_from_segments());

    // 2. Abweichender oder fehlender Fingerabdruck: erzwingt Rebuild in `load_records`.
    frozen.collections[0].text_analyzer_fp = Some(0xDEAD_BEEF);
    let mismatch = EngineApplier::new();
    mismatch.restore(&frozen).unwrap();
    let v_bad = mismatch.view(TenantId::SYSTEM, CatalogColId(1)).unwrap();
    assert!(!v_bad.state.read().text.is_restored_from_segments());

    frozen.collections[0].text_analyzer_fp = None;
    let legacy = EngineApplier::new();
    legacy.restore(&frozen).unwrap();
    let v_leg = legacy.view(TenantId::SYSTEM, CatalogColId(1)).unwrap();
    assert!(!v_leg.state.read().text.is_restored_from_segments());
}

/// `B-716`: `apply_batches_replay` liefert für `threads ∈ {1, 2, 8}` bitgleiche
/// Ergebnisse wie sequenzielles `apply_batch`.
#[test]
fn apply_batches_replay_bitgleich_threads_1_2_8() {
    use crate::compute_pool::{ComputePool, ComputePoolConfig};
    use contextra_store::record::{ChunkRecord, RecordFlags};

    let tenant = TenantId::SYSTEM;
    let col = CatalogColId(1);
    let gen = GenerationId(0);
    let mut batches = Vec::with_capacity(64);
    for i in 0u32..64 {
        let slot = ChunkSlot(i);
        let rec = ChunkRecord {
            doc_key: DocKey::try_new(format!("doc-{i}").into_bytes()).unwrap(),
            chunk_index: 0,
            section_id: String::new(),
            text: format!(
                "Contextra Retrieval Gedächtnis Dokument {i} mit Determinismus und Suche"
            ),
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(i % 5 == 0, 0),
        };
        let record_bytes = rec.encode().unwrap();
        batches.push(DurableBatch {
            commit_seq: CommitSeq::from_wire(u64::from(i) + 1),
            applied_bytes: 0,
            commit_unix_ms: 0,
            ops: vec![WalOp::PutRecord {
                tenant,
                col,
                gen,
                slot,
                record_bytes: record_bytes.into(),
            }],
        });
    }

    // Sequenzielle Referenz
    let seq_applier = EngineApplier::new();
    for batch in &batches {
        seq_applier.apply_batch(batch).unwrap();
    }
    let seq_seq = seq_applier.applied_seq();
    let seq_view = seq_applier.view(tenant, col).unwrap();
    let seq_visible = seq_view.vis.visible_bitmap(seq_seq, 64);
    let seq_tainted = seq_view.state.read().tainted.clone();
    let (seq_postings, seq_lengths) = seq_view.state.read().text.freeze(|_| true);

    for threads in [1usize, 2, 8] {
        let pool = ComputePool::new(ComputePoolConfig {
            l1_permits: threads,
            l2_permits: threads,
            threads,
            max_waiters_per_class: 16,
        })
        .unwrap();
        let par_applier = EngineApplier::new();
        par_applier
            .apply_batches_replay_with(&batches, |work| {
                pool.par_map(work, |&(batch_idx, op_idx, bytes)| {
                    (batch_idx, op_idx, prepare_put_record(bytes))
                })
            })
            .unwrap();

        assert_eq!(par_applier.applied_seq(), seq_seq, "threads={threads}");
        let par_view = par_applier.view(tenant, col).unwrap();
        assert_eq!(
            par_view.vis.visible_bitmap(seq_seq, 64),
            seq_visible,
            "threads={threads}"
        );
        assert_eq!(
            par_view.state.read().tainted,
            seq_tainted,
            "threads={threads}"
        );
        let (par_postings, par_lengths) = par_view.state.read().text.freeze(|_| true);
        assert_eq!(par_postings, seq_postings, "threads={threads}");
        assert_eq!(par_lengths, seq_lengths, "threads={threads}");
    }
}
