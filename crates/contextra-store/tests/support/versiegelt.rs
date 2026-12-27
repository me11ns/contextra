//! Versiegeltes Schreiben auf Store-Ebene (`D-229`): Ein neu angelegter verschlüsselter Store
//! nimmt nur Versiegeltes an. [`submit`] versiegelt deshalb, was ein Test im Klartext
//! formuliert, unter echten Dokument-DEKs; ohne `SEALED_SINCE_GENESIS` reicht es unverändert durch.
//!
//! Die Test-Applier bauen ihre Indizes aus Klartext. Den merkt sich dieses Modul je Chiffrat,
//! wie es die Engine mit `expect_sealed*` tut. Jedes Chiffrat trägt eine eigene Nonce; der
//! Eintrag gilt damit auch für das Replay nach einem Neustart im selben Testprozess.

use std::collections::BTreeMap;
use std::sync::Mutex;

use bytes::Bytes;
use contextra_ports::{CommitOutcome, CommitRequest, StagedOp, StorageEngine};
use contextra_store::record::{
    ChunkRecord, RecordFlags, StagedDocumentManifest, StagedSealedDocumentManifest,
    SEALED_VALUE_VERSION,
};
use contextra_store::LsmStorage;
use contextra_types::DocKey;

/// Dokument für Chunks eines Stapels ohne Manifest.
const OHNE_MANIFEST: &[u8] = b"ohne-manifest";

static RECORDS: Mutex<BTreeMap<Vec<u8>, Bytes>> = Mutex::new(BTreeMap::new());
static VEKTOREN: Mutex<BTreeMap<Vec<u8>, Vec<f32>>> = Mutex::new(BTreeMap::new());

/// Klartext eines Datensatzes, wie ihn der Test formuliert hat.
pub(crate) fn klar_record(stored: &Bytes) -> Bytes {
    if stored.first() != Some(&SEALED_VALUE_VERSION) {
        return stored.clone();
    }
    RECORDS
        .lock()
        .unwrap()
        .get(stored.as_ref())
        .cloned()
        .expect("versiegelter Datensatz ohne gemerkten Klartext")
}

/// Klartext eines versiegelten Vektors.
pub(crate) fn klar_vektor(sealed: &Bytes) -> Vec<f32> {
    VEKTOREN
        .lock()
        .unwrap()
        .get(sealed.as_ref())
        .cloned()
        .expect("versiegelter Vektor ohne gemerkten Klartext")
}

/// Wie `submit_commit` für einen Stapel; in einem streng versiegelnden Store mit Dokument-DEKs.
/// `PutChunk` und vorbereitete Manifeste gehören zum Dokument des ersten `PutManifest`.
pub(crate) async fn submit(store: &LsmStorage, ops: Vec<StagedOp>) -> CommitOutcome {
    let ops = if store.is_sealed_since_genesis() {
        versiegeln(store, ops).await
    } else {
        ops
    };
    store
        .submit_commit(CommitRequest::SubmitBatch { ops })
        .await
}

async fn versiegeln(store: &LsmStorage, ops: Vec<StagedOp>) -> Vec<StagedOp> {
    let doc = ops
        .iter()
        .find_map(|op| match op {
            StagedOp::PutManifest { doc_key, .. } => Some(doc_key.clone()),
            _ => None,
        })
        .unwrap_or_else(|| DocKey::try_new(OHNE_MANIFEST.to_vec()).expect("doc key"));
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        out.push(match op {
            StagedOp::PutChunk {
                tenant,
                col,
                record_bytes,
                vector,
            } => {
                store
                    .ensure_document_keys(tenant, col, std::slice::from_ref(&doc))
                    .await
                    .expect("ensure_document_keys");
                let record = ChunkRecord {
                    doc_key: doc.clone(),
                    chunk_index: 0,
                    section_id: "s".into(),
                    flags: RecordFlags::new(false, 0),
                    metadata: Default::default(),
                    text: String::from_utf8(record_bytes.to_vec()).expect("Text"),
                };
                let dim = vector.as_ref().map(|(dim, _)| *dim);
                let values = vector.map(|(_, values)| values);
                let (doc_in, values_in) = (doc.clone(), values.clone());
                let (sealed, sealed_vector) = store
                    .with_document_crypto(move |c| {
                        let sealed = c.seal_record(tenant, col, &record)?;
                        let vector = values_in
                            .map(|v| c.seal_vector(tenant, col, &doc_in, &v))
                            .transpose()?;
                        Ok((sealed, vector))
                    })
                    .await
                    .expect("versiegeln");
                RECORDS
                    .lock()
                    .unwrap()
                    .insert(sealed.to_vec(), record_bytes);
                if let (Some(sealed), Some(values)) = (&sealed_vector, values) {
                    VEKTOREN.lock().unwrap().insert(sealed.to_vec(), values);
                }
                StagedOp::PutSealedChunk {
                    tenant,
                    col,
                    record_bytes: sealed,
                    vector: dim.zip(sealed_vector),
                }
            }
            StagedOp::PutManifest {
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            } => {
                let m = StagedDocumentManifest::decode(&manifest_bytes).expect("Manifest");
                store
                    .ensure_document_keys(tenant, col, std::slice::from_ref(&doc_key))
                    .await
                    .expect("ensure_document_keys");
                let (doc_in, source) = (doc_key.clone(), m.source);
                let pages = source.pages;
                let sealed_source = store
                    .with_document_crypto(move |c| c.seal_source(tenant, col, &doc_in, &source))
                    .await
                    .expect("Quelle versiegeln");
                let sealed = StagedSealedDocumentManifest {
                    content_hash: m.content_hash,
                    chunk_slots: m.chunk_slots,
                    sealed_source,
                    pages,
                    acl_labels: m.acl_labels,
                    embedding_fingerprint: m.embedding_fingerprint,
                    ingested_at_ms: m.ingested_at_ms,
                    version: m.version,
                };
                StagedOp::PutManifest {
                    tenant,
                    col,
                    expected_version,
                    doc_key,
                    manifest_bytes: Bytes::from(sealed.encode().expect("Manifest")),
                }
            }
            other => other,
        });
    }
    out
}
