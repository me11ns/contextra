use super::{
    parse_footer, SSTABLE_FORMAT_CURRENT, SSTABLE_MAGIC_MFSX, TRAILER_LEN_V4, TRAILER_LEN_V7,
    TRAILER_TAG_LEN,
};
use crate::sstable::bloom::BloomHash;
use crate::sstable::builder::trailer_tag;
use contextra_types::ContextraError;
use std::path::Path;

fn build_v4_footer(
    min_tx: u64,
    max_tx: u64,
    min_seq: u64,
    max_seq: u64,
    bloom_offset: u64,
    index_offset: u64,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(TRAILER_LEN_V4 as usize);
    buf.extend_from_slice(&min_tx.to_le_bytes());
    buf.extend_from_slice(&max_tx.to_le_bytes());
    buf.extend_from_slice(&min_seq.to_le_bytes());
    buf.extend_from_slice(&max_seq.to_le_bytes());
    buf.extend_from_slice(&bloom_offset.to_le_bytes());
    buf.extend_from_slice(&index_offset.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&SSTABLE_MAGIC_MFSX.to_le_bytes());
    buf
}

#[test]
fn rejects_short_trailer() {
    let path = Path::new("short.sst");
    assert!(parse_footer(vec![0u8; 5], 5, path, None).is_err());
    assert!(parse_footer(vec![0u8; 11], 11, path, None).is_err());
}

#[test]
fn rejects_invalid_magic_and_future_version() {
    let path = Path::new("bad.sst");
    let mut bad_magic = build_v4_footer(1, 2, 3, 4, 0, 100);
    if let Some(slot) = bad_magic.get_mut(50..54) {
        slot.copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    }
    assert!(matches!(
        parse_footer(bad_magic, 200, path, None),
        Err(ContextraError::Storage(_))
    ));

    let mut future_ver = build_v4_footer(1, 2, 3, 4, 0, 100);
    if let Some(slot) = future_ver.get_mut(48..50) {
        slot.copy_from_slice(&(SSTABLE_FORMAT_CURRENT + 1).to_le_bytes());
    }
    assert!(matches!(
        parse_footer(future_ver, 200, path, None),
        Err(ContextraError::Storage(_))
    ));
}

#[test]
fn rejects_inconsistent_section_offsets() {
    let path = Path::new("offsets.sst");
    let file_size = 200u64;
    let trailer_offset = file_size - TRAILER_LEN_V4;

    // index_offset hinter dem Footer-Beginn
    let idx_past_end = build_v4_footer(1, 2, 3, 4, 0, trailer_offset + 1);
    assert!(parse_footer(idx_past_end, file_size, path, None).is_err());

    // bloom_offset vor index_offset
    let bloom_before_idx = build_v4_footer(1, 2, 3, 4, 40, 80);
    assert!(parse_footer(bloom_before_idx, file_size, path, None).is_err());

    // bloom_offset hinter dem Footer-Beginn
    let bloom_past_end = build_v4_footer(1, 2, 3, 4, trailer_offset + 1, 80);
    assert!(parse_footer(bloom_past_end, file_size, path, None).is_err());
}

#[test]
fn accepts_valid_v4_and_rejects_corrupted_v7_tag() {
    let path = Path::new("ok.sst");
    let file_size = 500u64;
    let v4 = build_v4_footer(10, 20, 30, 40, 200, 120);
    let parsed = parse_footer(v4, file_size, path, None);
    assert!(
        parsed.is_ok(),
        "gültiger V4-Footer abgelehnt: {:?}",
        parsed.as_ref().err()
    );
    if let Ok(f) = parsed {
        assert!(f.is_mfsx);
        assert_eq!(f.format_version, 4);
        assert!(f.has_crc);
        assert!(f.has_bloom);
        assert_eq!(f.min_tx_id, 10);
        assert_eq!(f.max_tx_id, 20);
        assert_eq!(f.min_seq, 30);
        assert_eq!(f.max_seq, 40);
        assert_eq!(f.index_offset, 120);
        assert_eq!(f.bloom_offset, 200);
        assert_eq!(f.trailer_offset, file_size - TRAILER_LEN_V4);
    }

    // V7-Footer mit verfälschtem Prüf-Tag
    let mut fields = Vec::with_capacity(49);
    for v in [1u64, 2, 3, 4, 150, 100] {
        fields.extend_from_slice(&v.to_le_bytes());
    }
    fields.push(BloomHash::Blake3Legacy.id());
    let tag_res = trailer_tag(None, &fields, 7);
    assert!(tag_res.is_ok());
    let mut tag = tag_res.unwrap_or([0u8; TRAILER_TAG_LEN]);
    if let Some(first) = tag.first_mut() {
        *first ^= 0xFF;
    }
    let mut v7 = Vec::with_capacity(TRAILER_LEN_V7 as usize);
    v7.extend_from_slice(&fields);
    v7.extend_from_slice(&tag);
    v7.extend_from_slice(&7u16.to_le_bytes());
    v7.extend_from_slice(&SSTABLE_MAGIC_MFSX.to_le_bytes());
    assert!(matches!(
        parse_footer(v7, file_size, path, None),
        Err(ContextraError::ChecksumMismatch { .. })
    ));
}
