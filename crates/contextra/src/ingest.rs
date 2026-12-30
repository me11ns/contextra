//! # Modul: ingest
//!
//! **Zweck:** Ordner und Dateien einlesen (`D-160`, PS §6.3).
//!
//! **Ablauf:** Dateien unter der Wurzel auflisten (ohne versteckte Einträge, symbolische
//! Verweise und das eigene Datenverzeichnis), je Datei den BLAKE3-Hash vergleichen,
//! geänderte Dateien extrahieren, in Abschnitte zerlegen und als **ein** Dokument
//! committen. Quellen unter der Wurzel, deren Datei fehlt, werden zurückgezogen (Retire).
//! Was nicht oder nur eingeschränkt aufgenommen wird, steht im Bericht. Hat sich eine solche Datei geändert (zu groß,
//! nicht zerlegbar, zu groß für einen Commit), wird ihr alter Stand ausgeblendet; bei Lese- und
//! Provider-Fehlern, die vorübergehen können, bleibt er stehen. Weist eine neue
//! [`CHUNKER_VERSION`] eine unveränderte Datei ab, wird der Stand der früheren Zerlegung
//! ebenfalls ausgeblendet (`B-775`), außer dem Build fehlt nur der Parser.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use contextra_engine::{
    CollectionHandle, DocumentWrite, ExpectedVersion, IngestChunk, ManifestSource, MetadataScalar,
    Principal, RecordFlags, ScopeOpts, WriteOutcome,
};
use contextra_ingest::detect::{detect, DetectHints};
use contextra_ingest::extractor::{ExtractContext, ResourceBudget};
use contextra_ingest::format::FormatId;
use contextra_ingest::limits::{ExtractPolicy, IngestLimits, MAX_INGEST_DOC_BYTES};
use contextra_ingest::registry::ExtractorRegistry;
use contextra_ingest::sections::{sections, Section, MIN_CHARS};
use contextra_ingest::IngestError;
use contextra_types::{CollectionName, ContextraError, DocKey, ErrorClass};

use crate::{Contextra, ProviderStatus};

/// Version der Zerlegung; eine Erhöhung liest alle Quellen neu ein.
pub const CHUNKER_VERSION: u32 = 4;

/// Zerlegt freien Text (einschließlich Markdown-Überschriften) mit demselben Chunker wie `ingest_path`.
pub fn chunk_text(text: &str) -> Vec<Section> {
    let ir = contextra_ingest::formats::text::markdown::parse_markdown(text);
    sections(&ir)
}
/// Höchstzahl der Abschnitte je Dokument: So viele Abschnitte der Mindestgröße ergibt das
/// größte Rohdokument. Ein Dokument ist ein Commit, also ein WAL-Rahmen (64 MiB im Store);
/// trägt der es samt Vektoren nicht, wird es ganz abgewiesen, nie zum Teil sichtbar.
#[expect(
    clippy::cast_possible_truncation,
    reason = "10 MiB passen in jedes usize"
)]
const MAX_SECTIONS_PER_DOCUMENT: usize = (MAX_INGEST_DOC_BYTES as usize) / MIN_CHARS;
/// Abschnitte je Anfrage an den Embedding-Provider.
const EMBED_BATCH: usize = 256;
const HASH_KEY: &str = "source_hash";
const PAGE_KEY: &str = "page";
/// Größte Länge eines Dokumentschlüssels; längere Pfade werden gehasht.
const MAX_KEY_BYTES: usize = 256;

/// Ergebnis von [`Contextra::ingest_path`](crate::Contextra::ingest_path).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct IngestReport {
    /// Neu aufgenommene Quellen.
    pub added: u32,
    /// Geänderte und ersetzte Quellen.
    pub updated: u32,
    /// Unveränderte Quellen.
    pub unchanged: u32,
    /// Zurückgezogene Quellen, deren Datei fehlt oder keinen Text mehr hat.
    pub removed: u32,
    /// Nicht aufgenommene Dateien mit Grund.
    pub skipped: Vec<SkippedFile>,
    /// Was beim Lesen einer neuen oder geänderten Datei ausgelassen oder geraten wurde
    /// (etwa ein übersprungener Anhang). Unveränderte Quellen melden nichts erneut.
    pub warnings: Vec<FileWarning>,
}

/// Eine Warnung der Extraktion zu einer Datei.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileWarning {
    pub path: String,
    pub detail: String,
}

/// Eine nicht aufgenommene Datei.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

/// Gefundene Dateien unter der Wurzel.
struct Listing {
    root: PathBuf,
    files: Vec<PathBuf>,
    /// Nicht lesbare Verzeichnisse: Darunter wird nichts entfernt.
    unreadable: Vec<SkippedFile>,
}

/// Warum eine Datei nicht zerlegt werden konnte.
struct Rejection {
    reason: String,
    /// `true`: Dieser Build liest das Format nicht; über den Inhalt sagt das nichts.
    parser_missing: bool,
}

impl From<IngestError> for Rejection {
    fn from(e: IngestError) -> Self {
        Self {
            parser_missing: matches!(e, IngestError::UnsupportedFormat { .. }),
            reason: e.to_string(),
        }
    }
}

struct Extracted {
    sections: Vec<Section>,
    mime: &'static str,
    warnings: Vec<String>,
}

/// Legt die Collection bei Bedarf an und liest `root` ein; `labels` siehe [`Run::labels`].
pub(crate) async fn into_collection(
    db: &Contextra,
    collection: &CollectionName,
    root: &Path,
    labels: Option<&BTreeSet<Box<str>>>,
) -> Result<IngestReport, ContextraError> {
    let handle = collection_for_ingest(db, collection).await?;
    run(&handle, &db.provider, &db.data_dir, root, labels, None).await
}

/// Die Collection, bei Bedarf neu angelegt und an den Provider gebunden.
pub(crate) async fn collection_for_ingest(
    db: &Contextra,
    collection: &CollectionName,
) -> Result<CollectionHandle, ContextraError> {
    match db.collection(collection).await {
        Err(ContextraError::NotFound(_)) => {
            let (dim, fingerprint) = match &db.provider {
                ProviderStatus::Ready {
                    dim, fingerprint, ..
                } => (*dim, fingerprint.as_slice()),
                ProviderStatus::Disabled => (0, &[][..]),
                ProviderStatus::Unreachable(_) => {
                    return Err(ContextraError::Overloaded {
                        retry_after_ms: 1000,
                    });
                }
            };
            let dim = u32::try_from(dim).map_err(|_| {
                ContextraError::InvalidInput("embedding dimension too large".into())
            })?;
            match db
                .create_collection(collection.clone(), dim, fingerprint)
                .await
            {
                Err(ContextraError::Conflict(_) | ContextraError::AlreadyLocked { .. }) => {
                    db.collection(collection).await
                }
                done => done,
            }
        }
        found => found,
    }
}

/// Zusatz für den Quellabgleich (`sync`, `B-1204`): Rechte je Pfad. Entfernen wird nur
/// vorgemerkt, weil erst der Aufrufer weiß, ob die Quelle dafür taugt.
pub(crate) struct Deferred<'a> {
    pub labels_for: &'a LabelRule<'a>,
    pub stop: &'a AtomicBool,
    /// Lebende Quellen unter der Wurzel vor dem Lauf.
    pub known: usize,
    /// Quellen ohne Datei in der Auflistung.
    pub missing: Vec<(String, Vec<DocKey>)>,
    /// Dokumente, deren Datei geändert und nicht mehr aufnehmbar ist.
    pub stale: Vec<DocKey>,
    /// Inhalts-Hashes der neu aufgenommenen Dokumente (erkennt Umbenennungen).
    pub added: Vec<String>,
    /// Dateien ohne Rechtezuordnung, abgewiesen (`D-243` Nr. 3).
    pub unmapped: u32,
    /// Dateien, deren Verarbeitung scheiterte; der Lauf ging weiter.
    pub failed: u32,
    /// Verzeichnisse, die nicht lesbar waren.
    pub unreadable: usize,
    /// Vorzeitig beendet: `missing` ist dann unvollständig.
    pub aborted: bool,
}

/// Labels einer Datei nach ihrem Pfad relativ zur Wurzel; `None`: nicht zugeordnet.
pub(crate) type LabelRule<'a> = dyn Fn(&Path) -> Option<BTreeSet<String>> + Send + Sync + 'a;

/// Ein Lauf über eine Wurzel.
struct Run<'a, 's> {
    col: &'a CollectionHandle,
    provider: &'a ProviderStatus,
    root: PathBuf,
    /// `None`: Vorhandene Labels bleiben, neue Dokumente sind unbeschränkt (`D-232`).
    labels: Option<BTreeSet<String>>,
    sync: Option<&'a mut Deferred<'s>>,
    /// Mehrere Dokumente können dieselbe URI tragen (`B-778`).
    known: BTreeMap<String, Vec<DocKey>>,
    restricted: Vec<(DocKey, BTreeSet<String>)>,
    /// Erst beim ersten neuen Dokument ohne Angabe gelesen.
    restricted_content: Option<BTreeMap<String, BTreeSet<String>>>,
    registry: Arc<ExtractorRegistry>,
    report: IngestReport,
}

pub(crate) async fn run(
    col: &CollectionHandle,
    provider: &ProviderStatus,
    data_dir: &Path,
    root: &Path,
    labels: Option<&BTreeSet<Box<str>>>,
    sync: Option<&mut Deferred<'_>>,
) -> Result<IngestReport, ContextraError> {
    let (root, data_dir) = (root.to_path_buf(), data_dir.to_path_buf());
    let listing = blocking(move || list(&root, &data_dir)).await??;

    let mut run = Run {
        col,
        provider,
        root: listing.root.clone(),
        labels: labels.map(|set| set.iter().map(ToString::to_string).collect()),
        sync,
        known: BTreeMap::new(),
        restricted: Vec::new(),
        restricted_content: None,
        registry: Arc::new(ExtractorRegistry::with_defaults()),
        report: IngestReport {
            skipped: listing.unreadable.clone(),
            ..IngestReport::default()
        },
    };
    for (key, source, doc_labels) in col.source_keys()? {
        if !doc_labels.is_empty() {
            run.restricted.push((key.clone(), doc_labels));
        }
        run.known.entry(source.uri).or_default().push(key);
    }
    if let Some(sync) = run.sync.as_deref_mut() {
        sync.unreadable = listing.unreadable.len();
        sync.known = run
            .known
            .keys()
            .filter(|uri| Path::new(uri).starts_with(&listing.root))
            .count();
    }
    let mut seen = BTreeSet::new();

    for path in listing.files {
        if let Some(sync) = run.sync.as_deref_mut() {
            if sync.stop.load(Ordering::Acquire) {
                sync.aborted = true;
                return Ok(run.report);
            }
        }
        let Some(uri) = path.to_str().map(str::to_string) else {
            run.report
                .skipped
                .push(skipped(&path, "Pfad ist kein gültiges UTF-8"));
            continue;
        };
        seen.insert(uri.clone());
        if let Err(e) = run.file(&path, uri).await {
            // Beim Abgleich hält eine einzelne Datei (etwa unter Legal Hold) nicht alle
            // übrigen Änderungen und Löschungen auf; sie zählt als Fehlschlag.
            let Some(sync) = run.sync.as_deref_mut() else {
                return Err(e);
            };
            sync.failed = sync.failed.saturating_add(1);
            run.report.skipped.push(skipped(&path, &e.to_string()));
        }
    }

    // Eine einzelne Datei sagt nichts über ihre Nachbarn: `starts_with` trifft nur sie selbst.
    run.known.retain(|uri, _| {
        let path = Path::new(uri);
        !seen.contains(uri)
            && path.starts_with(&listing.root)
            && !listing
                .unreadable
                .iter()
                .any(|dir| path.starts_with(&dir.path))
    });
    if let Some(sync) = run.sync.as_deref_mut() {
        sync.missing = std::mem::take(&mut run.known).into_iter().collect();
    }
    for keys in std::mem::take(&mut run.known).into_values() {
        for key in keys {
            col.delete(&key, ExpectedVersion::Any).await?;
        }
        run.report.removed += 1;
    }
    Ok(run.report)
}

impl Run<'_, '_> {
    async fn file(&mut self, path: &Path, uri: String) -> Result<(), ContextraError> {
        let col = self.col;
        let mapped = match self.sync.as_deref_mut() {
            Some(sync) => {
                let relative = path.strip_prefix(&self.root).unwrap_or(path);
                match (sync.labels_for)(relative) {
                    Some(labels) => Some(labels),
                    None => {
                        sync.unmapped = sync.unmapped.saturating_add(1);
                        let reason = "keine Rechte zugeordnet";
                        self.report.skipped.push(skipped(path, reason));
                        return Ok(());
                    }
                }
            }
            None => self.labels.clone(),
        };
        // Ersetzt wird der selbst angelegte Schlüssel, sonst das erste Dokument der Quelle.
        let previous = match self.known.get(&uri) {
            Some(keys) => {
                let own = doc_key_for(col, &uri)?;
                keys.iter()
                    .find(|key| **key == own)
                    .or_else(|| keys.first())
                    .cloned()
            }
            None => None,
        };
        let key = match &previous {
            Some(key) => key.clone(),
            None => doc_key_for(col, &uri)?,
        };
        let existing = col.stored_acl_labels(&key).await?;
        let labelled = mapped.is_some();
        let mut wanted = mapped.unwrap_or_else(|| existing.clone().unwrap_or_default());
        let read = {
            let path = path.to_path_buf();
            blocking(move || read_limited(&path)).await?
        };
        let bytes = match read {
            Ok(bytes) => bytes,
            // Über der Grenze war die Datei noch nie aufnehmbar: Der Bestand ist veraltet.
            Err(ReadError::TooLarge(limit)) => {
                let reason = format!("größer als {limit} Bytes");
                return self.reject(path, reason, previous.as_ref()).await;
            }
            Err(ReadError::Io(e)) => {
                if let Some(sync) = self.sync.as_deref_mut() {
                    sync.failed = sync.failed.saturating_add(1);
                }
                self.report.skipped.push(skipped(path, &e.to_string()));
                return Ok(());
            }
        };
        let hash = format!("{CHUNKER_VERSION}:{}", blake3::hash(&bytes).to_hex());
        // Geändert: Der Bestand ist veraltet, gleich warum die Datei abgewiesen wird.
        let mut stale = None;
        if let Some(key) = &previous {
            let stored = stored_hash(col, key, existing.as_ref()).await?;
            if stored.as_deref() == Some(hash.as_str()) {
                // Nur die Rechte: ohne neue Zerlegung und ohne Embedding-Provider.
                if col.set_acl_labels(key, wanted).await? {
                    self.report.updated += 1;
                } else {
                    self.report.unchanged += 1;
                }
                return Ok(());
            }
            // Ein Stand früherer Zerlegung mit gleichem Inhalt ist nicht veraltet.
            if stored.as_deref().map(content_hash) != Some(content_hash(&hash)) {
                stale = Some(key);
            }
        }
        let extracted = {
            let (registry, path) = (Arc::clone(&self.registry), path.to_path_buf());
            blocking(move || extract(&registry, &path, &bytes)).await?
        };
        let extracted = match extracted {
            Ok(extracted) => extracted,
            Err(Rejection {
                mut reason,
                parser_missing,
            }) => {
                // Unverändert, aber heute abgewiesen: Der alte Stand kann Text tragen, den die
                // Zerlegung jetzt auslässt (`B-775`). Ein Build ohne Parser entfernt nichts.
                let outdated = stale.or(previous.as_ref().filter(|_| !parser_missing));
                note_kept(&mut reason, previous.as_ref(), outdated);
                return self.reject(path, reason, outdated).await;
            }
        };
        // Vor allen weiteren Ausstiegen: Auch eine leere oder abgewiesene Datei behält
        // ihre Warnungen.
        self.report
            .warnings
            .extend(extracted.warnings.iter().map(|detail| FileWarning {
                path: uri.clone(),
                detail: detail.clone(),
            }));
        if extracted.sections.is_empty() {
            self.report
                .skipped
                .push(skipped(path, "kein Text gefunden"));
            if let Some(key) = &previous {
                self.hide(key).await?;
            }
            return Ok(());
        }
        // Ein neu angelegtes Dokument mit dem Inhalt eines beschränkten (umbenannt, kopiert)
        // erbt dessen Labels, statt ihn stillschweigend freizugeben (`B-784`).
        if !labelled && existing.is_none() && !self.restricted.is_empty() {
            if self.restricted_content.is_none() {
                self.restricted_content = Some(labels_by_content(col, &self.restricted).await?);
            }
            if let Some(inherited) = self
                .restricted_content
                .as_ref()
                .and_then(|map| map.get(content_hash(&hash)))
            {
                wanted.clone_from(inherited);
            }
        }
        let write = match document(col, self.provider, key, uri, extracted, &hash).await {
            Ok(mut write) => {
                write.acl_labels = wanted.into_iter().map(String::into_boxed_str).collect();
                write
            }
            Err(mut reason) => {
                note_kept(&mut reason, previous.as_ref(), stale);
                if let Some(sync) = self.sync.as_deref_mut() {
                    sync.failed = sync.failed.saturating_add(1);
                }
                self.report.skipped.push(skipped(path, &reason));
                return Ok(());
            }
        };
        match col.upsert(write).await {
            Ok(WriteOutcome::Unchanged { .. }) => self.report.unchanged += 1,
            Ok(WriteOutcome::Committed { .. }) if previous.is_some() => self.report.updated += 1,
            Ok(WriteOutcome::Committed { .. }) => {
                self.report.added += 1;
                if let Some(sync) = self.sync.as_deref_mut() {
                    sync.added.push(content_hash(&hash).to_string());
                }
            }
            // Zu groß für einen Commit oder sonst ungültig: betrifft nur diese Datei.
            Err(e) if e.class() == ErrorClass::Input => {
                // Wie bei der Extraktion: Die heutige Zerlegung nimmt die Datei nicht auf.
                self.reject(path, e.to_string(), previous.as_ref()).await?;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Blendet einen veralteten Stand aus; beim Abgleich nur als Vormerkung.
    async fn hide(&mut self, key: &DocKey) -> Result<(), ContextraError> {
        match self.sync.as_deref_mut() {
            Some(sync) => sync.stale.push(key.clone()),
            None => {
                self.col.delete(key, ExpectedVersion::Any).await?;
                self.report.removed += 1;
            }
        }
        Ok(())
    }

    /// Meldet eine nicht aufnehmbare Datei und blendet ihren veralteten Stand aus (`B-757`).
    async fn reject(
        &mut self,
        path: &Path,
        mut reason: String,
        stale: Option<&DocKey>,
    ) -> Result<(), ContextraError> {
        if let Some(key) = stale {
            self.hide(key).await?;
            reason.push_str("; alter Stand wird ausgeblendet");
        }
        self.report.skipped.push(skipped(path, &reason));
        Ok(())
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ContextraError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| ContextraError::Internal(format!("Ingest-Aufgabe abgebrochen: {e}").into()))
}

fn skipped(path: &Path, reason: &str) -> SkippedFile {
    SkippedFile {
        path: path.to_string_lossy().into_owned(),
        reason: reason.to_string(),
    }
}

/// Inhaltsanteil des gespeicherten Hashs (ohne die Version der Zerlegung).
pub(crate) fn content_hash(stored: &str) -> &str {
    stored.split_once(':').map_or(stored, |(_, hash)| hash)
}

/// Ein Bestand, der nicht ausgeblendet wird (unverändert, aber aus einer früheren Zerlegung),
/// kann Text enthalten, den die heutige auslässt. Der Bericht sagt das (`B-614`).
fn note_kept(reason: &mut String, previous: Option<&DocKey>, stale: Option<&DocKey>) {
    if previous.is_some() && stale.is_none() {
        reason.push_str("; Stand einer früheren Zerlegung bleibt suchbar");
    }
}

/// Listet die Dateien unter `root` in stabiler Reihenfolge auf.
fn list(root: &Path, data_dir: &Path) -> Result<Listing, ContextraError> {
    let root = std::fs::canonicalize(root)
        .map_err(|e| ContextraError::InvalidInput(format!("{}: {e}", root.display()).into()))?;
    let data_dir = std::fs::canonicalize(data_dir)?;
    let mut listing = Listing {
        root: root.clone(),
        files: Vec::new(),
        unreadable: Vec::new(),
    };
    if root.is_file() {
        listing.files.push(root);
        return Ok(listing);
    }
    let mut open = vec![root];
    while let Some(dir) = open.pop() {
        if dir == data_dir {
            continue;
        }
        let entries = match std::fs::read_dir(&dir).and_then(Iterator::collect::<Result<Vec<_>, _>>)
        {
            Ok(entries) => entries,
            Err(e) => {
                listing.unreadable.push(skipped(&dir, &e.to_string()));
                continue;
            }
        };
        for entry in entries {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => open.push(entry.path()),
                Ok(kind) if kind.is_file() => listing.files.push(entry.path()),
                // Symbolische Verweise und Sonderdateien: Schleifen und Ausbruch vermeiden.
                Ok(_) => {}
                Err(e) => listing
                    .unreadable
                    .push(skipped(&entry.path(), &e.to_string())),
            }
        }
    }
    listing.files.sort();
    Ok(listing)
}

enum ReadError {
    TooLarge(u64),
    Io(std::io::Error),
}

fn read_limited(path: &Path) -> Result<Vec<u8>, ReadError> {
    use std::io::Read;
    let limit = IngestLimits::default().max_document_bytes;
    let file = std::fs::File::open(path).map_err(ReadError::Io)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(ReadError::Io)?;
    if bytes.len() as u64 > limit {
        return Err(ReadError::TooLarge(limit));
    }
    Ok(bytes)
}

fn extract(
    registry: &ExtractorRegistry,
    path: &Path,
    bytes: &[u8],
) -> Result<Extracted, Rejection> {
    let filename = path.file_name().and_then(|n| n.to_str());
    let hints = DetectHints {
        filename,
        mime: None,
    };
    let format = detect(bytes, &hints)?.format;
    let mime = match format {
        FormatId::Txt => "text/plain",
        FormatId::Markdown => "text/markdown",
        FormatId::Pdf => "application/pdf",
        FormatId::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        FormatId::Rtf => "application/rtf",
        FormatId::Tex => "application/x-tex",
        FormatId::Rst => "text/x-rst",
        FormatId::AsciiDoc => "text/asciidoc",
        FormatId::Eml => "message/rfc822",
        FormatId::Mbox => "application/mbox",
        _ => {
            return Err(Rejection {
                reason: "Dateityp wird nicht unterstützt".to_string(),
                parser_missing: true,
            })
        }
    };
    let limits = IngestLimits::default();
    let policy = ExtractPolicy::default();
    let budget = ResourceBudget::new(limits.clone());
    let context = ExtractContext {
        limits: &limits,
        policy: &policy,
        budget: &budget,
        registry,
        filename,
    };
    let ir = registry.extract(format, bytes, &context)?;
    let sections = sections(&ir);
    if sections.len() > MAX_SECTIONS_PER_DOCUMENT {
        return Err(Rejection {
            reason: format!("mehr als {MAX_SECTIONS_PER_DOCUMENT} Abschnitte"),
            parser_missing: false,
        });
    }
    let warnings = ir
        .warnings
        .iter()
        .map(|w| format!("{:?}: {}", w.code, w.detail))
        .collect();
    Ok(Extracted {
        sections,
        mime,
        warnings,
    })
}

/// Schlüssel für eine neu aufgenommene Quelle (`D-229` Nr. 2): In einem Store mit
/// `SEALED_SINCE_GENESIS` steht statt der URI ihr MAC unter dem Installationsschlüssel, sonst
/// läge sie trotz versiegeltem Manifest im Katalog. Bestandsstores behalten ihre Schlüssel.
pub(crate) fn doc_key_for(col: &CollectionHandle, uri: &str) -> Result<DocKey, ContextraError> {
    match col.derive_uri_doc_key(uri)? {
        Some(key) => Ok(key),
        None => doc_key(uri),
    }
}

/// Die URI selbst (über [`MAX_KEY_BYTES`] ihr Hash) als Schlüssel.
pub(crate) fn doc_key(uri: &str) -> Result<DocKey, ContextraError> {
    if uri.len() <= MAX_KEY_BYTES {
        DocKey::try_new(uri.as_bytes().to_vec())
    } else {
        DocKey::try_new(blake3::hash(uri.as_bytes()).to_hex().as_bytes().to_vec())
    }
}

pub(crate) async fn stored_hash(
    col: &CollectionHandle,
    key: &DocKey,
    labels: Option<&BTreeSet<String>>,
) -> Result<Option<String>, ContextraError> {
    // Wartung: liest mit den Labels des Dokuments selbst (`D-232`).
    let mut principal = Principal::for_tenant(col.tenant());
    principal.labels = labels
        .into_iter()
        .flatten()
        .map(|l| l.as_str().into())
        .collect();
    // Auch als verdächtig markierte Abschnitte zählen zum Dokument.
    let opts = ScopeOpts {
        exclude_tainted: false,
    };
    let document = col.get(key, &principal, opts).await?;
    Ok(document
        .chunks
        .first()
        .and_then(|c| match c.metadata.get(HASH_KEY) {
            Some(MetadataScalar::Str(hash)) => Some(hash.clone()),
            _ => None,
        }))
}

/// Labels beschränkter Dokumente je Inhalts-Hash. Gesperrte (Legal Hold) sind nicht lesbar
/// und fehlen.
async fn labels_by_content(
    col: &CollectionHandle,
    restricted: &[(DocKey, BTreeSet<String>)],
) -> Result<BTreeMap<String, BTreeSet<String>>, ContextraError> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (key, labels) in restricted {
        match stored_hash(col, key, Some(labels)).await {
            Ok(Some(hash)) => map
                .entry(content_hash(&hash).to_string())
                .or_default()
                .extend(labels.iter().cloned()),
            Ok(None) | Err(ContextraError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(map)
}

async fn document(
    col: &CollectionHandle,
    provider: &ProviderStatus,
    doc_key: DocKey,
    uri: String,
    extracted: Extracted,
    hash: &str,
) -> Result<DocumentWrite, String> {
    let mut vectors = Vec::new();
    let mut fingerprint = Vec::new();
    if let Some((embedder, bound)) = provider.ready().filter(|_| col.dimension() > 0) {
        let texts: Vec<&str> = extracted.sections.iter().map(|s| s.text.as_str()).collect();
        for part in texts.chunks(EMBED_BATCH) {
            vectors.extend(
                embedder
                    .embed_batch(part)
                    .await
                    .map_err(|e| format!("Embedding fehlgeschlagen: {e}"))?,
            );
        }
        if vectors.len() != texts.len() {
            return Err(format!(
                "Embedding-Provider lieferte {} statt {} Vektoren",
                vectors.len(),
                texts.len()
            ));
        }
        fingerprint = bound.to_vec();
    }
    let mut vectors = vectors.into_iter();
    let mut pages = 1;
    let mut chunks = Vec::with_capacity(extracted.sections.len());
    for (index, section) in (0u32..).zip(extracted.sections) {
        let mut metadata =
            BTreeMap::from([(HASH_KEY.to_string(), MetadataScalar::Str(hash.into()))]);
        if let Some(page) = section.page {
            metadata.insert(PAGE_KEY.to_string(), MetadataScalar::Int(i64::from(page)));
            pages = pages.max(page);
        }
        chunks.push(IngestChunk {
            chunk_index: index,
            section_id: section.heading_path.join(" > "),
            text: section.text,
            vector: vectors.next(),
            metadata,
            flags: RecordFlags::new(false, 0),
        });
    }
    Ok(DocumentWrite {
        collection: col.name().clone(),
        doc_key,
        chunks,
        source: ManifestSource {
            uri,
            mime: extracted.mime.to_string(),
            pages,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: fingerprint,
        ingested_at_ms: 0,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests;
