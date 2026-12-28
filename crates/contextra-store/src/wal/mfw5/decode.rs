//! Payload- und Frame-Dekodierung sowie Frame-Prüfung für `MFW5`.

use super::frame::{build_frame_aad, FrameHead, FrameSite, Mfw5Header, FRAME_HEAD_LEN};
use super::MAX_MFW5_PAYLOAD_LEN;
use bytes::Bytes;
use contextra_crypto::KeyManager;
use contextra_ports::{DurableBatch, WalOp};
use contextra_types::{
    CatalogColId, ChunkSlot, CommitSeq, ContextraError, DocKey, GenerationId, Result, TenantId,
};

/// Dekodiert den entschlüsselten Payload in `(CommitSeq, commit_unix_ms, Vec<WalOp>)`.
pub fn decode_batch_payload(data: &[u8], frame_offset: u64) -> Result<DurableBatch> {
    let mut cur = PayloadCursor::new(data, frame_offset);
    let commit_seq = CommitSeq::from_wire(cur.read_u64_le()?);
    let commit_unix_ms = cur.read_u64_le()?;
    let op_count = usize::try_from(cur.read_u32_le()?)
        .map_err(|_| ContextraError::wal_corruption(frame_offset, "MFW5 op_count exceeds usize"))?;
    let mut ops = Vec::with_capacity(op_count.min(4096));

    for _ in 0..op_count {
        let tag = cur.read_u8()?;
        let op = match tag {
            0x01 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                let gen = GenerationId(cur.read_u64_le()?);
                let slot = ChunkSlot(cur.read_u32_le()?);
                let record_bytes = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                WalOp::PutRecord {
                    tenant,
                    col,
                    gen,
                    slot,
                    record_bytes,
                }
            }
            0x02 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                let slot = ChunkSlot(cur.read_u32_le()?);
                let dim = cur.read_u32_le()?;
                let count = usize::try_from(cur.read_u32_le()?).map_err(|_| {
                    ContextraError::wal_corruption(frame_offset, "PutVector count exceeds usize")
                })?;
                let byte_len = count.checked_mul(4).ok_or_else(|| {
                    ContextraError::wal_corruption(frame_offset, "PutVector byte size overflow")
                })?;
                let raw = cur.read_exact(byte_len)?;
                let mut values = Vec::with_capacity(count);
                for ch in raw.chunks_exact(4) {
                    let arr: [u8; 4] = ch.try_into().map_err(|_| {
                        ContextraError::wal_corruption(frame_offset, "PutVector alignment")
                    })?;
                    values.push(f32::from_le_bytes(arr));
                }
                WalOp::PutVector {
                    tenant,
                    col,
                    slot,
                    dim,
                    values,
                }
            }
            0x03 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                let gen = GenerationId(cur.read_u64_le()?);
                let slot = ChunkSlot(cur.read_u32_le()?);
                WalOp::Retire {
                    tenant,
                    col,
                    gen,
                    slot,
                }
            }
            0x04 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                let has_expected = cur.read_u8()?;
                let expected_raw = cur.read_u64_le()?;
                let expected_version = match has_expected {
                    0 => None,
                    1 => Some(expected_raw),
                    other => {
                        return Err(ContextraError::wal_corruption(
                            frame_offset,
                            format!("invalid PutManifest has_expected byte: {other}"),
                        ));
                    }
                };
                let dk_len = usize::from(cur.read_u16_le()?);
                let dk_slice = cur.read_exact(dk_len)?;
                let doc_key = DocKey::try_new(dk_slice.to_vec()).map_err(|e| {
                    ContextraError::wal_corruption(
                        frame_offset,
                        format!("invalid DocKey in MFW5: {e}"),
                    )
                })?;
                let manifest_bytes = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                WalOp::PutManifest {
                    tenant,
                    col,
                    expected_version,
                    doc_key,
                    manifest_bytes,
                }
            }
            0x05 => {
                let key = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                let value = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                WalOp::KvPut { key, value }
            }
            0x06 => {
                let key = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                WalOp::KvDelete { key }
            }
            0x07 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                let slot = ChunkSlot(cur.read_u32_le()?);
                let dim = cur.read_u32_le()?;
                let sealed_bytes = Bytes::copy_from_slice(cur.read_bytes_u32()?);
                WalOp::PutSealedVector {
                    tenant,
                    col,
                    slot,
                    dim,
                    sealed_bytes,
                }
            }
            0x08 => {
                let tenant = TenantId(cur.read_u64_le()?);
                let col = CatalogColId(cur.read_u32_le()?);
                WalOp::DropCollection { tenant, col }
            }
            other => {
                return Err(ContextraError::wal_corruption(
                    frame_offset,
                    format!("unknown MFW5 op tag {other:#x}"),
                ));
            }
        };
        ops.push(op);
    }

    if !cur.is_eof() {
        return Err(ContextraError::wal_corruption(
            frame_offset,
            "trailing bytes in MFW5 frame payload",
        ));
    }

    let applied_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
    Ok(DurableBatch {
        commit_seq,
        commit_unix_ms,
        ops,
        applied_bytes,
    })
}

pub(super) enum FrameCheck {
    CleanEof,
    /// Hier steht etwas, aber kein gültiger Frame. Was das heißt, entscheidet [`scan_tail`].
    Damaged(String),
    Valid {
        batch: DurableBatch,
        frame_len: usize,
        tag: [u8; 16],
    },
}

pub(super) fn inspect_frame_slice(
    buf: &[u8],
    header: Mfw5Header,
    frame_offset: u64,
    prev_tag: &[u8; 16],
    key_manager: Option<&KeyManager>,
) -> FrameCheck {
    if buf.iter().all(|&b| b == 0) {
        return FrameCheck::CleanEof;
    }
    let damaged = |reason: &str| FrameCheck::Damaged(reason.into());
    let Some(head) = FrameHead::decode(buf, header.seg_id, frame_offset) else {
        return damaged("MFW5 frame head missing or damaged");
    };
    let frame_len = head.frame_len(header);
    let Some((body, end)) = buf
        .get(FRAME_HEAD_LEN..frame_len)
        .and_then(|rest| rest.split_last_chunk::<4>())
    else {
        return damaged("MFW5 frame is cut off");
    };
    if u32::from_le_bytes(*end) != !head.len {
        return damaged("MFW5 frame end marker mismatch");
    }

    let (payload, tag) = if header.is_encrypted() {
        let Some(km) = key_manager else {
            return damaged("encrypted MFW5 frame without KeyManager");
        };
        let Some((nonce, (ct, tag))) = body
            .split_first_chunk::<12>()
            .and_then(|(nonce, rest)| Some((nonce, rest.split_last_chunk::<16>()?)))
        else {
            return damaged("MFW5 frame is too short");
        };
        let aad = build_frame_aad(FrameSite {
            seg_id: header.seg_id,
            offset: frame_offset,
            durable_to: head.durable_to,
            prev_tag,
        });
        let Ok(payload) = km.decrypt_with_nonce_and_aad(nonce, &aad, ct, tag) else {
            return damaged("MFW5 AEAD authentication failed");
        };
        (std::borrow::Cow::Owned(payload), *tag)
    } else {
        let Some((crc, payload)) = body.split_first_chunk::<4>() else {
            return damaged("MFW5 frame is too short");
        };
        let expected_crc = u32::from_le_bytes(*crc);
        let actual_crc = crc32fast::hash(payload);
        if expected_crc != actual_crc {
            return FrameCheck::Damaged(format!(
                "MFW5 CRC mismatch (expected {expected_crc:#x}, got {actual_crc:#x})"
            ));
        }
        (std::borrow::Cow::Borrowed(payload), [0u8; 16])
    };
    match decode_batch_payload(&payload, frame_offset) {
        Ok(batch) => FrameCheck::Valid {
            batch,
            frame_len,
            tag,
        },
        Err(e) => FrameCheck::Damaged(e.to_string()),
    }
}

/// Fuzzing-Einstiegspunkt für `inspect_frame_slice` (`SPEC-HO` Schritt 19).
/// Nur unter `feature = "test-hooks"` aktiv; verändert das Release-API nicht.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn fuzz_inspect_frame_slice(
    buf: &[u8],
    header: Mfw5Header,
    frame_offset: u64,
    prev_tag: &[u8; 16],
    key_manager: Option<&KeyManager>,
) {
    let _ = inspect_frame_slice(buf, header, frame_offset, prev_tag, key_manager);
}

struct PayloadCursor<'a> {
    rest: &'a [u8],
    frame_offset: u64,
}

impl<'a> PayloadCursor<'a> {
    fn new(rest: &'a [u8], frame_offset: u64) -> Self {
        Self { rest, frame_offset }
    }

    fn is_eof(&self) -> bool {
        self.rest.is_empty()
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > MAX_MFW5_PAYLOAD_LEN {
            return Err(ContextraError::wal_corruption(
                self.frame_offset,
                "MFW5 field exceeds MAX_MFW5_PAYLOAD_LEN",
            ));
        }
        let (head, tail) = self.rest.split_at_checked(n).ok_or_else(|| {
            ContextraError::wal_corruption(
                self.frame_offset,
                "unexpected EOF inside MFW5 frame payload",
            )
        })?;
        self.rest = tail;
        Ok(head)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.read_exact(N)?.try_into().map_err(|_| {
            ContextraError::wal_corruption(self.frame_offset, "MFW5 array length mismatch")
        })
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_array::<1>()?[0])
    }

    fn read_u16_le(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32_le(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64_le(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_bytes_u32(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.read_u32_le()?).map_err(|_| {
            ContextraError::wal_corruption(self.frame_offset, "MFW5 byte length exceeds usize")
        })?;
        self.read_exact(len)
    }
}
