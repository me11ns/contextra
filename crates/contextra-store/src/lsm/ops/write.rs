//! # Schreibpfad-Implementierung (Ring 1)
//!
//! Übergibt staged Transaktionsoperationen slot-los an die `MFW5`-Pipeline (`SPEC §6.9`).

use super::super::engine::LsmStorage;
use super::super::validate::derive_doc_id;
use super::super::MAX_BATCH_SIZE;
use crate::limits::{validate_key, validate_value};
use crate::txn::IndexOp;
use bytes::Bytes;
use contextra_ports::gate::ReadGate;
use contextra_ports::{CommitRequest, StagedOp, StorageEngine};
use contextra_types::{ContextraError, Result, TxId};

pub(super) fn put_sync(storage: &LsmStorage, tx_id: TxId, key: &[u8], value: &[u8]) -> Result<()> {
    storage.ensure_open()?;
    validate_key(key)?;
    validate_value(value)?;
    if !storage.budget.has_memory_capacity() {
        return Err(ContextraError::Overloaded { retry_after_ms: 25 });
    }
    let doc_id = derive_doc_id(key);
    storage.tx_buffer.stage_kv(
        tx_id,
        IndexOp::Insert {
            doc_id,
            data: (key.to_vec(), value.to_vec()),
        },
    )?;
    Ok(())
}

pub(super) async fn put(storage: &LsmStorage, tx_id: TxId, key: &[u8], value: &[u8]) -> Result<()> {
    put_sync(storage, tx_id, key, value)
}

struct InsertClaimGuard<'a> {
    buffer: &'a crate::txn::TxBuffer<(Vec<u8>, Vec<u8>)>,
    tx_id: TxId,
    key: &'a [u8],
    armed: bool,
}

impl Drop for InsertClaimGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.buffer.unclaim_insert(self.tx_id, self.key);
        }
    }
}

pub(super) async fn put_if_absent(
    storage: &LsmStorage,
    tx_id: TxId,
    key: &[u8],
    value: &[u8],
) -> Result<bool> {
    storage.ensure_open()?;
    validate_key(key)?;
    validate_value(value)?;
    if !storage.budget.has_memory_capacity() {
        return Err(ContextraError::Overloaded { retry_after_ms: 25 });
    }
    if !storage
        .tx_buffer
        .try_claim_insert(tx_id, Bytes::copy_from_slice(key))
    {
        return Ok(false);
    }
    let mut claim = InsertClaimGuard {
        buffer: &storage.tx_buffer,
        tx_id,
        key,
        armed: true,
    };
    if storage.get(key).await?.is_some() {
        return Ok(false);
    }
    let doc_id = derive_doc_id(key);
    storage.tx_buffer.stage(
        tx_id,
        IndexOp::Insert {
            doc_id,
            data: (key.to_vec(), value.to_vec()),
        },
    )?;
    if storage.tx_buffer.has_tx(tx_id) {
        claim.armed = false;
    }
    Ok(true)
}

pub(super) fn delete_sync(storage: &LsmStorage, tx_id: TxId, key: &[u8]) -> Result<()> {
    storage.ensure_open()?;
    validate_key(key)?;
    if !storage.budget.has_memory_capacity() {
        return Err(ContextraError::Overloaded { retry_after_ms: 25 });
    }
    let doc_id = derive_doc_id(key);
    storage.tx_buffer.stage_kv(
        tx_id,
        IndexOp::Delete {
            doc_id,
            data: Some((key.to_vec(), Vec::new())),
        },
    )?;
    Ok(())
}

pub(super) async fn delete(storage: &LsmStorage, tx_id: TxId, key: &[u8]) -> Result<()> {
    delete_sync(storage, tx_id, key)
}

pub(super) fn delete_many_sync(
    storage: &LsmStorage,
    tx_id: TxId,
    keys: Vec<Vec<u8>>,
) -> Result<u64> {
    storage.ensure_open()?;
    if keys.len() > MAX_BATCH_SIZE {
        return Err(ContextraError::InvalidInput(
            format!(
                "Batch size ({} items) exceeds limit of {} items",
                keys.len(),
                MAX_BATCH_SIZE
            )
            .into(),
        ));
    }
    for key in &keys {
        validate_key(key)?;
    }
    if !storage.budget.has_memory_capacity() {
        return Err(ContextraError::Overloaded { retry_after_ms: 25 });
    }
    let count = keys.len() as u64;
    if count == 0 {
        return Ok(0);
    }
    let ops: Vec<IndexOp<(Vec<u8>, Vec<u8>)>> = keys
        .into_iter()
        .map(|key| {
            let doc_id = derive_doc_id(&key);
            IndexOp::Delete {
                doc_id,
                data: Some((key, Vec::new())),
            }
        })
        .collect();
    storage.tx_buffer.stage_many(tx_id, ops)?;
    Ok(count)
}

pub(super) async fn delete_many(
    storage: &LsmStorage,
    tx_id: TxId,
    keys: Vec<Vec<u8>>,
) -> Result<u64> {
    delete_many_sync(storage, tx_id, keys)
}

pub(super) async fn delete_prefix(storage: &LsmStorage, tx_id: TxId, prefix: &[u8]) -> Result<u64> {
    storage.ensure_open()?;
    let gate = storage.erasure.gate_ref();
    let gate_active = gate.is_active();
    let matching_keys: Vec<Vec<u8>> = storage
        .scan_prefix(prefix)
        .await?
        .into_iter()
        .map(|(key, _)| key.to_vec())
        .filter(|key| !gate_active || !gate.check(key).is_blocked())
        .collect();
    storage.delete_many(tx_id, matching_keys).await
}

fn record_commit_metrics(storage: &LsmStorage, start_nanos: u64, ok: bool) {
    let end_nanos = storage.clock().monotonic_nanos();
    let elapsed_secs = (end_nanos.saturating_sub(start_nanos)) as f64 / 1_000_000_000.0;
    let status_label = if ok { "success" } else { "failure" };
    let sink = storage.metrics_sink();
    sink.record_histogram(
        "lsm_commit_duration_seconds",
        elapsed_secs,
        &[("status", status_label)],
    );
    sink.record_counter("lsm_commit_total", 1, &[("status", status_label)]);
}

/// Synchroner Kern zum Bündeln und Deduplizieren von KV-Operationen vor dem Commit.
fn build_staged_kv_ops(ops: &[IndexOp<(Vec<u8>, Vec<u8>)>]) -> Vec<StagedOp> {
    let mut staged_ops: Vec<StagedOp> = Vec::with_capacity(ops.len());
    let mut key_positions: std::collections::BTreeMap<Bytes, usize> =
        std::collections::BTreeMap::new();
    for op in ops {
        let staged = match op {
            IndexOp::Insert { doc_id: _, data } => {
                let (key, value) = data;
                StagedOp::KvPut {
                    key: Bytes::copy_from_slice(key),
                    value: Bytes::copy_from_slice(value),
                }
            }
            IndexOp::Delete { doc_id: _, data } => {
                let Some((key, _)) = data else {
                    continue;
                };
                StagedOp::KvDelete {
                    key: Bytes::copy_from_slice(key),
                }
            }
        };
        let key_ref = match &staged {
            StagedOp::KvPut { key, .. } | StagedOp::KvDelete { key } => key.clone(),
            _ => continue,
        };
        if let Some(&idx) = key_positions.get(&key_ref) {
            if let Some(slot) = staged_ops.get_mut(idx) {
                *slot = staged;
            }
        } else {
            key_positions.insert(key_ref, staged_ops.len());
            staged_ops.push(staged);
        }
    }
    staged_ops
}

pub(super) async fn commit(storage: &LsmStorage, tx_id: TxId) -> Result<()> {
    // M-4c-Umschaltstelle: `lock_order::operation` umschließt nur den asynchronen Commit-Ablauf.
    crate::lsm::lock_order::operation(async move {
        storage.ensure_open()?;
        let start_nanos = storage.clock().monotonic_nanos();
        let res = commit_internal(storage, tx_id).await;
        record_commit_metrics(storage, start_nanos, res.is_ok());
        res
    })
    .await
}

async fn commit_internal(storage: &LsmStorage, tx_id: TxId) -> Result<()> {
    if !storage.budget.has_memory_capacity() {
        return Err(ContextraError::Overloaded { retry_after_ms: 25 });
    }

    struct CommitTrackGuard<'a> {
        buffer: &'a crate::txn::TxBuffer<(Vec<u8>, Vec<u8>)>,
        tx_id: TxId,
        ops: Vec<IndexOp<(Vec<u8>, Vec<u8>)>>,
    }

    impl Drop for CommitTrackGuard<'_> {
        fn drop(&mut self) {
            self.buffer.finish_commit_kv(self.tx_id, &self.ops);
        }
    }

    let ops = storage.tx_buffer.drain_kv_keep_tracked(tx_id);
    if ops.is_empty() {
        return Ok(());
    }

    let staged_ops = build_staged_kv_ops(&ops);

    let _track_guard = CommitTrackGuard {
        buffer: &storage.tx_buffer,
        tx_id,
        ops,
    };

    let request = CommitRequest::SubmitBatch { ops: staged_ops };
    storage.check_holds(&request).await?;
    let outcome = storage.pipeline.submit(request).await;
    drop(_track_guard);
    outcome.into_result()?;

    let needs_flush = {
        let state = storage.state.read().await;
        state.memtable.size() > storage.config.memtable_size_limit
    };
    if needs_flush {
        storage.request_flush();
    }

    Ok(())
}
