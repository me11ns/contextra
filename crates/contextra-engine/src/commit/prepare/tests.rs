use super::*;
use contextra_store::record::{ManifestSource, RecordFlags};
use contextra_types::{GenerationId, KeyVersion};
use std::collections::BTreeMap;

fn sample_write() -> DocumentWrite {
    DocumentWrite {
        collection: CollectionName::try_new("default").unwrap(),
        doc_key: DocKey::try_new(b"doc".to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s0".into(),
            text: "hallo".into(),
            vector: Some(vec![1.0, 0.0]),
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: "mem://doc".into(),
            mime: "text/plain".into(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: b"fp".to_vec(),
        ingested_at_ms: 100,
    }
}

fn target(name: &CollectionName) -> WriteTarget<'_> {
    WriteTarget {
        tenant: TenantId::SYSTEM,
        col: CatalogColId(1),
        gen: GenerationId(0),
        name,
        dim: 2,
    }
}

#[test]
fn validate_write_rejects_invalid_inputs() {
    let col = CollectionName::try_new("default").unwrap();
    let mut w = sample_write();
    w.chunks.clear();
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    let mut w = sample_write();
    w.acl_labels = (0..=MAX_ACL_LABELS)
        .map(|i| Box::<str>::from(format!("l{i}")))
        .collect();
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    let mut w = sample_write();
    w.source.uri = "bad\0uri".into();
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    let mut w = sample_write();
    w.chunks[0].text = "bad\0text".into();
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    let mut w = sample_write();
    w.chunks[0].vector = Some(vec![1.0]);
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    let mut w = sample_write();
    w.chunks[0].vector = Some(vec![f32::NAN, 0.0]);
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));
}

#[test]
fn write_with_foreign_collection_is_invalid_input() {
    let col = CollectionName::try_new("default").unwrap();
    let mut w = sample_write();
    w.collection = CollectionName::try_new("foreign").unwrap();
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));
}

#[test]
fn write_with_reserved_ctx_metadata_prefix_is_invalid_input() {
    let col = CollectionName::try_new("default").unwrap();
    let mut w = sample_write();
    w.chunks[0].metadata.insert(
        contextra_types::metadata::CTX_RECORD_KIND.to_string(),
        contextra_store::record::MetadataScalar::Int(1),
    );
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));

    // Nicht reservierte Schlüssel (ohne Präfix `_ctx.`) bleiben erlaubt.
    let mut ok_write = sample_write();
    ok_write.chunks[0].metadata.insert(
        "x_ctx.tag".to_string(),
        contextra_store::record::MetadataScalar::Int(1),
    );
    assert!(validate_write(&ok_write, &col, 2).is_ok());
}

#[test]
fn duplicate_chunk_index_is_invalid_input() {
    let col = CollectionName::try_new("default").unwrap();
    let mut w = sample_write();
    let dup = w.chunks[0].clone();
    w.chunks.push(dup);
    assert!(matches!(
        validate_write(&w, &col, 2),
        Err(ContextraError::InvalidInput(_))
    ));
}

#[test]
fn prepare_write_handles_fcw_noop_and_manifest_only() {
    let col = CollectionName::try_new("default").unwrap();
    let mut w = sample_write();
    let encoded: Vec<Vec<u8>> = build_chunk_records(&w.doc_key, &w.chunks)
        .iter()
        .map(|r| r.encode().unwrap())
        .collect();
    let hash = compute_content_hash(&encoded);
    let existing = DocumentManifest {
        content_hash: hash,
        chunk_count: 1,
        chunk_slots: vec![ChunkSlot(1)],
        source: w.source.clone(),
        acl_labels: BTreeSet::new(),
        embedding_fingerprint: w.embedding_fingerprint.clone(),
        ingested_at_ms: 100,
        version: 3,
        gen: GenerationId(0),
    };

    // Absent bei vorhandenem Manifest -> Conflict
    w.expected_version = ExpectedVersion::Absent;
    assert!(matches!(
        prepare_write(target(&col), &w, Some(&existing), false),
        Err(ContextraError::Conflict(_))
    ));

    // Exactly falsch -> Conflict; Exactly auf fehlendem Dokument -> Conflict
    w.expected_version = ExpectedVersion::Exactly(KeyVersion::try_new(2).unwrap());
    assert!(matches!(
        prepare_write(target(&col), &w, Some(&existing), false),
        Err(ContextraError::Conflict(_))
    ));
    assert!(matches!(
        prepare_write(target(&col), &w, None, false),
        Err(ContextraError::Conflict(_))
    ));

    // Unverändert -> NoOp (None)
    w.expected_version = ExpectedVersion::Exactly(KeyVersion::try_new(3).unwrap());
    assert!(prepare_write(target(&col), &w, Some(&existing), false)
        .unwrap()
        .is_none());

    // Nur Metadaten/ACL geändert -> PutManifestOnly
    w.acl_labels = BTreeSet::from([Box::from("team-a")]);
    let prep = prepare_write(target(&col), &w, Some(&existing), false)
        .unwrap()
        .unwrap();
    assert_eq!(prep.next_version, 4);

    // prepare_manifest_without: fremder Slot -> None
    let other = BTreeSet::from([ChunkSlot(99)]);
    assert!(prepare_manifest_without(
        TenantId::SYSTEM,
        CatalogColId(1),
        w.doc_key.clone(),
        &existing,
        &other
    )
    .unwrap()
    .is_none());
}

/// Zwei Chunks ersetzen bei vorhandenem Manifest, danach einen Slot löschen: hält die
/// Manifest-Bytes und die Reihenfolge der Ops fest.
fn replace_and_erase_fixture() -> (DocumentWrite, DocumentManifest, BTreeSet<ChunkSlot>) {
    let mut write = sample_write();
    let mut second = write.chunks[0].clone();
    second.chunk_index = 1;
    second.vector = None;
    write.chunks.push(second);
    write.acl_labels = BTreeSet::from([Box::from("team-a")]);
    let existing = DocumentManifest {
        content_hash: [7; 32],
        chunk_count: 2,
        chunk_slots: vec![ChunkSlot(4), ChunkSlot(5)],
        source: write.source.clone(),
        acl_labels: BTreeSet::new(),
        embedding_fingerprint: write.embedding_fingerprint.clone(),
        ingested_at_ms: 50,
        version: 3,
        gen: GenerationId(0),
    };
    (write, existing, BTreeSet::from([ChunkSlot(4)]))
}

fn replaced(write: &DocumentWrite, content_hash: [u8; 32]) -> StagedDocumentManifest {
    StagedDocumentManifest {
        content_hash,
        chunk_slots: vec![ChunkSlotRef::New(3), ChunkSlotRef::New(4)],
        source: write.source.clone(),
        acl_labels: BTreeSet::from(["team-a".to_string()]),
        embedding_fingerprint: write.embedding_fingerprint.clone(),
        ingested_at_ms: 100,
        version: 4,
    }
}

fn partially_erased(existing: &DocumentManifest) -> StagedDocumentManifest {
    StagedDocumentManifest {
        content_hash: PARTIALLY_ERASED,
        chunk_slots: vec![ChunkSlotRef::Existing(ChunkSlot(5))],
        source: existing.source.clone(),
        acl_labels: BTreeSet::new(),
        embedding_fingerprint: existing.embedding_fingerprint.clone(),
        ingested_at_ms: 50,
        version: 4,
    }
}

fn sealed_bytes(staged: StagedDocumentManifest, sealed_source: &Bytes) -> Bytes {
    let sealed = StagedSealedDocumentManifest {
        content_hash: staged.content_hash,
        chunk_slots: staged.chunk_slots,
        sealed_source: sealed_source.to_vec(),
        pages: staged.source.pages,
        acl_labels: staged.acl_labels,
        embedding_fingerprint: staged.embedding_fingerprint,
        ingested_at_ms: staged.ingested_at_ms,
        version: staged.version,
    };
    Bytes::from(sealed.encode().unwrap())
}

fn put_manifest(doc_key: &DocKey, manifest_bytes: Bytes) -> StagedOp {
    StagedOp::PutManifest {
        tenant: TenantId::SYSTEM,
        col: CatalogColId(1),
        expected_version: Some(3),
        doc_key: doc_key.clone(),
        manifest_bytes,
    }
}

fn retires() -> [StagedOp; 2] {
    [4, 5].map(|slot| StagedOp::Retire {
        tenant: TenantId::SYSTEM,
        col: CatalogColId(1),
        gen: GenerationId(0),
        slot: ChunkSlot(slot),
    })
}

#[test]
fn klartext_ops_sind_bytegleich_festgeschrieben() {
    let name = CollectionName::try_new("default").unwrap();
    let (write, existing, erased) = replace_and_erase_fixture();
    let prepared = prepare_write_with_chunk_offset(target(&name), &write, Some(&existing), true, 3)
        .unwrap()
        .unwrap();
    let records = build_chunk_records(&write.doc_key, &write.chunks);
    let encoded: Vec<Vec<u8>> = records.iter().map(|r| r.encode().unwrap()).collect();
    let hash = compute_content_hash(&encoded);
    let mut expected: Vec<StagedOp> = write
        .chunks
        .iter()
        .zip(encoded)
        .map(|(chunk, bytes)| StagedOp::PutChunk {
            tenant: TenantId::SYSTEM,
            col: CatalogColId(1),
            record_bytes: Bytes::from(bytes),
            vector: chunk.vector.clone().map(|v| (2, v)),
        })
        .collect();
    let manifest = Bytes::from(replaced(&write, hash).encode().unwrap());
    expected.push(put_manifest(&write.doc_key, manifest));
    expected.extend(retires());
    let CommitRequest::SubmitBatch { ops } = prepared.request else {
        panic!("SubmitBatch erwartet");
    };
    assert!(ops == expected);

    let op = prepare_manifest_without(
        TenantId::SYSTEM,
        CatalogColId(1),
        write.doc_key.clone(),
        &existing,
        &erased,
    )
    .unwrap()
    .unwrap();
    let manifest = Bytes::from(partially_erased(&existing).encode().unwrap());
    assert!(op == put_manifest(&write.doc_key, manifest));
}

#[tokio::test]
async fn versiegelte_ops_tragen_nur_umschlaege_in_gleicher_reihenfolge() {
    let dir = tempfile::tempdir().unwrap();
    let storage = contextra_store::LsmStorage::open(contextra_store::LsmConfig {
        path: dir.path().to_path_buf(),
        encryption_passphrase: Some(std::sync::Arc::new(contextra_crypto::SecretString::new(
            "test-passphrase".to_string(),
        ))),
        ..Default::default()
    })
    .await
    .unwrap();
    let (write, existing, erased) = replace_and_erase_fixture();
    storage
        .ensure_document_keys(
            TenantId::SYSTEM,
            CatalogColId(1),
            std::slice::from_ref(&write.doc_key),
        )
        .await
        .unwrap();
    storage
        .with_document_crypto(move |crypto| {
            let (tenant, col) = (TenantId::SYSTEM, CatalogColId(1));
            let name = CollectionName::try_new("default").unwrap();
            let (prepared, pending) = prepare_sealed_write_with_chunk_offset(
                crypto,
                target(&name),
                &write,
                Some(&existing),
                true,
                3,
                usize::MAX,
            )?
            .unwrap();
            let records = build_chunk_records(&write.doc_key, &write.chunks);
            let encoded: Vec<Vec<u8>> = records.iter().map(|r| r.encode().unwrap()).collect();
            let slices: Vec<&[u8]> = encoded.iter().map(Vec::as_slice).collect();
            let hash = crypto.content_hash(tenant, col, &write.doc_key, &slices)?;

            assert_eq!(pending.records.len(), 2);
            assert_eq!(pending.vectors.len(), 1);
            assert_eq!(pending.manifests.len(), 1);
            assert!(pending.records.iter().map(|(_, r)| r).eq(records.iter()));
            assert!(pending
                .records
                .iter()
                .all(|(s, _)| crate::sealed::is_sealed(s)));
            assert_eq!(pending.vectors[0].1, vec![1.0, 0.0]);
            assert_eq!(pending.manifests[0].1, write.source);

            let mut expected: Vec<StagedOp> = pending
                .records
                .iter()
                .enumerate()
                .map(|(i, (sealed, _))| StagedOp::PutSealedChunk {
                    tenant,
                    col,
                    record_bytes: sealed.clone(),
                    vector: (i == 0).then(|| (2, pending.vectors[0].0.clone())),
                })
                .collect();
            let manifest = sealed_bytes(replaced(&write, hash), &pending.manifests[0].0);
            expected.push(put_manifest(&write.doc_key, manifest));
            expected.extend(retires());
            let CommitRequest::SubmitBatch { ops } = prepared.request else {
                panic!("SubmitBatch erwartet");
            };
            assert!(ops == expected);

            let (op, pending) = prepare_sealed_manifest_without(
                crypto,
                tenant,
                col,
                write.doc_key.clone(),
                &existing,
                &erased,
            )?
            .unwrap();
            let manifest = sealed_bytes(partially_erased(&existing), &pending.manifests[0].0);
            assert!(op == put_manifest(&write.doc_key, manifest));
            Ok(())
        })
        .await
        .unwrap();
    storage.close().await.unwrap();
}
