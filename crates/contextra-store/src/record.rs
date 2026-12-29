//! Kanonisches Datensatz-, Manifest- und Schlüsselformat für Chunk-Slots (`D-49`, `D-68`, `D-69`, `D-86`, `D-88`).
//!
//! Physische Schlüssel (`I-15`):
//! - Chunk-Datensatz: `t:{tenant}:c:{col_id}:g:{gen}:r:{slot_be32}`
//! - Vektor zum Datensatz: `t:{tenant}:c:{col_id}:g:{gen}:v:{slot_be32}` (`B-545`)
//! - Dokument-Manifest: `t:{tenant}:c:{col_id}:dm:{doc_key}`
//! - Katalog-Mapping: `t:{tenant}:cat:{collection_name}`
//!
//! Kodierung ist kanonisch (feste Feldreihenfolge, sortierte Metadaten, kein JSON, kein Vektor),
//! sodass Slot-Wiederverwendung (`D-88`) über Byte-Gleichheit prüfbar bleibt.

use bytes::{Bytes, BytesMut};
use contextra_types::{
    CatalogColId, ChunkSlot, ContextraError, DocKey, GenerationId, Result, TenantId,
};
use std::collections::{BTreeMap, BTreeSet};

/// Aktuelle Formatversion eines binären Chunk-Datensatzes (`r:{slot}`).
pub const CHUNK_RECORD_VERSION: u8 = 1;

/// Aktuelle Formatversion eines Vektoreintrags (`v:{slot}`).
pub const VECTOR_RECORD_VERSION: u8 = 1;

/// Aktuelle Formatversion eines Dokument-Manifests (`dm:{doc_key}`).
pub const DOC_MANIFEST_VERSION: u8 = 1;

/// Formatversion eines vorbereiteten (slot-losen) Dokument-Manifests in `StagedOp::PutManifest` (`G-1`).
/// Wird vom Store-Aktor vor dem Schreiben des WAL-Frames in Version 1 (`DocumentManifest`) aufgelöst.
pub const STAGED_MANIFEST_VERSION: u8 = 0x81;

/// Versionsbyte eines versiegelten Chunk-Datensatzes oder Vektoreintrags (`D-229`, `L-7`):
/// Dahinter steht der Umschlag (`contextra_crypto::RecordCipher`) um die Kodierung in Version 1.
/// Der Umschlag beginnt selbst mit 1 und wäre ohne dieses Byte nicht zu unterscheiden.
pub const SEALED_VALUE_VERSION: u8 = 0x81;

/// Versionsbyte eines Dokument-Manifests mit versiegelter URI und MIME (`D-229`). Nicht `0x81`:
/// `StagedOp::PutManifest` unterscheidet dort am ersten Byte das vorbereitete Manifest.
pub const SEALED_MANIFEST_VERSION: u8 = 0x82;

/// Versionsbyte eines vorbereiteten (slot-losen) versiegelten Dokument-Manifests in
/// `StagedOp::PutManifest` (`D-229`). Der Store-Aktor löst es in [`SEALED_MANIFEST_VERSION`]
/// (`0x82`, [`SealedDocumentManifest`]) auf.
pub const STAGED_SEALED_MANIFEST_VERSION: u8 = 0x83;

/// Maximale Länge eines serialisierten Chunk-Datensatzes oder Manifests (16 MiB).
const MAX_CODED_FIELD_LEN: usize = 16 * 1024 * 1024;

/// Flags eines Chunk-Datensatzes (`D-88`): Taint-Bit und Version des Injection-Detektors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordFlags {
    pub tainted: bool,
    pub detector_version: u8,
}

impl RecordFlags {
    pub const fn new(tainted: bool, detector_version: u8) -> Self {
        Self {
            tainted,
            detector_version,
        }
    }

    pub const fn encode(self) -> u16 {
        let low = if self.tainted { 1u16 } else { 0u16 };
        let high = (self.detector_version as u16) << 8;
        low | high
    }

    pub fn decode(raw: u16) -> Result<Self> {
        let reserved = raw & 0x00FE;
        if reserved != 0 {
            return Err(ContextraError::Serialization(
                "reserved bits set in RecordFlags".into(),
            ));
        }
        Ok(Self {
            tainted: (raw & 1) != 0,
            detector_version: (raw >> 8) as u8,
        })
    }
}

/// Kanonisch kodierbarer Metadatenwert ohne JSON-Serialisierung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataScalar {
    Null,
    Bool(bool),
    Int(i64),
    FloatBits(u64),
    Str(String),
}

/// Binärer Chunk-Datensatz ohne Vektor und ohne JSON (`SPEC §5.1`, `D-69`, `D-88`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkRecord {
    pub doc_key: DocKey,
    pub chunk_index: u32,
    pub section_id: String,
    pub flags: RecordFlags,
    pub metadata: BTreeMap<String, MetadataScalar>,
    pub text: String,
}

/// Herkunftsinformationen eines Dokuments im Manifest (`SPEC §5.1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestSource {
    pub uri: String,
    pub mime: String,
    pub pages: u32,
}

/// Dokument-Manifest unter `t:{tenant}:c:{col_id}:dm:{doc_key}` (`SPEC §5.1`, `D-88`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentManifest {
    pub content_hash: [u8; 32],
    pub chunk_count: u32,
    pub chunk_slots: Vec<ChunkSlot>,
    pub gen: GenerationId,
    pub source: ManifestSource,
    pub acl_labels: BTreeSet<String>,
    pub embedding_fingerprint: Vec<u8>,
    pub ingested_at_ms: u64,
    pub version: u64,
}

/// Dokument-Manifest, dessen URI und MIME nur im Umschlag des Dokument-DEK stehen (`D-229`).
///
/// Die übrigen Felder bleiben ohne den Dokumentschlüssel lesbar: Katalog, Replay und Bereinigung
/// brauchen Slots und Version auch nach dem Widerruf. Die Verdichtung übernimmt `sealed_source`
/// bytegleich.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedDocumentManifest {
    pub content_hash: [u8; 32],
    pub chunk_slots: Vec<ChunkSlot>,
    pub gen: GenerationId,
    /// Umschlag um URI und MIME.
    pub sealed_source: Vec<u8>,
    pub pages: u32,
    pub acl_labels: BTreeSet<String>,
    pub embedding_fingerprint: Vec<u8>,
    pub ingested_at_ms: u64,
    pub version: u64,
}

/// Referenz auf einen Chunk-Slot in einem vorbereiteten Manifest vor der Slot-Vergabe (`G-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkSlotRef {
    /// Bestehender, wiederverwendeter Slot aus der aktuellen Generation (`D-88`).
    Existing(ChunkSlot),
    /// Neuer Slot, der vom Store-Aktor für das `i`-te `StagedOp::PutChunk` im selben Batch vergeben wird.
    New(u32),
}

/// Vorbereitetes Dokument-Manifest vor der Slot-Auflösung durch den Store-Aktor (`G-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDocumentManifest {
    pub content_hash: [u8; 32],
    pub chunk_slots: Vec<ChunkSlotRef>,
    pub source: ManifestSource,
    pub acl_labels: BTreeSet<String>,
    pub embedding_fingerprint: Vec<u8>,
    pub ingested_at_ms: u64,
    pub version: u64,
}

/// Vorbereitetes versiegeltes Dokument-Manifest vor der Slot-Auflösung durch den Store-Aktor (`D-229`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSealedDocumentManifest {
    pub content_hash: [u8; 32],
    pub chunk_slots: Vec<ChunkSlotRef>,
    /// Umschlag um URI und MIME.
    pub sealed_source: Vec<u8>,
    pub pages: u32,
    pub acl_labels: BTreeSet<String>,
    pub embedding_fingerprint: Vec<u8>,
    pub ingested_at_ms: u64,
    pub version: u64,
}

/// Ergebnis der Idempotenz- und Aktualisierungsprüfung beim `upsert` (`D-88` Nr. 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertPlan {
    /// Identischer Inhalt, Fingerprint, Quelle und ACL-Labels -> No-op.
    NoOp { existing_version: u64 },
    /// Inhalt und Fingerprint gleich, nur `source` oder `acl_labels` geändert -> nur `PutManifest`.
    PutManifestOnly,
    /// Inhalt oder Fingerprint geändert -> neue/wiederverwendete Slots + neues Manifest.
    ReplaceChunks,
}

/// Baut den physischen Datensatzschlüssel `t:{tenant}:c:{col_id}:g:{gen}:r:{slot_be32}` (`I-15`).
pub fn record_key(
    tenant: TenantId,
    col_id: CatalogColId,
    gen: GenerationId,
    slot: ChunkSlot,
) -> Bytes {
    let prefix = record_prefix(tenant, col_id, gen);
    let mut buf = BytesMut::with_capacity(prefix.len() + 4);
    buf.extend_from_slice(&prefix);
    buf.extend_from_slice(&slot.to_be_bytes());
    buf.freeze()
}

/// Physischer Schlüssel, den eine WAL-Operation schreibt oder (bei `Retire`) betrifft;
/// `None` für `PutVector`: Der Operation fehlt die Generation, siehe [`frame_keys`].
pub fn wal_op_key(op: &contextra_ports::WalOp) -> Option<Bytes> {
    use contextra_ports::WalOp;
    match op {
        WalOp::PutRecord {
            tenant,
            col,
            gen,
            slot,
            ..
        }
        | WalOp::Retire {
            tenant,
            col,
            gen,
            slot,
        } => Some(record_key(*tenant, *col, *gen, *slot)),
        WalOp::PutManifest {
            tenant,
            col,
            doc_key,
            ..
        } => Some(manifest_key(*tenant, *col, doc_key)),
        WalOp::KvPut { key, .. } | WalOp::KvDelete { key } => Some(key.clone()),
        WalOp::DropCollection { tenant, col } => Some(Bytes::from(
            crate::catalog_key::CatalogKey::Collection((*tenant, *col)).encode(),
        )),
        WalOp::PutVector { .. } | WalOp::PutSealedVector { .. } => None,
    }
}

/// Alle Operationen eines WAL-Frames mit ihrem physischen Schlüssel.
///
/// `PutVector` und `PutSealedVector` tragen keine Generation. Der Aktor schreibt den Vektor aber
/// immer in denselben Frame direkt hinter den `PutRecord` seines Slots; von dort kommt sie. Ein
/// Vektor ohne diesen Vorgänger hat keinen Datensatz, mit dem er gelöscht würde, und bekommt
/// deshalb keinen Schlüssel.
pub(crate) fn frame_keys(
    ops: &[contextra_ports::WalOp],
) -> impl Iterator<Item = (&contextra_ports::WalOp, Option<Bytes>)> + '_ {
    use contextra_ports::WalOp;
    let mut last_record: Option<(TenantId, CatalogColId, GenerationId, ChunkSlot)> = None;
    ops.iter().map(move |op| {
        let key = match op {
            WalOp::PutVector {
                tenant, col, slot, ..
            }
            | WalOp::PutSealedVector {
                tenant, col, slot, ..
            } => last_record
                .filter(|(t, c, _, s)| (t, c, s) == (tenant, col, slot))
                .map(|(t, c, g, s)| vector_key(t, c, g, s)),
            other => wal_op_key(other),
        };
        if let WalOp::PutRecord {
            tenant,
            col,
            gen,
            slot,
            ..
        } = op
        {
            last_record = Some((*tenant, *col, *gen, *slot));
        }
        (op, key)
    })
}

/// Baut den Schlüssel des Vektors zum Datensatz [`record_key`] (`B-545`).
///
/// Eigener Schlüssel statt Feld im `ChunkRecord`, damit Treffer ohne Vektor gelesen werden.
/// Gelöscht wird er immer mit seinem Datensatz: Das Löschgate führt ihn auf dessen Schlüssel
/// zurück, ein Löschauftrag nennt nur Datensätze.
pub fn vector_key(
    tenant: TenantId,
    col_id: CatalogColId,
    gen: GenerationId,
    slot: ChunkSlot,
) -> Bytes {
    let prefix = format!(
        "t:{}:c:{}:g:{}:v:",
        tenant.as_u64(),
        col_id.as_u32(),
        gen.as_u64()
    );
    let mut buf = BytesMut::with_capacity(prefix.len() + 4);
    buf.extend_from_slice(prefix.as_bytes());
    buf.extend_from_slice(&slot.to_be_bytes());
    buf.freeze()
}

/// Kodiert einen Vektor als `version:u8 | dim:u32 | f32…` (Little Endian).
pub(crate) fn encode_vector(dim: u32, values: &[f32]) -> Bytes {
    let mut buf = BytesMut::with_capacity(vector_encoded_len(values.len()));
    buf.extend_from_slice(&[VECTOR_RECORD_VERSION]);
    buf.extend_from_slice(&dim.to_le_bytes());
    for v in values {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.freeze()
}

/// Kodierte Länge von [`encode_vector`].
pub(crate) const fn vector_encoded_len(values: usize) -> usize {
    values.saturating_mul(4).saturating_add(5)
}

/// Dekodiert einen Vektoreintrag und hängt seine Komponenten an `out` an; liefert die Dimension.
///
/// # Fehler
/// `Serialization` bei unbekannter Version oder einer Länge, die nicht zur Dimension passt;
/// `out` bleibt dann unverändert.
pub fn decode_vector_into(data: &[u8], out: &mut Vec<f32>) -> Result<u32> {
    let mut cursor = Cursor::new(data);
    let version = cursor.read_u8()?;
    if version != VECTOR_RECORD_VERSION {
        return Err(ContextraError::Serialization(
            format!("unsupported vector record version {version}").into(),
        ));
    }
    let dim = cursor.read_u32_le()?;
    let len = usize::try_from(dim)
        .map_err(|_| ContextraError::Serialization("vector dimension exceeds usize".into()))?
        .checked_mul(4)
        .ok_or_else(|| ContextraError::Serialization("vector length overflow".into()))?;
    let raw = cursor.read_exact(len)?;
    if !cursor.is_eof() {
        return Err(ContextraError::Serialization(
            "trailing bytes after vector record".into(),
        ));
    }
    out.extend(
        raw.chunks_exact(4)
            .filter_map(|c| c.first_chunk::<4>())
            .map(|c| f32::from_le_bytes(*c)),
    );
    Ok(dim)
}

/// Kodiert einen versiegelten Chunk-Datensatz oder Vektoreintrag als `0x81 | Umschlag`.
pub(crate) fn encode_sealed_value(envelope: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(envelope.len().saturating_add(1));
    buf.extend_from_slice(&[SEALED_VALUE_VERSION]);
    buf.extend_from_slice(envelope);
    buf.freeze()
}

/// Liefert den Umschlag eines versiegelten Chunk-Datensatzes oder Vektoreintrags.
///
/// # Fehler
/// `Serialization` bei anderem Versionsbyte oder leerem Umschlag.
pub fn decode_sealed_value(data: &[u8]) -> Result<&[u8]> {
    match data.split_first() {
        Some((&SEALED_VALUE_VERSION, envelope)) if !envelope.is_empty() => Ok(envelope),
        _ => Err(ContextraError::Serialization(
            "not a sealed record value".into(),
        )),
    }
}

/// Klartext des Umschlags um URI und MIME: `len:u16 | uri | len:u16 | mime`.
pub(crate) fn encode_source_names(uri: &str, mime: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(uri.len().saturating_add(mime.len()).saturating_add(4));
    write_str_u16(&mut out, uri)?;
    write_str_u16(&mut out, mime)?;
    Ok(out)
}

/// Umkehrung von [`encode_source_names`]; liefert `(uri, mime)`.
pub(crate) fn decode_source_names(data: &[u8]) -> Result<(String, String)> {
    let mut cursor = Cursor::new(data);
    let uri = cursor.read_str_u16()?;
    let mime = cursor.read_str_u16()?;
    if !cursor.is_eof() {
        return Err(ContextraError::Serialization(
            "trailing bytes after source names".into(),
        ));
    }
    Ok((uri, mime))
}

/// Dekodiert einen Vektorschlüssel `t:{tenant}:c:{col_id}:g:{gen}:v:{slot_be32}`.
pub fn decode_vector_key(key: &[u8]) -> Option<(TenantId, CatalogColId, GenerationId, ChunkSlot)> {
    decode_record_key(&owner_record_key(key)?)
}

/// Lage des Artbuchstabens (`r` oder `v`) hinter `t:{t}:c:{c}:g:{g}:`; `None`, wenn `bytes`
/// dieses Präfix nicht vollständig trägt.
fn slot_kind_offset(bytes: &[u8]) -> Option<usize> {
    let mut rest = bytes;
    for tag in [b"t:", b"c:", b"g:"] {
        rest = rest.strip_prefix(tag)?;
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = rest.get(digits..)?.strip_prefix(b":")?;
    }
    bytes.len().checked_sub(rest.len())
}

/// Tauscht in einem Datensatz- oder Vektorschlüssel (auch in einem Präfix davon) die Art.
fn swap_slot_kind(bytes: &[u8], from: u8, to: u8) -> Option<Vec<u8>> {
    let at = slot_kind_offset(bytes)?;
    let (kind, rest) = bytes.get(at..)?.split_first()?;
    if *kind != from || !matches!(rest.first(), None | Some(b':')) {
        return None;
    }
    let mut out = bytes.to_vec();
    *out.get_mut(at)? = to;
    Some(out)
}

/// `true`, wenn `bytes` mindestens bis zur Generation einer Collection reicht. Solche Muster
/// treffen Datensätze und Vektoren, nie Manifeste.
pub(crate) fn is_slot_key_prefix(bytes: &[u8]) -> bool {
    slot_kind_offset(bytes).is_some()
}

/// Schlüssel, dessen Löschung `key` mit erfasst: der Datensatz eines Vektors oder der
/// Eigentümer einer Katalogzeile (`0x02` Collection, `0x03` Quelle, `0x06` Retired).
/// `None` für jeden anderen Schlüssel.
pub(crate) fn owner_key(key: &[u8]) -> Option<Bytes> {
    crate::catalog_key::catalog_owner(key).or_else(|| owner_record_key(key).map(Bytes::from))
}

/// Schlüssel des Datensatzes, zu dem ein Vektorschlüssel gehört; `None` für jeden anderen.
pub(crate) fn owner_record_key(key: &[u8]) -> Option<Vec<u8>> {
    // Vorprüfung ohne Allokation: Das Gate fragt für jeden gelesenen Schlüssel.
    let kind_at = key.len().checked_sub(6)?;
    if key.get(kind_at..kind_at.checked_add(2)?) != Some(b"v:".as_slice())
        || slot_kind_offset(key)? != kind_at
    {
        return None;
    }
    swap_slot_kind(key, b'v', b'r')
}

/// Wie [`owner_record_key`] für ein Scan-Präfix über Vektoren.
pub(crate) fn owner_record_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    swap_slot_kind(prefix, b'v', b'r')
}

/// Muster der Vektoren, die ein Löschmuster über Datensätze mit erfasst.
pub(crate) fn vector_sibling_pattern(record_pattern: &[u8]) -> Option<Vec<u8>> {
    swap_slot_kind(record_pattern, b'r', b'v')
}

/// Präfix aller Chunk-Datensätze einer Collection-Generation: `t:{tenant}:c:{col_id}:g:{gen}:r:`.
pub fn record_prefix(tenant: TenantId, col_id: CatalogColId, gen: GenerationId) -> Vec<u8> {
    format!(
        "t:{}:c:{}:g:{}:r:",
        tenant.as_u64(),
        col_id.as_u32(),
        gen.as_u64()
    )
    .into_bytes()
}

/// Baut den physischen Manifestschlüssel `t:{tenant}:c:{col_id}:dm:{doc_key}` (`I-15`).
pub fn manifest_key(tenant: TenantId, col_id: CatalogColId, doc_key: &DocKey) -> Bytes {
    let prefix = manifest_prefix(tenant, col_id);
    let dk = doc_key.as_bytes();
    let mut buf = BytesMut::with_capacity(prefix.len() + dk.len());
    buf.extend_from_slice(&prefix);
    buf.extend_from_slice(dk);
    buf.freeze()
}

/// Präfix aller Dokument-Manifeste einer Collection: `t:{tenant}:c:{col_id}:dm:`.
pub fn manifest_prefix(tenant: TenantId, col_id: CatalogColId) -> Vec<u8> {
    format!("t:{}:c:{}:dm:", tenant.as_u64(), col_id.as_u32()).into_bytes()
}

/// Katalogschlüssel im Store für `(TenantId, CollectionName) -> CatalogColId`.
pub fn catalog_key(tenant: TenantId, name: &str) -> Bytes {
    Bytes::from(format!("t:{}:cat:{name}", tenant.as_u64()).into_bytes())
}

/// Dekodiert einen physischen Datensatzschlüssel `t:{tenant}:c:{col_id}:g:{gen}:r:{slot_be32}`.
pub fn decode_record_key(key: &[u8]) -> Option<(TenantId, CatalogColId, GenerationId, ChunkSlot)> {
    let split = key.len().checked_sub(4)?;
    let (prefix_bytes, slot_bytes) = key.split_at(split);
    let Ok(prefix) = std::str::from_utf8(prefix_bytes) else {
        return None;
    };
    let rest = prefix.strip_prefix("t:")?;
    let (tenant_str, rest) = rest.split_once(":c:")?;
    let (col_str, rest) = rest.split_once(":g:")?;
    let gen_str = rest.strip_suffix(":r:")?;
    let Ok(tenant_raw) = tenant_str.parse::<u64>() else {
        return None;
    };
    let Ok(col_raw) = col_str.parse::<u32>() else {
        return None;
    };
    let Ok(gen_raw) = gen_str.parse::<u64>() else {
        return None;
    };
    let Ok(arr) = <[u8; 4]>::try_from(slot_bytes) else {
        return None;
    };
    Some((
        TenantId(tenant_raw),
        CatalogColId(col_raw),
        GenerationId(gen_raw),
        ChunkSlot::from_be_bytes(arr),
    ))
}

/// Dekodiert einen physischen Manifestschlüssel `t:{tenant}:c:{col_id}:dm:{doc_key}`.
pub fn decode_manifest_key(key: &[u8]) -> Option<(TenantId, CatalogColId, DocKey)> {
    let marker = b":dm:";
    let pos = key.windows(marker.len()).position(|w| w == marker)?;
    let prefix_bytes = key.get(..pos)?;
    let doc_bytes = key.get(pos + marker.len()..)?;
    let Ok(prefix) = std::str::from_utf8(prefix_bytes) else {
        return None;
    };
    let rest = prefix.strip_prefix("t:")?;
    let (tenant_str, col_str) = rest.split_once(":c:")?;
    let Ok(tenant_raw) = tenant_str.parse::<u64>() else {
        return None;
    };
    let Ok(col_raw) = col_str.parse::<u32>() else {
        return None;
    };
    let Ok(doc_key) = DocKey::try_new(doc_bytes.to_vec()) else {
        return None;
    };
    Some((TenantId(tenant_raw), CatalogColId(col_raw), doc_key))
}

/// Dekodiert einen Katalogschlüssel `t:{tenant}:cat:{collection_name}`.
#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: None heißt \"kein Schlüssel dieses Typs\", der Parsefehler trägt keine weitere Information"
)]
pub fn decode_catalog_key(key: &[u8]) -> Option<(TenantId, contextra_types::CollectionName)> {
    let s = std::str::from_utf8(key).ok()?;
    let rest = s.strip_prefix("t:")?;
    let (tenant_str, col_name) = rest.split_once(":cat:")?;
    let tenant_raw = tenant_str.parse::<u64>().ok()?;
    let name = contextra_types::CollectionName::try_new(col_name.to_string()).ok()?;
    Some((TenantId(tenant_raw), name))
}

impl ChunkRecord {
    /// Kanonische binäre Kodierung (`version | flags | chunk_index | doc_key | section_id | sorted metadata | text`).
    pub fn encode(&self) -> Result<Vec<u8>> {
        let dk = self.doc_key.as_bytes();
        let dk_len = u16::try_from(dk.len())
            .map_err(|_| ContextraError::InvalidInput("doc_key exceeds u16 length".into()))?;
        let sec = self.section_id.as_bytes();
        let sec_len = u16::try_from(sec.len())
            .map_err(|_| ContextraError::InvalidInput("section_id exceeds u16 length".into()))?;
        let meta_count = u32::try_from(self.metadata.len())
            .map_err(|_| ContextraError::InvalidInput("metadata entries exceed u32".into()))?;
        let text_bytes = self.text.as_bytes();
        if text_bytes.len() > MAX_CODED_FIELD_LEN {
            return Err(ContextraError::InvalidInput(
                "chunk text exceeds maximum record length".into(),
            ));
        }
        let text_len = u32::try_from(text_bytes.len())
            .map_err(|_| ContextraError::InvalidInput("chunk text exceeds u32".into()))?;

        let mut out = Vec::with_capacity(32 + dk.len() + sec.len() + text_bytes.len());
        out.push(CHUNK_RECORD_VERSION);
        out.extend_from_slice(&self.flags.encode().to_le_bytes());
        out.extend_from_slice(&self.chunk_index.to_le_bytes());
        out.extend_from_slice(&dk_len.to_le_bytes());
        out.extend_from_slice(dk);
        out.extend_from_slice(&sec_len.to_le_bytes());
        out.extend_from_slice(sec);
        out.extend_from_slice(&meta_count.to_le_bytes());

        // BTreeMap garantiert deterministische Sortierung nach Key-Bytes.
        for (k, v) in &self.metadata {
            write_str_u16(&mut out, k)?;
            match v {
                MetadataScalar::Null => out.push(0),
                MetadataScalar::Bool(b) => {
                    out.push(1);
                    out.push(u8::from(*b));
                }
                MetadataScalar::Int(i) => {
                    out.push(2);
                    out.extend_from_slice(&i.to_le_bytes());
                }
                MetadataScalar::FloatBits(bits) => {
                    out.push(3);
                    out.extend_from_slice(&bits.to_le_bytes());
                }
                MetadataScalar::Str(s) => {
                    out.push(4);
                    write_str_u32(&mut out, s)?;
                }
            }
        }

        out.extend_from_slice(&text_len.to_le_bytes());
        out.extend_from_slice(text_bytes);
        Ok(out)
    }

    /// Dekodiert einen kanonischen Chunk-Datensatz strikt und fail-closed.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let version = cursor.read_u8()?;
        if version != CHUNK_RECORD_VERSION {
            return Err(ContextraError::Serialization(
                format!("unsupported ChunkRecord version {version}").into(),
            ));
        }
        let flags = RecordFlags::decode(cursor.read_u16_le()?)?;
        let chunk_index = cursor.read_u32_le()?;
        let dk_len = usize::from(cursor.read_u16_le()?);
        let dk_bytes = cursor.read_exact(dk_len)?;
        let doc_key = DocKey::try_new(dk_bytes.to_vec())?;
        let sec_len = usize::from(cursor.read_u16_le()?);
        let sec_bytes = cursor.read_exact(sec_len)?;
        let section_id = std::str::from_utf8(sec_bytes)
            .map_err(|_| ContextraError::Serialization("invalid UTF-8 in section_id".into()))?
            .to_string();

        let meta_count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("meta_count exceeds usize".into()))?;
        let mut metadata = BTreeMap::new();
        let mut prev_key: Option<String> = None;
        for _ in 0..meta_count {
            let k = cursor.read_str_u16()?;
            if let Some(prev) = &prev_key {
                if &k <= prev {
                    return Err(ContextraError::Serialization(
                        "non-canonical unsorted metadata keys in ChunkRecord".into(),
                    ));
                }
            }
            let val = match cursor.read_u8()? {
                0 => MetadataScalar::Null,
                1 => MetadataScalar::Bool(cursor.read_u8()? != 0),
                2 => MetadataScalar::Int(i64::from_le_bytes(cursor.read_array::<8>()?)),
                3 => MetadataScalar::FloatBits(u64::from_le_bytes(cursor.read_array::<8>()?)),
                4 => MetadataScalar::Str(cursor.read_str_u32()?),
                tag => {
                    return Err(ContextraError::Serialization(
                        format!("unknown MetadataScalar tag {tag}").into(),
                    ));
                }
            };
            prev_key = Some(k.clone());
            metadata.insert(k, val);
        }

        let text = cursor.read_str_u32()?;
        if !cursor.is_eof() {
            return Err(ContextraError::Serialization(
                "trailing bytes after ChunkRecord".into(),
            ));
        }

        Ok(Self {
            doc_key,
            chunk_index,
            section_id,
            flags,
            metadata,
            text,
        })
    }
}

/// Entscheidet nach `D-88` Nr. 1, ob ein bestehender Slot byte-gleich wiederverwendet werden darf.
pub fn can_reuse_slot(
    existing_record_bytes: &[u8],
    new_record: &ChunkRecord,
    stored_fingerprint: &[u8],
    new_fingerprint: &[u8],
    has_vector: bool,
) -> Result<bool> {
    if !has_vector || stored_fingerprint != new_fingerprint {
        return Ok(false);
    }
    let encoded = new_record.encode()?;
    Ok(encoded.as_slice() == existing_record_bytes)
}

impl DocumentManifest {
    /// Kanonische binäre Kodierung eines Dokument-Manifests (`D-49`, `D-88`).
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.chunk_slots.len()
            != usize::try_from(self.chunk_count).map_err(|_| {
                ContextraError::InvalidInput("chunk_count exceeds platform usize".into())
            })?
        {
            return Err(ContextraError::InvalidInput(
                "DocumentManifest chunk_count != chunk_slots.len()".into(),
            ));
        }

        let mut out = Vec::with_capacity(128);
        out.push(DOC_MANIFEST_VERSION);
        out.extend_from_slice(&self.content_hash);
        out.extend_from_slice(&self.chunk_count.to_le_bytes());
        for slot in &self.chunk_slots {
            out.extend_from_slice(&slot.as_u32().to_le_bytes());
        }
        out.extend_from_slice(&self.gen.as_u64().to_le_bytes());
        write_str_u16(&mut out, &self.source.uri)?;
        write_str_u16(&mut out, &self.source.mime)?;
        out.extend_from_slice(&self.source.pages.to_le_bytes());
        let acl_count = u32::try_from(self.acl_labels.len())
            .map_err(|_| ContextraError::InvalidInput("acl_labels exceed u32".into()))?;
        out.extend_from_slice(&acl_count.to_le_bytes());
        for label in &self.acl_labels {
            write_str_u16(&mut out, label)?;
        }
        let fp_len = u32::try_from(self.embedding_fingerprint.len())
            .map_err(|_| ContextraError::InvalidInput("fingerprint exceeds u32".into()))?;
        out.extend_from_slice(&fp_len.to_le_bytes());
        out.extend_from_slice(&self.embedding_fingerprint);
        out.extend_from_slice(&self.ingested_at_ms.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        Ok(out)
    }

    /// Dekodiert ein binäres Dokument-Manifest fail-closed.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let ver = cursor.read_u8()?;
        if ver != DOC_MANIFEST_VERSION {
            return Err(ContextraError::Serialization(
                format!("unsupported DocumentManifest version {ver}").into(),
            ));
        }
        let content_hash = cursor.read_array::<32>()?;
        let chunk_count = cursor.read_u32_le()?;
        let count_usize = usize::try_from(chunk_count)
            .map_err(|_| ContextraError::Serialization("chunk_count exceeds usize".into()))?;
        if count_usize > MAX_CODED_FIELD_LEN {
            return Err(ContextraError::Serialization(
                "chunk_count exceeds sanity limit".into(),
            ));
        }
        // Vor der Reservierung an die verbleibenden Input-Bytes binden (analog SealedDocumentManifest).
        let slot_bytes = cursor.read_exact(count_usize.checked_mul(4).ok_or_else(|| {
            ContextraError::Serialization("chunk_count exceeds sanity limit".into())
        })?)?;
        let chunk_slots = slot_bytes
            .chunks_exact(4)
            .filter_map(|c| c.first_chunk::<4>())
            .map(|c| ChunkSlot(u32::from_le_bytes(*c)))
            .collect();
        let gen = GenerationId(cursor.read_u64_le()?);
        let uri = cursor.read_str_u16()?;
        let mime = cursor.read_str_u16()?;
        let pages = cursor.read_u32_le()?;
        let acl_count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("acl_count exceeds usize".into()))?;
        let mut acl_labels = BTreeSet::new();
        for _ in 0..acl_count {
            acl_labels.insert(cursor.read_str_u16()?);
        }
        let fp_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("fp_len exceeds usize".into()))?;
        let embedding_fingerprint = cursor.read_exact(fp_len)?.to_vec();
        let ingested_at_ms = cursor.read_u64_le()?;
        let version = cursor.read_u64_le()?;
        if !cursor.is_eof() {
            return Err(ContextraError::Serialization(
                "trailing bytes after DocumentManifest".into(),
            ));
        }
        Ok(Self {
            content_hash,
            chunk_count,
            chunk_slots,
            gen,
            source: ManifestSource { uri, mime, pages },
            acl_labels,
            embedding_fingerprint,
            ingested_at_ms,
            version,
        })
    }

    /// Klassifiziert ein `upsert` gegen das bestehende Manifest (`D-88` Nr. 5).
    pub fn classify_upsert(
        &self,
        content_hash: [u8; 32],
        embedding_fingerprint: &[u8],
        source: &ManifestSource,
        acl_labels: &BTreeSet<String>,
    ) -> UpsertPlan {
        if self.content_hash != content_hash
            || self.embedding_fingerprint.as_slice() != embedding_fingerprint
        {
            return UpsertPlan::ReplaceChunks;
        }
        if &self.source != source || &self.acl_labels != acl_labels {
            return UpsertPlan::PutManifestOnly;
        }
        UpsertPlan::NoOp {
            existing_version: self.version,
        }
    }
}

impl SealedDocumentManifest {
    /// Kanonische binäre Kodierung: `0x82 | content_hash | count | slots | gen | len | Umschlag
    /// | pages | acl | fingerprint | ingested_at_ms | version`.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let chunk_count = u32::try_from(self.chunk_slots.len())
            .map_err(|_| ContextraError::InvalidInput("chunk_slots exceed u32".into()))?;
        let sealed_len = u32::try_from(self.sealed_source.len())
            .map_err(|_| ContextraError::InvalidInput("sealed source exceeds u32".into()))?;
        let acl_count = u32::try_from(self.acl_labels.len())
            .map_err(|_| ContextraError::InvalidInput("acl_labels exceed u32".into()))?;
        let fp_len = u32::try_from(self.embedding_fingerprint.len())
            .map_err(|_| ContextraError::InvalidInput("fingerprint exceeds u32".into()))?;
        let mut out = Vec::with_capacity(128 + self.sealed_source.len());
        out.push(SEALED_MANIFEST_VERSION);
        out.extend_from_slice(&self.content_hash);
        out.extend_from_slice(&chunk_count.to_le_bytes());
        for slot in &self.chunk_slots {
            out.extend_from_slice(&slot.as_u32().to_le_bytes());
        }
        out.extend_from_slice(&self.gen.as_u64().to_le_bytes());
        out.extend_from_slice(&sealed_len.to_le_bytes());
        out.extend_from_slice(&self.sealed_source);
        out.extend_from_slice(&self.pages.to_le_bytes());
        out.extend_from_slice(&acl_count.to_le_bytes());
        for label in &self.acl_labels {
            write_str_u16(&mut out, label)?;
        }
        out.extend_from_slice(&fp_len.to_le_bytes());
        out.extend_from_slice(&self.embedding_fingerprint);
        out.extend_from_slice(&self.ingested_at_ms.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        Ok(out)
    }

    /// Dekodiert ein Manifest mit versiegelter Quelle fail-closed.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let ver = cursor.read_u8()?;
        if ver != SEALED_MANIFEST_VERSION {
            return Err(ContextraError::Serialization(
                format!("unsupported SealedDocumentManifest version {ver}").into(),
            ));
        }
        let content_hash = cursor.read_array::<32>()?;
        let count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("chunk_count exceeds usize".into()))?;
        // Vor der Reservierung an die vorhandenen Bytes binden.
        let slot_bytes = cursor.read_exact(count.checked_mul(4).ok_or_else(|| {
            ContextraError::Serialization("chunk_count exceeds sanity limit".into())
        })?)?;
        let chunk_slots = slot_bytes
            .chunks_exact(4)
            .filter_map(|c| c.first_chunk::<4>())
            .map(|c| ChunkSlot(u32::from_le_bytes(*c)))
            .collect();
        let gen = GenerationId(cursor.read_u64_le()?);
        let sealed_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("sealed length exceeds usize".into()))?;
        let sealed_source = cursor.read_exact(sealed_len)?.to_vec();
        let pages = cursor.read_u32_le()?;
        let acl_count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("acl_count exceeds usize".into()))?;
        let mut acl_labels = BTreeSet::new();
        for _ in 0..acl_count {
            acl_labels.insert(cursor.read_str_u16()?);
        }
        let fp_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("fp_len exceeds usize".into()))?;
        let embedding_fingerprint = cursor.read_exact(fp_len)?.to_vec();
        let ingested_at_ms = cursor.read_u64_le()?;
        let version = cursor.read_u64_le()?;
        if !cursor.is_eof() {
            return Err(ContextraError::Serialization(
                "trailing bytes after SealedDocumentManifest".into(),
            ));
        }
        Ok(Self {
            content_hash,
            chunk_slots,
            gen,
            sealed_source,
            pages,
            acl_labels,
            embedding_fingerprint,
            ingested_at_ms,
            version,
        })
    }
}

impl StagedDocumentManifest {
    /// Kanonische binäre Kodierung eines vorbereiteten Manifests (`G-1`).
    pub fn encode(&self) -> Result<Vec<u8>> {
        let chunk_count = u32::try_from(self.chunk_slots.len())
            .map_err(|_| ContextraError::InvalidInput("chunk_slots exceed u32".into()))?;
        let mut out = Vec::with_capacity(128);
        out.push(STAGED_MANIFEST_VERSION);
        out.extend_from_slice(&self.content_hash);
        out.extend_from_slice(&chunk_count.to_le_bytes());
        for slot_ref in &self.chunk_slots {
            match *slot_ref {
                ChunkSlotRef::Existing(slot) => {
                    out.push(0);
                    out.extend_from_slice(&slot.as_u32().to_le_bytes());
                }
                ChunkSlotRef::New(idx) => {
                    out.push(1);
                    out.extend_from_slice(&idx.to_le_bytes());
                }
            }
        }
        write_str_u16(&mut out, &self.source.uri)?;
        write_str_u16(&mut out, &self.source.mime)?;
        out.extend_from_slice(&self.source.pages.to_le_bytes());
        let acl_count = u32::try_from(self.acl_labels.len())
            .map_err(|_| ContextraError::InvalidInput("acl_labels exceed u32".into()))?;
        out.extend_from_slice(&acl_count.to_le_bytes());
        for label in &self.acl_labels {
            write_str_u16(&mut out, label)?;
        }
        let fp_len = u32::try_from(self.embedding_fingerprint.len())
            .map_err(|_| ContextraError::InvalidInput("fingerprint exceeds u32".into()))?;
        out.extend_from_slice(&fp_len.to_le_bytes());
        out.extend_from_slice(&self.embedding_fingerprint);
        out.extend_from_slice(&self.ingested_at_ms.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        Ok(out)
    }

    /// Dekodiert ein vorbereitetes Manifest fail-closed.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let ver = cursor.read_u8()?;
        if ver != STAGED_MANIFEST_VERSION {
            return Err(ContextraError::Serialization(
                format!("unsupported StagedDocumentManifest version {ver}").into(),
            ));
        }
        let content_hash = cursor.read_array::<32>()?;
        let chunk_count = cursor.read_u32_le()?;
        let count_usize = usize::try_from(chunk_count)
            .map_err(|_| ContextraError::Serialization("chunk_count exceeds usize".into()))?;
        if count_usize > MAX_CODED_FIELD_LEN {
            return Err(ContextraError::Serialization(
                "chunk_count exceeds sanity limit".into(),
            ));
        }
        let mut chunk_slots = Vec::with_capacity(count_usize);
        for _ in 0..count_usize {
            let tag = cursor.read_u8()?;
            let val = cursor.read_u32_le()?;
            match tag {
                0 => chunk_slots.push(ChunkSlotRef::Existing(ChunkSlot(val))),
                1 => chunk_slots.push(ChunkSlotRef::New(val)),
                _ => {
                    return Err(ContextraError::Serialization(
                        format!("unknown ChunkSlotRef tag {tag}").into(),
                    ));
                }
            }
        }
        let uri = cursor.read_str_u16()?;
        let mime = cursor.read_str_u16()?;
        let pages = cursor.read_u32_le()?;
        let acl_count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("acl_count exceeds usize".into()))?;
        let mut acl_labels = BTreeSet::new();
        for _ in 0..acl_count {
            acl_labels.insert(cursor.read_str_u16()?);
        }
        let fp_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("fp_len exceeds usize".into()))?;
        let embedding_fingerprint = cursor.read_exact(fp_len)?.to_vec();
        let ingested_at_ms = cursor.read_u64_le()?;
        let version = cursor.read_u64_le()?;
        if !cursor.is_eof() {
            return Err(ContextraError::Serialization(
                "trailing bytes after StagedDocumentManifest".into(),
            ));
        }
        Ok(Self {
            content_hash,
            chunk_slots,
            source: ManifestSource { uri, mime, pages },
            acl_labels,
            embedding_fingerprint,
            ingested_at_ms,
            version,
        })
    }

    /// Löst alle `ChunkSlotRef::New(i)` gegen die im selben Batch vergebenen Slots auf (`G-1`).
    pub fn resolve(
        self,
        tenant: TenantId,
        col: CatalogColId,
        gen: GenerationId,
        assigned_chunks: &[(TenantId, CatalogColId, ChunkSlot)],
    ) -> Result<DocumentManifest> {
        let resolved_slots = resolve_slot_refs(self.chunk_slots, tenant, col, assigned_chunks)?;
        let chunk_count = u32::try_from(resolved_slots.len())
            .map_err(|_| ContextraError::InvalidInput("resolved chunk_slots exceed u32".into()))?;
        Ok(DocumentManifest {
            content_hash: self.content_hash,
            chunk_count,
            chunk_slots: resolved_slots,
            gen,
            source: self.source,
            acl_labels: self.acl_labels,
            embedding_fingerprint: self.embedding_fingerprint,
            ingested_at_ms: self.ingested_at_ms,
            version: self.version,
        })
    }
}

fn resolve_slot_refs(
    chunk_slots: Vec<ChunkSlotRef>,
    tenant: TenantId,
    col: CatalogColId,
    assigned_chunks: &[(TenantId, CatalogColId, ChunkSlot)],
) -> Result<Vec<ChunkSlot>> {
    let mut resolved_slots = Vec::with_capacity(chunk_slots.len());
    for slot_ref in chunk_slots {
        match slot_ref {
            ChunkSlotRef::Existing(slot) => resolved_slots.push(slot),
            ChunkSlotRef::New(idx) => {
                let idx_usize = usize::try_from(idx).map_err(|_| {
                    ContextraError::InvalidInput("ChunkSlotRef::New index exceeds usize".into())
                })?;
                let &(t, c, slot) = assigned_chunks.get(idx_usize).ok_or_else(|| {
                    ContextraError::InvalidInput(
                        format!(
                            "ChunkSlotRef::New({idx}) out of bounds (batch has {} PutChunk ops)",
                            assigned_chunks.len()
                        )
                        .into(),
                    )
                })?;
                if t != tenant || c != col {
                    return Err(ContextraError::InvalidInput(
                        format!(
                            "ChunkSlotRef::New({idx}) belongs to different collection (t:{}:c:{})",
                            t.as_u64(),
                            c.as_u32()
                        )
                        .into(),
                    ));
                }
                resolved_slots.push(slot);
            }
        }
    }
    Ok(resolved_slots)
}

impl StagedSealedDocumentManifest {
    /// Kanonische binäre Kodierung eines vorbereiteten versiegelten Manifests (`0x83`, `D-229`).
    pub fn encode(&self) -> Result<Vec<u8>> {
        let chunk_count = u32::try_from(self.chunk_slots.len())
            .map_err(|_| ContextraError::InvalidInput("chunk_slots exceed u32".into()))?;
        let sealed_len = u32::try_from(self.sealed_source.len())
            .map_err(|_| ContextraError::InvalidInput("sealed source exceeds u32".into()))?;
        let acl_count = u32::try_from(self.acl_labels.len())
            .map_err(|_| ContextraError::InvalidInput("acl_labels exceed u32".into()))?;
        let fp_len = u32::try_from(self.embedding_fingerprint.len())
            .map_err(|_| ContextraError::InvalidInput("fingerprint exceeds u32".into()))?;
        let mut out = Vec::with_capacity(128 + self.sealed_source.len());
        out.push(STAGED_SEALED_MANIFEST_VERSION);
        out.extend_from_slice(&self.content_hash);
        out.extend_from_slice(&chunk_count.to_le_bytes());
        for slot_ref in &self.chunk_slots {
            match *slot_ref {
                ChunkSlotRef::Existing(slot) => {
                    out.push(0);
                    out.extend_from_slice(&slot.as_u32().to_le_bytes());
                }
                ChunkSlotRef::New(idx) => {
                    out.push(1);
                    out.extend_from_slice(&idx.to_le_bytes());
                }
            }
        }
        out.extend_from_slice(&sealed_len.to_le_bytes());
        out.extend_from_slice(&self.sealed_source);
        out.extend_from_slice(&self.pages.to_le_bytes());
        out.extend_from_slice(&acl_count.to_le_bytes());
        for label in &self.acl_labels {
            write_str_u16(&mut out, label)?;
        }
        out.extend_from_slice(&fp_len.to_le_bytes());
        out.extend_from_slice(&self.embedding_fingerprint);
        out.extend_from_slice(&self.ingested_at_ms.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        Ok(out)
    }

    /// Dekodiert ein vorbereitetes versiegeltes Manifest (`0x83`) fail-closed.
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let ver = cursor.read_u8()?;
        if ver != STAGED_SEALED_MANIFEST_VERSION {
            return Err(ContextraError::Serialization(
                format!("unsupported StagedSealedDocumentManifest version {ver}").into(),
            ));
        }
        let content_hash = cursor.read_array::<32>()?;
        let count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("chunk_count exceeds usize".into()))?;
        let slot_bytes = cursor.read_exact(count.checked_mul(5).ok_or_else(|| {
            ContextraError::Serialization("chunk_count exceeds sanity limit".into())
        })?)?;
        let mut chunk_slots = Vec::with_capacity(count);
        for entry in slot_bytes.chunks_exact(5) {
            let Some((&tag, rest)) = entry.split_first() else {
                return Err(ContextraError::Serialization(
                    "invalid ChunkSlotRef entry".into(),
                ));
            };
            let Some(val_bytes) = rest.first_chunk::<4>() else {
                return Err(ContextraError::Serialization(
                    "invalid ChunkSlotRef value".into(),
                ));
            };
            let val = u32::from_le_bytes(*val_bytes);
            match tag {
                0 => chunk_slots.push(ChunkSlotRef::Existing(ChunkSlot(val))),
                1 => chunk_slots.push(ChunkSlotRef::New(val)),
                _ => {
                    return Err(ContextraError::Serialization(
                        format!("unknown ChunkSlotRef tag {tag}").into(),
                    ));
                }
            }
        }
        let sealed_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("sealed length exceeds usize".into()))?;
        let sealed_source = cursor.read_exact(sealed_len)?.to_vec();
        let pages = cursor.read_u32_le()?;
        let acl_count = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("acl_count exceeds usize".into()))?;
        let mut acl_labels = BTreeSet::new();
        for _ in 0..acl_count {
            acl_labels.insert(cursor.read_str_u16()?);
        }
        let fp_len = usize::try_from(cursor.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("fp_len exceeds usize".into()))?;
        let embedding_fingerprint = cursor.read_exact(fp_len)?.to_vec();
        let ingested_at_ms = cursor.read_u64_le()?;
        let version = cursor.read_u64_le()?;
        if !cursor.is_eof() {
            return Err(ContextraError::Serialization(
                "trailing bytes after StagedSealedDocumentManifest".into(),
            ));
        }
        Ok(Self {
            content_hash,
            chunk_slots,
            sealed_source,
            pages,
            acl_labels,
            embedding_fingerprint,
            ingested_at_ms,
            version,
        })
    }

    /// Löst alle `ChunkSlotRef::New(i)` gegen die im selben Batch vergebenen Slots auf und
    /// liefert das finale [`SealedDocumentManifest`] (`0x82`).
    pub fn resolve(
        self,
        tenant: TenantId,
        col: CatalogColId,
        gen: GenerationId,
        assigned_chunks: &[(TenantId, CatalogColId, ChunkSlot)],
    ) -> Result<SealedDocumentManifest> {
        let chunk_slots = resolve_slot_refs(self.chunk_slots, tenant, col, assigned_chunks)?;
        Ok(SealedDocumentManifest {
            content_hash: self.content_hash,
            chunk_slots,
            gen,
            sealed_source: self.sealed_source,
            pages: self.pages,
            acl_labels: self.acl_labels,
            embedding_fingerprint: self.embedding_fingerprint,
            ingested_at_ms: self.ingested_at_ms,
            version: self.version,
        })
    }
}

fn write_str_u16(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len())
        .map_err(|_| ContextraError::InvalidInput("string exceeds u16 length".into()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_str_u32(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    if bytes.len() > MAX_CODED_FIELD_LEN {
        return Err(ContextraError::InvalidInput(
            "string exceeds MAX_CODED_FIELD_LEN".into(),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| ContextraError::InvalidInput("string exceeds u32 length".into()))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }

    fn is_eof(&self) -> bool {
        self.rest.is_empty()
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > MAX_CODED_FIELD_LEN {
            return Err(ContextraError::Serialization(
                "decoded length exceeds MAX_CODED_FIELD_LEN".into(),
            ));
        }
        let (head, tail) = self.rest.split_at_checked(n).ok_or_else(|| {
            ContextraError::Serialization("unexpected EOF decoding record".into())
        })?;
        self.rest = tail;
        Ok(head)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let slice = self.read_exact(N)?;
        slice
            .try_into()
            .map_err(|_| ContextraError::Serialization("slice length mismatch".into()))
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

    fn read_str_u16(&mut self) -> Result<String> {
        let len = usize::from(self.read_u16_le()?);
        let bytes = self.read_exact(len)?;
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|_| ContextraError::Serialization("invalid UTF-8 string".into()))
    }

    fn read_str_u32(&mut self) -> Result<String> {
        let len = usize::try_from(self.read_u32_le()?)
            .map_err(|_| ContextraError::Serialization("string length exceeds usize".into()))?;
        let bytes = self.read_exact(len)?;
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|_| ContextraError::Serialization("invalid UTF-8 string".into()))
    }
}

/// Präfix persistierter Löschabsichtsschlüssel (`erase-intent:{tenant}:{col}:{doc_key}`).
pub(crate) const ERASE_INTENT_PREFIX: &[u8] = b"erase-intent:";

/// Domäne für den 32-Byte-Dokument-Hash; die ersten 16 Bytes entsprechen exakt
/// `lsm::doc_keys::document_id` (`CTX-DOC-DEK-V1`).
const DOC_HASH_DOMAIN: &[u8] = b"CTX-DOC-DEK-V1";

/// Parst `erase-intent:{tenant}:{col}:{doc_key}` ohne Allokations-Panik.
pub(crate) fn decode_erase_intent_key(key: &[u8]) -> Option<(TenantId, CatalogColId, DocKey)> {
    let rest = key.strip_prefix(ERASE_INTENT_PREFIX)?;
    let mut parts = rest.splitn(3, |b| *b == b':');
    let tenant_bytes = parts.next()?;
    let col_bytes = parts.next()?;
    let doc_bytes = parts.next()?;
    let Ok(tenant_str) = std::str::from_utf8(tenant_bytes) else {
        return None;
    };
    let Ok(col_str) = std::str::from_utf8(col_bytes) else {
        return None;
    };
    let Ok(tenant_raw) = tenant_str.parse::<u64>() else {
        return None;
    };
    let Ok(col_raw) = col_str.parse::<u32>() else {
        return None;
    };
    let Ok(doc_key) = DocKey::try_new(doc_bytes.to_vec()) else {
        return None;
    };
    Some((TenantId(tenant_raw), CatalogColId(col_raw), doc_key))
}

/// Berechnet den deterministischen 32-Byte-Dokument-Hash ohne I/O.
///
/// Die ersten 16 Bytes sind bitgleich zu `lsm::doc_keys::document_id`, sodass
/// `KeyRevocationTarget::KIND_DOCUMENT` direkt gegen `doc_key_hash[..16]` geprüft werden kann.
#[cfg_attr(contextra_loom, allow(dead_code))]
pub(crate) fn document_id_32(
    store_id: &[u8; 16],
    tenant: u64,
    col: u32,
    doc_key: &[u8],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOC_HASH_DOMAIN);
    hasher.update(store_id);
    hasher.update(&tenant.to_le_bytes());
    hasher.update(&col.to_le_bytes());
    hasher.update(doc_key);
    *hasher.finalize().as_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;
