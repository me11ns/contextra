//! Footer, Bloom-Filter und Index einer SSTable einlesen.

use super::*;

/// Geparster SSTable-Footer über alle Formatversionen (`V0`..`V7` sowie Legacy).
pub(super) struct ParsedFooter {
    pub(super) is_mfsx: bool,
    pub(super) format_version: u16,
    pub(super) has_crc: bool,
    pub(super) has_bloom: bool,
    pub(super) bloom_hash: BloomHash,
    pub(super) bloom_offset: u64,
    pub(super) index_offset: u64,
    pub(super) trailer_offset: u64,
    pub(super) min_tx_id: u64,
    pub(super) max_tx_id: u64,
    pub(super) min_seq: u64,
    pub(super) max_seq: u64,
}

/// Liest die Footer-Bytes aus der Blockquelle und delegiert das Parsen an [`parse_footer`].
pub(super) fn read_footer(
    source: &BlockSource,
    file_size: u64,
    path: &Path,
    derived_km: Option<&KeyManager>,
) -> Result<ParsedFooter> {
    if file_size < 12 {
        return Err(ContextraError::Storage("SSTable file too small".into()));
    }

    // Footer: 71 Bytes (ab V7), 55 (V5, V6), 54 (V1..V4) oder 52 (V0) am Dateiende.
    let read_len = usize::try_from(TRAILER_LEN_V7.min(file_size))
        .map_err(|_| ContextraError::Storage("File size conversion failed".into()))?;
    let trailer_data = source
        .read(file_size.saturating_sub(read_len as u64), read_len)
        .map_err(|e| ContextraError::Storage(format!("Trailer read failed: {}", e).into()))?
        .to_vec();

    parse_footer(trailer_data, file_size, path, derived_km)
}

/// Parst die gelesenen Footer-Bytes inklusive Versions-, Prüfsumme- und Offset-Prüfung.
pub(super) fn parse_footer(
    mut trailer_data: Vec<u8>,
    file_size: u64,
    path: &Path,
    derived_km: Option<&KeyManager>,
) -> Result<ParsedFooter> {
    let bloom_hash = strip_v5_extension(&mut trailer_data, file_size, path, derived_km)?;
    let trailer_len = trailer_data.len();
    if trailer_len < 12 {
        return Err(ContextraError::Storage("Invalid trailer".into()));
    }

    let (is_mfsx, format_version) = detect_footer_format(&trailer_data)?;
    let has_crc = is_mfsx;
    let fields = if is_mfsx {
        parse_mfsx_footer_fields(&trailer_data, format_version)?
    } else {
        MfsxFooterFields {
            index_offset: parse_legacy_index_offset(&trailer_data, path)?,
            ..MfsxFooterFields::default()
        }
    };
    let has_bloom = fields.bloom_offset > 0;

    // Länge des Footers in der Datei (Ende des Bloom- bzw. Index-Abschnitts).
    let trailer_disk_len = footer_disk_len(is_mfsx, format_version);
    let trailer_offset = file_size.saturating_sub(trailer_disk_len);

    if fields.index_offset > trailer_offset
        || (has_bloom
            && (fields.bloom_offset < fields.index_offset || fields.bloom_offset > trailer_offset))
    {
        return Err(ContextraError::Storage(
            "corrupted SSTable: invalid section offsets".into(),
        ));
    }

    Ok(ParsedFooter {
        is_mfsx,
        format_version,
        has_crc,
        has_bloom,
        bloom_hash,
        bloom_offset: fields.bloom_offset,
        index_offset: fields.index_offset,
        trailer_offset,
        min_tx_id: fields.min_tx_id,
        max_tx_id: fields.max_tx_id,
        min_seq: fields.min_seq,
        max_seq: fields.max_seq,
    })
}

#[derive(Default)]
pub(super) struct MfsxFooterFields {
    pub(super) min_tx_id: u64,
    pub(super) max_tx_id: u64,
    pub(super) min_seq: u64,
    pub(super) max_seq: u64,
    pub(super) bloom_offset: u64,
    pub(super) index_offset: u64,
}

/// Prüft und entfernt Zusatzfelder vor Version/Magic ab Format V5 und normiert auf ≤ 54 Bytes.
pub(super) fn strip_v5_extension(
    trailer_data: &mut Vec<u8>,
    file_size: u64,
    path: &Path,
    derived_km: Option<&KeyManager>,
) -> Result<BloomHash> {
    // Ab V5 stehen vor Version und Magic weitere Felder. Sie werden geprüft und
    // herausgelöst, der Rest hat dann das 54-Byte-Layout, das V1–V4 teilen.
    let tail = trailer_data.len().saturating_sub(6);
    let tail_version =
        if crate::util::le_u32_at(trailer_data, tail + 2, "trailer magic")? == SSTABLE_MAGIC_MFSX {
            crate::util::le_u16_at(trailer_data, tail, "trailer version")?
        } else {
            0
        };
    if tail_version > SSTABLE_FORMAT_CURRENT {
        return Err(ContextraError::Storage(
            format!("Unsupported SSTable format version: {tail_version}").into(),
        ));
    }
    let mut bloom_hash = BloomHash::Blake3Legacy;
    if tail_version >= 5 {
        // `bloom_hash_id` und ab V7 der Prüfwert liegen unmittelbar vor der Version.
        let id_at = tail
            .checked_sub(if tail_version >= 7 {
                1 + TRAILER_TAG_LEN
            } else {
                1
            })
            .filter(|at| *at >= 48)
            .ok_or_else(|| ContextraError::Storage("Invalid trailer".into()))?;
        let fields = trailer_data
            .get(id_at - 48..=id_at)
            .ok_or_else(|| ContextraError::Storage("Invalid trailer".into()))?;
        if tail_version >= 7 {
            let stored: [u8; TRAILER_TAG_LEN] =
                crate::util::array_at(trailer_data, id_at + 1, "trailer tag")?;
            if trailer_tag(derived_km, fields, tail_version)? != stored {
                return Err(match derived_km {
                    Some(_) => ContextraError::Crypto(
                        format!("SSTable-Footer nicht authentisch: {}", path.display()).into(),
                    ),
                    None => ContextraError::checksum_mismatch(
                        path.to_string_lossy(),
                        file_size.saturating_sub(TRAILER_LEN_V7),
                    ),
                });
            }
        }
        bloom_hash = BloomHash::from_id(fields.last().copied().unwrap_or(u8::MAX))?;
        trailer_data.drain(id_at..tail);
    }
    let surplus = trailer_data.len().saturating_sub(54);
    trailer_data.drain(..surplus);
    Ok(bloom_hash)
}

/// Erkennt `MFSX` (V1..V7 bei 54 B, V0 bei 52 B); sonst `(false, 0)` für Legacy.
pub(super) fn detect_footer_format(trailer_data: &[u8]) -> Result<(bool, u16)> {
    let trailer_len = trailer_data.len();
    if trailer_len >= 54 {
        if let Some(slice) = trailer_data.get(50..54) {
            let magic_v1 = u32::from_le_bytes(
                slice
                    .try_into()
                    .map_err(|_| ContextraError::Storage("Invalid trailer".into()))?,
            );
            if magic_v1 == SSTABLE_MAGIC_MFSX {
                if let Some(ver_slice) = trailer_data.get(48..50) {
                    let format_version = u16::from_le_bytes(
                        ver_slice
                            .try_into()
                            .map_err(|_| ContextraError::Storage("Invalid trailer".into()))?,
                    );
                    return Ok((true, format_version));
                }
            }
        }
    }

    if trailer_len >= 52 {
        if let Some(slice) = trailer_data.get(48..52) {
            let magic_v0 = u32::from_le_bytes(
                slice
                    .try_into()
                    .map_err(|_| ContextraError::Storage("Invalid trailer".into()))?,
            );
            if magic_v0 == SSTABLE_MAGIC_MFSX {
                return Ok((true, 0));
            }
        }
    }

    Ok((false, 0))
}

/// Dekodiert die sechs `u64`-Felder eines normierten `MFSX`-Footers.
pub(super) fn parse_mfsx_footer_fields(
    trailer_data: &[u8],
    format_version: u16,
) -> Result<MfsxFooterFields> {
    let base = if format_version >= 1 { 0 } else { 2 };
    let read_u64 = |offset: usize, label: &str| -> Result<u64> {
        let bytes = trailer_data
            .get(offset..offset + 8)
            .ok_or_else(|| ContextraError::ParseError(label.into()))?;
        Ok(u64::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| ContextraError::ParseError(label.into()))?,
        ))
    };
    Ok(MfsxFooterFields {
        min_tx_id: read_u64(base, "Invalid min_tx_id")?,
        max_tx_id: read_u64(base + 8, "Invalid max_tx_id")?,
        min_seq: read_u64(base + 16, "Invalid min_seq")?,
        max_seq: read_u64(base + 24, "Invalid max_seq")?,
        bloom_offset: read_u64(base + 32, "Invalid bloom_offset")?,
        index_offset: read_u64(base + 40, "Invalid index_offset")?,
    })
}

/// Prüft Magic-Zahl und liest den `index_offset` eines Legacy-Footers.
pub(super) fn parse_legacy_index_offset(trailer_data: &[u8], path: &Path) -> Result<u64> {
    if trailer_data.len() >= 54 {
        let magic_legacy = u32::from_le_bytes(
            crate::util::array_at::<4>(trailer_data, 50, "legacy magic")
                .map_err(|_| ContextraError::checksum_mismatch(path.to_string_lossy(), 0))?,
        );
        if magic_legacy == SSTABLE_MAGIC_LEGACY {
            crate::util::le_u64_at(trailer_data, 42, "legacy index offset")
        } else {
            Err(ContextraError::Storage(
                "Invalid SSTable magic number".into(),
            ))
        }
    } else {
        Err(ContextraError::Storage(
            "Invalid SSTable trailer length".into(),
        ))
    }
}

/// Länge des Footers auf der Platte für das erkannte Format.
pub(super) const fn footer_disk_len(is_mfsx: bool, format_version: u16) -> u64 {
    if !is_mfsx {
        12
    } else if format_version >= 7 {
        TRAILER_LEN_V7
    } else if format_version >= 5 {
        TRAILER_LEN_V5
    } else if format_version >= 1 {
        TRAILER_LEN_V4
    } else {
        52
    }
}

/// Lädt, prüft und entschlüsselt den dateiweiten Bloom-Filter (falls vorhanden).
pub(super) fn load_bloom(
    source: &BlockSource,
    file_size: u64,
    footer: &ParsedFooter,
    path: &Path,
    derived_km: Option<&KeyManager>,
) -> Result<Option<BloomFilter>> {
    if !footer.has_bloom {
        return Ok(None);
    }

    let bloom_end = if footer.is_mfsx {
        footer.trailer_offset
    } else {
        file_size.saturating_sub(20)
    };
    let bloom_read_len =
        usize::try_from(bloom_end.saturating_sub(footer.bloom_offset)).map_err(|_| {
            ContextraError::Storage("Bloom filter read length conversion failed".into())
        })?;
    let bloom_data_raw = source
        .read(footer.bloom_offset, bloom_read_len)
        .map_err(|e| ContextraError::Storage(format!("Bloom read failed: {}", e).into()))?;

    let bloom_data = if footer.has_crc {
        if bloom_data_raw.len() < 4 {
            return Err(ContextraError::Storage(
                "Bloom filter data too short for CRC".into(),
            ));
        }
        let stored_crc = crate::util::le_u32_at(&bloom_data_raw, 0, "bloom crc")?;
        let payload = bloom_data_raw.get(4..).unwrap_or_default();
        if crc32fast::hash(payload) != stored_crc {
            return Err(ContextraError::checksum_mismatch(
                path.to_string_lossy(),
                footer.bloom_offset,
            ));
        }
        payload
    } else {
        &bloom_data_raw
    };

    let bloom_plain = crate::sealed_blob::open(
        derived_km,
        crate::sealed_blob::BlobClass::SstBloom,
        bloom_data,
    )?;
    let parsed_bloom = BloomFilter::from_bytes(&bloom_plain)?.with_hash(footer.bloom_hash);
    // SSTable format v1 used a legacy probe-based bloom hash incompatible with
    // BloomFilter::may_contain (double hashing); skip filtering for v1 so
    // legacy fixtures never suffer false negatives while still validating bytes.
    if footer.format_version >= 2 {
        Ok(Some(parsed_bloom))
    } else {
        Ok(None)
    }
}

/// Lädt, prüft, entschlüsselt und parst den Block-Index der SSTable.
pub(super) fn load_index(
    source: &BlockSource,
    footer: &ParsedFooter,
    path: &Path,
    derived_km: Option<&KeyManager>,
) -> Result<Vec<(Bytes, u64)>> {
    let index_end = if footer.has_bloom {
        footer.bloom_offset
    } else {
        footer.trailer_offset
    };
    let index_read_len = usize::try_from(index_end.saturating_sub(footer.index_offset))
        .map_err(|_| ContextraError::Storage("Index read length conversion failed".into()))?;
    let index_bytes_raw = source
        .read(footer.index_offset, index_read_len)
        .map_err(|e| ContextraError::Storage(format!("Index read failed: {}", e).into()))?;

    let index_bytes = if footer.has_crc {
        if index_bytes_raw.len() < 4 {
            return Err(ContextraError::Storage(
                "Index data too short for CRC".into(),
            ));
        }
        let stored_crc = crate::util::le_u32_at(&index_bytes_raw, 0, "index crc")?;
        let payload = index_bytes_raw.slice(4..);
        if crc32fast::hash(&payload) != stored_crc {
            return Err(ContextraError::checksum_mismatch(
                path.to_string_lossy(),
                footer.index_offset,
            ));
        }
        payload
    } else {
        index_bytes_raw
    };

    let index_bytes = Bytes::from(crate::sealed_blob::open(
        derived_km,
        crate::sealed_blob::BlobClass::SstIndex,
        &index_bytes,
    )?);
    let mut index = Vec::new();
    let mut pos = 0;
    let index_len = index_bytes.len();

    while pos + 10 <= index_len {
        let key_len = usize::from(crate::util::le_u16_at(&index_bytes, pos, "index key_len")?);
        pos += 2;

        if pos + key_len + 8 > index_len {
            return Err(ContextraError::ParseError(
                "corrupted index: data too short".into(),
            ));
        }

        // Eigene Kopie: Schlüssel wandern in Metadaten und dürfen die Abbildung
        // nicht über die Lebensdauer des Readers hinaus festhalten.
        let key = Bytes::copy_from_slice(
            index_bytes
                .get(pos..pos + key_len)
                .ok_or_else(|| ContextraError::ParseError("corrupted index: key".into()))?,
        );
        pos += key_len;

        let offset = crate::util::le_u64_at(&index_bytes, pos, "index offset")?;
        pos += 8;

        if offset > footer.index_offset {
            return Err(ContextraError::Storage(
                "corrupted SSTable index: block offset exceeds index offset".into(),
            ));
        }

        if let Some((prev_key, prev_offset)) = index.last() {
            if key < *prev_key {
                return Err(ContextraError::Storage(
                    "corrupted SSTable index: keys out of order".into(),
                ));
            }
            if offset < *prev_offset {
                return Err(ContextraError::Storage(
                    "corrupted SSTable index: block offsets out of order".into(),
                ));
            }
        }

        index.push((key, offset));
    }

    if pos != index_len {
        return Err(ContextraError::ParseError(
            "corrupted index: trailing invalid bytes".into(),
        ));
    }

    Ok(index)
}
