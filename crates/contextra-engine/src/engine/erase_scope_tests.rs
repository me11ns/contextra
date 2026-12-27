//! `B-737a` bis `B-737c`: Schlüsselwiderruf bei `drop_collection` und `erase_tenant`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::{DocumentWrite, ExpectedVersion, IngestChunk, ManifestSource, RecordFlags};

/// `B-737a`: Vorbereitende Schlüsselaufträge dürfen keine Daten löschen. Sonst fände die
/// Wiederaufnahme nach einem Abbruch die übrigen Dokumente und ihre DEKs nicht mehr.
#[test]
fn b737a_vorbereitende_schluesselauftraege_loeschen_keine_daten() {
    let data = vec![
        KeyPattern::Prefix(b"t:1:c:2:".to_vec()),
        KeyPattern::Exact(b"erase-col-intent:1:2".to_vec()),
    ];
    let count = u32::try_from(2 * MAX_KEY_TARGETS_PER_JOB + 1).unwrap();
    let targets: Vec<KeyRevocationTarget> = (0..count)
        .map(|i| {
            let mut id_hash = [0u8; 16];
            id_hash[..4].copy_from_slice(&i.to_be_bytes());
            KeyRevocationTarget {
                kind: KeyRevocationTarget::KIND_DOCUMENT,
                id_hash,
            }
        })
        .collect();

    let jobs = plan_scope_jobs(data.clone(), targets.clone());

    let (last, preparatory) = jobs.split_last().unwrap();
    assert_eq!(preparatory.len(), 2);
    assert_eq!(last.0, data);
    for (patterns, keys) in preparatory {
        assert!(!keys.is_empty());
        assert!(!patterns.is_empty());
        for pattern in patterns {
            assert!(
                matches!(pattern, KeyPattern::Exact(k) if k.starts_with(b"erase-key-batch:")),
                "{pattern:?}"
            );
        }
    }
    assert_ne!(preparatory[0].0, preparatory[1].0);
    let planned: Vec<_> = jobs.iter().flat_map(|(_, k)| k.iter().cloned()).collect();
    assert_eq!(planned, targets);
}

fn name(s: &str) -> CollectionName {
    CollectionName::try_new(s.to_string()).unwrap()
}

async fn encrypted_engine(dir: &std::path::Path) -> Engine {
    let cfg = EngineConfig::new(LsmConfig {
        path: dir.to_path_buf(),
        ..LsmConfig::default()
    })
    .with_passphrase("b737-passphrase".to_string());
    Engine::open(cfg).await.unwrap()
}

fn doc(collection: &CollectionName, key: &str) -> DocumentWrite {
    DocumentWrite {
        collection: collection.clone(),
        doc_key: DocKey::try_new(key.as_bytes().to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s".to_string(),
            text: format!("geheimer text {key}"),
            vector: None,
            metadata: Default::default(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: format!("mem://{key}"),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: Default::default(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 1_700_000_000_000,
    }
}

/// Kopie der gespeicherten Chiffren, wie sie ein Angreifer vor dem Löschen ziehen könnte.
async fn record_copies(engine: &Engine, tenant: TenantId, col: CatalogColId) -> Vec<Bytes> {
    let prefix = record_prefix(tenant, col, GenerationId(0));
    let (page, _) = engine
        .storage
        .scan_prefix_bounded(&prefix, 16, None)
        .await
        .unwrap();
    page.into_iter()
        .map(|(_, v)| Bytes::copy_from_slice(&v))
        .collect()
}

async fn assert_unreadable(engine: &Engine, tenant: TenantId, col: CatalogColId, v: Vec<Bytes>) {
    let decoded = crate::sealed::decode_records(&engine.storage, tenant, col, v)
        .await
        .unwrap();
    for record in decoded {
        assert!(
            matches!(record, Err(ContextraError::Crypto(_))),
            "Kopie ist nach der Löschung noch entschlüsselbar"
        );
    }
}

/// `B-737b`: Ein Dokument, das nach Beginn von `drop_collection`, aber vor dem Commit
/// geschrieben wird, verliert auch seinen DEK.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b737b_spaet_geschriebenes_dokument_verliert_seinen_dek() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Arc::new(encrypted_engine(dir.path()).await);
    let tenant = TenantId::try_new(1).unwrap();
    let col_name = name("akten");
    let col = engine
        .create_collection(tenant, col_name.clone(), 0, b"")
        .await
        .unwrap();
    let id = col.col_id();

    let run = engine.erasure.run.lock().await;
    let task = tokio::spawn({
        let engine = Arc::clone(&engine);
        let col_name = col_name.clone();
        async move {
            engine
                .drop_collection(tenant, &col_name, &EraseOptions::default())
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    col.insert(doc(&col_name, "spaet")).await.unwrap();
    let copies = record_copies(&engine, tenant, id).await;
    assert_eq!(copies.len(), 1);
    drop(run);

    let outcome = task.await.unwrap().unwrap();
    assert!(outcome.crypto_erased);
    assert_eq!(outcome.affected_slots, 1);
    assert_unreadable(&engine, tenant, id, copies).await;
}

/// `B-737c`: `erase_tenant` schließt ein abgebrochenes `drop_collection` ab, bevor es dessen
/// Absicht per Präfix entfernt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b737c_erase_tenant_widerruft_deks_offener_collection_absicht() {
    let dir = tempfile::tempdir().unwrap();
    let engine = encrypted_engine(dir.path()).await;
    let tenant = TenantId::try_new(1).unwrap();
    let col_name = name("halb_geloescht");
    let col = engine
        .create_collection(tenant, col_name.clone(), 0, b"")
        .await
        .unwrap();
    let id = col.col_id();
    col.insert(doc(&col_name, "rest")).await.unwrap();
    let copies = record_copies(&engine, tenant, id).await;
    assert_eq!(copies.len(), 1);

    // Abbruch unmittelbar nach dem `DropCollection`-Commit.
    engine
        .storage
        .submit_commit(CommitRequest::DropCollection {
            tenant,
            name: col_name,
            intent_key: col_intent_key(tenant, id),
            intent_value: encode_intent(&EraseOptions::default(), &name("halb_geloescht")).unwrap(),
        })
        .await
        .into_result()
        .unwrap();

    // Zweitverweise auf alle Dateien: Der Abschluss der Absicht muss sie melden.
    let outside = tempfile::tempdir().unwrap();
    hard_link_files(dir.path(), outside.path(), &mut 0);

    let outcome = engine
        .erase_tenant(tenant, &EraseOptions::default())
        .await
        .unwrap();
    assert_unreadable(&engine, tenant, id, copies).await;
    assert_eq!(outcome.affected_slots, 1);
    assert!(
        outcome
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::ExternalHardlink { .. })),
        "{:?}",
        outcome.exceptions
    );
}

fn hard_link_files(from: &std::path::Path, to: &std::path::Path, next: &mut u32) {
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            hard_link_files(&path, to, next);
        } else {
            *next += 1;
            std::fs::hard_link(&path, to.join(next.to_string())).unwrap();
        }
    }
}

/// `B-737a`: Nach einem Abbruch hinter einem reinen Schlüsselauftrag schließt die
/// Wiederaufnahme die Löschung ab, obwohl ein Teil der DEKs schon widerrufen ist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b737a_wiederaufnahme_nach_reinem_schluesselauftrag() {
    let dir = tempfile::tempdir().unwrap();
    let engine = encrypted_engine(dir.path()).await;
    let tenant = TenantId::try_new(1).unwrap();
    let col_name = name("gross");
    let col = engine
        .create_collection(tenant, col_name.clone(), 0, b"")
        .await
        .unwrap();
    let id = col.col_id();
    col.insert(doc(&col_name, "eins")).await.unwrap();
    col.insert(doc(&col_name, "zwei")).await.unwrap();
    let copies = record_copies(&engine, tenant, id).await;
    assert_eq!(copies.len(), 2);

    engine
        .storage
        .submit_commit(CommitRequest::DropCollection {
            tenant,
            name: col_name.clone(),
            intent_key: col_intent_key(tenant, id),
            intent_value: encode_intent(&EraseOptions::default(), &col_name).unwrap(),
        })
        .await
        .into_result()
        .unwrap();

    // Nur der vorbereitende Auftrag für das erste Dokument läuft noch.
    let first = BTreeSet::from([DocKey::try_new(b"eins".to_vec()).unwrap()]);
    let keys = engine.build_key_targets(tenant, id, &first).unwrap();
    let patterns = vec![key_batch_pattern(&keys)];
    let job = kernel::erasure_id(&engine.install_key, tenant, 1, &patterns).unwrap();
    let target = PortEraseTarget::Collection {
        tenant,
        collection: col_name.as_str().to_string(),
    };
    accept_scope_job(
        &engine.storage,
        job,
        &target,
        &patterns,
        &[],
        &EraseOptions::default(),
        &keys,
    )
    .await
    .unwrap();
    kernel::drive_job(&engine.storage, job, &engine.erasure)
        .await
        .unwrap();
    assert_eq!(record_copies(&engine, tenant, id).await.len(), 2);

    assert_eq!(engine.resume_col_intents().await.unwrap(), 1);
    assert!(record_copies(&engine, tenant, id).await.is_empty());
    assert_unreadable(&engine, tenant, id, copies).await;
}
