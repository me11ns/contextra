//! Zulassung, Validierung und FCW-Übersetzung von [`CommitRequest`]s vor dem Schreibpuffer (`D-89`, `D-90`, `D-97`).

use super::{decode_poison_code, estimate_request_bytes, is_delete_only, WalWriterActorCtx};
use crate::erasure::gate::StoreGate;
use crate::lsm::catalog_state::{
    catalog_put, fingerprint_key, generation_key, generation_value, is_system_key, manifest_delete,
    CatalogTxn, ColMeta,
};
use bytes::Bytes;
use contextra_ports::gate::{RangeGate, ReadGate};
use contextra_ports::{CommitRequest, DurableBatch, StagedOp, WalOp};
use contextra_types::{
    CatalogColId, ChunkSlot, CollectionName, CommitSeq, ContextraError, DocKey, GenerationId,
    ModelMismatchDetail, Result, TenantId,
};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

/// Gemeinsame Leseansicht für die fokussierten Zulassungshelfer, damit `self.catalog`
/// exklusiv an [`CatalogTxn`] ausgeliehen bleiben kann.
struct AdmitEnv<'a> {
    gate: &'a StoreGate,
    col_mutation: &'a BTreeMap<(TenantId, CatalogColId), CommitSeq>,
    mutation_floor: CommitSeq,
    sealed_since_genesis: bool,
}

impl WalWriterActorCtx {
    /// Validiert & übersetzt einen `CommitRequest` VOR Eintritt in den Schreibpuffer (`D-89`, `D-90`, `D-97`).
    ///
    /// Bei Rückgabe von `Err(e)` darf garantiert nichts geschrieben worden sein (`Rejected(e)`).
    pub(super) fn admit_request(&mut self, req: CommitRequest) -> Result<DurableBatch> {
        if self.is_poisoned() {
            return Err(ContextraError::Poisoned {
                cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
            });
        }
        if self.read_only_degraded.load(Ordering::Acquire) && !is_delete_only(&req) {
            return Err(ContextraError::ReadOnlyDegraded);
        }

        let est_bytes = estimate_request_bytes(&req);
        let env = AdmitEnv {
            gate: &self.gate,
            col_mutation: &self.col_mutation,
            mutation_floor: self.mutation_floor,
            sealed_since_genesis: self.sealed_since_genesis,
        };
        // Übersetzen und sofort auf den Katalogzustand anwenden; jeder Fehler rollt die
        // ganze Anfrage zurück (`CatalogTxn`, ST-27). Schlägt danach das Schreiben fehl,
        // vergiftet der Aktor den Store, der RAM-Zustand wird nie wieder benutzt.
        let mut txn = self.catalog.begin();
        let mut ops = Vec::new();
        let mut push = |txn: &mut CatalogTxn<'_>, op: WalOp| -> Result<()> {
            txn.apply(&op)?;
            ops.push(op);
            Ok(())
        };
        match req {
            CommitRequest::CreateCollection {
                tenant,
                name,
                expected_dim,
                fingerprint_bytes,
            } => admit_create_collection(
                &mut txn,
                &mut push,
                tenant,
                name,
                expected_dim,
                fingerprint_bytes,
            )?,
            CommitRequest::BindFingerprint {
                tenant,
                col,
                dim,
                fingerprint_bytes,
            } => bind_fingerprint(&mut txn, &mut push, tenant, col, dim, fingerprint_bytes)?,
            CommitRequest::CompactCutover {
                tenant,
                col,
                new_gen,
                new_next_slot,
                rewritten_manifests,
                expected_mutation,
            } => admit_compact_cutover(
                &env,
                &mut txn,
                &mut push,
                tenant,
                col,
                new_gen,
                new_next_slot,
                rewritten_manifests,
                expected_mutation,
            )?,
            CommitRequest::DropCollection {
                tenant,
                name,
                intent_key,
                intent_value,
            } => {
                admit_drop_collection(&mut txn, &mut push, tenant, name, intent_key, intent_value)?
            }
            CommitRequest::SubmitBatch { ops: staged } => {
                admit_submit_batch(&env, &mut txn, &mut push, staged)?;
            }
        }
        if env.sealed_since_genesis {
            ensure_all_sealed(&ops)?;
        }
        check_erasure_gate(env.gate, &ops)?;
        // SB-31: Grenzen vor Budget, Katalog und `CommitSeq` prüfen; `txn` wird sonst verworfen.
        crate::limits::validate_ops(&ops)?;
        txn.commit(self.next_seq);
        let concrete_ops = ops;

        let commit_seq = self.next_seq;
        self.next_seq = commit_seq
            .next()
            .ok_or_else(|| ContextraError::InvalidSequenceNumber(commit_seq.as_u64()))?;
        for op in &concrete_ops {
            if let Some(key) = op_collection(op) {
                self.col_mutation.insert(key, commit_seq);
            }
        }
        let now_ms = self.clock.now_unix_nanos() / 1_000_000;
        let commit_unix_ms = now_ms.max(self.last_unix_ms);
        self.last_unix_ms = commit_unix_ms;

        Ok(DurableBatch {
            commit_seq,
            commit_unix_ms,
            ops: concrete_ops,
            applied_bytes: est_bytes,
        })
    }
}

fn admit_create_collection<F>(
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    tenant: TenantId,
    name: CollectionName,
    expected_dim: Option<u32>,
    fingerprint_bytes: Option<Vec<u8>>,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    // Beide Felder oder keins (`B-55`): sonst entstünde die Collection ohne
    // vollständige Bindung.
    let binding = match (expected_dim, fingerprint_bytes) {
        (None, None) => None,
        (Some(dim), Some(fp)) => Some((dim, Bytes::from(fp))),
        _ => {
            return Err(ContextraError::invalid_input(
                "CreateCollection needs expected_dim and fingerprint_bytes together",
            ));
        }
    };
    let id = match txn.state().col_id(tenant, &name) {
        Some(existing) => existing,
        None => txn.state().next_col_id(tenant)?,
    };
    push(txn, catalog_put(tenant, &name, id))?;
    if let Some((dim, fp)) = binding {
        bind_fingerprint(txn, push, tenant, id, dim, fp)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn admit_compact_cutover<F>(
    env: &AdmitEnv<'_>,
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    tenant: TenantId,
    col: CatalogColId,
    new_gen: GenerationId,
    new_next_slot: u32,
    rewritten_manifests: Vec<(DocKey, Option<u64>, Bytes)>,
    expected_mutation: CommitSeq,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    let cur_gen = txn
        .state()
        .col(tenant, col)
        .ok_or_else(|| col_not_found(tenant, col))?
        .generation;
    if cur_gen.as_u64().checked_add(1) != Some(new_gen.as_u64()) {
        return Err(ContextraError::invalid_input(format!(
            "CompactCutover new_gen ({new_gen}) must be current + 1 ({cur_gen} + 1)"
        )));
    }
    // WPS-10: Phase A hat die Datensätze am Stand `expected_mutation` kopiert;
    // jede spätere Mutation (Chunk, Retire, Manifest) fehlte in `new_gen`.
    let last = last_mutation(env.col_mutation, env.mutation_floor, tenant, col);
    if last != expected_mutation {
        return Err(ContextraError::Conflict(format!(
            "CompactCutover t:{}:c:{} stale: collection changed at {last}, stage based on {expected_mutation}",
            tenant.as_u64(),
            col.as_u32()
        ).into()));
    }
    // Ein laufender Erasure-Auftrag auf der Collection verwirft die Stage: Sie
    // kann Kopien der zu löschenden Datensätze unter neuen Schlüsseln enthalten.
    if !matches!(
        env.gate.check_prefix(&col_prefix(tenant, col)),
        RangeGate::EntirelyOpen
    ) {
        return Err(ContextraError::Erased);
    }
    for (doc_key, expected_version, manifest_bytes) in rewritten_manifests {
        if env.sealed_since_genesis
            && manifest_bytes.first() != Some(&crate::record::SEALED_MANIFEST_VERSION)
        {
            return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
        }
        push(
            txn,
            WalOp::PutManifest {
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            },
        )?;
    }
    push(
        txn,
        WalOp::KvPut {
            key: generation_key(tenant, col),
            value: generation_value(new_gen, new_next_slot),
        },
    )
}

fn admit_drop_collection<F>(
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    tenant: TenantId,
    name: CollectionName,
    intent_key: Bytes,
    intent_value: Bytes,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    // `EraseTarget::Collection { collection: "default" }.validate()` schützt `"default"`
    // beim einzelnen `drop_collection`; der Aktor selbst lässt das Entfernen zu, damit
    // `erase_tenant` auch `"default"` eines Mandanten vollständig bereinigen kann (`AP6`).
    reject_system_key(&intent_key)?;
    let col = txn.state().col_id(tenant, &name).ok_or_else(|| {
        ContextraError::NotFound(format!("collection not found: {}", name.as_str()).into())
    })?;
    push(txn, WalOp::DropCollection { tenant, col })?;
    push(
        txn,
        WalOp::KvDelete {
            key: crate::record::catalog_key(tenant, name.as_str()),
        },
    )?;
    push(
        txn,
        WalOp::KvPut {
            key: intent_key,
            value: intent_value,
        },
    )
}

fn admit_submit_batch<F>(
    env: &AdmitEnv<'_>,
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    staged: Vec<StagedOp>,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    let mut assigned_chunks: Vec<(TenantId, CatalogColId, ChunkSlot)> = Vec::new();
    for op in staged {
        match op {
            StagedOp::PutChunk {
                tenant,
                col,
                record_bytes,
                vector,
            } => admit_put_chunk(
                env.sealed_since_genesis,
                txn,
                push,
                &mut assigned_chunks,
                tenant,
                col,
                record_bytes,
                vector,
            )?,
            StagedOp::PutSealedChunk {
                tenant,
                col,
                record_bytes,
                vector,
            } => admit_put_sealed_chunk(
                env.sealed_since_genesis,
                txn,
                push,
                &mut assigned_chunks,
                tenant,
                col,
                record_bytes,
                vector,
            )?,
            StagedOp::Retire {
                tenant,
                col,
                gen,
                slot,
            } => push(
                txn,
                WalOp::Retire {
                    tenant,
                    col,
                    gen,
                    slot,
                },
            )?,
            StagedOp::PutManifest {
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            } => admit_put_manifest(
                env.sealed_since_genesis,
                txn,
                push,
                &assigned_chunks,
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            )?,
            StagedOp::DeleteManifest {
                tenant,
                col,
                expected_version,
                doc_key,
            } => admit_delete_manifest(txn, push, tenant, col, expected_version, doc_key)?,
            StagedOp::KvPut { key, value } => {
                reject_system_key(&key)?;
                push(txn, WalOp::KvPut { key, value })?;
            }
            StagedOp::KvDelete { key } => {
                reject_system_key(&key)?;
                push(txn, WalOp::KvDelete { key })?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn admit_put_chunk<F>(
    sealed_since_genesis: bool,
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    assigned_chunks: &mut Vec<(TenantId, CatalogColId, ChunkSlot)>,
    tenant: TenantId,
    col: CatalogColId,
    record_bytes: Bytes,
    vector: Option<(u32, Vec<f32>)>,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    if sealed_since_genesis {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    let meta = txn
        .state()
        .col(tenant, col)
        .ok_or_else(|| col_not_found(tenant, col))?;
    if let Some((dim, ref vals)) = vector {
        validate_vector(meta, dim, vals)?;
    }
    let slot = ChunkSlot(meta.next_slot);
    let gen = meta.generation;
    assigned_chunks.push((tenant, col, slot));
    push(
        txn,
        WalOp::PutRecord {
            tenant,
            col,
            gen,
            slot,
            record_bytes,
        },
    )?;
    if let Some((dim, values)) = vector {
        push(
            txn,
            WalOp::PutVector {
                tenant,
                col,
                slot,
                dim,
                values,
            },
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn admit_put_sealed_chunk<F>(
    sealed_since_genesis: bool,
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    assigned_chunks: &mut Vec<(TenantId, CatalogColId, ChunkSlot)>,
    tenant: TenantId,
    col: CatalogColId,
    record_bytes: Bytes,
    vector: Option<(u32, Bytes)>,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    if sealed_since_genesis && record_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION) {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    let meta = txn
        .state()
        .col(tenant, col)
        .ok_or_else(|| col_not_found(tenant, col))?;
    crate::record::decode_sealed_value(&record_bytes)?;
    if let Some((dim, ref sealed_bytes)) = vector {
        if sealed_since_genesis
            && sealed_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION)
        {
            return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
        }
        let Some((bound_dim, _)) = &meta.fingerprint else {
            return Err(ContextraError::invalid_input(
                "vector without bound embedding fingerprint",
            ));
        };
        if dim != *bound_dim {
            return Err(ContextraError::EmbeddingDimensionMismatch {
                expected: *bound_dim as usize,
                got: dim as usize,
            });
        }
        crate::record::decode_sealed_value(sealed_bytes)?;
    }
    let slot = ChunkSlot(meta.next_slot);
    let gen = meta.generation;
    assigned_chunks.push((tenant, col, slot));
    push(
        txn,
        WalOp::PutRecord {
            tenant,
            col,
            gen,
            slot,
            record_bytes,
        },
    )?;
    if let Some((dim, sealed_bytes)) = vector {
        push(
            txn,
            WalOp::PutSealedVector {
                tenant,
                col,
                slot,
                dim,
                sealed_bytes,
            },
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn admit_put_manifest<F>(
    sealed_since_genesis: bool,
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    assigned_chunks: &[(TenantId, CatalogColId, ChunkSlot)],
    tenant: TenantId,
    col: CatalogColId,
    expected_version: Option<u64>,
    doc_key: DocKey,
    manifest_bytes: Bytes,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    if sealed_since_genesis
        && !matches!(
            manifest_bytes.first().copied(),
            Some(
                crate::record::SEALED_MANIFEST_VERSION
                    | crate::record::STAGED_SEALED_MANIFEST_VERSION
            )
        )
    {
        return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
    }
    let resolved_bytes = match manifest_bytes.first().copied() {
        Some(crate::record::STAGED_MANIFEST_VERSION) => {
            let meta = txn
                .state()
                .col(tenant, col)
                .ok_or_else(|| col_not_found(tenant, col))?;
            let staged_manifest = crate::record::StagedDocumentManifest::decode(&manifest_bytes)?;
            let mut resolved =
                staged_manifest.resolve(tenant, col, meta.generation, assigned_chunks)?;
            // Der Store zählt die Version, auch über `DeleteManifest`
            // hinweg; das Manifest muss sie tragen, sonst scheitert jede
            // spätere FCW-Bedingung (`EX-05`).
            resolved.version = txn.state().next_version(tenant, col, &doc_key);
            Bytes::from(resolved.encode()?)
        }
        Some(crate::record::STAGED_SEALED_MANIFEST_VERSION) => {
            let meta = txn
                .state()
                .col(tenant, col)
                .ok_or_else(|| col_not_found(tenant, col))?;
            let staged_manifest =
                crate::record::StagedSealedDocumentManifest::decode(&manifest_bytes)?;
            let mut resolved =
                staged_manifest.resolve(tenant, col, meta.generation, assigned_chunks)?;
            resolved.version = txn.state().next_version(tenant, col, &doc_key);
            Bytes::from(resolved.encode()?)
        }
        _ => manifest_bytes,
    };
    push(
        txn,
        WalOp::PutManifest {
            tenant,
            col,
            expected_version,
            doc_key,
            manifest_bytes: resolved_bytes,
        },
    )
}

fn admit_delete_manifest<F>(
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    tenant: TenantId,
    col: CatalogColId,
    expected_version: u64,
    doc_key: DocKey,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    if txn.state().col(tenant, col).is_none() {
        return Err(col_not_found(tenant, col));
    }
    let cur = txn.state().doc(tenant, col, &doc_key);
    if !cur.present() || cur.version != expected_version {
        return Err(ContextraError::Conflict(
            format!(
                "FCW delete manifest mismatch on t:{}:c:{}:dm: expected {}, current {:?}",
                tenant.as_u64(),
                col.as_u32(),
                expected_version,
                cur.present().then_some(cur.version)
            )
            .into(),
        ));
    }
    push(txn, manifest_delete(tenant, col, &doc_key))
}

fn ensure_all_sealed(ops: &[WalOp]) -> Result<()> {
    for op in ops {
        let unsealed = match op {
            WalOp::PutRecord { record_bytes, .. } => {
                record_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION)
            }
            WalOp::PutVector { .. } => true,
            WalOp::PutSealedVector { sealed_bytes, .. } => {
                sealed_bytes.first() != Some(&crate::record::SEALED_VALUE_VERSION)
            }
            WalOp::PutManifest { manifest_bytes, .. } => {
                manifest_bytes.first() != Some(&crate::record::SEALED_MANIFEST_VERSION)
            }
            _ => false,
        };
        if unsealed {
            return Err(contextra_crypto::CryptoError::IntegrityViolation.into());
        }
    }
    Ok(())
}

/// Weist jede Operation auf einen vom Erasure-Gate gesperrten Schlüssel ab (ST-11);
/// bei unlesbarem Journal (Fail-Closed) jede schreibende Anfrage.
fn check_erasure_gate(gate: &StoreGate, ops: &[WalOp]) -> Result<()> {
    if !gate.is_active() {
        return Ok(());
    }
    if gate.is_fail_closed() {
        return Err(ContextraError::Storage(
            "erasure journal unreadable".to_string().into(),
        ));
    }
    for op in ops {
        if let Some(key) = crate::record::wal_op_key(op) {
            if gate.check(&key).is_blocked() {
                return Err(ContextraError::Erased);
            }
        }
    }
    Ok(())
}

/// Vektor nur bei gebundenem Fingerprint, mit dessen Dimension und nur endlichen Werten
/// (ST-08, Zielentwurf F).
fn validate_vector(meta: &ColMeta, dim: u32, vals: &[f32]) -> Result<()> {
    let Some((bound_dim, _)) = &meta.fingerprint else {
        return Err(ContextraError::invalid_input(
            "vector without bound embedding fingerprint",
        ));
    };
    if dim != *bound_dim || vals.len() != *bound_dim as usize {
        return Err(ContextraError::EmbeddingDimensionMismatch {
            expected: *bound_dim as usize,
            got: vals.len(),
        });
    }
    if !vals.iter().all(|v| v.is_finite()) {
        return Err(ContextraError::invalid_input(
            "vector contains NaN or infinite values",
        ));
    }
    Ok(())
}

/// Rohe KV-Operationen auf Systemschlüssel umgehen FCW und Katalog (ST-04).
fn reject_system_key(key: &[u8]) -> Result<()> {
    if is_system_key(key) || crate::record::decode_vector_key(key).is_some() {
        return Err(ContextraError::invalid_input(
            "raw KvPut/KvDelete on store system keys is not allowed",
        ));
    }
    Ok(())
}

/// Präfix aller Schlüssel einer Collection: `t:{tenant}:c:{col}:`.
pub(crate) fn col_prefix(tenant: TenantId, col: CatalogColId) -> Vec<u8> {
    format!("t:{}:c:{}:", tenant.as_u64(), col.as_u32()).into_bytes()
}

/// Letzte zugelassene Mutation einer Collection, mindestens `floor` (WPS-10).
pub(super) fn last_mutation(
    col_mutation: &BTreeMap<(TenantId, CatalogColId), CommitSeq>,
    floor: CommitSeq,
    tenant: TenantId,
    col: CatalogColId,
) -> CommitSeq {
    col_mutation.get(&(tenant, col)).copied().unwrap_or(floor)
}

/// Collection, die eine Operation verändert (WPS-10); `None` für Schlüssel außerhalb
/// von `t:{tenant}:c:{col}:` (Katalog, freie Nutzerschlüssel).
#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: None heißt \"Schlüssel ohne Collection-Präfix\", der Parsefehler trägt keine weitere Information"
)]
fn op_collection(op: &WalOp) -> Option<(TenantId, CatalogColId)> {
    if let WalOp::PutVector { tenant, col, .. }
    | WalOp::PutSealedVector { tenant, col, .. }
    | WalOp::DropCollection { tenant, col } = op
    {
        return Some((*tenant, *col));
    }
    let key = crate::record::wal_op_key(op)?;
    let (tenant, rest) = split_decimal(key.strip_prefix(b"t:")?)?;
    let (col, _) = split_decimal(rest.strip_prefix(b"c:")?)?;
    Some((TenantId(tenant), CatalogColId(u32::try_from(col).ok()?)))
}

/// Liest eine Dezimalzahl bis zum nächsten `:` und liefert den Rest danach.
#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: None heißt \"Schlüssel ohne Collection-Präfix\", der Parsefehler trägt keine weitere Information"
)]
fn split_decimal(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let end = bytes.iter().position(|b| *b == b':')?;
    let num = std::str::from_utf8(bytes.get(..end)?).ok()?.parse().ok()?;
    Some((num, bytes.get(end + 1..)?))
}

/// Gemeinsame Bindungslogik von `BindFingerprint` und `CreateCollection` (`B-55`).
///
/// Erste Bindung: `KvPut(fingerprint_key)` in dieselbe `txn`/`ops`-Folge, damit der
/// Aufrufer sie zusammen mit weiteren Operationen in einem `MFW5`-Frame schreibt.
/// Identische Bindung: idempotent ohne Mutation. Abweichende Bindung: `ModelMismatch`;
/// der Aufrufer verwirft die `txn` (Rollback), es entsteht keine Mutation.
fn bind_fingerprint<F>(
    txn: &mut CatalogTxn<'_>,
    push: &mut F,
    tenant: TenantId,
    col: CatalogColId,
    dim: u32,
    fingerprint_bytes: Bytes,
) -> Result<()>
where
    F: FnMut(&mut CatalogTxn<'_>, WalOp) -> Result<()>,
{
    let meta = txn
        .state()
        .col(tenant, col)
        .ok_or_else(|| col_not_found(tenant, col))?;
    if dim == 0 {
        return Err(ContextraError::invalid_input(
            "embedding dimension must be > 0",
        ));
    }
    match &meta.fingerprint {
        Some((stored_dim, stored_fp)) if *stored_dim != dim || *stored_fp != fingerprint_bytes => {
            Err(ContextraError::ModelMismatch(Box::new(
                ModelMismatchDetail {
                    collection: format!("t:{}:c:{}", tenant.as_u64(), col.as_u32()),
                    stored: format!("dim={stored_dim},len={}", stored_fp.len()),
                    offered: format!("dim={dim},len={}", fingerprint_bytes.len()),
                },
            )))
        }
        // Idempotent identischer Fingerprint: keine erneute Mutation nötig.
        Some(_) => Ok(()),
        None => {
            let mut val = Vec::with_capacity(4 + fingerprint_bytes.len());
            val.extend_from_slice(&dim.to_le_bytes());
            val.extend_from_slice(&fingerprint_bytes);
            push(
                txn,
                WalOp::KvPut {
                    key: fingerprint_key(tenant, col),
                    value: Bytes::from(val),
                },
            )
        }
    }
}

pub(super) fn col_not_found(tenant: TenantId, col: CatalogColId) -> ContextraError {
    ContextraError::NotFound(
        format!(
            "collection t:{}:c:{} does not exist",
            tenant.as_u64(),
            col.as_u32()
        )
        .into(),
    )
}
