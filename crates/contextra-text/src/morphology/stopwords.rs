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
    let lower = input.to_lowercase();
    if lower.contains(UMLAUTE) {
        falten(&lower)
    } else {
        lower
    }
}

const UMLAUTE: [char; 4] = ['ä', 'ö', 'ü', 'ß'];

/// Faltet bereits kleingeschriebenen Text in einem Durchgang; läuft je Token, daher ohne
/// Zwischenstrings.
pub(crate) fn falten(lower: &str) -> String {
    let mut out = String::with_capacity(lower.len());
    for c in lower.chars() {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            other => out.push(other),
        }
    }
    out
}
