//! # Modul: sync
//!
//! **Zweck:** Abgleich einer eingehängten Dateifreigabe (`B-1204`, `D-243` Nr. 4,
//! `INV-SYNC-1`): neu, geändert, umbenannt, gelöscht und Rechte geändert.
//!
//! **Kein Ausfall ist ein Löschsignal.** Gelöscht wird nur, wenn die Wurzel die Markierung
//! [`SHARE_MARKER`] vor und nach dem Auflisten trägt, die Datei nachweislich fehlt und die
//! Zahl der Löschungen unauffällig oder ausdrücklich bestätigt ist. Ein leerer Einhängepunkt
//! trägt die Markierung nicht.
//!
//! **Rechte zuerst.** Entzogene Labels wirken vor allem anderen, ohne die Freigabe zu lesen.
//! Neue Labels kommen erst hinzu, wenn die Datei in diesem Lauf gelesen wurde.
//!
//! Der Fortschritt steht im Store selbst: Jede Datei ist ein Commit mit ihrem Inhalts-Hash.
//! Ein abgebrochener Lauf wird durch den nächsten fortgesetzt.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use contextra_engine::{CollectionHandle, DerivedPolicy, EraseStage, MAX_ERASE_BATCH_DOCS};
use contextra_types::{CollectionName, ContextraError, DocKey, ErasureReason, ErrorClass};

use crate::ingest::{self, blocking, Deferred};
use crate::{Contextra, EraseSelection, SourceEraseOptions};

/// Datei in der Wurzel der Freigabe, ohne die nichts aufgenommen und nichts gelöscht wird.
pub const SHARE_MARKER: &str = ".contextra-quelle";

/// Label für Dokumente, die niemand sehen darf: Die Zuordnung nennt sie nicht mehr oder ihre
/// alten und neuen Rechte haben nichts gemeinsam. Ein leeres Label-Set gäbe sie frei.
/// Niemand darf dieses Label als Leserecht führen.
pub const BLOCKED_LABEL: &str = "contextra:gesperrt";

/// Bis zu dieser Zahl von Löschungen greift der Anteil nicht.
const SMALL_REMOVALS: usize = 5;

/// Auftrag für [`sync_share`].
pub struct ShareSync<'a> {
    /// Wurzel der eingehängten Freigabe.
    pub root: &'a Path,
    /// Labels einer Datei nach ihrem Pfad relativ zur Wurzel; `None`: nicht zugeordnet.
    pub labels_for: &'a (dyn Fn(&Path) -> Option<BTreeSet<String>> + Send + Sync),
    /// Mehr Löschungen je Lauf verlangen eine Bestätigung.
    pub max_removals: usize,
    /// Ein größerer Anteil des Bestands (ab sechs Löschungen) verlangt eine Bestätigung.
    pub max_removal_percent: u8,
    /// Vom Betreiber bestätigte Kennung aus [`PendingRemovals::token`].
    pub confirmed: Option<&'a str>,
    /// Wird zwischen zwei Dateien geprüft; `true` beendet den Lauf ohne Löschung.
    pub stop: &'a AtomicBool,
}

/// Löschungen, die auf eine Bestätigung warten. Die Dokumente bleiben bis dahin sichtbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemovals {
    /// Zahl der betroffenen Dokumente.
    pub count: usize,
    /// Kennung genau dieser Menge; eine andere Menge hat eine andere.
    pub token: String,
}

/// Ergebnis eines Laufs. Enthält weder Pfade noch Inhalte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SyncReport {
    /// Die Freigabe war erreichbar und trug die Markierung.
    pub available: bool,
    /// Vorzeitig beendet.
    pub aborted: bool,
    /// Neu aufgenommen.
    pub added: u32,
    /// Inhalt oder Rechte ersetzt.
    pub updated: u32,
    /// Unverändert.
    pub unchanged: u32,
    /// Rechte vorab enger gefasst.
    pub restricted: u32,
    /// Physisch gelöscht und belegt (`Purged`).
    pub removed: u32,
    /// Gelöscht, aber nicht belegt. Nach einem Umbenennen ist das der Regelfall: Derselbe
    /// Text steht unter dem neuen Pfad, eine Suche auf der Platte sagt dann nichts.
    pub unproven: u32,
    /// Unter Legal Hold zurückgehalten.
    pub held: u32,
    /// Davon Löschungen alter Pfade umbenannter Dateien.
    pub moved: u32,
    /// Ohne Rechtezuordnung abgewiesen.
    pub unmapped: u32,
    /// Fehlschläge einzelner Dateien oder Dokumente.
    pub failed: u32,
    /// Fehlerklasse des ersten Fehlschlags beim Ändern der Rechte oder beim Löschen.
    pub error_class: Option<ErrorClass>,
    /// Nicht lesbare Verzeichnisse; darunter wird nichts gelöscht.
    pub unreadable: u32,
    /// Fehlende Einträge, die nicht nachweislich gelöscht sind; sie bleiben.
    pub unclear: u32,
    /// Wartende Löschungen.
    pub pending: Option<PendingRemovals>,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Ersetzt eine Datei dauerhaft (Stand und Bestätigung eines Abgleichs): erst vollständig
/// daneben, dann umbenennen, dann das Verzeichnis sichern. Blockiert.
///
/// # Errors
/// Fehler des Betriebssystems; dann steht die alte oder die neue Fassung ganz da.
pub fn replace_file_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    let tmp = PathBuf::from(name);
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    contextra_sys::durable::sync_file_all(&file)?;
    std::fs::rename(&tmp, path)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    contextra_sys::sync_dir(parent.unwrap_or(Path::new(".")))?;
    Ok(())
}

/// Zählt einen Fehlschlag; die Klasse steht im Bericht, die Meldung kann Pfade enthalten.
fn fail(report: &mut SyncReport, error: &ContextraError) {
    report.failed = report.failed.saturating_add(1);
    report.error_class.get_or_insert(error.class());
}

/// Gleicht `collection` mit der Freigabe ab. Die Collection wird bei Bedarf angelegt.
///
/// # Errors
/// Store-Fehler. Eine nicht erreichbare Freigabe ist kein Fehler, sondern
/// `available = false`; enger gefasste Rechte gelten dann trotzdem.
pub async fn sync_share(
    db: &Contextra,
    collection: &CollectionName,
    request: ShareSync<'_>,
) -> Result<SyncReport, ContextraError> {
    let configured = request.root.to_path_buf();
    // Fehlt die Wurzel selbst, gilt der genannte Pfad: Er trägt die Rechte-Zuordnung.
    let root = blocking(move || std::fs::canonicalize(&configured).unwrap_or(configured)).await?;
    let mut report = SyncReport::default();
    match db.collection(collection).await {
        Ok(col) => restrict(&col, &root, &request, &mut report).await?,
        Err(ContextraError::NotFound(_)) => {}
        Err(e) => return Err(e),
    }
    if !is_share(&root).await? {
        return Ok(report);
    }

    let col = ingest::collection_for_ingest(db, collection).await?;
    let mut deferred = Deferred {
        labels_for: request.labels_for,
        stop: request.stop,
        known: 0,
        missing: Vec::new(),
        stale: Vec::new(),
        added: Vec::new(),
        unmapped: 0,
        failed: 0,
        unreadable: 0,
        aborted: false,
    };
    let ingested = ingest::run(
        &col,
        &db.provider,
        &db.data_dir,
        &root,
        None,
        Some(&mut deferred),
    )
    .await?;
    report.added = ingested.added;
    report.updated = ingested.updated;
    report.unchanged = ingested.unchanged;
    report.unmapped = deferred.unmapped;
    report.failed = report.failed.saturating_add(deferred.failed);
    report.unreadable = count(deferred.unreadable);
    report.aborted = deferred.aborted;
    if deferred.aborted {
        report.available = true;
        return Ok(report);
    }
    // Fiel die Freigabe während des Laufs aus, sagt die Auflistung nichts.
    if !is_share(&root).await? {
        return Ok(report);
    }
    report.available = true;
    remove(db, collection, &col, &request, deferred, &mut report).await?;
    Ok(report)
}

/// Verzeichnis mit der Markierung als gewöhnlicher Datei.
async fn is_share(root: &Path) -> Result<bool, ContextraError> {
    let marker = root.join(SHARE_MARKER);
    blocking(move || std::fs::symlink_metadata(marker).is_ok_and(|m| m.is_file())).await
}

/// Entzieht Labels, die die Zuordnung nicht mehr nennt; gibt nie welche hinzu.
async fn restrict(
    col: &CollectionHandle,
    root: &Path,
    request: &ShareSync<'_>,
    report: &mut SyncReport,
) -> Result<(), ContextraError> {
    for (key, source, old) in col.source_keys()? {
        if request.stop.load(Ordering::Acquire) {
            report.aborted = true;
            break;
        }
        let Ok(relative) = Path::new(&source.uri).strip_prefix(root) else {
            continue;
        };
        let new: BTreeSet<String> = match (request.labels_for)(relative) {
            // Bisher unbeschriftet: Jedes Label engt ein.
            Some(wanted) if old.is_empty() => wanted,
            Some(wanted) => old.intersection(&wanted).cloned().collect(),
            None => BTreeSet::new(),
        };
        let new = if new.is_empty() {
            BTreeSet::from([BLOCKED_LABEL.to_string()])
        } else {
            new
        };
        if new == old {
            continue;
        }
        match col.set_acl_labels(&key, new).await {
            Ok(changed) => report.restricted += u32::from(changed),
            // Gesperrt (Hold mit verlangter Löschung): Es ist für niemanden mehr lesbar und wird
            // nach dem Hold gelöscht.
            Err(ContextraError::NotFound(_)) => {}
            // Die übrigen Entzüge dürfen nicht an einem Dokument scheitern.
            Err(e) => fail(report, &e),
        }
    }
    Ok(())
}

/// Entscheidet über die vorgemerkten Löschungen und führt die zulässigen aus.
async fn remove(
    db: &Contextra,
    collection: &CollectionName,
    col: &CollectionHandle,
    request: &ShareSync<'_>,
    deferred: Deferred<'_>,
    report: &mut SyncReport,
) -> Result<(), ContextraError> {
    // Nur was nachweislich fehlt: Jeder andere Fehler (`EIO`, `ESTALE`, Recht) behält.
    let missing = deferred.missing;
    let (gone, unclear) = blocking(move || {
        let (gone, kept): (Vec<_>, Vec<_>) = missing.into_iter().partition(|(uri, _)| {
            std::fs::symlink_metadata(PathBuf::from(uri))
                .is_err_and(|e| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory))
        });
        (gone, kept.len())
    })
    .await?;
    report.unclear = count(unclear);

    // Umbenannt: Derselbe Inhalt kam in diesem Lauf neu hinzu. Die alte Stelle geht ohne
    // Bestätigung, je neuem Dokument höchstens eine.
    let mut added: BTreeMap<String, usize> = BTreeMap::new();
    for hash in deferred.added {
        *added.entry(hash).or_default() += 1;
    }
    let (mut moved, mut lost) = (Vec::new(), Vec::new());
    for (_, keys) in gone {
        let mut renamed = !keys.is_empty();
        for key in &keys {
            renamed &= take_added(col, key, &mut added, report).await?;
        }
        if renamed {
            moved.extend(keys);
        } else {
            lost.extend(keys);
        }
    }
    report.moved = count(moved.len());
    lost.extend(deferred.stale);
    lost.sort();
    lost.dedup();

    // Dokumente gegen lebende Quellen: Mehrere Dokumente je Quelle verschärfen nur.
    let affected = lost.len();
    let unusual = affected > 0
        && (affected > request.max_removals
            || affected >= deferred.known
            || (affected > SMALL_REMOVALS
                && affected.saturating_mul(100)
                    > deferred
                        .known
                        .saturating_mul(usize::from(request.max_removal_percent))));
    let mut erase = moved;
    if unusual {
        let token = token(&lost);
        if request.confirmed == Some(token.as_str()) {
            erase.extend(lost);
        } else {
            report.pending = Some(PendingRemovals {
                count: lost.len(),
                token,
            });
        }
    } else {
        erase.extend(lost);
    }

    for part in erase.chunks(MAX_ERASE_BATCH_DOCS) {
        let options = SourceEraseOptions {
            reason: ErasureReason::OperatorAction,
            derived: DerivedPolicy::Cascade,
            ..SourceEraseOptions::default()
        };
        let batch = db
            .erase_batch(
                collection,
                EraseSelection::Documents(part.to_vec()),
                options,
            )
            .await?;
        for entry in batch.sources {
            match (entry.outcome, entry.detail.map(|d| d.stage)) {
                (Ok(_), Some(EraseStage::Purged)) => report.removed += 1,
                (Ok(_), Some(EraseStage::Restricted)) => report.held += 1,
                (Ok(_), _) => report.unproven += 1,
                (Err(ContextraError::NotFound(_)), _) => {}
                (Err(e), _) => fail(report, &e),
            }
        }
    }
    Ok(())
}

/// `true`, wenn der Inhalt von `key` unter den neuen Dokumenten ist; verbraucht einen Treffer.
async fn take_added(
    col: &CollectionHandle,
    key: &DocKey,
    added: &mut BTreeMap<String, usize>,
    report: &mut SyncReport,
) -> Result<bool, ContextraError> {
    let labels = col.stored_acl_labels(key).await?;
    let hash = match ingest::stored_hash(col, key, labels.as_ref()).await {
        Ok(hash) => hash,
        // Gesperrt: kein Beleg für eine Umbenennung, die Löschung zählt mit.
        Err(ContextraError::NotFound(_)) => None,
        Err(e) => {
            fail(report, &e);
            None
        }
    };
    let Some(left) = hash.and_then(|h| added.get_mut(ingest::content_hash(&h))) else {
        return Ok(false);
    };
    let free = *left > 0;
    *left = left.saturating_sub(1);
    Ok(free)
}

/// Kennung genau dieser Menge von Dokumenten.
fn token(keys: &[DocKey]) -> String {
    let mut hasher = blake3::Hasher::new();
    for key in keys {
        let bytes = key.as_bytes();
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().to_hex().as_str().to_string()
}
