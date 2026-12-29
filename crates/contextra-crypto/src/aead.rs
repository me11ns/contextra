//! # AEAD-Bausteine, Domänenschlüssel und Nonce-Vergabe (`aead.rs`, AP2, F3)
//!
//! Eine Domäne verschlüsselt nie mit dem DEK selbst, sondern nur mit einem per HKDF
//! abgeleiteten Teilschlüssel ([`KeyManager::domain_key`]).
//!
//! Je Teilschlüssel-Instanz sind höchstens [`MAX_SEALS_PER_KEY`] (2^30) Verschlüsselungen
//! mit Zähler-Nonce erlaubt; danach liefert die Vergabe einen Fehler und der Aufrufer beginnt
//! eine neue Datei mit neuer Instanz (F11).

use std::sync::atomic::Ordering;

use aes_gcm_siv::aead::{Aead, Error as AeadError, KeyInit, Payload};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{hkdf_expand, KeyManager};
use crate::error::{CryptoError, Result};

/// `info`-Präfix der Domänenschlüssel.
pub(crate) const DOMAIN_KEY_INFO: &[u8] = b"contextra-domain-key-v1:";

/// Obergrenze der Verschlüsselungen je Teilschlüssel-Instanz (2^30).
pub(crate) const MAX_SEALS_PER_KEY: u64 = contextra_types::AEAD_MAX_MESSAGES_PER_SUBKEY;

const NONCE_LEN: usize = 12;

/// Einzige Stelle, an der aus 32 Byte Schlüsselmaterial eine AEAD-Instanz wird.
pub(crate) fn cipher(key: &[u8; 32]) -> Aes256GcmSiv {
    Aes256GcmSiv::new(key.into())
}

/// Umhüllt einen 32-Byte-Schlüssel. Der AEAD-Fehler ist inhaltslos; die Meldung setzt jede
/// Schlüsseldatei selbst.
pub(crate) fn wrap_key(
    kek: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plain: &[u8; 32],
) -> std::result::Result<Vec<u8>, AeadError> {
    cipher(kek).encrypt(Nonce::from_slice(nonce), Payload { msg: plain, aad })
}

/// Gegenstück zu [`wrap_key`]; Fehler bei falschem Schlüssel, Manipulation oder falscher Länge.
pub(crate) fn unwrap_key(
    kek: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    wrapped: &[u8],
) -> std::result::Result<Zeroizing<[u8; 32]>, AeadError> {
    let plain = Zeroizing::new(
        cipher(kek).decrypt(Nonce::from_slice(nonce), Payload { msg: wrapped, aad })?,
    );
    if plain.len() != 32 {
        return Err(AeadError);
    }
    // Direkt in den Schutzpuffer kopieren: ein Zwischenarray bliebe ungenullt auf dem Stack.
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plain);
    Ok(out)
}

/// Schlüsselbindendes Commitment (CMT-4): keyed BLAKE3 über `info ‖ nonce ‖ bound ‖ tag`.
/// GCM-SIV allein bindet ein Chiffrat nicht an genau einen Schlüssel.
pub(crate) fn commitment(
    key: &[u8; 32],
    info: &[u8],
    nonce: &[u8],
    bound: &[u8],
    tag: &[u8],
) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_keyed(key);
    hasher.update(info);
    hasher.update(nonce);
    hasher.update(bound);
    hasher.update(tag);
    let out = hasher.finalize();
    // Der Hasher hält den Schlüssel.
    hasher.zeroize();
    out
}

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
        let mut sub = Zeroizing::new([0u8; 32]);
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
