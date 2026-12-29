//! Stoppwörter, Fachvokabulare und der Zerleger je Vokabularauswahl.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::{DomainSet, Lang};
use crate::domain::DomainVocabulary;
#[cfg(feature = "domain-vocabs")]
use crate::domain::{LegalDomainVocabulary, MedicalDomainVocabulary};
use crate::morphology::{normalize_umlauts, GermanCompoundSplitter};

pub(super) const STOPWORDS_DE: &str =
    "aber am an auch auf bei beim bin bis da das dass dem den der des die \
    durch ein eine einem einen einer eines er es für hat haben ich im in ist kann können mehr mit \
    muss müssen nach nicht noch oder sehr sie sind soll sollen um und von war waren wenn werden \
    wird wir zu zum zur über dann";

pub(super) const STOPWORDS_EN: &str =
    "a an and are as at be but by for he her his i if in into is it its me \
    my no not of on or our she such that the their them then there these they this to was we will \
    with you your";

pub(super) fn stopwords(lang: Lang) -> &'static BTreeSet<String> {
    static DE: OnceLock<BTreeSet<String>> = OnceLock::new();
    static EN: OnceLock<BTreeSet<String>> = OnceLock::new();
    let (cell, raw) = match lang {
        Lang::De => (&DE, STOPWORDS_DE),
        Lang::En => (&EN, STOPWORDS_EN),
    };
    cell.get_or_init(|| raw.split_whitespace().map(normalize_umlauts).collect())
}

fn vocabularies(domains: DomainSet) -> Vec<&'static dyn DomainVocabulary> {
    #[cfg(feature = "domain-vocabs")]
    {
        let mut out: Vec<&'static dyn DomainVocabulary> = Vec::new();
        if domains.legal {
            out.push(&LegalDomainVocabulary);
        }
        if domains.medical {
            out.push(&MedicalDomainVocabulary);
        }
        out
    }
    #[cfg(not(feature = "domain-vocabs"))]
    {
        let _ = domains;
        Vec::new()
    }
}

/// Zerleger und geschützte Begriffe je Vokabularauswahl, einmal aufgebaut.
pub(super) struct Lexicon {
    pub(super) splitter: GermanCompoundSplitter,
    pub(super) protected: BTreeSet<String>,
}

pub(super) fn lexicon(domains: DomainSet) -> &'static Lexicon {
    static NONE: OnceLock<Lexicon> = OnceLock::new();
    static LEGAL: OnceLock<Lexicon> = OnceLock::new();
    static MEDICAL: OnceLock<Lexicon> = OnceLock::new();
    static BOTH: OnceLock<Lexicon> = OnceLock::new();
    let cell = match (domains.legal, domains.medical) {
        (false, false) => &NONE,
        (true, false) => &LEGAL,
        (false, true) => &MEDICAL,
        (true, true) => &BOTH,
    };
    cell.get_or_init(|| {
        let vocabularies = vocabularies(domains);
        Lexicon {
            splitter: GermanCompoundSplitter::with_domains(3, &vocabularies),
            protected: vocabularies
                .iter()
                .flat_map(|v| v.protected_terms())
                .map(|t| normalize_umlauts(t))
                .collect(),
        }
    })
}
