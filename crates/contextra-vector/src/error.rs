//! Fehlermodell von `contextra-vector`.
//!
//! `VectorError` ist der einzige Fehlertyp des Kerns; die Abbildung auf
//! `contextra_types::ContextraError` liegt beim Aufrufer.

use thiserror::Error;

/// Persistenzabschnitt, in dem eine Korruption festgestellt wurde.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum FormatError {
    #[error("unsupported format version")]
    UnsupportedVersion,
    #[error("bad magic")]
    BadMagic,
}

/// Art einer nachgewiesenen Persistenzkorruption.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum CorruptKind {
    #[error("truncated")]
    Truncated,
    #[error("checksum mismatch")]
    Checksum,
    #[error("offset or length out of bounds")]
    OutOfBounds,
    #[error("bad neighbor")]
    BadNeighbor,
}

/// Persistenzabschnitt einer korrupten Datei.
#[derive(Debug, Error, PartialEq, Clone)]
pub enum Section {
    #[error("header")]
    Header,
    #[error("vectors")]
    Vectors,
    #[error("connections")]
    Connections,
    #[error("trailer")]
    Trailer,
}

/// Fehlerzustände von `contextra-vector`.
#[derive(Debug, Error, PartialEq, Clone)]
#[non_exhaustive]
pub enum VectorError {
    /// Explizite Format- oder Versionsabweichung.
    #[error("format: {0}")]
    Format(FormatError),

    /// Geprüfte Datei ist korrupt.
    #[error("corrupt: {section} @{offset}: {kind}")]
    Corrupt {
        section: Section,
        offset: u64,
        kind: CorruptKind,
    },

    /// Ungültige Eingabe oder Konfiguration.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Inkonsistenz oder Fehlerzustand der Indexstruktur.
    #[error("index error: {0}")]
    Index(String),

    /// Dimensionsabweichung bei Einfügen oder Suche.
    #[error("dimension mismatch: expected {expected}, got {actual}")]
    DimensionMismatch {
        /// Erwartete Vektordimension.
        expected: usize,
        /// Tatsächlich übergebene Dimension.
        actual: usize,
    },

    /// Degradierte HNSW-Konnektivität erkannt.
    #[error("HNSW connectivity degraded: deleted ratio {deleted_ratio:.4}")]
    ConnectivityDegraded {
        /// Anteil gelöschter Knoten am Gesamtbestand.
        deleted_ratio: f64,
    },

    /// Konflikt mit dem Zustand des Index (z. B. laufender Rebuild).
    #[error("conflict: {0}")]
    Conflict(String),

    /// E/A- oder Speicherfehler.
    #[error("io error: {0}")]
    Io(String),

    /// Vom Indexmodul nicht unterstützte Fähigkeit.
    #[error("unsupported capability: {0}")]
    Unsupported(String),

    /// Ein Hintergrundjob wurde über sein `cancel`-Flag abgebrochen; der alte Stand bleibt aktiv.
    #[error("cancelled")]
    Cancelled,

    /// Umschlüsselung: ein behaltener Slot hat keinen Ziel-Slot (fehlt oder `u32::MAX`).
    #[error("slot map: no target for kept slot {old_slot}")]
    SlotMapMissing {
        /// Behaltener Quell-Slot ohne Ziel.
        old_slot: u32,
    },

    /// Umschlüsselung: die Abbildung ist nicht injektiv.
    #[error("slot map: target slot {new_slot} assigned twice (source slot {old_slot})")]
    SlotMapDuplicate {
        /// Quell-Slot, der den bereits belegten Ziel-Slot beansprucht.
        old_slot: u32,
        /// Doppelt belegter Ziel-Slot.
        new_slot: u32,
    },
}

/// Standard-Ergebnistyp von `contextra-vector`.
pub type Result<T> = std::result::Result<T, VectorError>;

impl From<std::io::Error> for VectorError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
