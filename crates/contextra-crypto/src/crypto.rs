//! # Schlüsselverwaltung und AEAD (`crypto.rs`)
//!
//! [`KeyManager`] hält einen 32-Byte-Schlüssel (Argon2id-Ausgabe oder entpackter DEK aus
//! `keys.hdr`), leitet per HKDF-Expand Teilschlüssel je Datei ab ([`KeyManager::derive_file_key`])
//! und verschlüsselt mit AES-256-GCM-SIV (RFC 8452, robust gegen Nonce-Missbrauch).
//!
//! ## Nonce-Aufbau (`encrypt_auto_nonce`)
//! - 96 Bit Zufallsbasis, einmal je Instanz aus `OsRng` (R-3-Ausnahme, Allowlist in `tests/arch`); Nonce = Basis + Zähler.
//! - Zähler atomar je Aufruf erhöht; nach 2^30 Nonces je Instanz ist Schluss (Fehler, keine
//!   Wiederholung). Entschlüsseln ist davon nicht betroffen.
//!
//! `encrypt_with_nonce_and_aad` nimmt Nonce und AAD vom Aufrufer (`MFW5`-Frames im `store`);
//! Eindeutigkeit und Verkettung verantwortet dort der Aufrufer.
//!
//! ## Invarianten
//! - Schlüssel liegen in `Zeroizing` und werden beim `Drop` genullt; `Debug` schwärzt sie.
//! - Diese Datei führt kein I/O aus und hält keine Sperre; `keys_file.rs` ergänzt [`KeyManager`]
//!   um Datei-I/O und eine statische Sperre.
//! - Kein Panic im Produktionspfad.

#![forbid(unsafe_code)]

use crate::error::{CryptoError, Result};
use aes_gcm_siv::{
    aead::{Aead, AeadInPlace, KeyInit},
    Aes256GcmSiv, Nonce, Tag,
};
use hkdf::Hkdf;
use sha2::Sha256;
use std::sync::atomic::AtomicU64;
use zeroize::Zeroizing;

/// `info`-Präfix der Dateischlüssel.
const FILE_KEY_INFO: &[u8] = b"contextra-file-key-v1:";
/// `info` der HKDF-Ableitung ohne Stretching (`KeyManager::try_new`, nur Tests).
const PASSPHRASE_KEY_INFO: &[u8] = b"contextra-aes-256-gcm-key";

/// HKDF-SHA256 expand helper.
pub(crate) fn hkdf_expand(prk: &[u8], info: &[u8], out: &mut [u8]) -> Result<()> {
    let hk = Hkdf::<Sha256>::from_prk(prk)
        .map_err(|_| CryptoError::Crypto("hkdf from_prk failed".into()))?;
    hk.expand(info, out)
        .map_err(|_| CryptoError::Crypto("hkdf expand failed".into()))?;
    Ok(())
}

/// Zentraler Schlüsselmanager für symmetrische Verschlüsselung.
///
/// Hält einen 32-Byte-Schlüssel im RAM, leitet per HKDF-Expand datei- und zweckgebundene
/// Teilschlüssel ab und kapselt AEAD-Ver- und Entschlüsselung. Der Nonce-Zähler gehört zur
/// Instanz; absichtlich ohne `Clone`.
pub struct KeyManager {
    pub(crate) key: Zeroizing<[u8; 32]>,
    pub(crate) cipher: Aes256GcmSiv,
    /// Zufallsbasis der Nonces (96 Bit, Bits 96..128 bleiben 0), CG-01.
    pub(crate) nonce_base: u128,
    pub(crate) nonce_counter: AtomicU64,
}

impl std::fmt::Debug for KeyManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyManager")
            .field("key", &"***REDACTED***")
            .field("nonce_base", &"***REDACTED***")
            .finish()
    }
}

impl KeyManager {
    /// Leitet den Schlüssel per HKDF-SHA256 ab, **ohne** Stretching.
    ///
    /// Nur für Tests, Benches und Golden-Fixtures (Feature `test-utils`, nie im Release):
    /// HKDF kostet je Rateversuch nur eine HMAC-Auswertung. Produktion öffnet über `keys.hdr` ([`Self::unlock`]).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn try_new(passphrase: &str, salt: &[u8]) -> Result<Self> {
        if passphrase.is_empty() {
            return Err(CryptoError::InvalidInput(
                "Passphrase cannot be empty".to_string(),
            ));
        }
        if salt.is_empty() {
            return Err(CryptoError::InvalidInput(
                "Salt cannot be empty".to_string(),
            ));
        }
        if salt.len() > 10_000 {
            return Err(CryptoError::InvalidInput(format!(
                "Salt length {} exceeds maximum allowed bound of 10000 bytes",
                salt.len()
            )));
        }
        let hk = Hkdf::<Sha256>::new(Some(salt), passphrase.as_bytes());
        let mut key_raw = Zeroizing::new([0u8; 32]);
        hk.expand(PASSPHRASE_KEY_INFO, &mut *key_raw)
            .map_err(|e| CryptoError::Crypto(format!("HKDF expansion failed: {}", e)))?;
        Self::from_key(key_raw)
    }

    pub(crate) fn from_key(key_raw: Zeroizing<[u8; 32]>) -> Result<Self> {
        let cipher = Aes256GcmSiv::new_from_slice(&*key_raw)
            .map_err(|e| CryptoError::Crypto(format!("Aes256GcmSiv key init failed: {}", e)))?;

        let mut basis = [0u8; 12];
        crate::zufall::fuellen(&mut basis)?;
        let mut wide = [0u8; 16];
        wide[4..].copy_from_slice(&basis);

        Ok(Self {
            key: key_raw,
            cipher,
            nonce_base: u128::from_be_bytes(wide),
            nonce_counter: AtomicU64::new(1),
        })
    }

    /// Derives a sub-key for a specific file or logical stream.
    /// This prevents nonce-reuse when multiple files use the same master key.
    pub fn derive_file_key(&self, file_id: &[u8]) -> Result<Self> {
        if file_id.is_empty() {
            return Err(CryptoError::InvalidInput(
                "file_id cannot be empty".to_string(),
            ));
        }
        if file_id.len() > 10_000 {
            return Err(CryptoError::InvalidInput(format!(
                "file_id length {} exceeds maximum allowed bound of 10000 bytes",
                file_id.len()
            )));
        }
        let file_id_len = u32::try_from(file_id.len())
            .map_err(|_| CryptoError::InvalidLength("file_id exceeds u32 length".to_string()))?;
        // self.key is 32 bytes of full entropy (Argon2id output or wrapped DEK), so it is a valid PRK.
        // We use HKDF-Expand with a domain-separating prefix to derive a per-file key.
        let hk = Hkdf::<Sha256>::from_prk(&*self.key)
            .map_err(|_| CryptoError::Crypto("Invalid PRK length".to_string()))?;

        let mut sub_key = Zeroizing::new([0u8; 32]);
        // S-2 (präventiv): Einheitliche Längenpräfixierung aller variablen Felder.
        // Aktuell nur file_id als variables Feld — Präfix jetzt schon, um zukünftige
        // Erweiterungen (z.B. zweites Feld) ohne diese Falle zu schreiben.
        let mut info = Vec::with_capacity(FILE_KEY_INFO.len() + 4 + file_id.len());
        info.extend_from_slice(FILE_KEY_INFO);
        info.extend_from_slice(&file_id_len.to_le_bytes());
        info.extend_from_slice(file_id);

        hk.expand(&info, &mut *sub_key)
            .map_err(|e| CryptoError::Crypto(format!("HKDF sub-key expansion failed: {}", e)))?;

        Self::from_key(sub_key)
    }

    /// Leitet aus diesem Schlüssel einen 32-Byte-Rohschlüssel für Zwecke außerhalb des Crates ab
    /// (HKDF-SHA256-Expand mit `info`), etwa für keyed BLAKE3.
    ///
    /// `info` benennt den Zweck. Die Präfixe der Ableitungen dieses Crates sind gesperrt, sonst
    /// ließe sich ein Verschlüsselungs-Teilschlüssel als Rohschlüssel herausziehen.
    ///
    /// # Errors
    /// `InvalidInput` bei leerem oder gesperrtem `info`.
    pub fn derive_subkey(&self, info: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        const RESERVED: [&[u8]; 5] = [
            FILE_KEY_INFO,
            crate::aead::DOMAIN_KEY_INFO,
            crate::record_crypto::SUBKEY_INFO,
            crate::record_crypto::CONTENT_HASH_INFO,
            PASSPHRASE_KEY_INFO,
        ];
        if info.is_empty() || RESERVED.iter().any(|prefix| info.starts_with(prefix)) {
            return Err(CryptoError::InvalidInput(
                "info für derive_subkey ist leer oder reserviert".to_string(),
            ));
        }
        let mut out = Zeroizing::new([0u8; 32]);
        hkdf_expand(&*self.key, info, &mut *out)?;
        Ok(out)
    }

    /// Encrypts a block of data with a deterministically generated 12-byte nonce.
    /// Returns the ciphertext and the full 12-byte nonce used.
    ///
    /// # Errors
    /// `Encryption`, sobald diese Instanz 2^30 Nonces vergeben hat.
    pub fn encrypt_auto_nonce(&self, data: &[u8]) -> Result<(Vec<u8>, [u8; 12])> {
        let nonce_bytes = self.next_nonce()?;

        let cipher = &self.cipher;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, data)
            .map_err(|e| CryptoError::Crypto(format!("Encryption failed: {}", e)))?;

        Ok((ciphertext, nonce_bytes))
    }

    /// Entschlüsselt mit 12-Byte-Nonce. Jede Fehlerursache ist `IntegrityViolation` (kein
    /// Detailtext, CG-06).
    ///
    /// # Errors
    /// `IntegrityViolation`.
    pub fn decrypt_auto_nonce(&self, ciphertext: &[u8], nonce_bytes: &[u8; 12]) -> Result<Vec<u8>> {
        let cipher = &self.cipher;
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| CryptoError::IntegrityViolation)
    }

    /// Wie [`Self::encrypt_auto_nonce`], aber mit AAD und getrenntem Tag. Die Nonce stammt aus dem
    /// Zähler der Instanz und unterliegt derselben Grenze.
    ///
    /// Liefert `(Chiffrat, Nonce, Tag)`; Gegenstück ist [`Self::decrypt_with_nonce_and_aad`].
    ///
    /// # Errors
    /// `Encryption`, sobald diese Instanz 2^30 Nonces vergeben hat.
    pub fn encrypt_auto_nonce_with_aad(
        &self,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, [u8; 12], [u8; 16])> {
        let nonce = self.next_nonce()?;
        let (ciphertext, tag) = self.encrypt_with_nonce_and_aad(&nonce, aad, plaintext)?;
        Ok((ciphertext, nonce, tag))
    }

    /// Verschlüsselt `plaintext` mit explizitem 12-Byte-Nonce und AAD (für `MFW5`, `I-13`, `SPEC §6.3`).
    pub fn encrypt_with_nonce_and_aad(
        &self,
        nonce_bytes: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, [u8; 16])> {
        let cipher = &self.cipher;
        let nonce = Nonce::from_slice(nonce_bytes);
        let mut buf = plaintext.to_vec();
        let tag = cipher
            .encrypt_in_place_detached(nonce, aad, &mut buf)
            .map_err(|e| CryptoError::Crypto(format!("AEAD encryption failed: {e}")))?;
        let tag_bytes: [u8; 16] = tag
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::Crypto("unexpected AEAD tag length".to_string()))?;
        Ok((buf, tag_bytes))
    }

    /// Entschlüsselt `ciphertext` mit explizitem 12-Byte-Nonce, AAD und 16-Byte-Tag (`MFW5`, `SPEC §6.3`).
    pub fn decrypt_with_nonce_and_aad(
        &self,
        nonce_bytes: &[u8; 12],
        aad: &[u8],
        ciphertext: &[u8],
        tag_bytes: &[u8; 16],
    ) -> Result<Vec<u8>> {
        let cipher = &self.cipher;
        let nonce = Nonce::from_slice(nonce_bytes);
        let tag = Tag::from_slice(tag_bytes);
        let mut buf = ciphertext.to_vec();
        cipher
            .decrypt_in_place_detached(nonce, aad, &mut buf, tag)
            .map_err(|_| CryptoError::IntegrityViolation)?;
        Ok(buf)
    }

    /// Provides access to the key bytes ONLY during testing.
    #[cfg(test)]
    pub fn inspect_key_bytes_for_test(&self) -> &[u8; 32] {
        &self.key
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;
