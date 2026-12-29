use super::*;
use crate::catalog::key;

const SEQ: CommitSeq = CommitSeq::from_wire(1);

/// Stand, den das Öffnen aus den Katalogzeilen bildet.
fn reloaded(s: &CatalogState) -> CatalogState {
    let mut back = CatalogState::default();
    for row in s.clone().take_changed_rows().unwrap() {
        if let Some(value) = row.value {
            if let Some(tenant) = key::decode_next_col_id_key(&row.key) {
                let next_id = key::decode_next_col_id(&value).unwrap();
                back.insert_next_col_id(tenant, next_id);
            } else {
                back.insert_row(CatalogRow::decode(&row.key, &value).unwrap())
                    .unwrap();
            }
        }
    }
    back
}

fn t() -> TenantId {
    TenantId(1)
}

fn created() -> CatalogState {
    let mut s = CatalogState::default();
    let name = CollectionName::try_new("docs").unwrap();
    s.apply_batch(SEQ, &[catalog_put(t(), &name, CatalogColId(1))])
        .unwrap();
    s
}

#[test]
fn slot_ops_of_other_generation_rejected() {
    let mut s = created();
    for gen in [GenerationId(1), GenerationId(7)] {
        let put = WalOp::PutRecord {
            tenant: t(),
            col: CatalogColId(1),
            gen,
            slot: ChunkSlot(0),
            record_bytes: Bytes::new(),
        };
        assert!(s.apply_batch(SEQ, &[put]).is_err(), "{gen:?}");
    }
    let ok = WalOp::PutRecord {
        tenant: t(),
        col: CatalogColId(1),
        gen: GenerationId::INITIAL,
        slot: ChunkSlot(0),
        record_bytes: Bytes::new(),
    };
    s.apply_batch(SEQ, &[ok]).unwrap();
    let stale_retire = WalOp::Retire {
        tenant: t(),
        col: CatalogColId(1),
        gen: GenerationId(1),
        slot: ChunkSlot(0),
    };
    assert!(s.apply_batch(SEQ, &[stale_retire]).is_err());
}

#[test]
fn failed_batch_rolls_back_everything() {
    let mut s = created();
    let before = s.clone();
    let ops = [
        WalOp::PutRecord {
            tenant: t(),
            col: CatalogColId(1),
            gen: GenerationId::INITIAL,
            slot: ChunkSlot(0),
            record_bytes: Bytes::new(),
        },
        WalOp::Retire {
            tenant: t(),
            col: CatalogColId(1),
            gen: GenerationId::INITIAL,
            slot: ChunkSlot(5),
        },
    ];
    assert!(s.apply_batch(SEQ, &ops).is_err());
    assert_eq!(s, before);
}

#[test]
fn snapshot_roundtrip() {
    let mut s = created();
    s.apply_batch(
        SEQ,
        &[
            WalOp::KvPut {
                key: fingerprint_key(t(), CatalogColId(1)),
                value: Bytes::from_static(&[3, 0, 0, 0, 9]),
            },
            WalOp::PutRecord {
                tenant: t(),
                col: CatalogColId(1),
                gen: GenerationId::INITIAL,
                slot: ChunkSlot(0),
                record_bytes: Bytes::new(),
            },
            WalOp::Retire {
                tenant: t(),
                col: CatalogColId(1),
                gen: GenerationId::INITIAL,
                slot: ChunkSlot(0),
            },
            WalOp::PutManifest {
                tenant: t(),
                col: CatalogColId(1),
                expected_version: None,
                doc_key: DocKey::try_new(b"d".to_vec()).unwrap(),
                manifest_bytes: Bytes::new(),
            },
        ],
    )
    .unwrap();
    assert_eq!(reloaded(&s), s);
}

fn real_manifest(gen: GenerationId, slots: &[u32]) -> Bytes {
    let m = crate::record::DocumentManifest {
        content_hash: [1; 32],
        chunk_count: slots.len() as u32,
        chunk_slots: slots.iter().map(|s| ChunkSlot(*s)).collect(),
        gen,
        source: crate::record::ManifestSource {
            uri: "file:///d".to_owned(),
            mime: "text/plain".to_owned(),
            pages: 1,
        },
        acl_labels: Default::default(),
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
        version: 1,
    };
    Bytes::from(m.encode().unwrap())
}

fn put_manifest(slots: &[u32], expected: Option<u64>) -> WalOp {
    WalOp::PutManifest {
        tenant: t(),
        col: CatalogColId(1),
        expected_version: expected,
        doc_key: DocKey::try_new(b"d".to_vec()).unwrap(),
        manifest_bytes: real_manifest(GenerationId::INITIAL, slots),
    }
}

fn dk() -> DocKey {
    DocKey::try_new(b"d".to_vec()).unwrap()
}

/// B-20: Nach `delete` kennt der Katalog die Slots der Quelle weiterhin (Retired).
#[test]
fn delete_keeps_source_slots_as_retired() {
    let mut s = created();
    s.apply_batch(SEQ, &[put_manifest(&[0, 1], None)]).unwrap();
    let rec = s.source(t(), CatalogColId(1), &dk()).unwrap();
    assert_eq!(rec.state, SourceState::Active);
    s.apply_batch(
        SEQ,
        &[WalOp::KvDelete {
            key: manifest_key(t(), CatalogColId(1), &dk()),
        }],
    )
    .unwrap();
    let rec = s.source(t(), CatalogColId(1), &dk()).unwrap();
    assert_eq!(rec.state, SourceState::Retired);
    assert_eq!(rec.slots, BTreeSet::from([ChunkSlot(0), ChunkSlot(1)]));
    assert_eq!(rec.version, 1);
}

/// B-20: Slots früherer Manifestversionen bleiben bis `Purged` erhalten.
#[test]
fn slots_accumulate_across_versions_until_purged() {
    let mut s = created();
    s.apply_batch(SEQ, &[put_manifest(&[0], None)]).unwrap();
    s.apply_batch(SEQ, &[put_manifest(&[1], Some(1))]).unwrap();
    s.apply_batch(
        SEQ,
        &[WalOp::KvDelete {
            key: manifest_key(t(), CatalogColId(1), &dk()),
        }],
    )
    .unwrap();
    let rec = s.source(t(), CatalogColId(1), &dk()).unwrap();
    assert_eq!(rec.slots, BTreeSet::from([ChunkSlot(0), ChunkSlot(1)]));
    s.mark_purged(t(), CatalogColId(1), &dk()).unwrap();
    assert_eq!(s.source(t(), CatalogColId(1), &dk()), None);
    assert_eq!(
        s.next_version(t(), CatalogColId(1), &dk()),
        3,
        "ABA-Schutz: neue Dokumente beginnen über version_floor"
    );
}

#[test]
fn active_source_cannot_be_marked_purged() {
    let mut s = created();
    s.apply_batch(SEQ, &[put_manifest(&[0], None)]).unwrap();
    assert!(s.mark_purged(t(), CatalogColId(1), &dk()).is_err());
    // Unbekannt heißt schon entfernt.
    s.mark_purged(
        t(),
        CatalogColId(1),
        &DocKey::try_new(b"x".to_vec()).unwrap(),
    )
    .unwrap();
}

fn deleted_after(versions: u64) -> CatalogState {
    let mut s = created();
    s.apply_batch(SEQ, &[put_manifest(&[0], None)]).unwrap();
    for v in 1..versions {
        s.apply_batch(SEQ, &[put_manifest(&[v as u32], Some(v))])
            .unwrap();
    }
    s.apply_batch(
        SEQ,
        &[WalOp::KvDelete {
            key: manifest_key(t(), CatalogColId(1), &dk()),
        }],
    )
    .unwrap();
    s
}

/// `B-554`: Nur ausgeblendete Quellen des Auftrags verschwinden, samt Schlüssel.
#[test]
fn forget_hidden_sources_drops_key_and_raises_floor() {
    let mut s = deleted_after(3);
    let wanted = manifest_key(t(), CatalogColId(1), &dk());
    s.forget_hidden_sources(|_| false);
    assert!(s.source(t(), CatalogColId(1), &dk()).is_some());
    s.forget_hidden_sources(|key| key == wanted.as_ref());
    assert_eq!(s.source(t(), CatalogColId(1), &dk()), None);
    assert_eq!(s.col(t(), CatalogColId(1)).unwrap().version_floor, 3);
    let back = reloaded(&s);
    assert_eq!(back, s);
    assert_eq!(back.next_version(t(), CatalogColId(1), &dk()), 4);

    let mut live = created();
    live.apply_batch(SEQ, &[put_manifest(&[0], None)]).unwrap();
    live.forget_hidden_sources(|_| true);
    assert!(live.source(t(), CatalogColId(1), &dk()).is_some());
}

/// Replay mit altem Snapshot: Die Quelle ist noch bekannt, das Manifest nennt aber die
/// bei der Zulassung vergebene höhere Version.
#[test]
fn replay_follows_version_of_manifest() {
    let mut s = deleted_after(1);
    let mut manifest =
        crate::record::DocumentManifest::decode(&real_manifest(GenerationId::INITIAL, &[5]))
            .unwrap();
    manifest.version = 9;
    s.apply_batch(
        SEQ,
        &[WalOp::PutManifest {
            tenant: t(),
            col: CatalogColId(1),
            expected_version: None,
            doc_key: dk(),
            manifest_bytes: Bytes::from(manifest.encode().unwrap()),
        }],
    )
    .unwrap();
    assert_eq!(s.source(t(), CatalogColId(1), &dk()).unwrap().version, 9);
}

#[test]
fn source_snapshot_roundtrip_keeps_slots_and_state() {
    let mut s = created();
    s.apply_batch(SEQ, &[put_manifest(&[3, 4], None)]).unwrap();
    s.apply_batch(
        SEQ,
        &[WalOp::KvDelete {
            key: manifest_key(t(), CatalogColId(1), &dk()),
        }],
    )
    .unwrap();
    let back = reloaded(&s);
    assert_eq!(back, s);
    assert_eq!(
        back.source(t(), CatalogColId(1), &dk()).unwrap().state,
        SourceState::Retired
    );
}

/// Ein Manifest mit Versionsbyte, das nicht dekodiert, lehnt den Batch ab (fail-closed).
#[test]
fn corrupt_versioned_manifest_rejected() {
    let mut s = created();
    let bad = WalOp::PutManifest {
        tenant: t(),
        col: CatalogColId(1),
        expected_version: None,
        doc_key: dk(),
        manifest_bytes: Bytes::from_static(&[1, 0xFF]),
    };
    assert!(s.apply_batch(SEQ, &[bad]).is_err());
    assert!(s.source(t(), CatalogColId(1), &dk()).is_none());
}

#[test]
fn is_generation_key_matches_only_gen_keys() {
    assert!(is_generation_key(&generation_key(t(), CatalogColId(1))));
    assert!(is_generation_key(b"t:42:c:7:gen"));
    assert!(!is_generation_key(&fingerprint_key(t(), CatalogColId(1))));
    assert!(!is_generation_key(&manifest_key(
        t(),
        CatalogColId(1),
        &dk()
    )));
    assert!(!is_generation_key(b"t:1:c:1:g:0:r:\x00\x00\x00\x00"));
    assert!(!is_generation_key(b"t:1:c:1:gen:extra"));
    assert!(!is_generation_key(b""));
}

#[test]
fn active_generations_tracks_cutover_seq_and_rolls_back() {
    let mut s = created();
    let col = CatalogColId(1);
    assert_eq!(s.cutover_seq(t(), col), CommitSeq::ZERO);
    assert_eq!(
        s.active_generations().get(&(t(), col)),
        Some(&(GenerationId::INITIAL, CommitSeq::ZERO))
    );

    let cutover_seq = CommitSeq::from_wire(17);
    s.apply_batch(
        cutover_seq,
        &[WalOp::KvPut {
            key: generation_key(t(), col),
            value: generation_value(GenerationId(1), 2),
        }],
    )
    .unwrap();
    assert_eq!(s.cutover_seq(t(), col), cutover_seq);
    assert_eq!(
        s.active_generations().get(&(t(), col)),
        Some(&(GenerationId(1), cutover_seq))
    );

    let shared: ActiveGenerations = Arc::new(parking_lot::RwLock::new(BTreeMap::new()));
    sync_active_generations(&shared, s.active_generations());
    assert_eq!(
        shared.read().get(&(t(), col)),
        Some(&(GenerationId(1), cutover_seq))
    );

    // Fehlgeschlagener Folge-Batch rollt auch `cutover_seq` zurück.
    let bad_ops = [
        WalOp::KvPut {
            key: generation_key(t(), col),
            value: generation_value(GenerationId(2), 0),
        },
        WalOp::Retire {
            tenant: t(),
            col,
            gen: GenerationId(2),
            slot: ChunkSlot(99),
        },
    ];
    assert!(s.apply_batch(CommitSeq::from_wire(25), &bad_ops).is_err());
    assert_eq!(s.cutover_seq(t(), col), cutover_seq);
    assert_eq!(
        s.active_generations().get(&(t(), col)),
        Some(&(GenerationId(1), cutover_seq))
    );

    // Geladener Katalog übernimmt `applied_seq` konservativ für `gen > 0`.
    let mut back = reloaded(&s);
    assert_eq!(back.cutover_seq(t(), col), CommitSeq::ZERO);
    let applied = CommitSeq::from_wire(30);
    back.init_loaded_cutover_seqs(applied);
    assert_eq!(back.cutover_seq(t(), col), applied);
    assert_eq!(
        back.active_generations().get(&(t(), col)),
        Some(&(GenerationId(1), applied))
    );
}

#[test]
fn drop_collection_clears_state_keeps_next_col_id_and_emits_tombstone() {
    let mut s = created();
    let col = CatalogColId(1);
    let name = CollectionName::try_new("docs").unwrap();
    s.apply_batch(
        SEQ,
        &[
            WalOp::PutRecord {
                tenant: t(),
                col,
                gen: GenerationId::INITIAL,
                slot: ChunkSlot(0),
                record_bytes: Bytes::new(),
            },
            WalOp::Retire {
                tenant: t(),
                col,
                gen: GenerationId::INITIAL,
                slot: ChunkSlot(0),
            },
            put_manifest(&[0], None),
        ],
    )
    .unwrap();
    assert_eq!(s.next_col_id(t()).unwrap(), CatalogColId(2));

    // Fehlgeschlagener Batch nach DropCollection rollt vollständig zurück.
    let before = s.clone();
    let bad_batch = [
        WalOp::DropCollection { tenant: t(), col },
        WalOp::Retire {
            tenant: t(),
            col,
            gen: GenerationId::INITIAL,
            slot: ChunkSlot(0),
        },
    ];
    assert!(s.apply_batch(CommitSeq::from_wire(2), &bad_batch).is_err());
    assert_eq!(s, before);

    // Atomarer Drop entfernt Name, ColMeta, Docs, Retired, behält aber `next_col_ids`.
    let drop_seq = CommitSeq::from_wire(3);
    s.apply_batch(
        drop_seq,
        &[
            WalOp::DropCollection { tenant: t(), col },
            WalOp::KvDelete {
                key: catalog_key(t(), name.as_str()),
            },
        ],
    )
    .unwrap();
    assert_eq!(s.col_id(t(), &name), None);
    assert!(s.col(t(), col).is_none());
    assert!(s.source(t(), col, &dk()).is_none());
    assert_eq!(s.retired_seq(t(), col, ChunkSlot(0)), None);
    assert_eq!(s.next_col_id(t()).unwrap(), CatalogColId(2));

    // Schreibzugriff auf die alte Collection-ID scheitert mit NotFound.
    let stale_put = WalOp::PutRecord {
        tenant: t(),
        col,
        gen: GenerationId::INITIAL,
        slot: ChunkSlot(1),
        record_bytes: Bytes::new(),
    };
    assert!(matches!(
        s.apply_batch(CommitSeq::from_wire(4), &[stale_put]),
        Err(ContextraError::NotFound(_))
    ));

    // `take_changed_rows` liefert einen Grabstein (`None`) für `0x02 | t | col`.
    let rows = s.take_changed_rows().unwrap();
    let col_row_key = CatalogKey::Collection((t(), col)).encode();
    let col_row = rows.iter().find(|r| r.key == col_row_key).unwrap();
    assert_eq!(col_row.value, None);
    assert_eq!(col_row.seq, drop_seq);

    // Neuanlage gleichen Namens bekommt `col_id = 2` (kein ABA).
    let new_id = s.next_col_id(t()).unwrap();
    assert_eq!(new_id, CatalogColId(2));
    s.apply_batch(CommitSeq::from_wire(5), &[catalog_put(t(), &name, new_id)])
        .unwrap();
    assert_eq!(s.col_id(t(), &name), Some(CatalogColId(2)));
}

#[test]
fn unknown_collection_rejected_without_state_change() {
    let mut s = created();
    let before = s.clone();
    let missing = CatalogColId(99);
    let ops = [
        WalOp::PutRecord {
            tenant: t(),
            col: missing,
            gen: GenerationId::INITIAL,
            slot: ChunkSlot(0),
            record_bytes: Bytes::new(),
        },
        WalOp::PutVector {
            tenant: t(),
            col: missing,
            slot: ChunkSlot(0),
            dim: 3,
            values: vec![1.0, 2.0, 3.0],
        },
        WalOp::PutSealedVector {
            tenant: t(),
            col: missing,
            slot: ChunkSlot(0),
            dim: 3,
            sealed_bytes: Bytes::from_static(&[0x81, 0x00]),
        },
        WalOp::Retire {
            tenant: t(),
            col: missing,
            gen: GenerationId::INITIAL,
            slot: ChunkSlot(0),
        },
        WalOp::PutManifest {
            tenant: t(),
            col: missing,
            expected_version: None,
            doc_key: dk(),
            manifest_bytes: Bytes::new(),
        },
        WalOp::DropCollection {
            tenant: t(),
            col: missing,
        },
    ];
    for op in ops {
        assert!(
            matches!(s.apply_batch(SEQ, &[op]), Err(ContextraError::NotFound(_))),
            "erwartet NotFound für unbekannte Collection"
        );
        assert_eq!(s, before);
    }
}

#[test]
fn put_vector_and_sealed_vector_validate_dim_and_slot() {
    let mut s = created();
    let col = CatalogColId(1);
    s.apply_batch(
        SEQ,
        &[
            WalOp::KvPut {
                key: fingerprint_key(t(), col),
                value: Bytes::from_static(&[3, 0, 0, 0, 9]),
            },
            WalOp::PutRecord {
                tenant: t(),
                col,
                gen: GenerationId::INITIAL,
                slot: ChunkSlot(0),
                record_bytes: Bytes::new(),
            },
        ],
    )
    .unwrap();

    s.apply_batch(
        SEQ,
        &[WalOp::PutVector {
            tenant: t(),
            col,
            slot: ChunkSlot(0),
            dim: 3,
            values: vec![1.0, 2.0, 3.0],
        }],
    )
    .unwrap();

    // Dimensions- und Längenfehler werden abgewiesen.
    assert!(matches!(
        s.apply_batch(
            SEQ,
            &[WalOp::PutVector {
                tenant: t(),
                col,
                slot: ChunkSlot(0),
                dim: 2,
                values: vec![1.0, 2.0],
            }]
        ),
        Err(ContextraError::EmbeddingDimensionMismatch {
            expected: 3,
            got: 2
        })
    ));
    assert!(matches!(
        s.apply_batch(
            SEQ,
            &[WalOp::PutVector {
                tenant: t(),
                col,
                slot: ChunkSlot(0),
                dim: 3,
                values: vec![1.0, 2.0],
            }]
        ),
        Err(ContextraError::EmbeddingDimensionMismatch {
            expected: 3,
            got: 2
        })
    ));

    // Nicht allozierter Slot wird abgewiesen.
    assert!(s
        .apply_batch(
            SEQ,
            &[WalOp::PutVector {
                tenant: t(),
                col,
                slot: ChunkSlot(1),
                dim: 3,
                values: vec![1.0, 2.0, 3.0],
            }]
        )
        .is_err());

    // Versiegelter Vektor: falsche Dimension, nicht allozierter Slot und kaputtes Format.
    assert!(matches!(
        s.apply_batch(
            SEQ,
            &[WalOp::PutSealedVector {
                tenant: t(),
                col,
                slot: ChunkSlot(0),
                dim: 4,
                sealed_bytes: Bytes::from_static(&[0x81, 0x00]),
            }]
        ),
        Err(ContextraError::EmbeddingDimensionMismatch {
            expected: 3,
            got: 4
        })
    ));
    assert!(s
        .apply_batch(
            SEQ,
            &[WalOp::PutSealedVector {
                tenant: t(),
                col,
                slot: ChunkSlot(1),
                dim: 3,
                sealed_bytes: Bytes::from_static(&[0x81, 0x00]),
            }]
        )
        .is_err());
    assert!(s
        .apply_batch(
            SEQ,
            &[WalOp::PutSealedVector {
                tenant: t(),
                col,
                slot: ChunkSlot(0),
                dim: 3,
                sealed_bytes: Bytes::from_static(&[0x00, 0xFF]),
            }]
        )
        .is_err());
}

#[test]
fn duplicate_manifest_op_in_batch_and_idempotent_catalog_put() {
    let mut s = created();
    let name = CollectionName::try_new("docs").unwrap();
    let before = s.clone();

    // Identisches catalog_put ist idempotent; abweichende ID wird abgewiesen.
    s.apply_batch(SEQ, &[catalog_put(t(), &name, CatalogColId(1))])
        .unwrap();
    assert_eq!(s, before);
    assert!(s
        .apply_batch(SEQ, &[catalog_put(t(), &name, CatalogColId(2))])
        .is_err());
    assert_eq!(s, before);

    // Zwei Manifest-Operationen auf demselben Dokument in einem Batch werden zurückgerollt.
    let dup_batch = [
        put_manifest(&[0], None),
        manifest_delete(t(), CatalogColId(1), &dk()),
    ];
    assert!(s.apply_batch(SEQ, &dup_batch).is_err());
    assert_eq!(s, before);

    // FCW-Konflikt bei falscher `expected_version`.
    s.apply_batch(SEQ, &[put_manifest(&[0], None)]).unwrap();
    assert!(matches!(
        s.apply_batch(SEQ, &[put_manifest(&[1], Some(99))]),
        Err(ContextraError::Conflict(_))
    ));
}

/// `B-566`: Die persistente `0x01 | 0x0002`-Hochwassermarke verhindert die Wiederverwendung
/// einer `CatalogColId` auch dann, wenn nach `DropCollection` + Purge keine einzige
/// `0x02`/`0x03`/`0x06`-Zeile mehr vorhanden ist.
///
/// Rot-Probe: Ohne die `0x01 | 0x0002`-Zeile liefert ein frischer `CatalogState::default()`
/// wieder `CatalogColId(1)` (die gelöschte ID).
#[test]
fn next_col_id_hwm_survives_drop_and_reload_without_col_rows() {
    let mut s = created();
    let col = CatalogColId(1);
    let name = CollectionName::try_new("docs").unwrap();
    s.apply_batch(
        CommitSeq::from_wire(2),
        &[
            WalOp::DropCollection { tenant: t(), col },
            WalOp::KvDelete {
                key: catalog_key(t(), name.as_str()),
            },
        ],
    )
    .unwrap();

    let rows = s.take_changed_rows().unwrap();
    let hwm_key = key::next_col_id_key(t());
    assert!(key::is_reserved(&hwm_key));
    assert_eq!(key::catalog_owner(&hwm_key), None);
    assert_eq!(key::decode_next_col_id_key(&hwm_key), Some(t()));
    assert!(key::decode_next_col_id(&[1, 2, 3]).is_err());

    let hwm_row = rows
        .iter()
        .find(|r| r.key == hwm_key)
        .expect("0x01|0x0002-Hochwassermarkenzeile muss emittiert werden");
    let hwm_val = hwm_row.value.as_ref().expect("kein Grabstein für HWM");
    assert_eq!(key::decode_next_col_id(hwm_val).unwrap(), 2);

    // Rot-Probe: Ohne persistierte HWM und ohne `0x02`/`0x03`/`0x06`-Zeilen würde `col_id = 1`
    // wiederverwendet werden.
    let without_hwm = CatalogState::default();
    assert_eq!(without_hwm.next_col_id(t()).unwrap(), CatalogColId(1));

    // Mit nur der `0x01 | 0x0002`-Zeile (ohne jede `0x02`/`0x03`/`0x06`-Zeile!) bleibt die
    // nächste ID strikt höher als die gelöschte ID `1`.
    let mut reloaded_only_hwm = CatalogState::default();
    let tenant = key::decode_next_col_id_key(&hwm_row.key).unwrap();
    let next_id = key::decode_next_col_id(hwm_val).unwrap();
    reloaded_only_hwm.insert_next_col_id(tenant, next_id);
    assert_eq!(reloaded_only_hwm.next_col_id(t()).unwrap(), CatalogColId(2));

    // Ein niedrigerer Wert darf die Hochwassermarke niemals absenken.
    reloaded_only_hwm.insert_next_col_id(t(), 1);
    assert_eq!(reloaded_only_hwm.next_col_id(t()).unwrap(), CatalogColId(2));

    // Abwärtskompatibilität: Älterer Store nur mit `0x02`-Zeile (ohne `0x01 | 0x0002`)
    // öffnet normal und hebt `next_col_id` auf `max_col + 1`.
    let mut legacy = CatalogState::default();
    legacy
        .insert_row(CatalogRow::Collection(
            (t(), CatalogColId(5)),
            CollectionRow {
                name,
                meta: ColMeta::default(),
            },
        ))
        .unwrap();
    assert_eq!(legacy.next_col_id(t()).unwrap(), CatalogColId(6));
}
