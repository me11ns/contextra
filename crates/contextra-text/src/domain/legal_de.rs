// FILE-CONTEXT: Deutsches Juristisches Fachvokabular (domain::legal_de).
// ZWECK: Definiert Komposita-Staemme und geschuetzte Begriffe fuer domaenenspezifische Sprachanforderungen.
// QUELLE: data/legal_de.txt (Offene Rechts- und Justizterminologie der Bundesrepublik Deutschland).
// REGELN: Kleingeschrieben, alphabetisch sortiert, keine Duplikate, Staemme und geschuetzte Begriffe ueberschneiden sich nicht, keine Eigennamen/Marken.

//! Deutsches Juristisches Fachvokabular (`domain::legal_de`).
//!
//! # Ring-Zuordnung
//! Ring 0 (Kern).

use super::{parse_domain_resource, DomainVocabulary, ParsedVocabulary};
use std::sync::OnceLock;

const RAW_LEGAL_DATA: &str = include_str!("../../data/legal_de.txt");

static PARSED_LEGAL: OnceLock<ParsedVocabulary> = OnceLock::new();

fn get_parsed_legal() -> &'static ParsedVocabulary {
    PARSED_LEGAL.get_or_init(|| parse_domain_resource(RAW_LEGAL_DATA))
}

// ANCHOR[contextra-text:DOM-002]
/// Deutsches Juristisches Fachvokabular zur Anbindung an [`DomainVocabulary`].
pub struct LegalDomainVocabulary;

impl DomainVocabulary for LegalDomainVocabulary {
    fn compound_stems(&self) -> &'static [&'static str] {
        &get_parsed_legal().compound_stems
    }

    fn protected_terms(&self) -> &'static [&'static str] {
        &get_parsed_legal().protected_terms
    }

    fn domain_id(&self) -> &'static str {
        "legal_de"
    }
}
