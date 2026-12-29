use super::*;
use crate::lsm::LsmConfig;
use crate::record::RecordFlags;

/// Ein Datensatz von `a`, unter dem DEK von `b` versiegelt: Der Umschlag selbst ist gültig,
/// nur der Kennungsvergleich nach dem Öffnen lehnt ihn ab.
#[tokio::test]
async fn record_unter_fremdem_dokument_dek_wird_abgelehnt() {
    let (tenant, col) = (TenantId(1), CatalogColId(1));
    let a = DocKey::try_new(b"a".to_vec()).unwrap();
    let b = DocKey::try_new(b"b".to_vec()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = LsmStorage::open(LsmConfig {
        path: tmp.path().to_path_buf(),
        encryption_passphrase: Some(std::sync::Arc::new(contextra_crypto::SecretString::new(
            "p".to_string(),
        ))),
        ..Default::default()
    })
    .await
    .unwrap();
    store
        .ensure_document_keys(tenant, col, &[a.clone(), b.clone()])
        .await
        .unwrap();
    let record = ChunkRecord {
        doc_key: a,
        chunk_index: 0,
        section_id: String::new(),
        flags: RecordFlags::new(false, 1),
        metadata: Default::default(),
        text: "t".into(),
    };
    let result = store
        .with_document_crypto(move |c| {
            let other = c.id(tenant, col, &b);
            let envelope = c.seal(other, KIND_CHUNK, tenant, col, &record.encode()?)?;
            c.open_record(tenant, col, &record::encode_sealed_value(&envelope))
        })
        .await;
    assert!(
        matches!(result, Err(ContextraError::Crypto(_))),
        "{result:?}"
    );
    store.close().await.unwrap();
}

/// Im Sammelöffnen reißt ein unter fremdem Dokument-DEK gültig versiegelter Datensatz
/// (falscher `doc_key` im Klartext) die gültigen Nachbarn nicht mit.
#[tokio::test]
async fn open_records_lehnt_fremden_doc_key_unter_gueltigem_dek_isoliert_ab() {
    let (tenant, col) = (TenantId(1), CatalogColId(1));
    let a = DocKey::try_new(b"a".to_vec()).unwrap();
    let b = DocKey::try_new(b"b".to_vec()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = LsmStorage::open(LsmConfig {
        path: tmp.path().to_path_buf(),
        encryption_passphrase: Some(std::sync::Arc::new(contextra_crypto::SecretString::new(
            "p".to_string(),
        ))),
        ..Default::default()
    })
    .await
    .unwrap();
    store
        .ensure_document_keys(tenant, col, &[a.clone(), b.clone()])
        .await
        .unwrap();
    let rec_a = ChunkRecord {
        doc_key: a,
        chunk_index: 0,
        section_id: String::new(),
        flags: RecordFlags::new(false, 1),
        metadata: Default::default(),
        text: "text-a".into(),
    };
    let rec_b = ChunkRecord {
        doc_key: b.clone(),
        chunk_index: 0,
        section_id: String::new(),
        flags: RecordFlags::new(false, 1),
        metadata: Default::default(),
        text: "text-b".into(),
    };
    let want_a = rec_a.clone();
    let want_b = rec_b.clone();
    let out = store
        .with_document_crypto(move |c| {
            let good_a = c.seal_record(tenant, col, &rec_a)?;
            let good_b = c.seal_record(tenant, col, &rec_b)?;
            let other_id = c.id(tenant, col, &b);
            let mismatched_env = c.seal(other_id, KIND_CHUNK, tenant, col, &rec_a.encode()?)?;
            let mismatched = record::encode_sealed_value(&mismatched_env);
            c.open_records(tenant, col, &[good_a, mismatched, good_b])
        })
        .await
        .unwrap();

    assert_eq!(out.len(), 3);
    let mut results = out.into_iter();
    assert_eq!(results.next().unwrap().unwrap(), want_a);
    let err = results.next().unwrap();
    assert!(matches!(err, Err(ContextraError::Crypto(_))), "{err:?}");
    assert_eq!(results.next().unwrap().unwrap(), want_b);
    assert!(results.next().is_none());
    store.close().await.unwrap();
}
