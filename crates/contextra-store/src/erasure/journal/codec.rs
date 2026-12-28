//! Reiner Binär-Codec für das Erasure-Journal (0 Datei-I/O).
//!
//! Enthält Header-, Rahmen-, CRC-32- und AEAD-Kodierung sowie `encode_body`/`decode_body`
//! für [`JournalRecord`] und Hilfsfunktionen für [`WitnessLayer`], [`ErasureException`] und
//! [`ResolvedScope`].

use super::JournalRecord;
use contextra_crypto::KeyManager;
use contextra_ports::erasure::{
    DocScope, KeyPattern, KeyRevocationTarget, KeyScope, ResolvedScope, Verdict,
};
use contextra_ports::scanner::WitnessLayer;
use contextra_types::{
    DocId, ErasureError, ErasureException, ErasureId, ErasurePolicy, ErasureReason, LayerErrorKind,
    ReinsertPolicy, TargetKind, TenantId,
};
use std::collections::BTreeSet;

pub(super) const JOURNAL_MAGIC: &[u8; 8] = b"CTXERJ01";
pub(super) const JOURNAL_VERSION_PLAIN: u16 = 1;
pub(super) const JOURNAL_VERSION_ENC: u16 = 2;
pub(super) const JOURNAL_HEADER_LEN: usize = 16;
pub(super) const FRAME_HEADER_LEN_V1: usize = 8; // len(4) + crc(4)
pub(super) const FRAME_HEADER_LEN_V2: usize = 32; // ct_len(4) + nonce(12) + tag(16)
const JOURNAL_V2_AAD_DOMAIN: &[u8; 8] = b"CTXERJ02";
const JOURNAL_V2_HDR_CHECK_INFO: &[u8] = b"CTXERJ02-hdr-key-check-v1";
const JOURNAL_V2_HDR_CHECK_LEN: usize = 6;

pub(super) fn journal_v2_aad(frame_offset: u64, ct_len: u32) -> [u8; 20] {
    let mut aad = [0u8; 20];
    let bytes = JOURNAL_V2_AAD_DOMAIN
        .iter()
        .copied()
        .chain(frame_offset.to_le_bytes())
        .chain(ct_len.to_le_bytes());
    for (dst, src) in aad.iter_mut().zip(bytes) {
        *dst = src;
    }
    aad
}

pub(super) fn journal_v2_key_check(
    file_key: &KeyManager,
) -> Result<[u8; JOURNAL_V2_HDR_CHECK_LEN], ErasureError> {
    let derived = file_key
        .derive_subkey(JOURNAL_V2_HDR_CHECK_INFO)
        .map_err(|e| ErasureError::Io(format!("journal key check failed: {e}")))?;
    let mut check = [0u8; JOURNAL_V2_HDR_CHECK_LEN];
    for (dst, src) in check.iter_mut().zip(derived.iter().copied()) {
        *dst = src;
    }
    Ok(check)
}

pub(super) fn encode_journal_header_v1() -> [u8; JOURNAL_HEADER_LEN] {
    let mut hdr = [0u8; JOURNAL_HEADER_LEN];
    let bytes = JOURNAL_MAGIC
        .iter()
        .copied()
        .chain(JOURNAL_VERSION_PLAIN.to_le_bytes());
    for (dst, src) in hdr.iter_mut().zip(bytes) {
        *dst = src;
    }
    hdr
}

pub(super) fn encode_journal_header_v2(
    file_key: &KeyManager,
) -> Result<[u8; JOURNAL_HEADER_LEN], ErasureError> {
    let check = journal_v2_key_check(file_key)?;
    let mut hdr = [0u8; JOURNAL_HEADER_LEN];
    let bytes = JOURNAL_MAGIC
        .iter()
        .copied()
        .chain(JOURNAL_VERSION_ENC.to_le_bytes())
        .chain(check);
    for (dst, src) in hdr.iter_mut().zip(bytes) {
        *dst = src;
    }
    Ok(hdr)
}

/// Maximale Anzahl an Widerrufszielen pro `KeyPlan`-Record (analog zu [`KeyScope::MAX_RULES`]).
pub(crate) const MAX_KEY_REVOCATION_TARGETS: usize = KeyScope::MAX_RULES;

/// Prüft, ob eine Schlüsselart den bekannten `subjects.kdb`-Konstanten entspricht.
pub(crate) fn is_valid_key_revocation_kind(kind: u8) -> bool {
    matches!(
        kind,
        KeyRevocationTarget::KIND_SUBJECT
            | KeyRevocationTarget::KIND_DOCUMENT
            | KeyRevocationTarget::KIND_HOLD
    )
}

/// Persistierte Länge als `u16`; Überlauf ist ein Kodierungsfehler, keine stille Kürzung.
fn len_u16(len: usize, what: &'static str) -> Result<u16, ErasureError> {
    u16::try_from(len).map_err(|_| ErasureError::InvalidTarget(what))
}

/// Layer-Tag-Kodierung (§5.2, normativ).
pub(crate) fn encode_layer(layer: &WitnessLayer, out: &mut Vec<u8>) -> Result<(), ErasureError> {
    match layer {
        WitnessLayer::LsmMemtable => out.push(1),
        WitnessLayer::SsTableAllLevels => out.push(2),
        WitnessLayer::HnswIndex => out.push(3),
        WitnessLayer::WalAllSegments => out.push(4),
        WitnessLayer::CsrGraph => out.push(5),
        WitnessLayer::EmbeddingCache => out.push(7),
        WitnessLayer::TextSegments => out.push(8),
        WitnessLayer::VectorSegments => out.push(9),
        WitnessLayer::Checkpoints => out.push(10),
        WitnessLayer::Quarantine => out.push(11),
        WitnessLayer::Custom(s) => {
            let b = s.as_bytes();
            if b.len() > 64 {
                return Err(ErasureError::InvalidTarget(
                    "custom layer name exceeds 64 bytes",
                ));
            }
            out.push(0xFF);
            // b.len() ≤ 64 (oben geprüft) ⇒ passt verlustfrei in u8.
            out.push(
                u8::try_from(b.len()).map_err(|_| {
                    ErasureError::InvalidTarget("custom layer name exceeds 64 bytes")
                })?,
            );
            out.extend_from_slice(b);
        }
    }
    Ok(())
}

/// Dekodiert einen Layer-Tag aus `CursorReader`.
pub(crate) fn decode_layer(r: &mut ByteReader<'_>) -> Result<WitnessLayer, ErasureError> {
    let tag = r.read_u8()?;
    match tag {
        1 => Ok(WitnessLayer::LsmMemtable),
        2 => Ok(WitnessLayer::SsTableAllLevels),
        3 => Ok(WitnessLayer::HnswIndex),
        4 => Ok(WitnessLayer::WalAllSegments),
        5 => Ok(WitnessLayer::CsrGraph),
        // 6: reserviert (ehem. KvCacheSegments, entfernt). Nicht wiederverwenden.
        7 => Ok(WitnessLayer::EmbeddingCache),
        8 => Ok(WitnessLayer::TextSegments),
        9 => Ok(WitnessLayer::VectorSegments),
        10 => Ok(WitnessLayer::Checkpoints),
        11 => Ok(WitnessLayer::Quarantine),
        0xFF => {
            let len = r.read_u8()? as usize;
            if len > 64 {
                return Err(ErasureError::Io(
                    "custom layer name exceeds 64 bytes".into(),
                ));
            }
            let bytes = r.read_bytes(len)?;
            let s = std::str::from_utf8(bytes)
                .map_err(|_| ErasureError::Io("invalid utf-8 in custom layer".into()))?;
            Ok(WitnessLayer::Custom(s.to_string()))
        }
        _ => Err(ErasureError::Io("unknown witness layer tag".into())),
    }
}

pub(crate) fn layer_sort_key(layer: &WitnessLayer) -> (u8, &str) {
    match layer {
        WitnessLayer::LsmMemtable => (1, ""),
        WitnessLayer::SsTableAllLevels => (2, ""),
        WitnessLayer::HnswIndex => (3, ""),
        WitnessLayer::WalAllSegments => (4, ""),
        WitnessLayer::CsrGraph => (5, ""),
        WitnessLayer::EmbeddingCache => (7, ""),
        WitnessLayer::TextSegments => (8, ""),
        WitnessLayer::VectorSegments => (9, ""),
        WitnessLayer::Checkpoints => (10, ""),
        WitnessLayer::Quarantine => (11, ""),
        WitnessLayer::Custom(s) => (0xFF, s.as_str()),
    }
}

pub(crate) fn encode_reason(r: &ErasureReason) -> u8 {
    match r {
        ErasureReason::UserRequest => 1,
        ErasureReason::LegalRequest => 2,
        ErasureReason::RetentionExpiry => 3,
        ErasureReason::OperatorAction => 4,
        ErasureReason::TenantOffboarding => 5,
        _ => 1,
    }
}

pub(crate) fn decode_reason(tag: u8) -> ErasureReason {
    match tag {
        1 => ErasureReason::UserRequest,
        2 => ErasureReason::LegalRequest,
        3 => ErasureReason::RetentionExpiry,
        4 => ErasureReason::OperatorAction,
        5 => ErasureReason::TenantOffboarding,
        _ => ErasureReason::UserRequest,
    }
}

fn encode_reinsert_policy(p: ReinsertPolicy) -> u8 {
    match p {
        ReinsertPolicy::Deny => 0,
        ReinsertPolicy::AllowAfterSealed => 1,
    }
}

fn decode_reinsert_policy(tag: u8) -> Result<ReinsertPolicy, ErasureError> {
    match tag {
        0 => Ok(ReinsertPolicy::Deny),
        1 => Ok(ReinsertPolicy::AllowAfterSealed),
        _ => Err(ErasureError::Io("invalid reinsert policy tag".into())),
    }
}

fn encode_target_kind(k: TargetKind) -> u8 {
    match k {
        TargetKind::Document => 1,
        TargetKind::Collection => 2,
        TargetKind::Tenant => 3,
        TargetKind::Subject => 4,
        TargetKind::DocumentReplace => 5,
        TargetKind::Superseded => 6,
        _ => 4,
    }
}

fn decode_target_kind(tag: u8) -> Result<TargetKind, ErasureError> {
    match tag {
        1 => Ok(TargetKind::Document),
        2 => Ok(TargetKind::Collection),
        3 => Ok(TargetKind::Tenant),
        4 => Ok(TargetKind::Subject),
        5 => Ok(TargetKind::DocumentReplace),
        6 => Ok(TargetKind::Superseded),
        _ => Err(ErasureError::Io("invalid target kind tag".into())),
    }
}

pub(crate) fn encode_error_kind(k: LayerErrorKind) -> u8 {
    match k {
        LayerErrorKind::Retryable => 1,
        LayerErrorKind::Permanent => 2,
        LayerErrorKind::Poisoned => 3,
        LayerErrorKind::ScopeViolation => 4,
        LayerErrorKind::Cancelled => 5,
    }
}

pub(crate) fn decode_error_kind(tag: u8) -> Result<LayerErrorKind, ErasureError> {
    match tag {
        1 => Ok(LayerErrorKind::Retryable),
        2 => Ok(LayerErrorKind::Permanent),
        3 => Ok(LayerErrorKind::Poisoned),
        4 => Ok(LayerErrorKind::ScopeViolation),
        5 => Ok(LayerErrorKind::Cancelled),
        _ => Err(ErasureError::Io("invalid layer error kind tag".into())),
    }
}

pub(crate) fn encode_exceptions(
    excs: &[ErasureException],
    out: &mut Vec<u8>,
) -> Result<(), ErasureError> {
    let n = u16::try_from(excs.len())
        .map_err(|_| ErasureError::InvalidTarget("too many exceptions"))?;
    out.extend_from_slice(&n.to_le_bytes());
    for exc in excs {
        match exc {
            ErasureException::OutOfScopeExternalCopies => out.push(1),
            ErasureException::LegalHold { checkpoint } => {
                let b = checkpoint.as_bytes();
                let len = u8::try_from(b.len())
                    .map_err(|_| ErasureError::InvalidTarget("checkpoint name > 255 bytes"))?;
                out.push(2);
                out.push(len);
                out.extend_from_slice(b);
            }
            ErasureException::NotMeasured { layer } => {
                let b = layer.as_bytes();
                let len = u8::try_from(b.len())
                    .map_err(|_| ErasureError::InvalidTarget("layer name > 255 bytes"))?;
                out.push(3);
                out.push(len);
                out.extend_from_slice(b);
            }
            ErasureException::FeatureDisabled { layer } => {
                let b = layer.as_bytes();
                let len = u8::try_from(b.len())
                    .map_err(|_| ErasureError::InvalidTarget("layer name > 255 bytes"))?;
                out.push(4);
                out.push(len);
                out.extend_from_slice(b);
            }
            ErasureException::Unprovenanced { objects } => {
                out.push(5);
                out.extend_from_slice(&objects.to_le_bytes());
            }
            ErasureException::OverlappingSnapshotPinned { min_seq } => {
                out.push(6);
                out.extend_from_slice(&min_seq.to_le_bytes());
            }
            ErasureException::ExternalHardlink { files } => {
                out.push(7);
                out.extend_from_slice(&files.to_le_bytes());
            }
            _ => out.push(1),
        }
    }
    Ok(())
}

pub(crate) fn decode_exceptions(
    r: &mut ByteReader<'_>,
) -> Result<Vec<ErasureException>, ErasureError> {
    let n = r.read_u16()? as usize;
    let mut out = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let tag = r.read_u8()?;
        match tag {
            1 => out.push(ErasureException::OutOfScopeExternalCopies),
            2 => {
                let len = r.read_u8()? as usize;
                let bytes = r.read_bytes(len)?;
                let s = std::str::from_utf8(bytes)
                    .map_err(|_| ErasureError::Io("invalid utf-8 in LegalHold".into()))?;
                out.push(ErasureException::LegalHold {
                    checkpoint: s.to_string(),
                });
            }
            3 => {
                let len = r.read_u8()? as usize;
                let bytes = r.read_bytes(len)?;
                let s = std::str::from_utf8(bytes)
                    .map_err(|_| ErasureError::Io("invalid utf-8 in NotMeasured".into()))?;
                out.push(ErasureException::NotMeasured {
                    layer: s.to_string(),
                });
            }
            4 => {
                let len = r.read_u8()? as usize;
                let bytes = r.read_bytes(len)?;
                let s = std::str::from_utf8(bytes)
                    .map_err(|_| ErasureError::Io("invalid utf-8 in FeatureDisabled".into()))?;
                out.push(ErasureException::FeatureDisabled {
                    layer: s.to_string(),
                });
            }
            5 => {
                let objects = r.read_u64()?;
                out.push(ErasureException::Unprovenanced { objects });
            }
            6 => {
                let min_seq = r.read_u64()?;
                out.push(ErasureException::OverlappingSnapshotPinned { min_seq });
            }
            7 => {
                let files = r.read_u32()?;
                out.push(ErasureException::ExternalHardlink { files });
            }
            _ => return Err(ErasureError::Io("unknown exception tag".into())),
        }
    }
    Ok(out)
}

pub(crate) fn encode_resolved_scope(scope: &ResolvedScope) -> Result<Vec<u8>, ErasureError> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&scope.id.0);
    out.push(encode_target_kind(scope.target_kind));
    out.extend_from_slice(&scope.plan_hash);

    let rules = scope.keys.rules();
    let n_rules = u32::try_from(rules.len())
        .map_err(|_| ErasureError::InvalidTarget("too many scope rules"))?;
    out.extend_from_slice(&n_rules.to_le_bytes());
    for (pat, verdict) in rules {
        let v_tag = match verdict {
            Verdict::Out => 0u8,
            Verdict::In => 1u8,
        };
        let k_tag = match pat {
            KeyPattern::Prefix(_) => 1u8,
            KeyPattern::Exact(_) => 2u8,
        };
        out.push(v_tag);
        out.push(k_tag);
        let b = pat.bytes();
        let len =
            u32::try_from(b.len()).map_err(|_| ErasureError::InvalidTarget("pattern too large"))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(b);
    }

    let n_docs = u32::try_from(scope.docs.len())
        .map_err(|_| ErasureError::InvalidTarget("too many doc scopes"))?;
    out.extend_from_slice(&n_docs.to_le_bytes());
    for ds in &scope.docs {
        match ds {
            DocScope::Set {
                tenant,
                collection,
                docs,
            } => {
                out.push(1);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                let cb = collection.as_bytes();
                let clen = u32::try_from(cb.len())
                    .map_err(|_| ErasureError::InvalidTarget("collection name too long"))?;
                out.extend_from_slice(&clen.to_le_bytes());
                out.extend_from_slice(cb);
                let nd = u32::try_from(docs.len())
                    .map_err(|_| ErasureError::InvalidTarget("too many doc ids"))?;
                out.extend_from_slice(&nd.to_le_bytes());
                for doc_id in docs {
                    out.extend_from_slice(&doc_id.0.to_le_bytes());
                }
            }
            DocScope::Collection { tenant, collection } => {
                out.push(2);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                let cb = collection.as_bytes();
                let clen = u32::try_from(cb.len())
                    .map_err(|_| ErasureError::InvalidTarget("collection name too long"))?;
                out.extend_from_slice(&clen.to_le_bytes());
                out.extend_from_slice(cb);
            }
            DocScope::Tenant { tenant } => {
                out.push(3);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
            }
        }
    }

    out.extend_from_slice(&scope.unprovenanced.to_le_bytes());
    Ok(out)
}

pub(crate) fn decode_resolved_scope(blob: &[u8]) -> Result<ResolvedScope, ErasureError> {
    let mut r = ByteReader::new(blob);
    let id = ErasureId(r.read_arr32_or_16()?);
    let target_kind = decode_target_kind(r.read_u8()?)?;
    let plan_hash = r.read_arr32()?;

    let n_rules = r.read_u32()? as usize;
    if n_rules > KeyScope::MAX_RULES {
        return Err(ErasureError::Io(
            "rule count exceeds KeyScope::MAX_RULES".into(),
        ));
    }
    let mut rules = Vec::with_capacity(n_rules);
    for _ in 0..n_rules {
        let v_tag = r.read_u8()?;
        let k_tag = r.read_u8()?;
        let len = r.read_u32()? as usize;
        let bytes = r.read_bytes(len)?.to_vec();
        let verdict = match v_tag {
            0 => Verdict::Out,
            1 => Verdict::In,
            _ => return Err(ErasureError::Io("invalid verdict tag".into())),
        };
        let pat = match k_tag {
            1 => KeyPattern::Prefix(bytes),
            2 => KeyPattern::Exact(bytes),
            _ => return Err(ErasureError::Io("invalid pattern kind tag".into())),
        };
        rules.push((pat, verdict));
    }
    let keys = KeyScope::new(rules)?;

    let n_docs = r.read_u32()? as usize;
    let mut docs = Vec::with_capacity(n_docs.min(1024));
    for _ in 0..n_docs {
        let tag = r.read_u8()?;
        match tag {
            1 => {
                let tenant_raw = r.read_u64()?;
                let tenant = TenantId::try_new(tenant_raw)
                    .map_err(|_| ErasureError::Io("invalid tenant id".into()))?;
                let clen = r.read_u32()? as usize;
                let cbytes = r.read_bytes(clen)?;
                let collection = std::str::from_utf8(cbytes)
                    .map_err(|_| ErasureError::Io("invalid collection utf-8".into()))?
                    .to_string();
                let nd = r.read_u32()? as usize;
                let mut set = BTreeSet::new();
                for _ in 0..nd {
                    let doc = DocId(r.read_u64()?);
                    set.insert(doc);
                }
                docs.push(DocScope::Set {
                    tenant,
                    collection,
                    docs: set,
                });
            }
            2 => {
                let tenant_raw = r.read_u64()?;
                let tenant = TenantId::try_new(tenant_raw)
                    .map_err(|_| ErasureError::Io("invalid tenant id".into()))?;
                let clen = r.read_u32()? as usize;
                let cbytes = r.read_bytes(clen)?;
                let collection = std::str::from_utf8(cbytes)
                    .map_err(|_| ErasureError::Io("invalid collection utf-8".into()))?
                    .to_string();
                docs.push(DocScope::Collection { tenant, collection });
            }
            3 => {
                let tenant_raw = r.read_u64()?;
                let tenant = TenantId::try_new(tenant_raw)
                    .map_err(|_| ErasureError::Io("invalid tenant id".into()))?;
                docs.push(DocScope::Tenant { tenant });
            }
            _ => return Err(ErasureError::Io("invalid DocScope tag".into())),
        }
    }

    let unprovenanced = r.read_u64()?;
    if !r.is_empty() {
        return Err(ErasureError::Io("trailing bytes in plan_blob".into()));
    }

    Ok(ResolvedScope {
        id,
        target_kind,
        keys,
        docs,
        plan_hash,
        unprovenanced,
        expected_layers: Vec::new(),
    })
}

impl JournalRecord {
    pub(super) fn encode_body(&self, max_plan_bytes: u32) -> Result<Vec<u8>, ErasureError> {
        let mut body = Vec::with_capacity(96);
        match self {
            Self::Requested { .. }
            | Self::Planned { .. }
            | Self::GateIntent { .. }
            | Self::Gated { .. }
            | Self::KeysDestroying { .. }
            | Self::PurgeStart { .. } => self.encode_initiation_body(&mut body)?,
            Self::LayerProgress { .. }
            | Self::StoreProgress { .. }
            | Self::CollapseKeys { .. }
            | Self::TempFile { .. } => self.encode_progress_body(&mut body)?,
            Self::Verified { .. }
            | Self::Sealed { .. }
            | Self::Completed { .. }
            | Self::Failed { .. }
            | Self::Quarantined { .. }
            | Self::Summary { .. }
            | Self::KeysDestroyed { .. }
            | Self::KeyPlan { .. }
            | Self::CompletedV2 { .. } => self.encode_finalization_body(&mut body)?,
        }

        let body_len = u32::try_from(body.len())
            .map_err(|_| ErasureError::InvalidTarget("journal frame exceeds u32"))?;
        if body_len > max_plan_bytes {
            return Err(ErasureError::InvalidTarget(
                "journal frame exceeds max_plan_bytes",
            ));
        }
        Ok(body)
    }

    /// Kodiert Einleitungs- und Gate-Records (Tags 1–6).
    fn encode_initiation_body(&self, body: &mut Vec<u8>) -> Result<(), ErasureError> {
        match self {
            Self::Requested {
                id,
                target_hash,
                reason,
                policy,
                ts,
            } => {
                body.push(1);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(target_hash);
                body.push(encode_reason(reason));
                // Reserved legacy checkpoint_policy byte (CTXERJ01 wire compatibility).
                body.push(0);
                body.push(encode_reinsert_policy(policy.reinsert));
                body.extend_from_slice(&policy.sla_secs.to_le_bytes());
                body.push(u8::from(policy.allow_g2_unavailable));
                body.extend_from_slice(&ts.to_le_bytes());
            }
            Self::Planned {
                id,
                plan_hash,
                expected_layers,
                plan_blob,
                unprovenanced,
            } => {
                body.push(2);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(plan_hash);
                let n_layers = u8::try_from(expected_layers.len())
                    .map_err(|_| ErasureError::InvalidTarget("expected_layers > 255"))?;
                body.push(n_layers);
                for layer in expected_layers {
                    encode_layer(layer, body)?;
                }
                let blob_len = u32::try_from(plan_blob.len())
                    .map_err(|_| ErasureError::InvalidTarget("plan_blob exceeds u32"))?;
                body.extend_from_slice(&blob_len.to_le_bytes());
                body.extend_from_slice(plan_blob);
                body.extend_from_slice(&unprovenanced.to_le_bytes());
            }
            Self::GateIntent { id, ts } => {
                body.push(3);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&ts.to_le_bytes());
            }
            Self::Gated {
                id,
                gated_seq,
                epoch,
                ts,
            } => {
                body.push(4);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&gated_seq.to_le_bytes());
                body.extend_from_slice(&epoch.to_le_bytes());
                body.extend_from_slice(&ts.to_le_bytes());
            }
            Self::KeysDestroying {
                id,
                vault_generation,
            } => {
                body.push(5);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&vault_generation.to_le_bytes());
            }
            Self::PurgeStart { id, ts } => {
                body.push(6);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&ts.to_le_bytes());
            }
            _ => {
                return Err(ErasureError::InvalidTarget(
                    "unexpected record in initiation group",
                ));
            }
        }
        Ok(())
    }

    /// Kodiert Fortschritts- und Arbeitsrecords (Tags 7–10).
    fn encode_progress_body(&self, body: &mut Vec<u8>) -> Result<(), ErasureError> {
        match self {
            Self::LayerProgress {
                id,
                layer,
                cursor,
                units_done,
                bytes_freed,
                attempt,
            } => {
                if cursor.len() > 256 {
                    return Err(ErasureError::InvalidCursor);
                }
                body.push(7);
                body.extend_from_slice(&id.0);
                encode_layer(layer, body)?;
                body.extend_from_slice(
                    &len_u16(cursor.len(), "journal cursor exceeds 65535 bytes")?.to_le_bytes(),
                );
                body.extend_from_slice(cursor);
                body.extend_from_slice(&units_done.to_le_bytes());
                body.extend_from_slice(&bytes_freed.to_le_bytes());
                body.extend_from_slice(&attempt.to_le_bytes());
            }
            Self::StoreProgress {
                id,
                phase,
                cursor,
                units_done,
                bytes_freed,
                attempt,
            } => {
                if cursor.len() > 256 {
                    return Err(ErasureError::InvalidCursor);
                }
                body.push(8);
                body.extend_from_slice(&id.0);
                body.push(*phase);
                body.extend_from_slice(
                    &len_u16(cursor.len(), "journal cursor exceeds 65535 bytes")?.to_le_bytes(),
                );
                body.extend_from_slice(cursor);
                body.extend_from_slice(&units_done.to_le_bytes());
                body.extend_from_slice(&bytes_freed.to_le_bytes());
                body.extend_from_slice(&attempt.to_le_bytes());
            }
            Self::CollapseKeys { id, entries } => {
                if entries.len() > 1024 {
                    return Err(ErasureError::InvalidTarget("collapse batch > 1024"));
                }
                body.push(9);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(
                    &len_u16(
                        entries.len(),
                        "journal collapse batch exceeds 65535 entries",
                    )?
                    .to_le_bytes(),
                );
                for (k, keep_from) in entries {
                    let klen = u16::try_from(k.len())
                        .map_err(|_| ErasureError::InvalidTarget("collapse key > 64 KiB"))?;
                    body.extend_from_slice(&klen.to_le_bytes());
                    body.extend_from_slice(k);
                    body.extend_from_slice(&keep_from.to_le_bytes());
                }
            }
            Self::TempFile { id, path } => {
                let pb = path.as_bytes();
                let plen = u16::try_from(pb.len())
                    .map_err(|_| ErasureError::InvalidTarget("temp path > 64 KiB"))?;
                body.push(10);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&plen.to_le_bytes());
                body.extend_from_slice(pb);
            }
            _ => {
                return Err(ErasureError::InvalidTarget(
                    "unexpected record in progress group",
                ));
            }
        }
        Ok(())
    }

    /// Kodiert Abschluss-, Fehler- und Schlüsselplan-Records (Tags 11–19).
    fn encode_finalization_body(&self, body: &mut Vec<u8>) -> Result<(), ErasureError> {
        match self {
            Self::Verified {
                id,
                witness_root,
                attempt,
            } => {
                body.push(11);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(witness_root);
                body.extend_from_slice(&attempt.to_le_bytes());
            }
            Self::Sealed {
                id,
                guarantee,
                exceptions,
            } => {
                body.push(12);
                body.extend_from_slice(&id.0);
                // Reserved legacy ledger_index slot (CTXERJ01 wire compatibility).
                body.extend_from_slice(&(-1i64).to_le_bytes());
                body.push(*guarantee);
                encode_exceptions(exceptions, body)?;
            }
            Self::Completed { id, ts } => {
                body.push(13);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&ts.to_le_bytes());
            }
            Self::Failed {
                id,
                layer,
                kind,
                attempt,
            } => {
                body.push(14);
                body.extend_from_slice(&id.0);
                match layer {
                    Some(l) => {
                        body.push(1);
                        encode_layer(l, body)?;
                    }
                    None => body.push(0),
                }
                body.push(encode_error_kind(*kind));
                body.extend_from_slice(&attempt.to_le_bytes());
            }
            Self::Quarantined { id, layer } => {
                body.push(15);
                body.extend_from_slice(&id.0);
                encode_layer(layer, body)?;
            }
            Self::Summary {
                id_hmac,
                plan_hmac,
                guarantee,
                completed_at,
            } => {
                body.push(16);
                body.extend_from_slice(id_hmac);
                body.extend_from_slice(plan_hmac);
                body.push(*guarantee);
                body.extend_from_slice(&completed_at.to_le_bytes());
            }
            Self::KeysDestroyed { id, key_epoch } => {
                body.push(17);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&key_epoch.to_le_bytes());
            }
            Self::KeyPlan { id, targets } => {
                if targets.len() > MAX_KEY_REVOCATION_TARGETS {
                    return Err(ErasureError::InvalidTarget(
                        "key revocation plan exceeds maximum target count (4096)",
                    ));
                }
                body.push(18);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(
                    &len_u16(targets.len(), "key revocation plan exceeds 65535 targets")?
                        .to_le_bytes(),
                );
                for target in targets {
                    if !is_valid_key_revocation_kind(target.kind) {
                        return Err(ErasureError::InvalidTarget("invalid key revocation kind"));
                    }
                    body.push(target.kind);
                    body.extend_from_slice(&target.id_hash);
                }
            }
            Self::CompletedV2 { id, ts, purged_seq } => {
                body.push(19);
                body.extend_from_slice(&id.0);
                body.extend_from_slice(&ts.to_le_bytes());
                body.extend_from_slice(&purged_seq.to_le_bytes());
            }
            _ => {
                return Err(ErasureError::InvalidTarget(
                    "unexpected record in finalization group",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn encode_frame(&self, max_plan_bytes: u32) -> Result<Vec<u8>, ErasureError> {
        let body = self.encode_body(max_plan_bytes)?;
        let body_len = u32::try_from(body.len())
            .map_err(|_| ErasureError::InvalidTarget("journal frame exceeds u32"))?;
        let crc = crc32fast::hash(&body);
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN_V1 + body.len());
        frame.extend_from_slice(&body_len.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(&body);
        Ok(frame)
    }

    pub(crate) fn encode_frame_v2(
        &self,
        max_plan_bytes: u32,
        frame_offset: u64,
        file_key: &KeyManager,
    ) -> Result<Vec<u8>, ErasureError> {
        let body = self.encode_body(max_plan_bytes)?;
        let ct_len = u32::try_from(body.len())
            .map_err(|_| ErasureError::InvalidTarget("journal frame exceeds u32"))?;
        let aad = journal_v2_aad(frame_offset, ct_len);
        let (ct, nonce, tag) = file_key
            .encrypt_auto_nonce_with_aad(&aad, &body)
            .map_err(|e| ErasureError::Io(format!("journal frame encryption failed: {e}")))?;
        if ct.len() != body.len() {
            return Err(ErasureError::Io(
                "unexpected journal ciphertext length".into(),
            ));
        }
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN_V2 + ct.len());
        frame.extend_from_slice(&ct_len.to_le_bytes());
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(&tag);
        frame.extend_from_slice(&ct);
        Ok(frame)
    }

    pub(crate) fn decode_body(body: &[u8]) -> Result<Self, ErasureError> {
        let mut r = ByteReader::new(body);
        let rec_type = r.read_u8()?;
        let rec = match rec_type {
            1..=6 => Self::decode_initiation_record(rec_type, &mut r)?,
            7..=10 => Self::decode_progress_record(rec_type, &mut r)?,
            11..=19 => Self::decode_finalization_record(rec_type, &mut r)?,
            _ => return Err(ErasureError::Io("unknown journal record type".into())),
        };
        if !r.is_empty() {
            return Err(ErasureError::Io("trailing bytes in journal frame".into()));
        }
        Ok(rec)
    }

    /// Dekodiert Einleitungs- und Gate-Records (Tags 1–6).
    fn decode_initiation_record(
        rec_type: u8,
        r: &mut ByteReader<'_>,
    ) -> Result<Self, ErasureError> {
        match rec_type {
            1 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let target_hash = r.read_arr32()?;
                let reason = decode_reason(r.read_u8()?);
                let _legacy_checkpoint = r.read_u8()?;
                let reinsert = decode_reinsert_policy(r.read_u8()?)?;
                let sla_secs = r.read_u64()?;
                let allow_g2_unavailable = r.read_u8()? != 0;
                let ts = r.read_u64()?;
                Ok(Self::Requested {
                    id,
                    target_hash,
                    reason,
                    policy: ErasurePolicy {
                        reinsert,
                        sla_secs,
                        allow_g2_unavailable,
                    },
                    ts,
                })
            }
            2 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let plan_hash = r.read_arr32()?;
                let n_layers = r.read_u8()? as usize;
                let mut expected_layers = Vec::with_capacity(n_layers);
                for _ in 0..n_layers {
                    expected_layers.push(decode_layer(r)?);
                }
                let blob_len = r.read_u32()? as usize;
                let plan_blob = r.read_bytes(blob_len)?.to_vec();
                let unprovenanced = r.read_u64()?;
                Ok(Self::Planned {
                    id,
                    plan_hash,
                    expected_layers,
                    plan_blob,
                    unprovenanced,
                })
            }
            3 => Ok(Self::GateIntent {
                id: ErasureId(r.read_arr32_or_16()?),
                ts: r.read_u64()?,
            }),
            4 => Ok(Self::Gated {
                id: ErasureId(r.read_arr32_or_16()?),
                gated_seq: r.read_u64()?,
                epoch: r.read_u64()?,
                ts: r.read_u64()?,
            }),
            5 => Ok(Self::KeysDestroying {
                id: ErasureId(r.read_arr32_or_16()?),
                vault_generation: r.read_u64()?,
            }),
            6 => Ok(Self::PurgeStart {
                id: ErasureId(r.read_arr32_or_16()?),
                ts: r.read_u64()?,
            }),
            _ => Err(ErasureError::Io("unknown initiation record type".into())),
        }
    }

    /// Dekodiert Fortschritts- und Arbeitsrecords (Tags 7–10).
    fn decode_progress_record(rec_type: u8, r: &mut ByteReader<'_>) -> Result<Self, ErasureError> {
        match rec_type {
            7 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let layer = decode_layer(r)?;
                let clen = r.read_u16()? as usize;
                if clen > 256 {
                    return Err(ErasureError::Io("cursor len > 256".into()));
                }
                let cursor = r.read_bytes(clen)?.to_vec();
                let units_done = r.read_u64()?;
                let bytes_freed = r.read_u64()?;
                let attempt = r.read_u32()?;
                Ok(Self::LayerProgress {
                    id,
                    layer,
                    cursor,
                    units_done,
                    bytes_freed,
                    attempt,
                })
            }
            8 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let phase = r.read_u8()?;
                let clen = r.read_u16()? as usize;
                if clen > 256 {
                    return Err(ErasureError::Io("cursor len > 256".into()));
                }
                let cursor = r.read_bytes(clen)?.to_vec();
                let units_done = r.read_u64()?;
                let bytes_freed = r.read_u64()?;
                let attempt = r.read_u32()?;
                Ok(Self::StoreProgress {
                    id,
                    phase,
                    cursor,
                    units_done,
                    bytes_freed,
                    attempt,
                })
            }
            9 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let n = r.read_u16()? as usize;
                if n > 1024 {
                    return Err(ErasureError::Io("collapse batch > 1024".into()));
                }
                let mut entries = Vec::with_capacity(n);
                for _ in 0..n {
                    let klen = r.read_u16()? as usize;
                    let key = r.read_bytes(klen)?.to_vec();
                    let keep_from = r.read_u64()?;
                    entries.push((key, keep_from));
                }
                Ok(Self::CollapseKeys { id, entries })
            }
            10 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let plen = r.read_u16()? as usize;
                let pbytes = r.read_bytes(plen)?;
                let path = std::str::from_utf8(pbytes)
                    .map_err(|_| ErasureError::Io("invalid utf-8 in TempFile".into()))?
                    .to_string();
                Ok(Self::TempFile { id, path })
            }
            _ => Err(ErasureError::Io("unknown progress record type".into())),
        }
    }

    /// Dekodiert Abschluss-, Fehler- und Schlüsselplan-Records (Tags 11–19).
    fn decode_finalization_record(
        rec_type: u8,
        r: &mut ByteReader<'_>,
    ) -> Result<Self, ErasureError> {
        match rec_type {
            11 => Ok(Self::Verified {
                id: ErasureId(r.read_arr32_or_16()?),
                witness_root: r.read_arr32()?,
                attempt: r.read_u32()?,
            }),
            12 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let _legacy_ledger_index = r.read_i64()?;
                Ok(Self::Sealed {
                    id,
                    guarantee: r.read_u8()?,
                    exceptions: decode_exceptions(r)?,
                })
            }
            13 => Ok(Self::Completed {
                id: ErasureId(r.read_arr32_or_16()?),
                ts: r.read_u64()?,
            }),
            14 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let layer_present = r.read_u8()?;
                let layer = if layer_present != 0 {
                    Some(decode_layer(r)?)
                } else {
                    None
                };
                let kind = decode_error_kind(r.read_u8()?)?;
                let attempt = r.read_u32()?;
                Ok(Self::Failed {
                    id,
                    layer,
                    kind,
                    attempt,
                })
            }
            15 => Ok(Self::Quarantined {
                id: ErasureId(r.read_arr32_or_16()?),
                layer: decode_layer(r)?,
            }),
            16 => Ok(Self::Summary {
                id_hmac: r.read_arr32()?,
                plan_hmac: r.read_arr32()?,
                guarantee: r.read_u8()?,
                completed_at: r.read_u64()?,
            }),
            17 => Ok(Self::KeysDestroyed {
                id: ErasureId(r.read_arr32_or_16()?),
                key_epoch: r.read_u64()?,
            }),
            18 => {
                let id = ErasureId(r.read_arr32_or_16()?);
                let n = usize::from(r.read_u16()?);
                if n > MAX_KEY_REVOCATION_TARGETS {
                    return Err(ErasureError::Io(
                        "key revocation plan exceeds maximum target count".into(),
                    ));
                }
                let mut targets = Vec::with_capacity(n);
                for _ in 0..n {
                    let kind = r.read_u8()?;
                    if !is_valid_key_revocation_kind(kind) {
                        return Err(ErasureError::Io("invalid key revocation kind".into()));
                    }
                    let id_hash = r.read_arr32_or_16()?;
                    targets.push(KeyRevocationTarget { kind, id_hash });
                }
                Ok(Self::KeyPlan { id, targets })
            }
            19 => Ok(Self::CompletedV2 {
                id: ErasureId(r.read_arr32_or_16()?),
                ts: r.read_u64()?,
                purged_seq: r.read_u64()?,
            }),
            _ => Err(ErasureError::Io("unknown finalization record type".into())),
        }
    }
}

pub(crate) struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    pub(crate) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ErasureError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| ErasureError::Io("offset overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| ErasureError::Io("unexpected EOF in binary layout".into()))?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, ErasureError> {
        let b = self.read_bytes(1)?;
        b.first()
            .copied()
            .ok_or_else(|| ErasureError::Io("unexpected EOF".into()))
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16, ErasureError> {
        let b = self.read_bytes(2)?;
        let arr: [u8; 2] = b
            .try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))?;
        Ok(u16::from_le_bytes(arr))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, ErasureError> {
        let b = self.read_bytes(4)?;
        let arr: [u8; 4] = b
            .try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))?;
        Ok(u32::from_le_bytes(arr))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64, ErasureError> {
        let b = self.read_bytes(8)?;
        let arr: [u8; 8] = b
            .try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))?;
        Ok(u64::from_le_bytes(arr))
    }

    pub(crate) fn read_i64(&mut self) -> Result<i64, ErasureError> {
        let b = self.read_bytes(8)?;
        let arr: [u8; 8] = b
            .try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))?;
        Ok(i64::from_le_bytes(arr))
    }

    pub(crate) fn read_arr32_or_16(&mut self) -> Result<[u8; 16], ErasureError> {
        let b = self.read_bytes(16)?;
        b.try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))
    }

    pub(crate) fn read_arr32(&mut self) -> Result<[u8; 32], ErasureError> {
        let b = self.read_bytes(32)?;
        b.try_into()
            .map_err(|_| ErasureError::Io("unexpected EOF".into()))
    }
}

/// Sucht an jeder Position hinter dem Bruch nach einem vollständigen Frame mit passender
/// Integritätsprüfung (v1: CRC-32; v2: AEAD mit Positions-AAD) und dekodierbarem Inhalt.
/// Position 0 ist der bereits verworfene Frame selbst.
pub(super) fn contains_valid_frame(
    tail: &[u8],
    base_offset: u64,
    max_plan_bytes: u32,
    version: u16,
    file_key: Option<&KeyManager>,
) -> bool {
    (1..tail.len()).any(|start| {
        let Some(rest) = tail.get(start..) else {
            return false;
        };
        let Some((len_arr, rest)) = rest.split_first_chunk::<4>() else {
            return false;
        };
        let payload_len = u32::from_le_bytes(*len_arr);
        if payload_len == 0 || payload_len > max_plan_bytes {
            return false;
        }
        if version == JOURNAL_VERSION_ENC {
            let Some(fk) = file_key else {
                return false;
            };
            let Some((nonce, rest)) = rest.split_first_chunk::<12>() else {
                return false;
            };
            let Some((tag, rest)) = rest.split_first_chunk::<16>() else {
                return false;
            };
            let Some(ct) = rest.get(..payload_len as usize) else {
                return false;
            };
            let Ok(delta) = u64::try_from(start) else {
                return false;
            };
            let Some(frame_offset) = base_offset.checked_add(delta) else {
                return false;
            };
            let aad = journal_v2_aad(frame_offset, payload_len);
            match fk.decrypt_with_nonce_and_aad(nonce, &aad, ct, tag) {
                Ok(plain) => JournalRecord::decode_body(&plain).is_ok(),
                Err(_) => false,
            }
        } else {
            let Some((crc_arr, rest)) = rest.split_first_chunk::<4>() else {
                return false;
            };
            let Some(body) = rest.get(..payload_len as usize) else {
                return false;
            };
            crc32fast::hash(body) == u32::from_le_bytes(*crc_arr)
                && JournalRecord::decode_body(body).is_ok()
        }
    })
}
