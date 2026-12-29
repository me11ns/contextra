//! Der eine Analyseweg für Index- und Anfragezeit (I-TXT-1).
//!
//! Termmodell: NFC, Kleinschreibung, `ä→ae ö→oe ü→ue ß→ss`, nur die gefaltete Form. Ein Wort
//! zählt eine Position; Komposita-Teile und Kennungsbestandteile kommen mit Inkrement 0 hinzu.
//! `doc_len` ist die Summe der Inkremente. Bekannte Grenzen: kein Stemming, und die Faltung
//! vereint echte `ue`-Wörter mit `ü`.

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use crate::error::{Result, TextError};
use crate::morphology::{falten, normalize_umlauts};

mod fingerprint;
mod identifier;
mod lexicon;
mod paragraph;

pub use fingerprint::analyzer_fingerprint;
use identifier::{
    iban_passt, is_iban_group, is_iban_head, is_identifier, is_surrounding_punctuation,
};
use lexicon::{lexicon, stopwords};
use paragraph::paragraph_references;

/// Version der Termbildung. Jede Änderung, die andere Terme erzeugt, hebt sie an.
pub const ANALYZER_VERSION: u16 = 5;

/// Längste Eingabe in Bytes, die der Komposita-Zerleger annimmt.
const SPLITTER_MAX_BYTES: usize = 128;

/// Sprache der Eingabe; wählt Stoppwörter und Komposita-Zerlegung.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lang {
    /// Deutsch mit Komposita-Zerlegung.
    #[default]
    De,
    /// Englisch ohne Zerlegung.
    En,
}

/// Zugeschaltete Fachvokabulare (Default: keines).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DomainSet {
    /// Rechtsvokabular.
    pub legal: bool,
    /// Medizinvokabular.
    pub medical: bool,
}

/// Ressourcengrenzen. Überschreitungen sind Fehler, nichts wird abgeschnitten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalyzerLimits {
    /// Höchste Eingabelänge in Bytes.
    pub max_input_bytes: usize,
    /// Höchste Zahl emittierter Terme.
    pub max_terms: usize,
}

impl Default for AnalyzerLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 1 << 20,
            max_terms: 100_000,
        }
    }
}

/// Konfiguration von [`analyze`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnalyzerConfig {
    /// Sprache.
    pub lang: Lang,
    /// Fachvokabulare.
    pub domains: DomainSet,
    /// Grenzen.
    pub limits: AnalyzerLimits,
}

/// Ein gefalteter Suchterm, geordnet nach Bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Term(Box<str>);

impl Term {
    /// Ein beim Indexieren bereits gefalteter Term aus einem Segment.
    pub(crate) fn from_stored(term: &str) -> Self {
        Self(term.into())
    }

    /// Der Term als Text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Ergebnis von [`analyze`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Analysis {
    /// Alle Emissionen in Textreihenfolge; Wiederholungen zählen als `tf`.
    pub terms: Vec<Term>,
    /// Summe der Positionsinkremente.
    pub doc_len: u32,
    /// Wörter, die für den Zerleger zu lang waren oder die Segmentgrenze erreichten und ungeteilt blieben.
    pub splitter_limit_hits: u32,
}

impl Analysis {
    fn push(&mut self, term: String, increment: u32, limit: usize) -> Result<()> {
        if self.terms.len() >= limit {
            return Err(TextError::CapacityExceeded {
                requested: self.terms.len().saturating_add(1),
                maximum: limit,
            });
        }
        self.terms.push(Term(term.into_boxed_str()));
        self.doc_len = self.doc_len.saturating_add(increment);
        Ok(())
    }
}

/// Zerlegt `text` in Terme. `out` wird geleert und wiederverwendet.
///
/// # Errors
/// [`TextError::CapacityExceeded`], wenn Eingabe oder Termzahl die Grenzen überschreiten.
pub fn analyze(text: &str, cfg: &AnalyzerConfig, out: &mut Analysis) -> Result<()> {
    out.terms.clear();
    out.doc_len = 0;
    out.splitter_limit_hits = 0;
    if text.len() > cfg.limits.max_input_bytes {
        return Err(TextError::CapacityExceeded {
            requested: text.len(),
            maximum: cfg.limits.max_input_bytes,
        });
    }

    let text = bereinigt(text);
    let max = cfg.limits.max_terms;
    let mut chunks = text.split_whitespace().peekable();
    while let Some(chunk) = chunks.next() {
        let core = chunk.trim_matches(is_surrounding_punctuation);
        if is_iban_head(core) {
            let mut iban = core.to_string();
            let mut groups = Vec::new();
            while let Some(next) = chunks.next_if(|c| is_iban_group(c) && iban_passt(&iban, c)) {
                let group = next.trim_matches(is_surrounding_punctuation);
                iban.push_str(group);
                groups.push(group);
            }
            out.push(normalize_umlauts(&iban), 1, max)?;
            if !groups.is_empty() {
                for part in std::iter::once(core).chain(groups) {
                    out.push(normalize_umlauts(part), 0, max)?;
                }
            }
        } else if is_identifier(core) {
            out.push(normalize_umlauts(core), 1, max)?;
            for word in core.unicode_words() {
                if word != core {
                    out.push(normalize_umlauts(word), 0, max)?;
                }
                push_identifier_parts(word, core, cfg, out)?;
            }
        } else {
            for word in chunk.unicode_words() {
                push_word(word, cfg, out)?;
            }
        }
    }
    for reference in paragraph_references(&text) {
        out.push(reference, 0, max)?;
    }
    Ok(())
}

/// NFC nach Entfernen der Artefakte aus PDF- und Office-Texten: weiche und unsichtbare
/// Trennzeichen fallen weg (sie stünden sonst im Term oder trennten das Wort), Ligaturen
/// werden aufgelöst (NFC zerlegt sie nicht).
fn bereinigt(text: &str) -> String {
    let mut roh = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{ad}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {}
            '\u{fb00}' => roh.push_str("ff"),
            '\u{fb01}' => roh.push_str("fi"),
            '\u{fb02}' => roh.push_str("fl"),
            '\u{fb03}' => roh.push_str("ffi"),
            '\u{fb04}' => roh.push_str("ffl"),
            '\u{fb05}' | '\u{fb06}' => roh.push_str("st"),
            other => roh.push(other),
        }
    }
    roh.nfc().collect()
}

/// Bestandteile eines Kennungsworts. Unicode hält `01.02.2024`, `max.mueller` und `joint_3`
/// als je ein Wort zusammen; die Teile (samt Stammform) kommen mit Inkrement 0 dazu (B-404).
fn push_identifier_parts(
    word: &str,
    core: &str,
    cfg: &AnalyzerConfig,
    out: &mut Analysis,
) -> Result<()> {
    let max = cfg.limits.max_terms;
    for part in word.split(['.', ':', '_', ',']).filter(|p| !p.is_empty()) {
        let folded = normalize_umlauts(part);
        if cfg.lang == Lang::De {
            if let Some(stem) = light_stem(&folded) {
                out.push(stem.to_string(), 0, max)?;
            }
        }
        // Das ungeteilte Wort steht schon da.
        if part != word && part != core {
            out.push(folded, 0, max)?;
        }
    }
    Ok(())
}

/// Terme einer Anfrage, ohne Wiederholungen und nach Bytes sortiert.
///
/// # Errors
/// Wie [`analyze`].
pub fn analyze_query(text: &str, cfg: &AnalyzerConfig) -> Result<Vec<Term>> {
    let mut analysis = Analysis::default();
    analyze(text, cfg, &mut analysis)?;
    analysis.terms.sort_unstable();
    analysis.terms.dedup();
    Ok(analysis.terms)
}

fn push_word(word: &str, cfg: &AnalyzerConfig, out: &mut Analysis) -> Result<()> {
    let lower = word.to_lowercase();
    let folded = falten(&lower);
    let lexicon = lexicon(cfg.domains);
    if stopwords(cfg.lang).contains(&folded) && !lexicon.protected.contains(&folded) {
        return Ok(());
    }
    let max = cfg.limits.max_terms;
    // Der gefaltete Originalterm bleibt immer erhalten; Stammform und Teile kommen dazu.
    out.push(folded.clone(), 1, max)?;
    if cfg.lang != Lang::De {
        return Ok(());
    }
    if !lexicon.protected.contains(&folded) {
        if let Some(stem) = light_stem(&folded) {
            out.push(stem.to_string(), 0, max)?;
        }
    }
    if lower.len() > SPLITTER_MAX_BYTES {
        out.splitter_limit_hits = out.splitter_limit_hits.saturating_add(1);
        return Ok(());
    }
    let (mut parts, hit_depth_limit) = lexicon.splitter.decompose_with_limit(&lower);
    // Flektierte Komposita (`…kündigungen`): das Grundwort steht nur ohne Endung im Wörterbuch.
    if parts.len() <= 1 && !lexicon.protected.contains(&folded) {
        if let Some(stem) = light_stem(&folded) {
            parts = lexicon.splitter.decompose_with_limit(stem).0;
        }
    }
    if hit_depth_limit && parts.len() == 1 {
        out.splitter_limit_hits = out.splitter_limit_hits.saturating_add(1);
    }
    if parts.len() > 1 {
        for part in parts {
            let part_folded = normalize_umlauts(part);
            let domain_word = lexicon.protected.contains(&part_folded);
            if part.chars().count() < MIN_PART_CHARS && !domain_word {
                continue;
            }
            match light_stem(&part_folded) {
                Some(stem) if !domain_word => {
                    out.push(stem.to_string(), 0, max)?;
                    out.push(part_folded, 0, max)?;
                }
                _ => out.push(part_folded, 0, max)?,
            }
        }
    }
    Ok(())
}

/// Kürzere Zerlegungsteile (`PS §6.2`) treffen zu viel und werden nicht indiziert; Wörter des
/// Fachvokabulars sind ausgenommen.
const MIN_PART_CHARS: usize = 5;

/// Leichte deutsche Stammform: genau eine Flexionsendung, nur bei reinen Wörtern und
/// ausreichend langem Rest. Index und Anfrage nutzen dieselbe Regel.
fn light_stem(word: &str) -> Option<&str> {
    const SUFFIXES: [(&str, usize); 8] = [
        ("ern", 4),
        ("em", 4),
        ("en", 4),
        ("er", 4),
        ("es", 4),
        ("e", 4),
        ("n", 5),
        ("s", 5),
    ];
    if !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    SUFFIXES.iter().find_map(|&(suffix, min_rest)| {
        word.strip_suffix(suffix)
            .filter(|rest| rest.len() >= min_rest)
    })
}
