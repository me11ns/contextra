//! Einlesen und Härten eines bestehenden Journals beim Öffnen.

use super::*;

/// Ergebnis des Frame-Replays beim Öffnen des Journals.
pub(super) struct ReplayOutcome {
    pub(super) records: Vec<JournalRecord>,
    pub(super) valid_end: usize,
    pub(super) torn_tail_truncated: bool,
}

/// Ergebnis der Entschlüsselung bzw. CRC-Prüfung eines einzelnen Frame-Payloads.
pub(super) enum FramePayload<'a> {
    Plain(&'a [u8]),
    Decrypted(Vec<u8>),
    TornTail,
    Corrupt,
}

/// Prüft Header-Magic, Version und ggf. den v2-Schlüsselprüfwert.
/// Liefert `Ok(None)` bei jedem Fail-Closed-Verstoß (zu kurz, falsches Magic, falscher Schlüssel,
/// unbekannte Version, v2 ohne Schlüssel, v1 unter Strict-Mode).
pub(super) fn parse_journal_header(
    bytes: &[u8],
    file_key: Option<&KeyManager>,
    reject_legacy_v1: bool,
) -> Result<Option<u16>, ErasureError> {
    if bytes.len() < JOURNAL_HEADER_LEN {
        return Ok(None);
    }
    let magic_ok = bytes.get(..8) == Some(JOURNAL_MAGIC.as_slice());
    let file_version = bytes
        .get(8..10)
        .and_then(|s| s.first_chunk::<2>().copied())
        .map(u16::from_le_bytes);
    let expected_v2_check = match file_key {
        Some(fk) => Some(journal_v2_key_check(fk)?),
        None => None,
    };

    match (magic_ok, file_version, expected_v2_check) {
        (true, Some(JOURNAL_VERSION_PLAIN), _) if !(reject_legacy_v1 && file_key.is_some()) => {
            Ok(Some(JOURNAL_VERSION_PLAIN))
        }
        (true, Some(JOURNAL_VERSION_ENC), Some(expected_check))
            if bytes.get(10..16) == Some(expected_check.as_slice()) =>
        {
            Ok(Some(JOURNAL_VERSION_ENC))
        }
        _ => Ok(None),
    }
}

/// Prüft und liest einen v2-AEAD-Frame ab `pos`.
pub(super) fn decode_v2_frame_body(
    bytes: &[u8],
    pos: usize,
    len_end: usize,
    body_start: usize,
    frame_end: usize,
    payload_len: u32,
    file_key: Option<&KeyManager>,
) -> FramePayload<'static> {
    let Some(fk) = file_key else {
        return FramePayload::Corrupt;
    };
    let Some(nonce_end) = len_end.checked_add(12) else {
        return FramePayload::TornTail;
    };
    let Some(nonce_slice) = bytes.get(len_end..nonce_end) else {
        return FramePayload::TornTail;
    };
    let Some(tag_slice) = bytes.get(nonce_end..body_start) else {
        return FramePayload::TornTail;
    };
    let Some(ct) = bytes.get(body_start..frame_end) else {
        return FramePayload::TornTail;
    };
    let (Ok(nonce), Ok(tag)) = (
        <[u8; 12]>::try_from(nonce_slice),
        <[u8; 16]>::try_from(tag_slice),
    ) else {
        return FramePayload::TornTail;
    };
    let Ok(frame_offset) = u64::try_from(pos) else {
        return FramePayload::Corrupt;
    };
    let aad = journal_v2_aad(frame_offset, payload_len);
    match fk.decrypt_with_nonce_and_aad(&nonce, &aad, ct, &tag) {
        Ok(plain) => FramePayload::Decrypted(plain),
        Err(_) => {
            let tail = bytes.get(frame_end..).unwrap_or(&[]);
            if tail.is_empty() || tail.iter().all(|b| *b == 0) {
                FramePayload::TornTail
            } else {
                FramePayload::Corrupt
            }
        }
    }
}

/// Prüft und liest einen v1-Klartext-Frame (CRC-32).
pub(super) fn decode_v1_frame_body(
    bytes: &[u8],
    len_end: usize,
    body_start: usize,
    frame_end: usize,
) -> FramePayload<'_> {
    let Some(crc_slice) = bytes.get(len_end..body_start) else {
        return FramePayload::TornTail;
    };
    let Ok(crc_arr) = <[u8; 4]>::try_from(crc_slice) else {
        return FramePayload::TornTail;
    };
    let expected_crc = u32::from_le_bytes(crc_arr);
    let Some(body) = bytes.get(body_start..frame_end) else {
        return FramePayload::TornTail;
    };
    if crc32fast::hash(body) != expected_crc {
        // Falsche CRC: Ist dies der letzte Frame (oder folgt nur vorallokiertes Nullpadding)?
        let tail = bytes.get(frame_end..).unwrap_or(&[]);
        return if tail.is_empty() || tail.iter().all(|b| *b == 0) {
            FramePayload::TornTail
        } else {
            FramePayload::Corrupt
        };
    }
    FramePayload::Plain(body)
}

/// Liest alle gültigen Frames ab `JOURNAL_HEADER_LEN`. Liefert `None` bei Korruption
/// (inkl. beschädigtem Längenfeld vor einem dahinter liegenden gültigen Frame).
pub(super) fn replay_journal_frames(
    bytes: &[u8],
    parsed_version: u16,
    frame_overhead: usize,
    file_key: Option<&KeyManager>,
    max_plan_bytes: u32,
) -> Option<ReplayOutcome> {
    let mut pos = JOURNAL_HEADER_LEN;
    let mut records = Vec::new();
    let mut torn_tail_truncated = false;

    while pos < bytes.len() {
        // Ein gültiger Frame hat len >= 1; len == 0 beendet den geschriebenen Bereich,
        // sofern der gesamte Rest genullt ist (Pre-Allokation).
        let Some(len_end) = pos.checked_add(4) else {
            torn_tail_truncated = true;
            break;
        };
        let Some(len_arr) = bytes
            .get(pos..len_end)
            .and_then(|s| s.first_chunk::<4>().copied())
        else {
            torn_tail_truncated = true;
            break;
        };
        let payload_len = u32::from_le_bytes(len_arr);
        if payload_len == 0 {
            let rest = bytes.get(pos..).unwrap_or(&[]);
            if rest.iter().all(|b| *b == 0) {
                break;
            }
            return None;
        }

        if payload_len > max_plan_bytes {
            let expected_end = pos
                .saturating_add(frame_overhead)
                .saturating_add(payload_len as usize);
            if expected_end >= bytes.len() {
                torn_tail_truncated = true;
                break;
            }
            return None;
        }

        let Some(body_start) = pos.checked_add(frame_overhead) else {
            torn_tail_truncated = true;
            break;
        };
        let Some(frame_end) = body_start.checked_add(payload_len as usize) else {
            torn_tail_truncated = true;
            break;
        };

        let payload = if parsed_version == JOURNAL_VERSION_ENC {
            decode_v2_frame_body(
                bytes,
                pos,
                len_end,
                body_start,
                frame_end,
                payload_len,
                file_key,
            )
        } else {
            decode_v1_frame_body(bytes, len_end, body_start, frame_end)
        };
        let body_slice = match payload {
            FramePayload::Plain(body) => body,
            FramePayload::Decrypted(ref plain) => plain.as_slice(),
            FramePayload::TornTail => {
                torn_tail_truncated = true;
                break;
            }
            FramePayload::Corrupt => return None,
        };

        match JournalRecord::decode_body(body_slice) {
            Ok(rec) => {
                records.push(rec);
                pos = frame_end;
            }
            Err(_) => return None,
        }
    }

    // Ein beschädigtes Längenfeld sieht aus wie ein abgerissener Tail. Liegt dahinter
    // noch ein gültiger Frame, würde die Kürzung bestätigte Datensätze vernichten.
    if torn_tail_truncated
        && contains_valid_frame(
            bytes.get(pos..).unwrap_or(&[]),
            pos as u64,
            max_plan_bytes,
            parsed_version,
            file_key,
        )
    {
        return None;
    }

    Some(ReplayOutcome {
        records,
        valid_end: pos,
        torn_tail_truncated,
    })
}

/// Kürzt einen erkannten Torn Tail, härtet den gelesenen Stand auf Platte und öffnet
/// das Journal-Handle erneut für spätere Anhänge.
pub(super) fn harden_opened_journal_sync(
    io: &StoreIo,
    path: &std::path::Path,
    dir: &std::path::Path,
    mut bytes: Vec<u8>,
    valid_end: usize,
    frame_overhead: usize,
    torn_tail_truncated: bool,
) -> Result<(SharedJournalFile, u64), ErasureError> {
    let valid_end_u64 = valid_end as u64;
    let current_len = bytes.len() as u64;
    let tmp = dir.join(JOURNAL_NEW_NAME);
    let io_error = |e: contextra_types::ContextraError| ErasureError::Io(e.to_string());
    let opts = VfsOpenOptions {
        read: true,
        write: true,
        ..Default::default()
    };
    let final_len = if torn_tail_truncated {
        let f = io.open(path, &opts).map_err(io_error)?;
        f.set_len(valid_end_u64)
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        f.sync_all().map_err(|e| ErasureError::Io(e.to_string()))?;
        valid_end_u64
    } else {
        current_len.max(valid_end_u64)
    };
    // Vor jedem Anhängen: Der gelesene Stand kann nach einem gescheiterten
    // `fsync` nur im Page-Cache stehen.
    bytes.truncate(valid_end);
    crate::io_seam::harden_frames(
        io,
        path,
        tmp,
        crate::io_seam::IoWriteCategory::Journal,
        &crate::io_seam::FramedFile {
            bytes: &bytes,
            header_len: JOURNAL_HEADER_LEN,
            frame_overhead,
            min_len: final_len,
        },
    )
    .map_err(io_error)?;
    let f = io.open(path, &opts).map_err(io_error)?;
    Ok((Arc::new(Mutex::new(f)), final_len))
}
