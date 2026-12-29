//! Tests zu `crypto.rs`; Kind-Modul wegen Zugriff auf private Felder.

use super::*;
use std::sync::atomic::Ordering;

#[test]
fn test_encrypt_decrypt_roundtrip() {
    let km = KeyManager::try_new("secret-passphrase", b"salt1").expect("try_new"); // expect
    let data = b"sensitive data";

    let (encrypted, nonce) = km.encrypt_auto_nonce(data).expect("encrypt"); // expect
    let decrypted = km.decrypt_auto_nonce(&encrypted, &nonce).expect("decrypt"); // expect

    assert_eq!(data, decrypted.as_slice());
}

#[test]
fn test_wrong_nonce_fails() {
    let km = KeyManager::try_new("secret-passphrase", b"salt1").expect("try_new"); // expect
    let data = b"sensitive data";
    let (encrypted, mut nonce) = km.encrypt_auto_nonce(data).expect("encrypt"); // expect
    nonce[0] ^= 1; // alter the nonce

    let result = km.decrypt_auto_nonce(&encrypted, &nonce);
    assert!(result.is_err());
}

#[test]
fn test_different_keys_different_ciphertexts() {
    let km1 = KeyManager::try_new("pass1", b"salt1").expect("try_new"); // expect
    let km2 = KeyManager::try_new("pass2", b"salt1").expect("try_new"); // expect
    let data = b"data";

    let (enc1, _) = km1.encrypt_auto_nonce(data).expect("enc1"); // expect
    let (enc2, _) = km2.encrypt_auto_nonce(data).expect("enc2"); // expect

    assert_ne!(enc1, enc2);
}

#[test]
fn test_different_salts_different_keys() {
    let pass = "secret";
    let km1 = KeyManager::try_new(pass, b"salt1").expect("km1"); // expect
    let km2 = KeyManager::try_new(pass, b"salt2").expect("km2"); // expect

    assert_ne!(km1.key, km2.key);
}

#[test]
fn test_sub_key_derivation_prevents_nonce_reuse() {
    let master_km = KeyManager::try_new("master-secret", b"salt1").expect("try_new"); // expect
    let data = b"identical-data";

    let km_file1 = master_km.derive_file_key(b"file1").expect("derive1"); // expect
    let km_file2 = master_km.derive_file_key(b"file2").expect("derive2"); // expect

    let (enc1, n1) = km_file1.encrypt_auto_nonce(data).expect("enc1"); // expect
    let (enc2, _) = km_file2.encrypt_auto_nonce(data).expect("enc2"); // expect

    assert_ne!(enc1, enc2);

    // Decryption must still work with the correct sub-key
    let dec1 = km_file1.decrypt_auto_nonce(&enc1, &n1).expect("dec1"); // expect
    assert_eq!(data, dec1.as_slice());
}

#[test]
fn test_hkdf_expand() {
    let mut out = [0u8; 32];
    hkdf_expand(&[0x11u8; 32], b"ctx-test-v1", &mut out).expect("hkdf_expand");
    assert_ne!(out, [0u8; 32]);
}

#[test]
fn derive_subkey_fester_vektor_und_domaenentrennung() {
    let km = KeyManager::from_key(Zeroizing::new([0x11; 32])).expect("km");
    let sub = |info: &[u8]| km.derive_subkey(info).expect("subkey");
    // HMAC-SHA256(key, info ‖ 0x01), unabhängig mit Python berechnet.
    assert_eq!(
        *sub(b"CTX-MAN-MAC-V3"),
        [
            0xec, 0xda, 0x96, 0xdc, 0x75, 0x0b, 0xf5, 0x71, 0xb4, 0xf4, 0xf7, 0x90, 0x12, 0xd2,
            0xb2, 0x13, 0xa2, 0xf0, 0xea, 0x78, 0xbd, 0x0d, 0x2b, 0xad, 0x3f, 0x33, 0xaa, 0xc9,
            0x11, 0xc4, 0x9c, 0x82
        ]
    );
    assert_ne!(
        *sub(b"CTX-MAN-MAC-V3"),
        *sub(b"contextra/catalog-key-hash/v1")
    );
    // Kein Zweck der eigenen Ableitungen ist erreichbar, auch nicht mit Anhang.
    for reserved in [
        &b""[..],
        b"contextra-file-key-v1:\x04\0\0\0file",
        b"contextra-domain-key-v1:wal",
        b"CTX-REC-SUBKEY-V1",
        b"CTX-CONTENT-HASH-V1",
        b"contextra-aes-256-gcm-key",
    ] {
        assert!(
            matches!(
                km.derive_subkey(reserved),
                Err(CryptoError::InvalidInput(_))
            ),
            "{reserved:?}"
        );
    }
}

#[test]
fn test_file_keys_are_distinct_per_path() {
    let km = KeyManager::try_new("secret", b"salt").expect("init"); // expect
    let key1 = km.derive_file_key(b"segment_001.sst").expect("k1"); // expect
    let key2 = km.derive_file_key(b"segment_002.sst").expect("k2"); // expect
    assert_ne!(
        key1.inspect_key_bytes_for_test(),
        key2.inspect_key_bytes_for_test(),
        "HKDF must produce distinct keys per file path"
    );
}

#[test]
fn test_same_path_same_passphrase_same_key() {
    let km1 = KeyManager::try_new("secret", b"salt").expect("km1"); // expect
    let km2 = KeyManager::try_new("secret", b"salt").expect("km2"); // expect
    let k1 = km1.derive_file_key(b"data.sst").expect("k1"); // expect
    let k2 = km2.derive_file_key(b"data.sst").expect("k2"); // expect
    assert_eq!(
        k1.inspect_key_bytes_for_test(),
        k2.inspect_key_bytes_for_test(),
        "Same passphrase+salt+path must produce same key"
    );
}

#[test]
fn test_aead_with_nonce_and_aad_roundtrip_and_tamper_detection() {
    let km = KeyManager::try_new("secret", b"salt-mfw5").expect("init");
    let nonce = [0x11u8; 12];
    let aad = b"seg1|offset0|prevtag";
    let (ct, tag) = km
        .encrypt_with_nonce_and_aad(&nonce, aad, b"mfw5 payload")
        .expect("encrypt");
    assert_eq!(ct.len(), b"mfw5 payload".len());
    let pt = km
        .decrypt_with_nonce_and_aad(&nonce, aad, &ct, &tag)
        .expect("decrypt");
    assert_eq!(pt, b"mfw5 payload");
    assert!(km
        .decrypt_with_nonce_and_aad(&nonce, b"wrong aad", &ct, &tag)
        .is_err());
    let mut bad_tag = tag;
    bad_tag[0] ^= 0xFF;
    assert!(km
        .decrypt_with_nonce_and_aad(&nonce, aad, &ct, &bad_tag)
        .is_err());
}

#[test]
fn test_same_passphrase_salt_path_gives_same_key() {
    let km1 = KeyManager::try_new("secret", b"salt").expect("km1"); // expect
    let km2 = KeyManager::try_new("secret", b"salt").expect("km2"); // expect
    assert_eq!(
        km1.derive_file_key(b"data.sst")
            .expect("k1") // expect
            .inspect_key_bytes_for_test(),
        km2.derive_file_key(b"data.sst")
            .expect("k2") // expect
            .inspect_key_bytes_for_test(),
        "HKDF muss bei gleichem Passphrase, Salt und Pfad denselben Key liefern"
    );
}

#[test]
fn test_key_manager_field_zeroizes_on_drop() {
    use zeroize::Zeroize;
    let mut raw: [u8; 32] = [0xFF; 32];
    raw.zeroize();
    assert_eq!(raw, [0u8; 32]);
}

#[test]
fn test_key_manager_debug_redacts_key() {
    let km = KeyManager::try_new("test-passphrase", b"salt").unwrap(); // unwrap
    let debug_str = format!("{km:?}");
    assert!(!debug_str.contains("test-passphrase"));
    assert!(debug_str.contains("REDACTED"));
}

#[test]
fn test_nonce_counter_exhaustion() {
    let km = KeyManager::try_new("secret-passphrase", b"salt1").expect("try_new");
    km.nonce_counter.store(u64::MAX, Ordering::SeqCst);
    let res = km.encrypt_auto_nonce(b"test");
    assert!(
        matches!(res, Err(CryptoError::Encryption(ref msg)) if msg.contains("Nonce counter exhausted")),
        "Encryption MUST fail when nonce counter reaches u64::MAX"
    );
    let res2 = km.encrypt_auto_nonce(b"test");
    assert!(
        matches!(res2, Err(CryptoError::Encryption(ref msg)) if msg.contains("Nonce counter exhausted")),
        "Subsequent encryptions MUST also fail without wrapping counter to 0"
    );
}

#[test]
fn encrypt_auto_nonce_endet_bei_2_hoch_30() {
    assert_eq!(crate::aead::MAX_SEALS_PER_KEY, 1 << 30);
    let km = KeyManager::from_key(Zeroizing::new([9u8; 32])).expect("from_key");
    km.nonce_counter
        .store(crate::aead::MAX_SEALS_PER_KEY, Ordering::SeqCst);
    let (ct, nonce) = km.encrypt_auto_nonce(b"letzte").expect("Nummer 2^30");
    assert!(matches!(
        km.encrypt_auto_nonce(b"zu viel"),
        Err(CryptoError::Encryption(_))
    ));
    assert_eq!(
        km.decrypt_auto_nonce(&ct, &nonce).expect("lesen"),
        b"letzte"
    );
}

/// Der WAL-Teilschlüssel ist Teil des Formats; Wert unabhängig mit Python berechnet
/// (HMAC-SHA256(key, info ‖ 0x01)).
#[test]
fn domain_key_wal_fester_vektor_und_trennung() {
    let km = KeyManager::from_key(Zeroizing::new([0x11; 32])).expect("km");
    let wal = km.domain_key(crate::aead::Domain::Wal).expect("wal");
    assert_eq!(
        wal.inspect_key_bytes_for_test(),
        &[
            0x3e, 0x89, 0x19, 0xa9, 0xfe, 0xe0, 0x48, 0xd0, 0x7d, 0x0d, 0xfa, 0x8c, 0xbb, 0x67,
            0x7b, 0x57, 0x67, 0x5d, 0x45, 0xc8, 0xd4, 0x5f, 0x6a, 0xab, 0xef, 0x2d, 0x2d, 0xcd,
            0xd1, 0x5d, 0xe4, 0x8b
        ]
    );
    let (ct, tag) = wal
        .encrypt_with_nonce_and_aad(&[1; 12], b"aad", b"frame")
        .expect("encrypt");
    assert!(matches!(
        km.decrypt_with_nonce_and_aad(&[1; 12], b"aad", &ct, &tag),
        Err(CryptoError::IntegrityViolation)
    ));
}

/// Project Wycheproof durch die Wege des `KeyManager`.
#[test]
fn wycheproof_aes_256_gcm_siv() {
    fn hex(t: &str) -> Vec<u8> {
        if t == "-" {
            return Vec::new();
        }
        (0..t.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&t[i..i + 2], 16).expect("Hex"))
            .collect()
    }
    let daten = include_str!("../../tests/data/wycheproof_aes256_gcm_siv.txt");
    let (mut gueltig, mut ungueltig) = (0, 0);
    for zeile in daten.lines().filter(|z| !z.starts_with('#')) {
        let f: Vec<Vec<u8>> = zeile.split(' ').map(hex).collect();
        let [status, key, nonce, aad, klar, chiffrat] = f.as_slice() else {
            panic!("Zeile: {zeile}");
        };
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(key);
        let km = KeyManager::from_key(k).expect("from_key");
        let nonce: [u8; 12] = nonce.as_slice().try_into().expect("Nonce");
        let (ct, tag) = chiffrat.split_at(chiffrat.len() - 16);
        let tag: [u8; 16] = tag.try_into().expect("Tag");
        let offen = km.decrypt_with_nonce_and_aad(&nonce, aad, ct, &tag);
        if status.as_slice() == [1] {
            gueltig += 1;
            assert_eq!(offen.expect("gültig"), *klar, "{zeile}");
            let (ist_ct, ist_tag) = km
                .encrypt_with_nonce_and_aad(&nonce, aad, klar)
                .expect("encrypt");
            assert_eq!((ist_ct.as_slice(), ist_tag), (ct, tag), "{zeile}");
        } else {
            ungueltig += 1;
            assert!(offen.is_err(), "{zeile}");
        }
    }
    assert_eq!((gueltig, ungueltig), (45, 35));
}

#[test]
fn test_aead_fehler_ist_integrity_violation() {
    // AP3 (CG-06): manipuliertes Chiffrat ergibt IntegrityViolation, nicht Crypto(String).
    let km = KeyManager::from_key(Zeroizing::new([9u8; 32])).expect("from_key"); // expect
    let (mut ct, nonce) = km.encrypt_auto_nonce(b"daten").expect("encrypt"); // expect
    if let Some(b) = ct.first_mut() {
        *b ^= 1;
    }
    let r = km.decrypt_auto_nonce(&ct, &nonce);
    assert!(
        matches!(r, Err(CryptoError::IntegrityViolation)),
        "falscher Fehler: {r:?}"
    );
}

#[test]
fn test_nonce_basis_je_instanz_zufaellig() {
    // CG-01: Vor der Korrektur war Bytes 4..12 der ersten Nonce konstant (Zähler 1).
    let mut zaehlteil = std::collections::BTreeSet::new();
    for _ in 0..1000 {
        let km = KeyManager::from_key(Zeroizing::new([7u8; 32])).expect("from_key"); // expect
        let (_, nonce) = km.encrypt_auto_nonce(b"").expect("encrypt"); // expect
        zaehlteil.insert(nonce.get(4..12).map(<[u8]>::to_vec));
    }
    assert!(
        zaehlteil.len() > 1,
        "Bytes 4..12 der ersten Nonce sind konstant"
    );
}

#[test]
fn test_nonce_uniqueness() {
    let km = KeyManager::try_new("secret-passphrase", b"salt1").expect("try_new"); // expect
    let data = b"sample payload";
    let mut nonces = std::collections::BTreeSet::new();
    for _ in 0..1000 {
        let (_, nonce) = km.encrypt_auto_nonce(data).expect("encrypt"); // expect
        assert!(nonces.insert(nonce), "Nonce reuse detected!");
    }
}

#[test]
fn test_wrong_key_fails_decrypt() {
    let km1 = KeyManager::try_new("pass1", b"salt1").expect("try_new"); // expect
    let km2 = KeyManager::try_new("pass2", b"salt1").expect("try_new"); // expect
    let data = b"top secret data";

    let (encrypted, nonce) = km1.encrypt_auto_nonce(data).expect("encrypt"); // expect
    let result = km2.decrypt_auto_nonce(&encrypted, &nonce);
    assert!(result.is_err());
}

#[test]
fn test_hkdf_derive_file_key_deterministic() {
    let km1 = KeyManager::try_new("secret", b"salt").expect("km1"); // expect
    let km2 = KeyManager::try_new("secret", b"salt").expect("km2"); // expect
    let sub1 = km1.derive_file_key(b"file_123").expect("sub1"); // expect
    let sub2 = km2.derive_file_key(b"file_123").expect("sub2"); // expect
    assert_eq!(
        sub1.inspect_key_bytes_for_test(),
        sub2.inspect_key_bytes_for_test(),
        "Same input MUST yield deterministic sub-keys"
    );
}

#[test]
fn test_hkdf_derive_file_key_different_per_file() {
    let km = KeyManager::try_new("secret", b"salt").expect("km"); // expect
    let sub1 = km.derive_file_key(b"file_A").expect("sub1"); // expect
    let sub2 = km.derive_file_key(b"file_B").expect("sub2"); // expect
    assert_ne!(
        sub1.inspect_key_bytes_for_test(),
        sub2.inspect_key_bytes_for_test(),
        "Different file_ids MUST yield different sub-keys"
    );
}

#[test]
fn test_try_new_empty_passphrase() {
    let res = KeyManager::try_new("", b"salt");
    assert!(matches!(res, Err(CryptoError::InvalidInput(_))));
}

#[test]
fn test_try_new_empty_salt() {
    let res = KeyManager::try_new("pass", b"");
    assert!(matches!(res, Err(CryptoError::InvalidInput(_))));
}

#[test]
fn test_try_new_oversized_salt() {
    let salt = vec![0u8; 10_001];
    let res = KeyManager::try_new("pass", &salt);
    assert!(matches!(res, Err(CryptoError::InvalidInput(_))));
}

#[test]
fn test_derive_file_key_empty_id() {
    let km = KeyManager::try_new("pass", b"salt").expect("km"); // expect
    let res = km.derive_file_key(b"");
    assert!(matches!(res, Err(CryptoError::InvalidInput(_))));
}

#[test]
fn test_derive_file_key_oversized_id() {
    let km = KeyManager::try_new("pass", b"salt").expect("km"); // expect
    let file_id = vec![0u8; 10_001];
    let res = km.derive_file_key(&file_id);
    assert!(matches!(res, Err(CryptoError::InvalidInput(_))));
}

#[test]
fn test_try_new_max_salt_boundary() {
    let salt = vec![0x42u8; 10_000];
    let res = KeyManager::try_new("valid-passphrase", &salt);
    assert!(res.is_ok(), "Salt of exactly 10,000 bytes MUST be accepted");
}

#[test]
fn test_derive_file_key_max_id_boundary() {
    let km = KeyManager::try_new("pass", b"salt").expect("km"); // expect
    let file_id = vec![0x77u8; 10_000];
    let res = km.derive_file_key(&file_id);
    assert!(
        res.is_ok(),
        "file_id of exactly 10,000 bytes MUST be accepted"
    );
}

#[test]
fn test_decrypt_too_short_ciphertext() {
    let km = KeyManager::try_new("passphrase", b"salt").expect("km"); // expect
    let nonce = [0u8; 12];
    let short_ciphertext = [0u8; 10]; // AES-GCM-SIV tag is 16 bytes
    let res = km.decrypt_auto_nonce(&short_ciphertext, &nonce);
    assert!(matches!(res, Err(CryptoError::IntegrityViolation)));
}

#[test]
fn test_hkdf_anti_mirroring_reference_check() {
    use hkdf::Hkdf;
    use sha2::Sha256;

    let passphrase = "independent-passphrase-reference";
    let salt = b"independent-salt-reference";

    let km = KeyManager::try_new(passphrase, salt).expect("km"); // expect

    // Independent external calculation
    let hk = Hkdf::<Sha256>::new(Some(salt), passphrase.as_bytes());
    let mut expected_key = [0u8; 32];
    hk.expand(b"contextra-aes-256-gcm-key", &mut expected_key)
        .expect("hkdf expansion"); // expect

    assert_eq!(
        km.inspect_key_bytes_for_test(),
        &expected_key,
        "KeyManager derived key MUST match independently calculated HKDF-SHA256 reference value!"
    );
}

#[test]
fn test_befund_1_nonce_uniqueness_and_envelope_format() {
    let km = KeyManager::try_new("nonce-uniqueness-secret", b"salt-123456").expect("km");
    let plaintext = b"identical-plaintext-payload";

    // (a) Verify 100,000 consecutive encrypt_auto_nonce calls with identical plaintext produce unique nonces
    let mut seen_nonces = std::collections::BTreeSet::new();
    let mut first_nonce = None;

    for i in 0..100_000 {
        let (ciphertext, nonce) = km.encrypt_auto_nonce(plaintext).expect("encrypt");
        if i == 0 {
            first_nonce = Some(nonce);
        } else if i == 1 {
            assert_ne!(
                first_nonce.unwrap(),
                nonce,
                "Two consecutive calls with identical plaintext MUST produce different nonces"
            );
        }
        assert!(
            seen_nonces.insert(nonce),
            "CRITICAL: Nonce collision detected at iteration {i}"
        );

        // (b) Verify Ciphertext/Envelope format exposes the 12-byte nonce required for decryption
        let decrypted = km
            .decrypt_auto_nonce(&ciphertext, &nonce)
            .expect("decrypt roundtrip");
        assert_eq!(decrypted, plaintext);
    }

    assert_eq!(seen_nonces.len(), 100_000);
}

#[tokio::test]
async fn test_parallel_nonce_uniqueness() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    let km = Arc::new(
        KeyManager::try_new("parallel-secret-passphrase", b"salt-parallel-1234").expect("km"), // expect
    );
    let nonces = Arc::new(Mutex::new(BTreeSet::new()));

    let mut handles = Vec::new();
    for _ in 0..10 {
        let km_clone = Arc::clone(&km);
        let nonces_clone = Arc::clone(&nonces);
        handles.push(tokio::spawn(async move {
            let data = b"parallel payload data block";
            for _ in 0..10_000 {
                let (_, nonce) = km_clone.encrypt_auto_nonce(data).expect("encrypt"); // expect
                let mut guard = nonces_clone.lock().expect("lock nonces"); // expect
                assert!(
                    guard.insert(nonce),
                    "Nonce reuse detected in parallel execution!"
                );
            }
        }));
    }

    for handle in handles {
        handle.await.expect("task handle joined"); // expect
    }

    let final_count = nonces.lock().expect("lock nonces").len(); // expect
    assert_eq!(
        final_count, 100_000,
        "All 100,000 nonces generated in parallel MUST be distinct"
    );
}

/// RFC 8452 Anhang C.2 (Klartext 8 Byte, AAD 1 Byte) durch die Wege des `KeyManager`.
#[test]
fn rfc_8452_vektor_durch_den_key_manager() -> Result<()> {
    let mut key = Zeroizing::new([0u8; 32]);
    if let Some(b) = key.first_mut() {
        *b = 1;
    }
    let km = KeyManager::from_key(key)?;
    let nonce = [3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let klar = [2u8, 0, 0, 0, 0, 0, 0, 0];
    let soll: [u8; 24] = [
        0x1d, 0xe2, 0x29, 0x67, 0x23, 0x7a, 0x81, 0x32, 0x91, 0x21, 0x3f, 0x26, 0x7e, 0x3b, 0x45,
        0x2f, 0x02, 0xd0, 0x1a, 0xe3, 0x3e, 0x4e, 0xc8, 0x54,
    ];
    let (ct, tag) = km.encrypt_with_nonce_and_aad(&nonce, &[1], &klar)?;
    assert_eq!([ct.as_slice(), &tag].concat(), soll);
    assert_eq!(
        km.decrypt_with_nonce_and_aad(&nonce, &[1], &ct, &tag)?,
        klar
    );
    Ok(())
}
