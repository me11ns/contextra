//! Payload- und Frame-Kodierung für `MFW5`.

use super::frame::{build_frame_aad, build_frame_nonce, FrameHead, FrameSite, FRAME_HEAD_LEN};
use super::MAX_MFW5_PAYLOAD_LEN;
use contextra_crypto::KeyManager;
use contextra_ports::{DurableBatch, WalOp};
use contextra_types::{ContextraError, Result};

/// Kodiert den unverschlüsselten Payload `[commit_seq | commit_unix_ms | op_count | ops..]`.
pub fn encode_batch_payload(batch: &DurableBatch) -> Result<Vec<u8>> {
    let op_count = u32::try_from(batch.ops.len())
        .map_err(|_| ContextraError::invalid_input("MFW5 op_count exceeds u32"))?;
    let mut out = Vec::with_capacity(32 + batch.ops.len() * 32);
    out.extend_from_slice(&batch.commit_seq.as_u64().to_le_bytes());
    out.extend_from_slice(&batch.commit_unix_ms.to_le_bytes());
    out.extend_from_slice(&op_count.to_le_bytes());

    for op in &batch.ops {
        match op {
            WalOp::PutRecord {
                tenant,
                col,
                gen,
                slot,
                record_bytes,
            } => {
                out.push(0x01);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
                out.extend_from_slice(&gen.as_u64().to_le_bytes());
                out.extend_from_slice(&slot.as_u32().to_le_bytes());
                write_bytes_u32(&mut out, record_bytes)?;
            }
            WalOp::PutVector {
                tenant,
                col,
                slot,
                dim,
                values,
            } => {
                let count = u32::try_from(values.len()).map_err(|_| {
                    ContextraError::invalid_input("PutVector value count exceeds u32")
                })?;
                out.push(0x02);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
                out.extend_from_slice(&slot.as_u32().to_le_bytes());
                out.extend_from_slice(&dim.to_le_bytes());
                out.extend_from_slice(&count.to_le_bytes());
                for &v in values {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            WalOp::Retire {
                tenant,
                col,
                gen,
                slot,
            } => {
                out.push(0x03);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
                out.extend_from_slice(&gen.as_u64().to_le_bytes());
                out.extend_from_slice(&slot.as_u32().to_le_bytes());
            }
            WalOp::PutManifest {
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            } => {
                out.push(0x04);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
                match expected_version {
                    Some(v) => {
                        out.push(1);
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                    None => {
                        out.push(0);
                        out.extend_from_slice(&0u64.to_le_bytes());
                    }
                }
                let dk = doc_key.as_bytes();
                let dk_len = u16::try_from(dk.len()).map_err(|_| {
                    ContextraError::invalid_input("PutManifest doc_key exceeds u16")
                })?;
                out.extend_from_slice(&dk_len.to_le_bytes());
                out.extend_from_slice(dk);
                write_bytes_u32(&mut out, manifest_bytes)?;
            }
            WalOp::KvPut { key, value } => {
                out.push(0x05);
                write_bytes_u32(&mut out, key)?;
                write_bytes_u32(&mut out, value)?;
            }
            WalOp::KvDelete { key } => {
                out.push(0x06);
                write_bytes_u32(&mut out, key)?;
            }
            WalOp::PutSealedVector {
                tenant,
                col,
                slot,
                dim,
                sealed_bytes,
            } => {
                out.push(0x07);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
                out.extend_from_slice(&slot.as_u32().to_le_bytes());
                out.extend_from_slice(&dim.to_le_bytes());
                write_bytes_u32(&mut out, sealed_bytes)?;
            }
            WalOp::DropCollection { tenant, col } => {
                out.push(0x08);
                out.extend_from_slice(&tenant.as_u64().to_le_bytes());
                out.extend_from_slice(&col.as_u32().to_le_bytes());
            }
        }
    }

    if out.len() > MAX_MFW5_PAYLOAD_LEN {
        return Err(ContextraError::InvalidInput(
            format!(
                "MFW5 frame payload ({}) exceeds MAX_MFW5_PAYLOAD_LEN ({MAX_MFW5_PAYLOAD_LEN})",
                out.len()
            )
            .into(),
        ));
    }
    Ok(out)
}

/// Kodiert einen vollständigen `MFW5`-Frame (Klartext oder AES-256-GCM-SIV-verkettet).
///
/// Liefert `(frame_bytes, new_tag)`. Im Klartextfall ist `new_tag == [0u8; 16]`.
pub fn encode_frame(
    batch: &DurableBatch,
    site: FrameSite<'_>,
    boot_random: &[u8; 8],
    frame_counter: u32,
    key_manager: Option<&KeyManager>,
) -> Result<(Vec<u8>, [u8; 16])> {
    // Ein Leser verwürfe den Frame, nachdem der Commit bestätigt ist.
    if site.durable_to > site.offset {
        return Err(ContextraError::Internal(
            format!(
                "MFW5 frame at {} claims {} as confirmed",
                site.offset, site.durable_to
            )
            .into(),
        ));
    }
    let payload = encode_batch_payload(batch)?;
    let len = u32::try_from(payload.len())
        .map_err(|_| ContextraError::invalid_input("MFW5 frame len exceeds u32"))?;
    let end = !len;
    let head = FrameHead::encode(len, site);

    if let Some(km) = key_manager {
        let nonce = build_frame_nonce(boot_random, frame_counter);
        let aad = build_frame_aad(site);
        let (ct, tag) = km
            .encrypt_with_nonce_and_aad(&nonce, &aad, &payload)
            .map_err(|e| {
                ContextraError::Crypto(format!("MFW5 frame encrypt failed: {e}").into())
            })?;
        let mut frame = Vec::with_capacity(FRAME_HEAD_LEN + 32 + ct.len());
        frame.extend_from_slice(&head);
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(&ct);
        frame.extend_from_slice(&tag);
        frame.extend_from_slice(&end.to_le_bytes());
        Ok((frame, tag))
    } else {
        let crc = crc32fast::hash(&payload);
        let mut frame = Vec::with_capacity(FRAME_HEAD_LEN + 8 + payload.len());
        frame.extend_from_slice(&head);
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(&payload);
        frame.extend_from_slice(&end.to_le_bytes());
        Ok((frame, [0u8; 16]))
    }
}

fn write_bytes_u32(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| ContextraError::invalid_input("MFW5 field exceeds u32 length"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}
