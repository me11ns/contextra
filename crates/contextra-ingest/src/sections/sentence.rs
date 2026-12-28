//! Satzgrenzen-Erkennung (Sentence Boundary Detection) fuer Textzerlegung.
//!
//! # Zweck & Architektur
//! Gehoert zur Segmentierungsschicht (Ring 2) in `contextra-ingest`.
//! Zerlegt die hierarchische `DocumentIr` in semantisch zusammenhaengende,
//! budgetierte Einheiten (Chunks) fuer Embeddings und Volltext-Indexierung.
//!
// FILE-CONTEXT
// ZWECK: Satzsegmentierung für übergroße Absätze mit Abkürzungsbehandlung (de/en) (WP M3 / SPEC C-11.7).
// INVARIANTEN: Zero-Panic, UTF-8-sicher, keine Satzteilung bei bekannten Abkürzungen.
// STAND: TS:2026-10-31T00:00:00Z

use unicode_segmentation::UnicodeSegmentation;

/// Bekannte deutsche und englische Abkürzungen (in Kleinbuchstaben).
const ABBREVIATIONS: &[&str] = &[
    "z. b.", "z.b.", "dr.", "bzw.", "e. g.", "e.g.", "i. e.", "i.e.", "vs.", "mr.", "mrs.", "ms.",
    "prof.", "str.", "etc.", "ca.", "vgl.", "st.", "s.", "u. a.", "u.a.", "d. h.", "d.h.", "incl.",
    "excl.", "min.", "max.", "approx.", "nr.", "no.", "art.", "abs.", "sog.",
];

/// Zeichen am Satzende, die für die längste Abkürzung mehr als genügen.
const ABBREVIATION_WINDOW: usize = 32;

/// Zerlegt `text` in Sätze; aneinandergehängt ergeben sie wieder `text`. `split_sentence_bound_indices`
/// statt `unicode_sentences`: Letzteres verwirft Stücke ohne Buchstaben oder Ziffern
/// (etwa „€“), der Text ginge verloren.
pub fn split_sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0usize;
    for (at, raw) in text.split_sentence_bound_indices() {
        let end = at.saturating_add(raw.len());
        // Nach einer Abkürzung läuft der Satz in der nächsten UAX-29-Einheit weiter.
        let sentence = text.get(start..end).unwrap_or(raw);
        if !ends_with_abbreviation(sentence) {
            sentences.push(sentence);
            start = end;
        }
    }
    if let Some(rest) = text.get(start..).filter(|rest| !rest.is_empty()) {
        sentences.push(rest);
    }
    sentences
}

/// Prüft, ob ein Textende auf eine bekannte Abkürzung passt.
fn ends_with_abbreviation(text: &str) -> bool {
    let trimmed = text.trim_end();
    if !trimmed.ends_with('.') {
        return false;
    }

    // Nur das Ende ansehen: Der Satz wächst über viele Abkürzungen hinweg, ihn jedes Mal
    // ganz zu prüfen wäre quadratisch.
    let start = trimmed
        .char_indices()
        .rev()
        .nth(ABBREVIATION_WINDOW)
        .map_or(0, |(i, _)| i);
    let lower = trimmed.get(start..).unwrap_or(trimmed).to_lowercase();
    let Some(last_word) = lower.split_whitespace().next_back() else {
        return false;
    };

    for &abbr in ABBREVIATIONS {
        if !abbr.contains(' ') {
            if last_word == abbr {
                return true;
            }
        } else if lower.ends_with(abbr) {
            return true;
        }
    }

    // Einzelliteral + Punkt wie "A.", "B."
    let word_trim = last_word.trim_matches(|c: char| c.is_ascii_punctuation());
    if word_trim.len() == 1 && word_trim.chars().all(|c| c.is_alphabetic()) {
        return true;
    }

    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::get_first)]
mod tests {
    use super::*;

    #[test]
    fn test_split_sentences_german_abbreviation() {
        let text = "Das ist z. B. ein Test. Dr. Müller geht nach Hause. Er kommt bzw. bleibt hier.";
        let result = split_sentences(text);
        assert_eq!(result.len(), 3);
        assert_eq!(*result.first().unwrap(), "Das ist z. B. ein Test. ");
        assert_eq!(*result.get(1).unwrap(), "Dr. Müller geht nach Hause. ");
        assert_eq!(*result.get(2).unwrap(), "Er kommt bzw. bleibt hier.");
    }

    #[test]
    fn viele_abkuerzungen_in_folge_werden_nicht_quadratisch_geprueft() {
        let text = "A. ".repeat(200_000);
        let result = split_sentences(&text);
        let joined: String = result.concat();
        assert_eq!(joined, text);
    }

    #[test]
    fn test_split_sentences_spans() {
        let result = split_sentences("Erster Satz. Zweiter Satz.");
        assert_eq!(result, ["Erster Satz. ", "Zweiter Satz."]);
    }
}
