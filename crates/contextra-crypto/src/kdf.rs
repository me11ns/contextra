//! Argon2id-Ableitung der Passphrase samt Kosten (`D-63`, `I-CRY-4`).

use contextra_types::DeploymentProfile;
use zeroize::Zeroizing;

use crate::error::{CryptoError, Result};

/// Parameter der Passphrase-Ableitung (AU-S01), im Klartext in `keys.hdr` abgelegt (I-CRY-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Speicherkosten in KiB.
    pub m_kib: u32,
    /// Anzahl der Durchläufe.
    pub t_cost: u32,
    /// Parallelität (Lanes).
    pub p_cost: u32,
}

impl KdfParams {
    const M_KIB_RANGE: std::ops::RangeInclusive<u32> = (8 * 1024)..=(1024 * 1024);
    const T_COST_RANGE: std::ops::RangeInclusive<u32> = 1..=16;
    const P_COST_RANGE: std::ops::RangeInclusive<u32> = 1..=8;

    /// Profil `Micro` (`SPEC §9.1`): 19 MiB, 3 Durchläufe, 1 Lane. Bewusst schwächer als
    /// [`Self::DEFAULT`], damit 128-MiB-Geräte öffnen können. Zugleich die Untergrenze neuer Stores.
    pub const MICRO: Self = Self {
        m_kib: contextra_types::ARGON2_MEM_KIB_MICRO,
        t_cost: 3,
        p_cost: 1,
    };

    /// Kosten für einen neuen Store im gegebenen Profil.
    pub const fn for_profile(profile: DeploymentProfile) -> Self {
        match profile {
            DeploymentProfile::Micro => Self::MICRO,
            _ => Self::DEFAULT,
        }
    }

    /// Untergrenze für neue Stores. Bestände öffnen mit [`Self::validate`], sonst würden sie
    /// unlesbar.
    pub(crate) fn validate_new_store(&self) -> Result<()> {
        self.validate()?;
        if self.m_kib >= Self::MICRO.m_kib && self.t_cost >= Self::MICRO.t_cost {
            Ok(())
        } else {
            Err(CryptoError::InvalidInput(format!(
                "KDF parameters too weak for a new store: m_kib={}, t_cost={}",
                self.m_kib, self.t_cost
            )))
        }
    }

    /// Standard für neue Stores: 64 MiB, 3 Durchläufe, 4 Lanes (SPEC §9.1). Bestehende
    /// `keys.hdr` öffnen mit den dort gespeicherten Werten.
    pub const DEFAULT: Self = Self {
        m_kib: contextra_types::ARGON2_MEM_KIB_EDGE,
        t_cost: 3,
        p_cost: 4,
    };

    /// Prüft die Kosten gegen feste Grenzen (8 MiB…1 GiB, t 1…16, p 1…8).
    pub fn validate(&self) -> Result<()> {
        if Self::M_KIB_RANGE.contains(&self.m_kib)
            && Self::T_COST_RANGE.contains(&self.t_cost)
            && Self::P_COST_RANGE.contains(&self.p_cost)
        {
            Ok(())
        } else {
            Err(CryptoError::InvalidInput(format!(
                "KDF parameters out of bounds: m_kib={}, t_cost={}, p_cost={}",
                self.m_kib, self.t_cost, self.p_cost
            )))
        }
    }
}

/// Argon2id (RFC 9106) über `passphrase` und `salt` zu einem 32-Byte-Schlüssel (`D-63`).
///
/// Die Kosten kommen aus `keys.hdr`; sie werden vorher auf feste Grenzen geprüft, damit eine
/// manipulierte Datei keinen Speicher-DoS auslöst.
pub(crate) fn derive_argon2id_key(
    passphrase: &str,
    salt: &[u8],
    params: &KdfParams,
) -> Result<Zeroizing<[u8; 32]>> {
    if passphrase.is_empty() {
        return Err(CryptoError::InvalidInput(
            "Passphrase cannot be empty".to_string(),
        ));
    }
    if salt.len() < 16 || salt.len() > 10_000 {
        return Err(CryptoError::InvalidInput(format!(
            "Salt length {} outside 16..=10000 bytes",
            salt.len()
        )));
    }
    params.validate()?;
    let argon_params = argon2::Params::new(params.m_kib, params.t_cost, params.p_cost, Some(32))
        .map_err(|e| CryptoError::InvalidInput(format!("Argon2 parameters rejected: {e}")))?;
    let argon = argon2::Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        argon_params,
    );
    let mut key_raw = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key_raw)
        .map_err(|e| CryptoError::Crypto(format!("Argon2id derivation failed: {e}")))?;
    Ok(key_raw)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
