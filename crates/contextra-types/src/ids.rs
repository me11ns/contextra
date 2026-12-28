#![allow(deprecated)]
//! Kanonische IDs, Referenzen und Monotonie-Typen (SPEC 7.2, 7.3, 7.4, 8.1, 8.7, D-08, D-70, I-11, I-12, F.1, F.9, TY-08).
//!
//! Dazu die Primärschlüssel `DocId`, `EntityId`, `TxId`, `TenantId`, `CollectionId` als Newtypes,
//! damit Roh-Ganzzahlen nicht verwechselt werden.
//!
//! # Invarianten
//! - INV-TENANT-1: `TenantId(0)` ist zwingend für das System reserviert (`TenantId::SYSTEM`).
//! - AGT-GRAPH-001: `TxId` unterscheidet strikt zwischen regulären Collection-Transaktionen
//!   (`[1, MAX_COLLECTION_SEQUENCE]`) und internen System-Transaktionen (`[INTERNAL_BASE, u64::MAX]`).

use core::fmt;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

use crate::error::{ContextraError, Result};

/// Maximale Bytelänge für Referenz-Strings / Byte-Identifier.
pub const MAX_REF_LEN: usize = 256;

macro_rules! define_ref_newtype {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "Vec<u8>")]
        pub struct $name(Vec<u8>);

        impl TryFrom<Vec<u8>> for $name {
            type Error = ContextraError;

            fn try_from(bytes: Vec<u8>) -> Result<Self> {
                Self::try_new(bytes)
            }
        }

        impl $name {
            /// Erzeugt eine geprüfte Instanz. Verstoß führt zu `ContextraError::InvalidInput`.
            pub fn try_new(bytes: Vec<u8>) -> Result<Self> {
                if bytes.is_empty() {
                    return Err(ContextraError::InvalidInput("empty identifier".into()));
                }
                if bytes.len() > MAX_REF_LEN {
                    return Err(ContextraError::InvalidInput("identifier too long".into()));
                }
                Ok(Self(bytes))
            }

            /// Liefert die Bytes als Slice.
            #[inline]
            pub fn as_bytes(&self) -> &[u8] {
                &self.0
            }

            /// Verbraucht den Wrapper und liefert den Vektor.
            #[inline]
            pub fn into_inner(self) -> Vec<u8> {
                self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(
                    f,
                    "{}([REDACTED {} bytes])",
                    stringify!($name),
                    self.0.len()
                )
            }
        }
    };
}

define_ref_newtype!(TenantRef, "Mandanten-Referenz (SPEC 7.3).");
define_ref_newtype!(CollectionRef, "Collection-Referenz (SPEC 7.3).");
define_ref_newtype!(SubjectRef, "Betroffenen-Referenz (SPEC 7.2, 7.3).");
define_ref_newtype!(OperatorRef, "Opake Betreiberkennung (SPEC 7.3).");
define_ref_newtype!(DocKey, "Dokumentenschlüssel (SPEC 7.2).");

/// 16-Byte Lösch-Identifikator (SPEC 7.4, TY-09).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ErasureId(pub [u8; 16]);

impl ErasureId {
    /// Erzeugt eine `ErasureId` aus rohen 16 Bytes.
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Erzeugt eine `ErasureId` aus einem `u128` (Big-Endian).
    pub const fn from_u128(v: u128) -> Self {
        Self(v.to_be_bytes())
    }

    /// Wandelt die `ErasureId` in ein `u128` (Big-Endian) um.
    pub const fn as_u128(&self) -> u128 {
        u128::from_be_bytes(self.0)
    }

    /// Liefert die 16 Bytes als Slice.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for ErasureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{:02x}", b)?;
        }
        Ok(())
    }
}

impl fmt::Debug for ErasureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ErasureId({:02x}{:02x}{:02x}{:02x}..)",
            self.0[0], self.0[1], self.0[2], self.0[3]
        )
    }
}

/// Streng monoton steigende Sequenznummer (SPEC 8.7, I-12, TY-08).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub struct Seq(pub u64);

impl Seq {
    /// Erzeugt eine neue Sequenznummer.
    pub const fn new(val: u64) -> Self {
        Self(val)
    }

    /// Liefert den numerischen Wert als u64.
    pub const fn as_u64(&self) -> u64 {
        self.0
    }
}

/// Mikrosekunden-Zeitstempel in UTC (SPEC 7.4).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub struct Timestamp(pub u64);

impl Timestamp {
    /// Erzeugt einen neuen Zeitstempel aus einem Rohwert.
    pub const fn new(val: u64) -> Self {
        Self(val)
    }

    /// Erzeugt einen neuen Zeitstempel aus Mikrosekunden seit Unix-Epoche.
    pub const fn from_micros(micros: u64) -> Self {
        Self(micros)
    }

    /// Liefert den Mikrosekunden-Wert.
    pub const fn as_micros(&self) -> u64 {
        self.0
    }

    /// Liefert den Rohwert als `u64`.
    pub const fn as_u64(&self) -> u64 {
        self.0
    }
}

/// Streng monotone Commit-Sequenznummer aus dem WAL-Writer-Aktor (`D-66`, `D-79`, `I-3`).
///
/// Bewusst **ohne** `From<u64>`, **ohne** `From<TxId>` und **ohne** `MAX`-Sentinel;
/// Deserialisierung erfolgt ausschließlich über [`CommitSeq::from_wire`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[repr(transparent)]
pub struct CommitSeq(u64);

impl CommitSeq {
    /// Anfangszustand eines leeren Stores vor dem ersten Commit (`0`).
    pub const ZERO: Self = Self(0);

    /// Konstruiert eine `CommitSeq` ausschließlich aus Persistenz-/Wire-Dekodierern (`D-94`).
    #[inline]
    pub const fn from_wire(raw: u64) -> Self {
        Self(raw)
    }

    /// Liefert den inneren `u64`-Wert für Persistenz, Schlüsselbildung oder Telemetrie.
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Liefert `self + 1` oder `None` bei `u64`-Überlauf.
    #[inline]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Addiert ein Delta mit Überlaufprüfung.
    #[inline]
    pub const fn checked_add(self, delta: u64) -> Option<Self> {
        match self.0.checked_add(delta) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Subtrahiert sättigend bis minimal [`CommitSeq::ZERO`].
    #[inline]
    pub const fn saturating_sub(self, delta: u64) -> Self {
        Self(self.0.saturating_sub(delta))
    }
}

impl fmt::Display for CommitSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Dichte Chunk-Slot-Nummer innerhalb `(TenantId, CatalogColId, GenerationId)` (`D-68`, `D-86`, `V2`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[repr(transparent)]
pub struct ChunkSlot(pub u32);

impl ChunkSlot {
    /// Erster Slot (`0`).
    pub const ZERO: Self = Self(0);

    /// Liefert den inneren `u32`-Wert.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Big-Endian-Kodierung für schlüsselgeordnete Store-Präfixe (`r:{slot_be32}`, `I-15`).
    #[inline]
    pub const fn to_be_bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// Dekodiert Big-Endian-Bytes zu einem `ChunkSlot`.
    #[inline]
    pub const fn from_be_bytes(bytes: [u8; 4]) -> Self {
        Self(u32::from_be_bytes(bytes))
    }

    /// Nächster dichter Slot mit Überlaufprüfung (`None` bei `u32::MAX`).
    #[inline]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

impl fmt::Display for ChunkSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Generations-ID einer Collection für zweiphasiges `compact()` (`D-86`, `V2`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[repr(transparent)]
pub struct GenerationId(pub u64);

impl GenerationId {
    /// Startgeneration (`0`).
    pub const INITIAL: Self = Self(0);

    /// Liefert den inneren `u64`-Wert.
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Nächste Generation (`self + 1`).
    #[inline]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

impl fmt::Display for GenerationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Dichte `u32`-Collection-ID pro `TenantId` im Store-Katalog (`SPEC §5.1`, `D-86`, `D-97`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[repr(transparent)]
pub struct CatalogColId(pub u32);

impl CatalogColId {
    /// Liefert den inneren `u32`-Wert.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Nächste Katalog-ID mit Überlaufprüfung.
    #[inline]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

impl fmt::Display for CatalogColId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Validierter Collection-Name (`1..=64` Zeichen ASCII `[a-zA-Z0-9_-]`, `SPEC §5.1`).
///
/// Ein führendes `_` ist für Systemnamen reserviert (`D-87`). Auch die Deserialisierung läuft
/// über [`CollectionName::try_new`].
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct CollectionName(String);

impl TryFrom<String> for CollectionName {
    type Error = ContextraError;

    fn try_from(name: String) -> Result<Self> {
        Self::try_new(name)
    }
}

impl CollectionName {
    /// Maximale Länge in Bytes/ASCII-Zeichen.
    pub const MAX_LEN: usize = 64;

    /// Validiert und konstruiert einen [`CollectionName`].
    pub fn try_new(name: impl Into<String>) -> Result<Self> {
        let s = name.into();
        if s.is_empty() || s.len() > Self::MAX_LEN {
            return Err(ContextraError::InvalidInput(
                format!(
                    "CollectionName length must be 1..={}: got {}",
                    Self::MAX_LEN,
                    s.len()
                )
                .into_boxed_str(),
            ));
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ContextraError::InvalidInput(
                "CollectionName must contain only ASCII [a-zA-Z0-9_-]".into(),
            ));
        }
        if s.starts_with('_') {
            return Err(ContextraError::InvalidInput(
                "CollectionName must not start with '_' (reserved)".into(),
            ));
        }
        Ok(Self(s))
    }

    /// Liefert den validierten Namen als `&str`.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CollectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

///
/// LAYER-BEGRÜNDUNG: TenantId ist Abhängigkeit für Mandanten-Isolation (Layer 4).
/// In Layer 1+ definiert → zyklische Crate-Abhängigkeit unvermeidbar.
///
/// INVARIANTE INV-TENANT-1: TenantId(0) ist SYSTEM-reserviert.
/// `TenantId::try_new(0)` → Err. Keine Ausnahmen.
///
/// # Abgrenzung
/// Dieser Typ `contextra_types::TenantId` ist der kanonische 64-Bit-Ganzzahl-Mandantenidentifikator
/// in Ring 0 zur Durchsetzung der Mandantenisolation über Speicher, WAL und Indexe (INV-TENANT-1).
///
/// Bewusst ohne `Default` (`D-173`): Ein Mandant wird immer ausdrücklich angegeben, damit
/// kein Wert still zu [`TenantId::SYSTEM`] wird.
///
/// ```compile_fail,E0599
/// let _ = contextra_types::TenantId::default();
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct TenantId(pub u64);

impl TenantId {
    /// SYSTEM tenant identifier (`0`).
    pub const SYSTEM: Self = Self(0);

    /// Const-Konstruktor.
    ///
    /// # Invariante INV-TENANT-1 & Deprecation
    /// `TenantId::new` erlaubt die Erstellung von `TenantId(0)` ohne Laufzeit-Validierung.
    /// Da `TenantId(0)` zwingend für den System-Kontext ([`TenantId::SYSTEM`]) reserviert ist,
    /// umgeht `new()` die Invariante INV-TENANT-1.
    /// Verwende stattdessen [`TenantId::try_new`] für Benutzermandanten oder [`TenantId::SYSTEM`]
    /// für Systemtransaktionen.
    #[deprecated(
        since = "0.1.0",
        note = "Nutze TenantId::try_new() oder TenantId::SYSTEM — new() umgeht INV-TENANT-1 und wird in einer künftigen Version entfernt."
    )]
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Sicherer Konstruktor. Gibt Err wenn id == 0.
    pub fn try_new(id: u64) -> Result<Self> {
        if id == 0 {
            Err(ContextraError::InvalidInput(
                "TenantId(0) is reserved for TenantId::SYSTEM".into(),
            ))
        } else {
            Ok(Self(id))
        }
    }

    /// Returns the inner raw `u64` identifier.
    #[inline]
    pub const fn inner(self) -> u64 {
        self.0
    }

    /// Returns the inner raw `u64` identifier as a primitive `u64`.
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Returns `true` if this tenant ID is `SYSTEM` (0).
    #[inline]
    pub fn is_system(self) -> bool {
        self.0 == 0
    }
}

impl TryFrom<u64> for TenantId {
    type Error = ContextraError;

    fn try_from(id: u64) -> Result<Self> {
        Self::try_new(id)
    }
}

impl std::fmt::Display for TenantId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TenantId({})", self.0)
    }
}

/// Internal collection identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct CollectionId(pub u64);

impl CollectionId {
    /// Invalid collection identifier sentinel value (`0`).
    pub const INVALID: Self = Self(0);

    /// Creates a new `CollectionId` wrapping the provided `u64` identifier.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Creates a new `CollectionId`, ensuring `id != 0`.
    pub fn try_new(id: u64) -> Result<Self> {
        if id == 0 {
            Err(ContextraError::InvalidInput(
                "CollectionId cannot be 0".into(),
            ))
        } else {
            Ok(Self(id))
        }
    }

    /// Returns the inner raw `u64` identifier.
    #[inline]
    pub const fn inner(self) -> u64 {
        self.0
    }

    /// Deprecated backwards compatibility alias for .
    #[deprecated(note = "Nutze inner()")]
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl From<u64> for CollectionId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl std::fmt::Display for CollectionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CollectionId({})", self.0)
    }
}

/// Internal document identifier.
///
/// Fest 64 Bit (`u64`, I-TYP-3); kein Feature ändert die Breite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct DocId(pub u64);

impl DocId {
    /// Maximum possible `DocId` value (`u64::MAX`).
    pub const MAX: Self = Self(u64::MAX);
    /// Minimum possible `DocId` value (`0`).
    ///
    /// Note: `DocId(0)` is conventionally treated as a sentinel/null value
    /// by the MCP layer (`contextra-mcp/src/lib.rs` line 214 uses it as a
    /// fallback). Callers MUST propagate `from_key()` errors rather than
    /// silently producing `DocId(0)`.
    pub const MIN: Self = Self(0);

    /// Creates a new `DocId` wrapping the provided `u64` identifier.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the inner raw `u64` identifier.
    #[inline]
    pub const fn inner(self) -> u64 {
        self.0
    }

    /// Deprecated backwards compatibility alias for .
    #[deprecated(note = "Nutze inner()")]
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Derives a `DocId` from a string key using the first 8 bytes (64 bits) of its BLAKE3 hash.
    ///
    /// # Kollisionssicherheit & Entwurfsentscheidung (ADR-016)
    /// Durch die Trunkierung auf 64 Bit besteht bei sehr großen Dokumentenmengen (ca. 2^32 bzw. ~4 Milliarden Keys)
    /// eine theoretische Kollisionswahrscheinlichkeit von ~50% (Geburtstagsparadoxon).
    ///
    /// Um stille Datenkorruption zu verhindern, führt die Orchestrierungsschicht (`contextra-engine::Collection`)
    /// bei Einfügeoperationen (`insert_op` / `update_op`) eine Kollisionsprüfung durch (Reverse-Lookup des `doc_key`).
    /// Sollte eine Kollision mit einem abweichenden Originalschlüssel erkannt werden, wird die Operation
    /// mit `ContextraError::Internal` abgelehnt (Fail-Safe statt Fail-Silent).
    ///
    pub fn from_key(key: &str) -> Result<Self> {
        if key.is_empty() {
            return Err(ContextraError::InvalidInput("Key cannot be empty".into()));
        }
        Ok(Self(hash_key_u64(key)))
    }
}

impl From<u64> for DocId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl TryFrom<u128> for DocId {
    type Error = ContextraError;

    fn try_from(id: u128) -> Result<Self> {
        u64::try_from(id)
            .map(Self)
            .map_err(|_| ContextraError::invalid_input("DocId exceeds the configured 64-bit width"))
    }
}

impl std::fmt::Display for DocId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DocId({})", self.0)
    }
}

#[cfg(test)]
mod doc_id_conversion_tests {
    use super::DocId;

    #[test]
    fn rejects_values_outside_the_configured_width() {
        let value = u128::from(u64::MAX) + 1;
        assert!(DocId::try_from(value).is_err());
    }
}

/// Internal entity identifier for graph nodes (nie `0`, *Illegal State Unrepresentable*, `B-57a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct EntityId(NonZeroU64);

const _: () = assert!(std::mem::size_of::<Option<EntityId>>() == 8);

impl EntityId {
    /// Creates a new `EntityId`, returning `None` if `id == 0` (`B-57a`).
    #[inline]
    pub const fn new(id: u64) -> Option<Self> {
        Self::try_new(id)
    }

    /// Sicherer Konstruktor: lehnt `0` ab (`B-57a`).
    #[inline]
    pub const fn try_new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Liefert die zugrundeliegende `u64`-Kennung (`B-57a`).
    #[inline]
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    /// Returns the inner raw `u64` identifier (Übergangs-Alias für [`Self::get`]).
    #[inline]
    pub const fn inner(self) -> u64 {
        self.0.get()
    }

    /// Deprecated backwards compatibility alias for .
    #[deprecated(note = "Nutze get()")]
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0.get()
    }

    /// Converts the entity identifier into its string byte representation.
    pub fn as_bytes(&self) -> Vec<u8> {
        self.0.get().to_string().into_bytes()
    }

    /// Creates an `EntityId` from a `DocId`, returning `None` if `doc_id == 0`.
    pub const fn from_doc_id(doc_id: DocId) -> Option<Self> {
        Self::try_new(doc_id.inner())
    }

    /// Derives an `EntityId` from a string key using the first 8 bytes of its BLAKE3 hash.
    ///
    /// # Errors
    /// Returns `ContextraError::InvalidInput` if `key` is empty or hashes to `0`, mirroring `DocId::from_key`.
    ///
    /// Es gibt bewusst keine `From<&str>`-Umwandlung: `"42"` und `from_key("42")` lieferten
    /// sonst unterschiedliche Ids (S7). Zahlen werden über `TryFrom<u64>` übergeben.
    pub fn from_key(key: &str) -> Result<Self> {
        let doc_id = DocId::from_key(key)?;
        Self::from_doc_id(doc_id)
            .ok_or_else(|| ContextraError::InvalidInput("EntityId cannot be 0".into()))
    }
}

impl TryFrom<u64> for EntityId {
    type Error = ContextraError;

    fn try_from(id: u64) -> Result<Self> {
        Self::try_new(id).ok_or_else(|| ContextraError::InvalidInput("EntityId cannot be 0".into()))
    }
}

#[inline]
fn hash_key_u64(s: &str) -> u64 {
    let hash = blake3::hash(s.as_bytes());
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(buf)
}

impl std::fmt::Display for EntityId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EntityId({})", self.0.get())
    }
}

/// Transaction identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct TxId(pub u64);

impl TxId {
    /// Invalid or uninitialized transaction identifier sentinel value (`0`).
    ///
    /// `TxId(0)` is reserved as an uninitialized sentinel or null identifier across the system.
    /// Transaction allocation sequences start at 1 (`Collection::allocate_tx()`), making `0`
    /// an explicit indicator of unassigned or invalid transaction context.
    pub const INVALID: Self = Self(0);

    /// Upper bound of the Collection-sequenced transaction ID range (`10^12`).
    ///
    /// Transaction allocation sequences managed by `Collection::allocate_tx()` operate
    /// in the range `[1, MAX_COLLECTION_SEQUENCE]`.
    pub const MAX_COLLECTION_SEQUENCE: u64 = 1_000_000_000_000;

    /// Lower bound of the internal system transaction ID range.
    ///
    /// Exact numeric value: `u64::MAX - 1_000_000` (`18_446_744_073_708_551_615`).
    ///
    /// Dieser Grenzwert definiert die Trennlinie zwischen Collection-sequenzierten TxIds
    /// (`[1, MAX_COLLECTION_SEQUENCE]`, verwaltet von `Collection::allocate_tx()`) und system-internen TxIds
    /// (`[INTERNAL_BASE, u64::MAX]`, verwaltet von `INTERNAL_BASE + atomic counter`).
    ///
    /// Wall-clock-abgeleitete TxIds (Unix-Nanos `~1.7e18`) fallen in den Zwischenbereich
    /// (`10^12 < ~1.7e18 < INTERNAL_BASE`) und korrumpieren `rollback_to_tx()`-Kausalität,
    /// da bereichsbasierte Transaktions-Rollbacks und Graph-Pruning nicht zwischen
    /// Benutzertransaktionen und internen Snapshot-Grenzen unterscheiden können.
    ///
    /// See also: AGT-GRAPH-001.
    pub const INTERNAL_BASE: u64 = u64::MAX - 1_000_000;

    /// Creates a new `TxId` wrapping the provided `u64` transaction identifier.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the inner raw `u64` transaction identifier.
    #[inline]
    pub const fn inner(self) -> u64 {
        self.0
    }

    /// Deprecated backwards compatibility alias for .
    #[deprecated(note = "Nutze inner()")]
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Returns a new internal/system transaction ID.
    #[inline]
    pub const fn internal() -> Self {
        Self(Self::INTERNAL_BASE)
    }

    /// Checks if the transaction ID originates from a valid range per AGT-GRAPH-001.
    ///
    /// Returns `true` if `self.0 <= MAX_COLLECTION_SEQUENCE` (Collection sequence range)
    /// OR `self.0 >= INTERNAL_BASE` (Internal system range).
    /// Returns `false` for wall-clock derived TxIds (~1.7×10^18) in the unmanaged gap.
    #[inline]
    pub fn is_valid_origin(&self) -> bool {
        self.0 <= Self::MAX_COLLECTION_SEQUENCE || self.0 >= Self::INTERNAL_BASE
    }
}

// Compile-time invariant validations without assert! macro (Zero-Panic AST audit clean)
const _: [(); 0 - !(TxId::INTERNAL_BASE > TxId::MAX_COLLECTION_SEQUENCE) as usize] = [];
const _: [(); 0 - !(TxId::INTERNAL_BASE < u64::MAX) as usize] = [];

impl std::fmt::Display for TxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TxId({})", self.0)
    }
}

#[cfg(test)]
mod commit_seq_tests {
    use super::CommitSeq;

    #[test]
    fn commit_seq_wire_next_and_ordering() {
        assert_eq!(CommitSeq::ZERO.as_u64(), 0);
        let one = CommitSeq::ZERO.next().unwrap();
        let two = one.next().unwrap();
        assert!(CommitSeq::ZERO < one && one < two);
        assert_eq!(CommitSeq::from_wire(42).as_u64(), 42);
        assert_eq!(CommitSeq::from_wire(5).saturating_sub(10), CommitSeq::ZERO);
        assert_eq!(CommitSeq::from_wire(u64::MAX).next(), None);
        assert_eq!(format!("{two}"), "2");
    }
}
