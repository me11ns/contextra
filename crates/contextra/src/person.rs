//! Personensuche und Auskunft (`B-766`, `D-242` Nr. 6, `SPEC §9.2`).
//!
//! [`find_person`] liest jedes lebende Dokument aller Collections und vergleicht Text,
//! Metadaten, Quelle und Schlüssel. Kein Index, kein neues Format. Das Ergebnis ist eine
//! Vorschlagsliste: **Contextra behauptet nie, alle Stellen gefunden zu haben.** Ein Mensch
//! bestätigt die Treffer; danach gehen sie in die vorhandenen Wege
//! ([`Contextra::erase_batch`](crate::Contextra::erase_batch),
//! [`compliance`](crate::compliance)) oder in [`export_sources`].
//!
//! # Rechte
//! Beide Funktionen lesen **ohne ACL-Filter**. Der Aufrufer darf sie nur der Rolle
//! Datenschutz öffnen.
//!
//! # Protokoll
//! Suchbegriffe werden weder protokolliert noch gespeichert, stehen in keiner Fehlermeldung
//! und nicht in der `Debug`-Ausgabe von [`PersonQuery`].

use contextra_engine::{CollectionHandle, LoadedDocument, MetadataScalar, ScopeOpts};
use contextra_types::{CollectionName, ContextraError, DocKey};

use crate::person_match::{find, tokenize, words, Found, MatchKind, Pattern, Token, FOLDS};
use crate::{source_keys, Contextra};

/// Höchstzahl der Suchbegriffe je Anfrage.
const MAX_TERMS: usize = 32;
/// Höchstlänge eines Suchbegriffs in Byte.
const MAX_TERM_BYTES: usize = 256;
/// Kürzeste Kennung ohne Trennzeichen; darunter träfe fast jeder Text.
const MIN_IDENTIFIER_CHARS: usize = 4;
/// Voreinstellung für die Zahl der Treffer-Dokumente.
pub const DEFAULT_PERSON_HITS: usize = 500;
/// Fundstellen je Dokument.
const MAX_LOCATIONS: usize = 20;
/// Zeichen Umgebung je Seite eines Ausschnitts.
const EXCERPT_CONTEXT: usize = 60;
/// Höchstlänge des Fundes selbst im Ausschnitt.
const EXCERPT_MATCH: usize = 120;
/// Namentlich genannte nicht lesbare Stellen; alle weiteren werden gezählt.
const MAX_UNREADABLE: usize = 100;
/// Textmenge je Auskunft.
const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

/// Was nie durchsucht wird. Steht in jedem Ergebnis.
pub const PERSON_SEARCH_NOT_COVERED: &[&str] = &[
    "Originaldateien und Quellsysteme außerhalb des Datenverzeichnisses",
    "beim Einlesen übersprungene Dateien, Anhänge ohne Textauszug, Bilder und Scans ohne Texterkennung",
    "ausgeblendete, gelöschte und überschriebene Fassungen",
    "andere Mandanten, Vektoren, Protokolle, Sicherungen und Verläufe angeschlossener Werkzeuge",
    "Umschreibungen ohne Namen (Rolle, Spitzname, nur Vorname) und Schreibweisen mit mehr als einem abweichenden Zeichen",
];

/// Merkmale der gesuchten Person. Jedes Merkmal genügt für einen Treffer.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct PersonQuery {
    /// Namen samt weiterer Schreibweisen, je ein voller Name; der Nachname steht zuletzt.
    pub names: Vec<String>,
    /// E-Mail-Adressen.
    pub emails: Vec<String>,
    /// Kennungen wie Kunden-, Vertrags- oder Telefonnummer und IBAN.
    pub identifiers: Vec<String>,
}

/// Nennt nur die Anzahl (`B-766`: Suchbegriffe erscheinen in keinem Protokoll).
impl std::fmt::Debug for PersonQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersonQuery")
            .field("names", &self.names.len())
            .field("emails", &self.emails.len())
            .field("identifiers", &self.identifiers.len())
            .finish()
    }
}

impl PersonQuery {
    /// Muster je Umschrift. Fehlermeldungen nennen den Begriff nie.
    fn patterns(&self) -> Result<[Vec<Pattern>; 2], ContextraError> {
        let invalid = |why: &str| ContextraError::InvalidInput(why.to_string().into());
        let terms = || {
            self.names
                .iter()
                .chain(&self.emails)
                .chain(&self.identifiers)
        };
        let count = terms().count();
        if count == 0 || count > MAX_TERMS {
            return Err(invalid("Personensuche: 1 bis 32 Suchbegriffe angeben"));
        }
        if terms().any(|t| t.len() > MAX_TERM_BYTES) {
            return Err(invalid("Personensuche: Suchbegriff über 256 Byte"));
        }
        let mut out = [Vec::new(), Vec::new()];
        for (patterns, german) in out.iter_mut().zip(FOLDS) {
            for name in &self.names {
                let parts = words(name, german);
                if parts.last().is_none_or(|p| p.chars().count() < 2) {
                    return Err(invalid("Personensuche: Name ohne Nachnamen"));
                }
                patterns.push(Pattern::Name(parts));
            }
            for email in &self.emails {
                let Some((local, domain)) = email.split_once('@') else {
                    return Err(invalid("Personensuche: E-Mail-Adresse ohne @"));
                };
                let (local, domain) = (
                    words(local, german).concat(),
                    words(domain, german).concat(),
                );
                if local.is_empty() || domain.is_empty() {
                    return Err(invalid("Personensuche: E-Mail-Adresse unvollständig"));
                }
                // Auch die Umschreibung `name (at) firma.de`.
                for joined in [format!("{local}{domain}"), format!("{local}at{domain}")] {
                    patterns.push(Pattern::Joined(MatchKind::Email, joined));
                }
            }
            for identifier in &self.identifiers {
                let joined = words(identifier, german).concat();
                if joined.chars().count() < MIN_IDENTIFIER_CHARS {
                    return Err(invalid("Personensuche: Kennung unter 4 Zeichen"));
                }
                patterns.push(Pattern::Joined(MatchKind::Identifier, joined));
            }
        }
        Ok(out)
    }
}

/// Wo ein Treffer steht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonField {
    /// Text eines Abschnitts.
    Text {
        /// Laufende Nummer des Abschnitts.
        chunk_index: u32,
        /// Kennung des Abschnitts.
        section_id: String,
    },
    /// Metadatenfeld eines Abschnitts.
    Metadata {
        /// Laufende Nummer des Abschnitts.
        chunk_index: u32,
        /// Name des Feldes.
        key: String,
    },
    /// Quelle (Pfad oder URI).
    Source,
    /// Selbst gewählter Dokumentschlüssel.
    Key,
}

/// Eine Fundstelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonLocation {
    /// Feld.
    pub field: PersonField,
    /// Art des Treffers.
    pub kind: MatchKind,
    /// Ausschnitt um den Fund, für die Bestätigung durch einen Menschen.
    pub excerpt: String,
}

/// Ein Dokument mit mindestens einer Fundstelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonHit {
    /// Collection.
    pub collection: CollectionName,
    /// Dokumentschlüssel.
    pub doc_key: DocKey,
    /// Quelle, wie sie `erase`, `hold` und [`export_sources`] annehmen.
    pub source: String,
    /// Stärkste Art unter den Fundstellen.
    pub kind: MatchKind,
    /// Höchstens 20 Fundstellen, stärkste zuerst.
    pub locations: Vec<PersonLocation>,
    /// Weitere, nicht aufgeführte Fundstellen.
    pub locations_omitted: usize,
}

/// Etwas, das nicht (vollständig) gelesen werden konnte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonUnreadable {
    /// Collection.
    pub collection: CollectionName,
    /// Quelle; `None`, wenn die ganze Collection fehlt.
    pub source: Option<String>,
    /// Grund.
    pub reason: String,
}

/// Ergebnis von [`find_person`]. Nie ein Vollständigkeitsnachweis.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PersonSearchReport {
    /// Treffer, stärkste zuerst.
    pub hits: Vec<PersonHit>,
    /// Weitere Treffer-Dokumente jenseits der Grenze.
    pub hits_omitted: usize,
    /// Gelesene Dokumente.
    pub documents_searched: usize,
    /// Durchsuchte Collections.
    pub collections_searched: usize,
    /// Nicht lesbare Stellen (höchstens 100 genannt).
    pub unreadable: Vec<PersonUnreadable>,
    /// Weitere nicht lesbare Stellen.
    pub unreadable_omitted: usize,
    /// Ausgeblendete oder überschriebene Datensätze, die noch gespeichert, aber nicht
    /// durchsucht sind.
    pub retired_records: u64,
}

impl PersonSearchReport {
    /// `true`, wenn etwas fehlt, das hätte durchsucht oder gezeigt werden sollen.
    #[must_use]
    pub fn truncated_or_unreadable(&self) -> bool {
        self.hits_omitted > 0 || !self.unreadable.is_empty()
    }

    fn unreadable(&mut self, collection: &CollectionName, source: Option<&str>, reason: String) {
        if self.unreadable.len() < MAX_UNREADABLE {
            self.unreadable.push(PersonUnreadable {
                collection: collection.clone(),
                source: source.map(str::to_string),
                reason,
            });
        } else {
            self.unreadable_omitted = self.unreadable_omitted.saturating_add(1);
        }
    }

    /// Ordnet ein; jenseits von `limit` fällt der schwächste Treffer heraus.
    fn push(&mut self, hit: PersonHit, limit: usize) {
        let at = self.hits.partition_point(|h| h.kind <= hit.kind);
        self.hits.insert(at, hit);
        if self.hits.len() > limit {
            self.hits.pop();
            self.hits_omitted = self.hits_omitted.saturating_add(1);
        }
    }
}

/// Sucht eine Person in allen Collections dieses Mandanten, **ohne ACL-Filter** (Rolle
/// Datenschutz). Höchstens `max_hits` Dokumente; was darüber hinausgeht, wird gezählt.
///
/// # Errors
/// `InvalidInput` bei fehlenden oder unbrauchbaren Suchbegriffen oder `max_hits == 0`,
/// sonst Store-Fehler beim Lesen des Katalogs. Einzelne nicht lesbare Dokumente und
/// Collections stehen im Bericht.
pub async fn find_person(
    db: &Contextra,
    query: &PersonQuery,
    max_hits: usize,
) -> Result<PersonSearchReport, ContextraError> {
    if max_hits == 0 {
        return Err(ContextraError::InvalidInput(
            "Personensuche: Trefferzahl muss mindestens 1 sein".into(),
        ));
    }
    let patterns = query.patterns()?;
    let mut report = PersonSearchReport::default();
    for name in db.collections().await? {
        let (col, documents, principal) = match open_collection(db, &name).await {
            Ok(opened) => opened,
            Err(e) => {
                report.unreadable(&name, None, e.to_string());
                continue;
            }
        };
        report.collections_searched += 1;
        match col.retired_backlog().await {
            Ok(backlog) => {
                report.retired_records = report.retired_records.saturating_add(backlog.records);
            }
            Err(e) => report.unreadable(&name, None, e.to_string()),
        }
        for (key, source, _) in documents {
            // Verdächtig markierte Abschnitte gehören zur Auskunft.
            let opts = ScopeOpts {
                exclude_tainted: false,
            };
            match col.get(&key, &principal, opts).await {
                Ok(document) => {
                    report.documents_searched += 1;
                    if document.chunks.len() < document.manifest.chunk_slots.len() {
                        report.unreadable(
                            &name,
                            Some(&source.uri),
                            "Abschnitte gesperrt oder nicht lesbar".to_string(),
                        );
                    }
                    if let Some(hit) = match_document(&name, &source.uri, &document, &patterns) {
                        report.push(hit, max_hits);
                    }
                }
                Err(e) => report.unreadable(&name, Some(&source.uri), e.to_string()),
            }
        }
    }
    Ok(report)
}

type Opened = (
    CollectionHandle,
    Vec<(
        DocKey,
        contextra_engine::ManifestSource,
        std::collections::BTreeSet<String>,
    )>,
    contextra_engine::Principal,
);

async fn open_collection(db: &Contextra, name: &CollectionName) -> Result<Opened, ContextraError> {
    let col = db.collection(name).await?;
    let documents = col.source_keys()?;
    let principal = crate::maintenance_principal(&col)?;
    Ok((col, documents, principal))
}

/// Alle Fundstellen eines Dokuments.
fn match_document(
    collection: &CollectionName,
    source: &str,
    document: &LoadedDocument,
    patterns: &[Vec<Pattern>; 2],
) -> Option<PersonHit> {
    let mut chunks: Vec<_> = document.chunks.iter().collect();
    chunks.sort_by_key(|c| c.chunk_index);
    let mut found = Vec::new();

    // Der Text als eine Wortfolge: Ein Name über die Abschnittsgrenze zählt.
    let texts: Vec<(PersonField, &str)> = chunks
        .iter()
        .map(|c| {
            let field = PersonField::Text {
                chunk_index: c.chunk_index,
                section_id: c.section_id.clone(),
            };
            (field, c.text.as_str())
        })
        .collect();
    match_parts(&texts, patterns, &mut found);

    for chunk in &chunks {
        for (key, value) in &chunk.metadata {
            let value = match value {
                MetadataScalar::Str(s) => s.clone(),
                MetadataScalar::Int(i) => i.to_string(),
                MetadataScalar::Null | MetadataScalar::Bool(_) | MetadataScalar::FloatBits(_) => {
                    continue
                }
            };
            let field = PersonField::Metadata {
                chunk_index: chunk.chunk_index,
                key: key.clone(),
            };
            match_parts(&[(field, value.as_str())], patterns, &mut found);
        }
    }
    match_parts(&[(PersonField::Source, source)], patterns, &mut found);
    // Schlüssel aus Pfad oder Hash sind kein eigenes Feld.
    if let Ok(key) = std::str::from_utf8(document.doc_key.as_bytes()) {
        if key != source {
            match_parts(&[(PersonField::Key, key)], patterns, &mut found);
        }
    }

    // Gleiche Metadaten stehen an jedem Abschnitt: je Feld und Ausschnitt einmal.
    found.sort_by_key(|l: &PersonLocation| l.kind);
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|l| {
        let field = match &l.field {
            PersonField::Metadata { key, .. } => format!("m:{key}"),
            other => format!("{other:?}"),
        };
        seen.insert((field, l.excerpt.clone()))
    });
    let kind = found.first()?.kind;
    let locations_omitted = found.len().saturating_sub(MAX_LOCATIONS);
    found.truncate(MAX_LOCATIONS);
    Some(PersonHit {
        collection: collection.clone(),
        doc_key: document.doc_key.clone(),
        source: source.to_string(),
        kind,
        locations: found,
        locations_omitted,
    })
}

/// Vergleicht aufeinanderfolgende Teile als eine Wortfolge; je Stelle zählt die stärkste Art.
fn match_parts(
    parts: &[(PersonField, &str)],
    patterns: &[Vec<Pattern>; 2],
    out: &mut Vec<PersonLocation>,
) {
    // Lage des Fundes im ersten betroffenen Teil.
    let mut spans: std::collections::BTreeMap<(usize, usize), (usize, MatchKind)> =
        std::collections::BTreeMap::new();
    for (german, patterns) in FOLDS.into_iter().zip(patterns) {
        let mut tokens: Vec<Token> = Vec::new();
        for (index, (_, text)) in parts.iter().enumerate() {
            tokenize(text, german, index, &mut tokens);
        }
        let mut found: Vec<Found> = Vec::new();
        for pattern in patterns {
            find(&tokens, pattern, &mut found);
        }
        for f in found {
            let (Some(first), Some(last)) = (tokens.get(f.first), tokens.get(f.last)) else {
                continue;
            };
            let end = if last.part == first.part {
                last.end
            } else {
                parts.get(first.part).map_or(first.end, |(_, t)| t.len())
            };
            let span = spans
                .entry((first.part, first.start))
                .or_insert((end, f.kind));
            if (f.kind, std::cmp::Reverse(end)) < (span.1, std::cmp::Reverse(span.0)) {
                *span = (end, f.kind);
            }
        }
    }
    // Ein Fund innerhalb eines stärkeren (Nachname im vollen Namen) ist keine eigene Stelle.
    let mut covered: Option<(usize, usize, MatchKind)> = None;
    for ((part, start), (end, kind)) in spans {
        if covered.is_some_and(|(p, e, k)| p == part && end <= e && k <= kind) {
            continue;
        }
        covered = Some((part, end, kind));
        if let Some((field, text)) = parts.get(part) {
            out.push(PersonLocation {
                field: field.clone(),
                kind,
                excerpt: excerpt(text, start, end),
            });
        }
    }
}

fn excerpt(text: &str, start: usize, end: usize) -> String {
    let before = text.get(..start).unwrap_or_default();
    // Rückwärts, sonst kostete jeder Fund eines langen Dokuments dessen ganze Länge.
    let from = before
        .char_indices()
        .rev()
        .nth(EXCERPT_CONTEXT - 1)
        .map_or(0, |(at, _)| at);
    let mut out = before.get(from..).unwrap_or_default().to_string();
    out.extend(
        text.get(start..end)
            .unwrap_or_default()
            .chars()
            .take(EXCERPT_MATCH),
    );
    out.extend(
        text.get(end..)
            .unwrap_or_default()
            .chars()
            .take(EXCERPT_CONTEXT),
    );
    out
}

/// Ein Abschnitt in der Auskunft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportChunk {
    /// Laufende Nummer.
    pub chunk_index: u32,
    /// Kennung des Abschnitts.
    pub section_id: String,
    /// Text.
    pub text: String,
    /// Metadaten.
    pub metadata: std::collections::BTreeMap<String, MetadataScalar>,
}

/// Ein Dokument in der Auskunft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDocument {
    /// Quelle.
    pub source: String,
    /// Dokumentschlüssel.
    pub doc_key: DocKey,
    /// MIME-Typ der Quelle.
    pub mime: String,
    /// Zeitpunkt des Einlesens, Unix-Millisekunden.
    pub ingested_at_ms: u64,
    /// Abschnitte in Lesereihenfolge.
    pub chunks: Vec<ExportChunk>,
}

/// Auskunft zu bestätigten Quellen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PersonExport {
    /// Gelesene Dokumente.
    pub documents: Vec<ExportDocument>,
    /// Quellen, die ganz oder teilweise fehlen, mit Grund.
    pub not_exported: Vec<(String, String)>,
}

/// Liest die bestätigten Quellen einer Collection vollständig aus, **ohne ACL-Filter** (Rolle
/// Datenschutz). Ausgeblendete Fassungen sind nicht enthalten.
///
/// # Errors
/// `InvalidInput` ohne Quellen, `NotFound` für eine unbekannte Collection, sonst Store-Fehler.
/// Einzelne Quellen ohne lesbares Dokument stehen in [`PersonExport::not_exported`].
pub async fn export_sources(
    db: &Contextra,
    collection: &CollectionName,
    sources: &[String],
) -> Result<PersonExport, ContextraError> {
    if sources.is_empty() || sources.len() > crate::MAX_ERASE_BATCH_DOCS {
        return Err(ContextraError::InvalidInput(
            "Auskunft: 1 bis MAX_ERASE_BATCH_DOCS Quellen angeben".into(),
        ));
    }
    let col = db.collection(collection).await?;
    let principal = crate::maintenance_principal(&col)?;
    let by_uri = source_keys::keys_by_uri(&col)?;
    let mut export = PersonExport::default();
    let mut seen = std::collections::BTreeSet::new();
    let mut bytes = 0usize;
    for source in sources {
        let mut read_any = false;
        let mut reason = None;
        for key in source_keys::resolve(&col, &by_uri, source, false).await? {
            if !seen.insert(key.clone()) {
                read_any = true;
                continue;
            }
            let opts = ScopeOpts {
                exclude_tainted: false,
            };
            let document = match col.get(&key, &principal, opts).await {
                Ok(document) => document,
                Err(e) => {
                    reason = Some(e.to_string());
                    continue;
                }
            };
            let size: usize = document.chunks.iter().map(|c| c.text.len()).sum();
            if bytes.saturating_add(size) > MAX_EXPORT_BYTES {
                reason = Some("Grenze der Auskunft (64 MiB) erreicht".to_string());
                continue;
            }
            bytes += size;
            if document.chunks.len() < document.manifest.chunk_slots.len() {
                reason = Some("Abschnitte gesperrt oder nicht lesbar".to_string());
            }
            read_any = true;
            let mut chunks: Vec<ExportChunk> = document
                .chunks
                .into_iter()
                .map(|c| ExportChunk {
                    chunk_index: c.chunk_index,
                    section_id: c.section_id,
                    text: c.text,
                    metadata: c.metadata,
                })
                .collect();
            chunks.sort_by_key(|c| c.chunk_index);
            export.documents.push(ExportDocument {
                source: document.manifest.source.uri,
                doc_key: key,
                mime: document.manifest.source.mime,
                ingested_at_ms: document.manifest.ingested_at_ms,
                chunks,
            });
        }
        if let Some(reason) = reason {
            export.not_exported.push((source.clone(), reason));
        } else if !read_any {
            export
                .not_exported
                .push((source.clone(), "kein lebendes Dokument".to_string()));
        }
    }
    Ok(export)
}
