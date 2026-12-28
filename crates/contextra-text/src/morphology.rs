// FILE-CONTEXT: Deutsche Morphologie & Komposita-Zerlegung.
// ZWECK: Umlaut-Normalisierung (ä->ae, ö->oe, ü->ue, ß->ss) und Zerlegung deutscher Zusammensetzungen.
// INVARIANTEN: Decompose arbeitet ausschließlich auf Kleinbuchstaben und prüft Mindestkomponentenlänge.
// NICHT-OFFENSICHTLICH: KMU-Wörterbuch aus data/german_words.txt via include_str! geladen.
// HOTSPOTS: GermanCompoundSplitter::decompose, normalize_umlauts

//! # Morphologische Analyse & Komposita-Zerlegung (`morphology`)
//!
//! # Einordnung im Ring-Modell
//! Gehört zu **Ring 0 (Kern)**.
//!
//! # Zweck
//! Bereitstellung von Algorithmen zur linguistischen Vorverarbeitung deutscher Texte:
//! - Normalisierung von Umlauten (`ä -> ae`, `ö -> oe`, `ü -> ue`, `ß -> ss`).
//! - Zerlegung deutscher Mehrwortzusammensetzungen (Komposita) wie *Bundesverfassungsgericht*
//!   mittels Präfixbaum (Trie) und dynamischer Programmierung (DP).

mod compound_splitter;
mod stopwords;
mod trie;

#[cfg(test)]
mod tests;

pub use compound_splitter::GermanCompoundSplitter;
pub(crate) use stopwords::falten;
pub use stopwords::normalize_umlauts;
