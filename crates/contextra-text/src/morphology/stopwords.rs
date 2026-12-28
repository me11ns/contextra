//! Umlaut-Normalisierung.

// ANCHOR[contextra-text:MORPH-009]
/// Normalisiert deutsche Umlaute und Sonderzeichen für robusten Volltextabgleich.
///
/// # Ersetzungen
/// - `ä` -> `"ae"`
/// - `ö` -> `"oe"`
/// - `ü` -> `"ue"`
/// - `ß` -> `"ss"`
///
/// # Beispiel
/// ```
/// use contextra_text::morphology::{normalize_umlauts, GermanCompoundSplitter};
///
/// let splitter = GermanCompoundSplitter::new();
/// let normalized = normalize_umlauts("Bundesverfassungsgericht");
/// assert_eq!(normalized, "bundesverfassungsgericht");
/// let parts = splitter.decompose(&normalized);
/// assert!(parts.contains(&"gericht"));
/// ```
pub fn normalize_umlauts(input: &str) -> String {
    input
        .to_lowercase()
        .replace('ä', "ae")
        .replace('ö', "oe")
        .replace('ü', "ue")
        .replace('ß', "ss")
}
