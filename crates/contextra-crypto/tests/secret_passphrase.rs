//! Schritt 2 (`AU-S02b`): Passphrase nur als `SecretString`, auf dem Weg `create`/`unlock`.

use std::path::Path;

use contextra_crypto::{KdfParams, KeyManager, SecretString};
use contextra_ports::Vfs;
use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs};

fn pw(s: &str) -> SecretString {
    SecretString::new(s.to_owned())
}

#[test]
fn unlock_ist_deterministisch_und_trennt_passphrasen() {
    let vfs = CrashVfs::new(CrashSeed(1));
    let dir = Path::new("/k");
    vfs.create_dir_all(dir).expect("Verzeichnis");
    let a = KeyManager::create(&vfs, dir, &pw("richtig"), &KdfParams::MICRO).expect("a");
    let b = KeyManager::unlock(&vfs, dir, &pw("richtig")).expect("b");
    let (ct, nonce) = a.encrypt_auto_nonce(b"nutzlast").expect("seal");
    assert_eq!(
        b.decrypt_auto_nonce(&ct, &nonce).expect("open"),
        b"nutzlast"
    );
    assert!(KeyManager::unlock(&vfs, dir, &pw("falsch")).is_err());
}

#[test]
fn leere_passphrase_wird_abgelehnt() {
    let vfs = CrashVfs::new(CrashSeed(2));
    let dir = Path::new("/k");
    vfs.create_dir_all(dir).expect("Verzeichnis");
    assert!(KeyManager::create(&vfs, dir, &pw(""), &KdfParams::MICRO).is_err());
    KeyManager::create(&vfs, dir, &pw("p"), &KdfParams::MICRO).expect("v1");
    assert!(KeyManager::unlock(&vfs, dir, &pw("")).is_err());
}

#[test]
fn debug_zeigt_kein_geheimnis() {
    let s = SecretString::new("sehr-geheim-123".to_owned());
    let text = format!("{s:?}");
    assert!(!text.contains("sehr-geheim"), "{text}");
}

/// `B-319` (`SPEC §4 R-2`): SHA-256- und HMAC-Zustände tragen Schlüsselmaterial und werden beim
/// Freigeben genullt. Ohne die `zeroize`-Features von `sha2` und `hmac` übersetzt das nicht.
/// `Hmac` selbst trägt die Markierung nicht, geprüft werden seine Bestandteile: Kerne und Puffer.
#[test]
fn hash_und_hmac_zustaende_werden_beim_freigeben_genullt() {
    use hmac::digest::block_api::{Buffer, CoreProxy};
    fn nullt<T: zeroize::ZeroizeOnDrop>() {}
    nullt::<sha2::Sha256>();
    nullt::<<sha2::Sha256 as CoreProxy>::Core>();
    nullt::<Buffer<hmac::block_api::HmacCore<sha2::Sha256>>>();
}
