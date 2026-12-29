//! Kodierung von Ausnahmen und aufgelöstem Löschbereich.

use super::*;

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

/// Die 0 ist [`TenantId::SYSTEM`] und gültig; `try_new` lehnt sie nur für Benutzer ab. Ein
/// abgelehnter Plan sperrt beim nächsten Öffnen den ganzen Store (fail-closed).
pub(super) fn decode_tenant(raw: u64) -> Result<TenantId, ErasureError> {
    if raw == 0 {
        return Ok(TenantId::SYSTEM);
    }
    TenantId::try_new(raw).map_err(|_| ErasureError::Io("invalid tenant id".into()))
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
                let tenant = decode_tenant(tenant_raw)?;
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
                let tenant = decode_tenant(tenant_raw)?;
                let clen = r.read_u32()? as usize;
                let cbytes = r.read_bytes(clen)?;
                let collection = std::str::from_utf8(cbytes)
                    .map_err(|_| ErasureError::Io("invalid collection utf-8".into()))?
                    .to_string();
                docs.push(DocScope::Collection { tenant, collection });
            }
            3 => {
                let tenant_raw = r.read_u64()?;
                let tenant = decode_tenant(tenant_raw)?;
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
