//! # Kryptographisches Fehlersystem (`error.rs`)
//!
//! Dieses Modul definiert den kanonischen Fehlertyp [`CryptoError`] für alle kryptographischen
//! Operationen in Contextra (Ring 0).
//!
//! ## Invarianten
//! - Keine Panics in Fehlertyp-Konvertierungen.
//! - Fehler enthalten keine sensiblen Klartextdaten oder Schlüsselmaterialien.
//! - Nahtlose Integration in `ContextraError` (Ring 0/Types).
//!
//! Error types for `contextra-crypto`.

use thiserror::Error;

/// Result type alias for cryptographic operations in `contextra-crypto`.
pub type Result<T> = std::result::Result<T, CryptoError>;

/// Standalone error type for all operations within `contextra-crypto`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CryptoError {
    #[error("encryption failed: {0}")]
    Encryption(String),

    #[error("invalid nonce or key length: {0}")]
    InvalidLength(String),

    #[error("integrity check failed: authentication tag mismatch")]
    IntegrityViolation,

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("storage or I/O error: {0}")]
    Storage(#[from] contextra_types::ContextraError),

    /// Anlegen abgelehnt, damit keine Schlüssel verloren gehen.
    #[error("keys/subjects.kdb exists without keys.hdr, refusing to replace it")]
    SubjectKeysExist,

    /// Die Vernichtung des Schlüsselmediums ist nicht abgeschlossen (`B-320`). `locked`: Die
    /// Sperrdatei liegt dauerhaft, der Bestand öffnet bis zum erfolgreichen Abschluss nicht.
    /// Sonst ließ das Medium auch sie nicht zu.
    #[error("key medium wipe incomplete (locked: {locked}), call wipe_medium again: {cause}")]
    WipeIncomplete {
        /// Ob der Bestand gesperrt ist.
        locked: bool,
        /// Erster Fehler der Vernichtung.
        cause: Box<CryptoError>,
    },
}

impl From<CryptoError> for contextra_types::ContextraError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::Storage(inner) => inner,
            CryptoError::InvalidInput(msg) => Self::InvalidInput(msg.into()),
            other => Self::Crypto(other.to_string().into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contextra_types::ContextraError;

    #[test]
    fn test_from_crypto_error() {
        let invalid_input = CryptoError::InvalidInput("bad key".to_string());
        let mf_err_inv: ContextraError = invalid_input.into();
        assert!(matches!(
            mf_err_inv,
            ContextraError::InvalidInput(ref msg) if &**msg == "bad key"
        ));

        // AP3 (CG-06): typisierte Fehler überleben die Konvertierung.
        let io = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let e: ContextraError = CryptoError::Storage(ContextraError::Io(io)).into();
        assert!(
            matches!(e, ContextraError::Io(ref x) if x.kind() == std::io::ErrorKind::StorageFull)
        );
        let v: ContextraError = CryptoError::Storage(ContextraError::UnsupportedStoreVersion {
            found: "CKH2".into(),
        })
        .into();
        assert!(matches!(v, ContextraError::UnsupportedStoreVersion { .. }));

        let gen_crypto = CryptoError::Encryption("failed".to_string());
        let mf_err_gen: ContextraError = gen_crypto.into();
        assert!(matches!(
            mf_err_gen,
            ContextraError::Crypto(ref msg) if msg.contains("encryption failed")
        ));
    }
}
