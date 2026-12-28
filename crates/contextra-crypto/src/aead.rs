//! # Domänenschlüssel und Nonce-Vergabe (`aead.rs`, AP2, F3)
//!
//! Eine Domäne verschlüsselt nie mit dem DEK selbst, sondern nur mit einem per HKDF
//! abgeleiteten Teilschlüssel ([`KeyManager::domain_key`]).
//!
//! Je Teilschlüssel-Instanz sind höchstens [`MAX_SEALS_PER_KEY`] (2^30) Verschlüsselungen
//! mit Zähler-Nonce erlaubt; danach liefert die Vergabe einen Fehler und der Aufrufer beginnt
//! eine neue Datei mit neuer Instanz (F11).

use std::sync::atomic::Ordering;

use crate::crypto::{hkdf_expand, KeyManager};
use crate::error::{CryptoError, Result};

/// `info`-Präfix der Domänenschlüssel.
pub(crate) const DOMAIN_KEY_INFO: &[u8] = b"contextra-domain-key-v1:";

/// Obergrenze der Verschlüsselungen je Teilschlüssel-Instanz (2^30).
pub(crate) const MAX_SEALS_PER_KEY: u64 = contextra_types::AEAD_MAX_MESSAGES_PER_SUBKEY;

const NONCE_LEN: usize = 12;

/// Schlüsseldomäne; jede Domäne hat einen eigenen Teilschlüssel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    /// Write-Ahead-Log-Frames.
    Wal,
}

impl Domain {
    const fn name(self) -> &'static [u8] {
        match self {
            Self::Wal => b"wal",
        }
    }
}

impl KeyManager {
    /// Leitet den Teilschlüssel einer Domäne ab.
    ///
    /// # Errors
    /// `Crypto` bei HKDF-Fehlern.
    pub fn domain_key(&self, domain: Domain) -> Result<Self> {
        let mut info = Vec::with_capacity(32);
        info.extend_from_slice(DOMAIN_KEY_INFO);
        info.extend_from_slice(domain.name());
        let mut sub = zeroize::Zeroizing::new([0u8; 32]);
        hkdf_expand(&*self.key, &info, &mut *sub)?;
        Self::from_key(sub)
    }

    /// Vergibt die nächste Nonce `(Basis + Zähler) mod 2^96`.
    ///
    /// Einzige Stelle, an der Nonces entstehen: So gilt die Grenze [`MAX_SEALS_PER_KEY`] für
    /// `encrypt_auto_nonce` und `RecordCipher` gemeinsam. Der Zähler beginnt bei 1.
    pub(crate) fn next_nonce(&self) -> Result<[u8; NONCE_LEN]> {
        let counter = self
            .nonce_counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                (v <= MAX_SEALS_PER_KEY).then(|| v + 1)
            })
            .map_err(|_| {
                CryptoError::Encryption(
                    "Nonce counter exhausted: Teilschlüssel nach 2^30 Verschlüsselungen wechseln"
                        .to_string(),
                )
            })?;
        let wide = self
            .nonce_base
            .wrapping_add(u128::from(counter))
            .to_be_bytes();
        let [_, _, _, _, tail @ ..] = wide;
        Ok(tail)
    }
}
