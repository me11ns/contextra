//! Reserve-Freigabe und Größenschätzung von Commit-Anfragen.

use super::*;

/// Synchrone Freigabe der `RESERVE`-Datei für `0-tokio`-Pfade (`M-4c`).
pub(in super::super) fn release_reserve_sync(reserve: &crate::lsm::reserve::EraseReserve) {
    if let Err(error) = reserve.release() {
        tracing::warn!(%error, "RESERVE nicht freigebbar");
    }
}

pub(in super::super) async fn release_reserve(reserve: &Arc<crate::lsm::reserve::EraseReserve>) {
    let reserve = Arc::clone(reserve);
    if let Err(error) = tokio::task::spawn_blocking(move || release_reserve_sync(&reserve)).await {
        tracing::warn!(%error, "Freigabe der RESERVE abgebrochen");
    }
}

pub(in super::super) fn is_delete_only(req: &CommitRequest) -> bool {
    match req {
        CommitRequest::SubmitBatch { ops } => ops.iter().all(|op| {
            matches!(
                op,
                StagedOp::Retire { .. }
                    | StagedOp::KvDelete { .. }
                    | StagedOp::DeleteManifest { .. }
            )
        }),
        CommitRequest::DropCollection { .. } => true,
        CommitRequest::CreateCollection { .. }
        | CommitRequest::BindFingerprint { .. }
        | CommitRequest::CompactCutover { .. } => false,
    }
}

pub(in super::super) fn estimate_request_bytes(req: &CommitRequest) -> u64 {
    match req {
        CommitRequest::CreateCollection {
            name,
            fingerprint_bytes,
            ..
        } => (64 + name.as_str().len() + fingerprint_bytes.as_ref().map_or(0, Vec::len)) as u64,
        CommitRequest::BindFingerprint {
            fingerprint_bytes, ..
        } => (64 + fingerprint_bytes.len()) as u64,
        CommitRequest::CompactCutover {
            rewritten_manifests,
            ..
        } => {
            let mut sum = 128u64;
            for (dk, _, mb) in rewritten_manifests {
                sum = sum.saturating_add(64 + dk.as_bytes().len() as u64 + mb.len() as u64);
            }
            sum
        }
        CommitRequest::DropCollection {
            name,
            intent_key,
            intent_value,
            ..
        } => (64 + name.as_str().len() + intent_key.len() + intent_value.len()) as u64,
        CommitRequest::SubmitBatch { ops } => {
            let mut sum = 32u64;
            for op in ops {
                sum = sum.saturating_add(match op {
                    StagedOp::PutChunk {
                        record_bytes,
                        vector,
                        ..
                    } => {
                        let v_bytes = vector.as_ref().map_or(0, |(_, vals)| {
                            vals.len().saturating_mul(4).saturating_add(64)
                        });
                        64 + record_bytes.len() as u64 + v_bytes as u64
                    }
                    StagedOp::PutSealedChunk {
                        record_bytes,
                        vector,
                        ..
                    } => {
                        let v_bytes = vector
                            .as_ref()
                            .map_or(0, |(_, bytes)| bytes.len().saturating_add(64));
                        64 + record_bytes.len() as u64 + v_bytes as u64
                    }
                    StagedOp::Retire { .. } => 32,
                    StagedOp::PutManifest {
                        doc_key,
                        manifest_bytes,
                        ..
                    } => 64 + doc_key.as_bytes().len() as u64 + manifest_bytes.len() as u64,
                    StagedOp::KvPut { key, value } => 48 + key.len() as u64 + value.len() as u64,
                    StagedOp::KvDelete { key } => 48 + key.len() as u64,
                    StagedOp::DeleteManifest { doc_key, .. } => {
                        48 + doc_key.as_bytes().len() as u64
                    }
                });
            }
            sum
        }
    }
}
