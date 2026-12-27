//! Absturz im versiegelten Schreibweg (`D-229` §3, `AP3-5`/`AP3-7`, `L-2`, `L-7`): an jeder
//! mutierenden Operation von „DEK anlegen, versiegeln, committen“ abbrechen. Danach ist das
//! Dokument entweder vollständig lesbar, oder es gibt weder Datensatz noch DEK.

use crate::fsync_sites::Disk;
use bytes::Bytes;
use contextra_ports::{CatalogColId, CommitOutcome, CommitRequest, StagedOp, StorageEngine, Vfs};
use contextra_store::record::{
    record_key, ChunkRecord, ChunkSlotRef, ManifestSource, RecordFlags,
    StagedSealedDocumentManifest,
};
use contextra_store::{LsmConfig, LsmStorage};
use contextra_testkit::crash_vfs::CrashPolicy;
use contextra_types::{
    ChunkSlot, CollectionName, ContextraError, DeploymentProfile, DocKey, GenerationId, Result,
    TenantId,
};
use std::sync::Arc;

const T: TenantId = TenantId::SYSTEM;
const C: CatalogColId = CatalogColId(1);

fn doc() -> DocKey {
    DocKey::try_new(b"dok".to_vec()).expect("doc key")
}

fn record() -> ChunkRecord {
    ChunkRecord {
        doc_key: doc(),
        chunk_index: 0,
        section_id: "s".into(),
        flags: RecordFlags::new(false, 0),
        metadata: Default::default(),
        text: "zzversiegelterTEXT".into(),
    }
}

fn config(disk: &Disk) -> LsmConfig {
    LsmConfig {
        encryption_passphrase: Some(Arc::new(contextra_crypto::SecretString::new(
            "l7-passphrase".into(),
        ))),
        profile: Some(DeploymentProfile::Micro),
        ..disk.cfg()
    }
}

async fn write(store: &LsmStorage) -> Result<()> {
    store.ensure_document_keys(T, C, &[doc()]).await?;
    let (record_bytes, vector, sealed_source) = store
        .with_document_crypto(|c| {
            let source = ManifestSource {
                uri: "mem://dok".into(),
                mime: "text/plain".into(),
                pages: 1,
            };
            Ok((
                c.seal_record(T, C, &record())?,
                c.seal_vector(T, C, &doc(), &[1.0, 0.0])?,
                c.seal_source(T, C, &doc(), &source)?,
            ))
        })
        .await?;
    let manifest = StagedSealedDocumentManifest {
        content_hash: [0x33; 32],
        chunk_slots: vec![ChunkSlotRef::New(0)],
        sealed_source,
        pages: 1,
        acl_labels: Default::default(),
        embedding_fingerprint: b"fp".to_vec(),
        ingested_at_ms: 0,
        version: 1,
    };
    let ops = vec![
        StagedOp::PutSealedChunk {
            tenant: T,
            col: C,
            record_bytes,
            vector: Some((2, vector)),
        },
        StagedOp::PutManifest {
            tenant: T,
            col: C,
            expected_version: None,
            doc_key: doc(),
            manifest_bytes: Bytes::from(manifest.encode()?),
        },
    ];
    match store
        .submit_commit(CommitRequest::SubmitBatch { ops })
        .await
    {
        CommitOutcome::Committed(_) => Ok(()),
        other => Err(ContextraError::Internal(format!("{other:?}").into())),
    }
}

/// Neuer Store mit leerer Collection, sauber geschlossen.
async fn prepared(seed: u64) -> (Disk, LsmStorage) {
    let disk = Disk::seeded(seed);
    let store = LsmStorage::open(config(&disk)).await.expect("open");
    let out = store
        .submit_commit(CommitRequest::CreateCollection {
            tenant: T,
            name: CollectionName::try_new("docs").expect("name"),
            expected_dim: Some(2),
            fingerprint_bytes: Some(b"fp".to_vec()),
        })
        .await;
    assert!(matches!(out, CommitOutcome::Committed(_)), "{out:?}");
    (disk, store)
}

/// Stromausfall, Wiederanlauf, sauberes Schließen und erneutes Öffnen. Liefert, ob das
/// Dokument danach vorhanden ist; der DEK ist genau dann vorhanden.
async fn check(disk: &mut Disk, store: LsmStorage, policy: CrashPolicy, case: &str) -> bool {
    let after = disk.vfs.inner.restart(policy);
    disk.vfs.inner.crash_after(0);
    drop(store);
    disk.vfs.inner = after;

    // Ein abgerissenes WAL-Ende hält die Sammlung im ersten Lauf zurück (Fail-safe); erst der
    // Lauf nach einem sauberen Schließen muss aufgeräumt haben.
    let store = LsmStorage::open(config(disk))
        .await
        .unwrap_or_else(|e| panic!("{case}: Öffnen: {e}"));
    store.close().await.expect("close");
    drop(store);
    let store = LsmStorage::open(config(disk))
        .await
        .unwrap_or_else(|e| panic!("{case}: erneut öffnen: {e}"));

    let key = record_key(T, C, GenerationId(0), ChunkSlot(0));
    let stored = store.get(&key).await.expect("get");
    let source = store.source_record(T, C, &doc()).await.expect("source");
    assert_eq!(stored.is_some(), source.is_some(), "{case}: halber Commit");
    let present = stored.is_some();
    match stored {
        Some(value) => {
            let opened = store
                .with_document_crypto(move |c| c.open_record(T, C, &value))
                .await
                .unwrap_or_else(|e| panic!("{case}: DEK fehlt: {e}"));
            assert_eq!(opened, record(), "{case}");
        }
        None => {
            let sealed = store
                .with_document_crypto(|c| c.seal_record(T, C, &record()))
                .await;
            assert!(
                matches!(sealed, Err(ContextraError::Conflict(_))),
                "{case}: verwaister DEK {sealed:?}"
            );
        }
    }
    store.close().await.expect("close");
    present
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absturz_an_jeder_operation_hinterlaesst_weder_halbes_dokument_noch_dek() {
    let (disk, store) = prepared(0).await;
    let start = disk.vfs.inner.op_count();
    write(&store).await.expect("write");
    let ops = disk.vfs.inner.op_count() - start;
    store.close().await.expect("close");
    assert!(ops > 4, "Vorbedingung: {ops} Operationen");

    let (mut present, mut absent) = (0u32, 0u32);
    for at in 0..=ops {
        for policy in [
            CrashPolicy::DropUnsynced,
            CrashPolicy::PartialNamespace,
            CrashPolicy::KeepAll,
        ] {
            let case = format!("Op {at}/{ops}, {policy:?}");
            let (mut disk, store) = prepared(at).await;
            disk.vfs.inner.crash_after(disk.vfs.inner.op_count() + at);
            let acked = write(&store).await.is_ok();
            let found = check(&mut disk, store, policy, &case).await;
            assert!(found || !acked, "{case}: quittiert und verloren");
            if found {
                present += 1;
            } else {
                absent += 1;
            }
        }
    }
    assert!(present > 0 && absent > 0, "{present}/{absent}");
}
