//! On-Disk-Header, Frame-Kopf, AAD/Nonce und Ausrichtungs-Helfer für `MFW5`.

use super::{
    MAX_MFW5_PAYLOAD_LEN, MFW5_FLAG_DERIVED_WAL_KEY, MFW5_FLAG_ENCRYPTED, MFW5_FORMAT_VERSION,
    MFW5_FRAME_SYNC, MFW5_HEADER_LEN, MFW5_MAGIC, MFW5_WRITE_ALIGN,
};
use contextra_types::{CommitSeq, ContextraError, Result};

/// Dekodierter `MFW5`-Datei-Header (24 B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mfw5Header {
    pub version: u8,
    pub flags: u8,
    pub first_seq: CommitSeq,
    pub seg_id: u32,
}

impl Mfw5Header {
    /// Prüft, ob das Segment AES-256-GCM-SIV-verschlüsselt ist.
    pub const fn is_encrypted(self) -> bool {
        (self.flags & MFW5_FLAG_ENCRYPTED) != 0
    }

    /// Prüft, ob das Segment den abgeleiteten WAL-Domänenschlüssel (`Domain::Wal`) nutzt (`B-304`).
    pub const fn uses_derived_wal_key(self) -> bool {
        (self.flags & MFW5_FLAG_DERIVED_WAL_KEY) != 0
    }

    /// Serialisiert den 24-Byte-Header inklusive `hdr_crc`.
    pub fn encode(self) -> [u8; MFW5_HEADER_LEN] {
        let mut buf = [0u8; MFW5_HEADER_LEN];
        buf[0..4].copy_from_slice(MFW5_MAGIC);
        buf[4] = self.version;
        buf[5] = self.flags;
        // buf[6..8] reserved = 0
        buf[8..16].copy_from_slice(&self.first_seq.as_u64().to_le_bytes());
        buf[20..24].copy_from_slice(&self.seg_id.to_le_bytes());
        let crc = header_crc(&buf);
        buf[16..20].copy_from_slice(&crc.to_le_bytes());
        buf
    }

    /// Dekodiert einen 24-Byte-Header fail-closed und lehnt Legacy-Formate `MFW2`/`3`/`4` ab (`D-92`).
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::reject_other_versions(bytes)?;
        let buf: [u8; MFW5_HEADER_LEN] = bytes
            .get(..MFW5_HEADER_LEN)
            .and_then(|s| s.first_chunk().copied())
            .ok_or_else(|| ContextraError::wal_corruption(0, "MFW5 WAL header truncated"))?;
        if &buf[0..4] != MFW5_MAGIC {
            return Err(ContextraError::wal_corruption(
                0,
                "invalid WAL header magic (expected MFW5)",
            ));
        }
        let ver = buf[4];
        if ver != MFW5_FORMAT_VERSION {
            return Err(ContextraError::UnsupportedStoreVersion {
                found: format!("MFW5 ver={ver}").into_boxed_str(),
            });
        }
        let flags = buf[5];
        let known_flags = MFW5_FLAG_ENCRYPTED | MFW5_FLAG_DERIVED_WAL_KEY;
        if (flags & !known_flags) != 0 {
            return Err(ContextraError::wal_corruption(
                5,
                format!("unknown MFW5 header flags: {flags:#x}"),
            ));
        }
        if (flags & MFW5_FLAG_DERIVED_WAL_KEY) != 0 && (flags & MFW5_FLAG_ENCRYPTED) == 0 {
            return Err(ContextraError::wal_corruption(
                5,
                format!("invalid MFW5 header flags (derived key without encrypted): {flags:#x}"),
            ));
        }
        let rsv = u16::from_le_bytes([buf[6], buf[7]]);
        if rsv != 0 {
            return Err(ContextraError::wal_corruption(
                6,
                format!("non-zero reserved field in MFW5 header: {rsv:#x}"),
            ));
        }
        let stored_crc = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let expected_crc = header_crc(&buf);
        if stored_crc != expected_crc {
            return Err(ContextraError::wal_corruption(
                16,
                "MFW5 header CRC mismatch",
            ));
        }
        let first_seq = CommitSeq::from_wire(u64::from_le_bytes(
            buf[8..16]
                .try_into()
                .map_err(|_| ContextraError::wal_corruption(8, "invalid first_seq bytes"))?,
        ));
        let seg_id = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        Ok(Self {
            version: ver,
            flags,
            first_seq,
            seg_id,
        })
    }
}

impl Mfw5Header {
    /// Lehnt `MFW2` bis `MFW4` und jede andere `MFW5`-Version ab. Ein abgerissener Header
    /// (Version noch 0) ist kein fremdes Format.
    pub(super) fn reject_other_versions(bytes: &[u8]) -> Result<()> {
        let found = match bytes {
            [b'M', b'F', b'W', old @ b'2'..=b'4', ..] => format!("WAL MFW{}", char::from(*old)),
            [b'M', b'F', b'W', b'5', ver, ..] if *ver != 0 && *ver != MFW5_FORMAT_VERSION => {
                format!("MFW5 ver={ver}")
            }
            _ => return Ok(()),
        };
        Err(ContextraError::UnsupportedStoreVersion {
            found: found.into_boxed_str(),
        })
    }
}

fn header_crc(buf: &[u8; MFW5_HEADER_LEN]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(&buf[0..16]);
    h.update(&buf[20..24]);
    h.finalize()
}

/// Wo ein Frame liegt und was bei seinem Schreiben schon dauerhaft war.
#[derive(Debug, Clone, Copy)]
pub struct FrameSite<'a> {
    pub seg_id: u32,
    /// Anfang des Frames in der Segmentdatei.
    pub offset: u64,
    /// Alles vor diesem Offset war mit `fsync` bestätigt, bevor der Frame geschrieben wurde
    /// (`B-551`): das Ende des letzten bestätigten Frames, 0 im ersten Schreibvorgang.
    pub durable_to: u64,
    /// Tag des Frames davor.
    pub prev_tag: &'a [u8; 16],
}

impl<'a> FrameSite<'a> {
    /// Frame direkt hinter dem bestätigten Bestand, ohne Füllung davor.
    pub const fn after_confirmed(seg_id: u32, offset: u64, prev_tag: &'a [u8; 16]) -> Self {
        Self {
            seg_id,
            offset,
            durable_to: offset,
            prev_tag,
        }
    }
}

/// AAD eines Frames: `seg_id | offset | prev_tag | durable_to`.
pub(super) fn build_frame_aad(site: FrameSite<'_>) -> [u8; 36] {
    let mut aad = [0u8; 36];
    aad[0..4].copy_from_slice(&site.seg_id.to_le_bytes());
    aad[4..12].copy_from_slice(&site.offset.to_le_bytes());
    aad[12..28].copy_from_slice(site.prev_tag);
    aad[28..36].copy_from_slice(&site.durable_to.to_le_bytes());
    aad
}

/// Länge des Frame-Kopfs, siehe Moduldoku.
pub(super) const FRAME_HEAD_LEN: usize = 20;

/// Unversehrter Frame-Kopf.
///
/// Er beweist `durable_to` für sich allein, auch wenn der Rest des Frames beschädigt oder ohne
/// den Tag des Vorgängers nicht zu entschlüsseln ist: Geschrieben wurde er erst nach dem
/// `fsync`, auf den er sich beruft. Die CRC bindet Segment und Offset, damit Bytes in einer
/// Payload oder ein verirrter Sektor nicht als Kopf gelten.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameHead {
    /// Rohwert, dessen Komplement den Frame abschließt.
    pub(super) len: u32,
    payload_len: usize,
    pub(super) durable_to: u64,
}

impl FrameHead {
    pub(super) fn encode(len: u32, site: FrameSite<'_>) -> [u8; FRAME_HEAD_LEN] {
        let mut head = [0u8; FRAME_HEAD_LEN];
        head[0..4].copy_from_slice(&MFW5_FRAME_SYNC.to_le_bytes());
        head[4..8].copy_from_slice(&len.to_le_bytes());
        head[8..16].copy_from_slice(&site.durable_to.to_le_bytes());
        let crc = Self::checksum(&head[0..16], site.seg_id, site.offset);
        head[16..20].copy_from_slice(&crc.to_le_bytes());
        head
    }

    fn checksum(fields: &[u8], seg_id: u32, offset: u64) -> u32 {
        let mut h = crc32fast::Hasher::new();
        h.update(fields);
        h.update(&seg_id.to_le_bytes());
        h.update(&offset.to_le_bytes());
        h.finalize()
    }

    /// `None`, wenn `buf` nicht mit dem unversehrten Kopf eines Frames an dieser Stelle beginnt.
    pub(super) fn decode(buf: &[u8], seg_id: u32, offset: u64) -> Option<Self> {
        let (sync, rest) = buf.split_first_chunk::<4>()?;
        if u32::from_le_bytes(*sync) != MFW5_FRAME_SYNC {
            return None;
        }
        let (len, rest) = rest.split_first_chunk::<4>()?;
        let (durable_to, rest) = rest.split_first_chunk::<8>()?;
        let (crc, _) = rest.split_first_chunk::<4>()?;
        if Self::checksum(buf.get(..16)?, seg_id, offset) != u32::from_le_bytes(*crc) {
            return None;
        }
        let len = u32::from_le_bytes(*len);
        let Ok(payload_len) = usize::try_from(len) else {
            return None;
        };
        let durable_to = u64::from_le_bytes(*durable_to);
        let plausible = (1..=MAX_MFW5_PAYLOAD_LEN).contains(&payload_len) && durable_to <= offset;
        plausible.then_some(Self {
            len,
            payload_len,
            durable_to,
        })
    }

    /// Länge des ganzen Frames: Kopf, Payload, Prüfwerte und das Komplement am Ende.
    pub(super) fn frame_len(&self, header: Mfw5Header) -> usize {
        let checks = if header.is_encrypted() { 12 + 16 } else { 4 };
        self.payload_len + FRAME_HEAD_LEN + checks + 4
    }
}

/// Baut Nonce `boot_random[8 B] || frame_counter_u32le[4 B]` (`I-13`).
pub fn build_frame_nonce(boot_random: &[u8; 8], frame_counter: u32) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0..8].copy_from_slice(boot_random);
    nonce[8..12].copy_from_slice(&frame_counter.to_le_bytes());
    nonce
}

/// Länge der Nullfüllung, falls bei `offset` nur sie steht und an der nächsten Grenze der erste
/// Frame des nächsten Schreibvorgangs beginnt, sonst 0.
///
/// Er muss `offset` als bestätigte Grenze nennen. Sonst fehlt in der Lücke ein Frame.
pub(super) fn padding_before_frame(seg_id: u32, offset: u64, buf: &[u8]) -> usize {
    let aligned = offset.next_multiple_of(MFW5_WRITE_ALIGN);
    // Die Lücke ist kleiner als `MFW5_WRITE_ALIGN` und passt in `usize`.
    let Ok(gap) = usize::try_from(aligned - offset) else {
        return 0;
    };
    let next_write = buf
        .get(gap..)
        .and_then(|rest| FrameHead::decode(rest, seg_id, aligned))
        .is_some_and(|head| head.durable_to == offset);
    if next_write && buf.get(..gap).is_some_and(|p| p.iter().all(|&b| b == 0)) {
        gap
    } else {
        0
    }
}

/// Puffermenge, mit der [`padding_before_frame`] sicher entscheiden kann.
pub(super) const PADDING_LOOKAHEAD: usize = 4 * 1024 + FRAME_HEAD_LEN;
const _: () = assert!(PADDING_LOOKAHEAD as u64 == MFW5_WRITE_ALIGN + FRAME_HEAD_LEN as u64);
