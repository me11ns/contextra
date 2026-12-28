// FILE-CONTEXT: Deutsches Medizinisches Fachvokabular (domain::medical_de).
// ZWECK: Definiert Komposita-Staemme und geschuetzte Begriffe fuer domaenenspezifische Sprachanforderungen.
// QUELLE: data/medical_de.txt (BfArM ICD-10-GM / MeSH German / BMG Open Data).
// REGELN: Kleingeschrieben, alphabetisch sortiert, keine Duplikate, Staemme und geschuetzte Begriffe ueberschneiden sich nicht, keine Eigennamen/Marken.

//! Deutsches Medizinisches Fachvokabular (`domain::medical_de`).
//!
//! # Ring-Zuordnung
//! Ring 0 (Kern).

use super::{parse_domain_resource, DomainVocabulary, ParsedVocabulary};
use std::sync::OnceLock;

const RAW_MEDICAL_DATA: &str = include_str!("../../data/medical_de.txt");

static PARSED_MEDICAL: OnceLock<ParsedVocabulary> = OnceLock::new();

fn get_parsed_medical() -> &'static ParsedVocabulary {
    PARSED_MEDICAL.get_or_init(|| parse_domain_resource(RAW_MEDICAL_DATA))
}

// ANCHOR[contextra-text:DOM-007]
/// Deutsches Medizinisches Fachvokabular zur Anbindung an [`DomainVocabulary`].
pub struct MedicalDomainVocabulary;

impl DomainVocabulary for MedicalDomainVocabulary {
    fn compound_stems(&self) -> &'static [&'static str] {
        &get_parsed_medical().compound_stems
    }

    fn protected_terms(&self) -> &'static [&'static str] {
        &get_parsed_medical().protected_terms
    }

    fn domain_id(&self) -> &'static str {
        "medical_de"
    }
}
