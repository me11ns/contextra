//! Privilegierter Leser eines Löschauftrags.

use super::*;

/// Gate-umgehender Leser für aktive Layer-Purger, strikt auf den Scope beschränkt (§7.7).
pub(crate) struct StorePrivilegedReader {
    pub(super) deps: StoreDeps,
    pub(super) scope: Arc<ResolvedScope>,
    pub(super) sealed: Arc<AtomicBool>,
}

impl StorePrivilegedReader {
    pub(crate) fn new(deps: StoreDeps, scope: Arc<ResolvedScope>, sealed: Arc<AtomicBool>) -> Self {
        Self {
            deps,
            scope,
            sealed,
        }
    }

    pub(super) fn scope_err() -> ErasureError {
        ErasureError::Layer {
            layer: "store".to_string(),
            kind: LayerErrorKind::ScopeViolation,
        }
    }

    pub(super) fn check_prefix_in_scope(&self, prefix: &[u8]) -> bool {
        self.scope.keys.rules().iter().any(|(pat, verdict)| {
            *verdict == Verdict::In
                && match pat {
                    KeyPattern::Prefix(p) => prefix.starts_with(p.as_slice()),
                    KeyPattern::Exact(e) => e.as_slice() == prefix,
                }
        })
    }
    pub(super) fn lookup_memtables_at_seq_sync(
        memtable: &Arc<crate::memtable::MemTable>,
        immutables: &[Arc<crate::memtable::MemTable>],
        raw_key: &[u8],
        seq_no: u64,
        snapshot_tx: u64,
    ) -> Option<Option<Bytes>> {
        if let Some((val, seq, _tx)) = memtable.get_at_seq(raw_key, seq_no, snapshot_tx) {
            return Some(if (seq & TOMBSTONE_BIT) != 0 {
                None
            } else {
                Some(val)
            });
        }
        for mt in immutables.iter().rev() {
            if let Some((val, seq, _tx)) = mt.get_at_seq(raw_key, seq_no, snapshot_tx) {
                return Some(if (seq & TOMBSTONE_BIT) != 0 {
                    None
                } else {
                    Some(val)
                });
            }
        }
        None
    }

    pub(super) fn finalize_privileged_scan_sync(
        &self,
        merged: BTreeMap<Bytes, (Bytes, u64)>,
        after: Option<&[u8]>,
        capped: usize,
    ) -> Vec<(Bytes, Bytes)> {
        let mut out = Vec::new();
        for (k, (v, seq)) in merged {
            if (seq & TOMBSTONE_BIT) != 0 {
                continue;
            }
            if let Some(after_k) = after {
                if k.as_ref() <= after_k {
                    continue;
                }
            }
            if !scope_contains(&self.scope.keys, k.as_ref()) {
                continue;
            }
            out.push((k, v));
            if out.len() >= capped {
                break;
            }
        }
        out
    }
}

impl PrivilegedRead for StorePrivilegedReader {
    fn get<'a>(&'a self, raw_key: &'a [u8]) -> BoxFuture<'a, Result<Option<Bytes>, ErasureError>> {
        Box::pin(async move {
            if self.sealed.load(Ordering::Acquire) {
                return Err(Self::scope_err());
            }
            if !scope_contains(&self.scope.keys, raw_key) {
                return Err(Self::scope_err());
            }

            let seq_no = self.deps.pipeline.visible_seq_u64();
            let snapshot_tx = seq_no;

            let (memtable, immutables) = {
                let st = self.deps.state.read().await;
                (Arc::clone(&st.memtable), st.immutable_memtables.clone())
            };

            if let Some(found) = Self::lookup_memtables_at_seq_sync(
                &memtable,
                &immutables,
                raw_key,
                seq_no,
                snapshot_tx,
            ) {
                return Ok(found);
            }

            let ssts = self.deps.sstables.read().await.clone();
            for sst in ssts.iter().rev() {
                if let Some((val, seq, _tx)) = sst
                    .get_at(raw_key, seq_no, snapshot_tx)
                    .await
                    .map_err(|e| ErasureError::Io(e.to_string()))?
                {
                    return Ok(if (seq & TOMBSTONE_BIT) != 0 {
                        None
                    } else {
                        Some(val)
                    });
                }
            }

            Ok(None)
        })
    }

    fn scan_prefix<'a>(
        &'a self,
        prefix: &'a [u8],
        after: Option<&'a [u8]>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(Bytes, Bytes)>, ErasureError>> {
        Box::pin(async move {
            if self.sealed.load(Ordering::Acquire) {
                return Err(Self::scope_err());
            }
            if !self.check_prefix_in_scope(prefix) {
                return Err(Self::scope_err());
            }
            let capped = limit.min(1024);
            if capped == 0 {
                return Ok(Vec::new());
            }

            let snapshot_tx = self.deps.pipeline.visible_seq_u64();
            let mut merged: BTreeMap<Bytes, (Bytes, u64)> = BTreeMap::new();

            let ssts = self.deps.sstables.read().await.clone();
            for sst in &ssts {
                let entries = sst
                    .scan_prefix(prefix)
                    .await
                    .map_err(|e| ErasureError::Io(e.to_string()))?;
                for (k, v, seq, tx) in entries {
                    if tx <= snapshot_tx || tx >= contextra_types::TxId::INTERNAL_BASE {
                        let raw_seq = seq & !TOMBSTONE_BIT;
                        let entry = merged.entry(k).or_insert_with(|| (v.clone(), seq));
                        if raw_seq > (entry.1 & !TOMBSTONE_BIT) {
                            *entry = (v, seq);
                        }
                    }
                }
            }

            let (active, immutables) = {
                let st = self.deps.state.read().await;
                (Arc::clone(&st.memtable), st.immutable_memtables.clone())
            };
            for mt in immutables.iter().chain(std::iter::once(&active)) {
                mt.scan_prefix_into(
                    prefix,
                    snapshot_tx,
                    contextra_types::TxId::new(snapshot_tx),
                    &mut merged,
                );
            }

            Ok(self.finalize_privileged_scan_sync(merged, after, capped))
        })
    }
}
