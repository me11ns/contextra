//! Abdruck der Termbildung; er entscheidet, ob gespeicherte Terme noch gelten.

use super::lexicon::{STOPWORDS_DE, STOPWORDS_EN};
use super::{AnalyzerConfig, Lang, ANALYZER_VERSION};

/// Fingerabdruck über alles, was die Terme bestimmt: Version, Sprache, Vokabularauswahl,
/// Stoppwörter und die Wörterbuchdateien. Grenzen ändern keine Terme und fehlen deshalb.
pub fn analyzer_fingerprint(cfg: &AnalyzerConfig) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&ANALYZER_VERSION.to_le_bytes());
    hasher.update(&[
        match cfg.lang {
            Lang::De => 0,
            Lang::En => 1,
        },
        u8::from(cfg.domains.legal),
        u8::from(cfg.domains.medical),
    ]);
    #[cfg(feature = "domain-vocabs")]
    let parts: [&str; 5] = [
        STOPWORDS_DE,
        STOPWORDS_EN,
        include_str!("../data/german_words.txt"),
        include_str!("../../data/legal_de.txt"),
        include_str!("../../data/medical_de.txt"),
    ];
    #[cfg(not(feature = "domain-vocabs"))]
    let parts: [&str; 4] = [
        STOPWORDS_DE,
        STOPWORDS_EN,
        include_str!("../data/german_words.txt"),
        "no-domain-vocabs",
    ];
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let mut out = [0u8; 16];
    hasher.finalize_xof().fill(&mut out);
    out
}
