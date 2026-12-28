//! Tests zu `kdf.rs`.

use contextra_types::DeploymentProfile;

use super::*;
use crate::crypto::KeyManager;

const FAST: KdfParams = KdfParams {
    m_kib: 8 * 1024,
    t_cost: 1,
    p_cost: 1,
};

#[test]
fn kdf_kosten_je_profil() {
    assert_eq!(
        KdfParams::for_profile(DeploymentProfile::Micro),
        KdfParams {
            m_kib: 19 * 1024,
            t_cost: 3,
            p_cost: 1
        }
    );
    for p in [
        DeploymentProfile::Standard,
        DeploymentProfile::Edge,
        DeploymentProfile::Regulated,
    ] {
        assert_eq!(
            KdfParams::for_profile(p),
            KdfParams {
                m_kib: 64 * 1024,
                t_cost: 3,
                p_cost: 4
            }
        );
    }
}

#[test]
fn kdf_grenzen_lehnen_extreme_kosten_ab() {
    assert!(KdfParams::DEFAULT.validate().is_ok());
    for bad in [
        KdfParams {
            m_kib: u32::MAX,
            ..KdfParams::DEFAULT
        },
        KdfParams {
            t_cost: 0,
            ..KdfParams::DEFAULT
        },
        KdfParams {
            p_cost: 9,
            ..KdfParams::DEFAULT
        },
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
    }
}

#[test]
fn argon2id_differs_from_hkdf_and_is_deterministic() -> Result<()> {
    let salt = [7u8; 32];
    let a = derive_argon2id_key("pw", &salt, &FAST)?;
    let b = derive_argon2id_key("pw", &salt, &FAST)?;
    let h = KeyManager::try_new("pw", &salt)?;
    assert_eq!(*a, *b);
    assert_ne!(*a, *h.key);
    let c = derive_argon2id_key("pw2", &salt, &FAST)?;
    assert_ne!(*a, *c);
    assert!(derive_argon2id_key("pw", &[1u8; 8], &FAST).is_err());
    Ok(())
}

/// Referenzwerte aus OpenSSL 3.5 (`openssl kdf ... ARGON2ID`), also unabhängig vom
/// Argon2-Crate: prüft, dass Algorithmus, Version und alle drei Kosten ankommen.
#[test]
fn argon2id_stimmt_mit_openssl_ueberein() -> Result<()> {
    let faelle = [
        (
            64 * 1024,
            3,
            "e9e6f7e42d1f4d58ddefab3da9fb3238b752a79e1f11d41ca85d2ca5fc6daf92",
        ),
        (
            8 * 1024,
            1,
            "651e15b90574681caaec81e532add0f418971d0ecf6a1c4685ee35b7e8b2f909",
        ),
    ];
    for (m_kib, t_cost, soll) in faelle {
        let params = KdfParams {
            m_kib,
            t_cost,
            p_cost: 4,
        };
        let key = derive_argon2id_key("passwort-referenz", b"salz-0123456789ab", &params)?;
        let ist: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(ist, soll, "m={m_kib} t={t_cost}");
    }
    Ok(())
}
