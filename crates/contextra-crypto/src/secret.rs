//! Schutztyp der Passphrase (`AU-S02b`, SPEC R-2).

use zeroize::Zeroizing;

/// Passphrase, die beim Freigeben im Speicher überschrieben wird (`AU-S02b`, SPEC R-2).
///
/// Absichtlich weder `Clone`, `Default` noch `Serialize`; `Debug` zeigt keinen Inhalt.
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    /// Übernimmt die Passphrase; der übergebene `String` wandert ohne Kopie in den Schutztyp.
    pub fn new(passphrase: String) -> Self {
        Self(Zeroizing::new(passphrase))
    }

    /// Gibt den Klartext nur für die Schlüsselableitung frei.
    pub(crate) fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString(***REDACTED***)")
    }
}
