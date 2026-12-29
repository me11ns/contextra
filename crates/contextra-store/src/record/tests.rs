use super::*;
use proptest::prelude::*;

#[test]
fn physical_keys_encode_decode_roundtrip_and_big_endian_order() {
    let t = TenantId::try_new(7).unwrap();
    let c = CatalogColId(3);
    let s1 = ChunkSlot(1);
    let s2 = ChunkSlot(256);

    let g = GenerationId(2);
    let k1 = record_key(t, c, g, s1);
    let k2 = record_key(t, c, g, s2);
    assert!(k1 < k2, "big-endian slot ordering must hold");
    assert!(k1.starts_with(&record_prefix(t, c, g)));
    assert!(!k1.starts_with(&record_prefix(t, c, GenerationId(3))));
    assert_eq!(decode_record_key(&k1), Some((t, c, g, s1)));
    assert_eq!(decode_record_key(&k2), Some((t, c, g, s2)));

    let dk = DocKey::try_new(b"docs/intro.md".to_vec()).unwrap();
    let mk = manifest_key(t, c, &dk);
    assert!(mk.starts_with(&manifest_prefix(t, c)));
    assert_eq!(decode_manifest_key(&mk), Some((t, c, dk)));
}

#[test]
fn vector_key_belongs_to_its_record_for_every_slot_byte_pattern() {
    let t = TenantId::try_new(7).unwrap();
    let (c, g) = (CatalogColId(3), GenerationId(2));
    // Slot-Bytes, die selbst wie Trenner aussehen (`:r::`, `:v::`), dürfen nicht täuschen.
    for raw in [0, 1, 256, u32::MAX, 0x3a72_3a3a, 0x3a76_3a3a, 0x763a_763a] {
        let s = ChunkSlot(raw);
        let (vk, rk) = (vector_key(t, c, g, s), record_key(t, c, g, s));
        assert_eq!(owner_record_key(&vk).as_deref(), Some(rk.as_ref()));
        assert_eq!(decode_vector_key(&vk), Some((t, c, g, s)));
        assert_eq!(decode_record_key(&vk), None);
        assert_eq!(owner_record_key(&rk), None);
        assert!(vk > rk);
    }
    assert_eq!(owner_record_key(b"t:7:c:3:dm:v:abcd"), None);
    assert_eq!(owner_record_key(b"frei:v:abcd"), None);
}

#[test]
fn vector_value_roundtrip_and_rejects_damage() {
    let values = [1.5f32, -0.0, f32::MIN_POSITIVE];
    let bytes = encode_vector(3, &values);
    assert_eq!(bytes.len(), vector_encoded_len(3));
    let mut out = vec![9.0];
    assert_eq!(decode_vector_into(&bytes, &mut out).unwrap(), 3);
    assert_eq!(out, [9.0, 1.5, -0.0, f32::MIN_POSITIVE]);

    let mut trailing = bytes.to_vec();
    trailing.push(0);
    let mut unknown = bytes.to_vec();
    unknown[0] = 2;
    for bad in [&bytes[..bytes.len() - 1], &trailing, &unknown, &[]] {
        assert!(decode_vector_into(bad, &mut out).is_err());
    }
    assert_eq!(out.len(), 4, "Fehler dürfen nichts anhängen");
}

#[test]
fn frame_keys_take_the_generation_from_the_record_of_the_same_slot() {
    use contextra_ports::WalOp;
    let t = TenantId::try_new(7).unwrap();
    let (c, g) = (CatalogColId(3), GenerationId(2));
    let record = |slot| WalOp::PutRecord {
        tenant: t,
        col: c,
        gen: g,
        slot: ChunkSlot(slot),
        record_bytes: Bytes::new(),
    };
    let vector = |slot| WalOp::PutVector {
        tenant: t,
        col: c,
        slot: ChunkSlot(slot),
        dim: 1,
        values: vec![0.0],
    };
    let ops = [record(1), vector(1), record(2), vector(3)];
    let keys: Vec<_> = frame_keys(&ops).map(|(_, key)| key).collect();
    assert_eq!(
        keys,
        [
            Some(record_key(t, c, g, ChunkSlot(1))),
            Some(vector_key(t, c, g, ChunkSlot(1))),
            Some(record_key(t, c, g, ChunkSlot(2))),
            None,
        ]
    );

    let sealed_vec = |slot| WalOp::PutSealedVector {
        tenant: t,
        col: c,
        slot: ChunkSlot(slot),
        dim: 1,
        sealed_bytes: Bytes::from_static(b"\x81abc"),
    };
    let sealed_ops = [record(4), sealed_vec(4), record(5), sealed_vec(6)];
    let sealed_keys: Vec<_> = frame_keys(&sealed_ops).map(|(_, key)| key).collect();
    assert_eq!(
        sealed_keys,
        [
            Some(record_key(t, c, g, ChunkSlot(4))),
            Some(vector_key(t, c, g, ChunkSlot(4))),
            Some(record_key(t, c, g, ChunkSlot(5))),
            None,
        ]
    );

    let drop_op = WalOp::DropCollection { tenant: t, col: c };
    let expected_cat = Bytes::from(crate::catalog_key::CatalogKey::Collection((t, c)).encode());
    assert_eq!(wal_op_key(&drop_op), Some(expected_cat.clone()));
    let drop_keys: Vec<_> = frame_keys(&[drop_op]).map(|(_, k)| k).collect();
    assert_eq!(drop_keys, [Some(expected_cat)]);
}

#[test]
fn staged_sealed_manifest_roundtrip_and_resolve() {
    let t = TenantId::try_new(3).unwrap();
    let c = CatalogColId(2);
    let g = GenerationId(4);
    let staged = StagedSealedDocumentManifest {
        content_hash: [0xCD; 32],
        chunk_slots: vec![ChunkSlotRef::Existing(ChunkSlot(7)), ChunkSlotRef::New(0)],
        sealed_source: b"sealed-envelope-bytes".to_vec(),
        pages: 5,
        acl_labels: BTreeSet::from(["team".to_string()]),
        embedding_fingerprint: b"fp-v2".to_vec(),
        ingested_at_ms: 42,
        version: 9,
    };
    let encoded = staged.encode().unwrap();
    assert_eq!(encoded[0], STAGED_SEALED_MANIFEST_VERSION);
    let decoded = StagedSealedDocumentManifest::decode(&encoded).unwrap();
    assert_eq!(decoded, staged);

    let resolved = decoded.resolve(t, c, g, &[(t, c, ChunkSlot(12))]).unwrap();
    assert_eq!(resolved.chunk_slots, vec![ChunkSlot(7), ChunkSlot(12)]);
    assert_eq!(resolved.gen, g);
    assert_eq!(resolved.sealed_source, b"sealed-envelope-bytes");
    let resolved_bytes = resolved.encode().unwrap();
    assert_eq!(resolved_bytes[0], SEALED_MANIFEST_VERSION);
    assert_eq!(
        SealedDocumentManifest::decode(&resolved_bytes).unwrap(),
        resolved
    );
}

#[test]
fn chunk_record_canonical_roundtrip_and_reuse_predicates() {
    let dk = DocKey::try_new(b"doc-1".to_vec()).unwrap();
    let mut meta = BTreeMap::new();
    meta.insert("zeta".into(), MetadataScalar::Int(42));
    meta.insert("alpha".into(), MetadataScalar::Str("m1".into()));

    let rec = ChunkRecord {
        doc_key: dk.clone(),
        chunk_index: 0,
        section_id: "sec-a".into(),
        flags: RecordFlags::new(true, 3),
        metadata: meta,
        text: "hello world".into(),
    };
    let encoded = rec.encode().unwrap();
    assert_eq!(ChunkRecord::decode(&encoded).unwrap(), rec);

    // Identisch -> Reuse erlaubt, wenn has_vector && gleicher Fingerprint.
    assert!(can_reuse_slot(&encoded, &rec, b"fp1", b"fp1", true).unwrap());
    assert!(!can_reuse_slot(&encoded, &rec, b"fp1", b"fp1", false).unwrap());
    assert!(!can_reuse_slot(&encoded, &rec, b"fp1", b"fp2", true).unwrap());

    // Jede Änderung am ChunkRecord (Index, Metadaten, Flags, Taint, Section, Text) bricht Reuse (D-88).
    let mut shifted = rec.clone();
    shifted.chunk_index = 1;
    assert!(!can_reuse_slot(&encoded, &shifted, b"fp1", b"fp1", true).unwrap());

    let mut meta_changed = rec.clone();
    meta_changed
        .metadata
        .insert("alpha".into(), MetadataScalar::Str("m2".into()));
    assert!(!can_reuse_slot(&encoded, &meta_changed, b"fp1", b"fp1", true).unwrap());

    let mut detector_updated = rec.clone();
    detector_updated.flags.detector_version = 4;
    assert!(!can_reuse_slot(&encoded, &detector_updated, b"fp1", b"fp1", true).unwrap());
}

#[test]
fn document_manifest_roundtrip_and_acl_upsert_classification() {
    let hash = [0xABu8; 32];
    let src = ManifestSource {
        uri: "file:///a.md".into(),
        mime: "text/markdown".into(),
        pages: 2,
    };
    let acl1 = BTreeSet::from(["eng".to_string()]);
    let acl2 = BTreeSet::from(["eng".to_string(), "sec".to_string()]);
    let manifest = DocumentManifest {
        content_hash: hash,
        chunk_count: 2,
        chunk_slots: vec![ChunkSlot(10), ChunkSlot(11)],
        gen: GenerationId::INITIAL,
        source: src.clone(),
        acl_labels: acl1.clone(),
        embedding_fingerprint: b"fp-v1".to_vec(),
        ingested_at_ms: 1_700_000_000_000,
        version: 5,
    };
    let encoded = manifest.encode().unwrap();
    assert_eq!(DocumentManifest::decode(&encoded).unwrap(), manifest);

    assert_eq!(
        manifest.classify_upsert(hash, b"fp-v1", &src, &acl1),
        UpsertPlan::NoOp {
            existing_version: 5
        }
    );
    // Nur ACL geändert -> PutManifestOnly (D-88 Nr. 5)
    assert_eq!(
        manifest.classify_upsert(hash, b"fp-v1", &src, &acl2),
        UpsertPlan::PutManifestOnly
    );
    // Fingerprint geändert -> ReplaceChunks
    assert_eq!(
        manifest.classify_upsert(hash, b"fp-v2", &src, &acl1),
        UpsertPlan::ReplaceChunks
    );
}

#[test]
fn document_manifest_decode_lehnt_ueberhoehten_chunk_count_vor_allokation_ab() {
    let mut buf = Vec::with_capacity(37);
    buf.push(DOC_MANIFEST_VERSION);
    buf.extend_from_slice(&[0u8; 32]);
    buf.extend_from_slice(&(MAX_CODED_FIELD_LEN as u32).to_le_bytes());

    let err = DocumentManifest::decode(&buf).unwrap_err();
    assert!(
        matches!(
            &err,
            ContextraError::Serialization(msg)
                if msg.contains("MAX_CODED_FIELD_LEN") || msg.contains("sanity limit")
        ),
        "chunk_count muss vor Allokation gegen Input-Bytes/Limit geprüft werden, war: {err:?}"
    );
}

proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: if cfg!(miri) { 8 } else { 256 },
        // `None` statt `Off`: Off ruft beim Laden noch `getcwd` (Miri-Isolation).
        failure_persistence: if cfg!(miri) { None } else { proptest::test_runner::Config::default().failure_persistence },
        ..proptest::test_runner::Config::default()
    })]
    #[test]
    fn prop_chunk_record_reuse_only_on_byte_equality(
        idx1 in 0u32..100,
        idx2 in 0u32..100,
        taint1 in any::<bool>(),
        taint2 in any::<bool>(),
        det1 in any::<u8>(),
        det2 in any::<u8>(),
        m1 in "[a-z]{1,8}",
        m2 in "[a-z]{1,8}",
        text1 in "[a-zA-Z0-9 ]{1,32}",
        text2 in "[a-zA-Z0-9 ]{1,32}",
        has_vec in any::<bool>(),
        same_fp in any::<bool>(),
    ) {
        let dk = DocKey::try_new(b"doc-prop".to_vec()).unwrap();
        let mut map1 = BTreeMap::new();
        map1.insert("k".into(), MetadataScalar::Str(m1));
        let mut map2 = BTreeMap::new();
        map2.insert("k".into(), MetadataScalar::Str(m2));
        let r1 = ChunkRecord {
            doc_key: dk.clone(),
            chunk_index: idx1,
            section_id: "s".into(),
            flags: RecordFlags::new(taint1, det1),
            metadata: map1,
            text: text1,
        };
        let r2 = ChunkRecord {
            doc_key: dk,
            chunk_index: idx2,
            section_id: "s".into(),
            flags: RecordFlags::new(taint2, det2),
            metadata: map2,
            text: text2,
        };
        let b1 = r1.encode().unwrap();
        let fp2 = if same_fp { b"fp1".as_slice() } else { b"fp2".as_slice() };
        let reused = can_reuse_slot(&b1, &r2, b"fp1", fp2, has_vec).unwrap();
        prop_assert_eq!(reused, has_vec && same_fp && r1 == r2);
    }
}
