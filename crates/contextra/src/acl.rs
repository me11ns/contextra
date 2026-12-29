//! ACL-Labels an der Fassade (`D-232`): Der Host gibt der Instanz ihre Leserechte; neue
//! Dokumente bekommen Labels beim Einlesen.
//!
//! Das ist eine Lesefilterung in einem Prozess, der dem Host vertraut, keine
//! Authentifizierung und keine Verschlüsselung je Label.

use std::collections::BTreeSet;
use std::path::Path;

use contextra_engine::{CollectionHandle, Principal, MAX_ACL_LABELS};
use contextra_types::{CollectionName, ContextraError};

use crate::{Contextra, IngestReport};

/// Der Aufrufer dieser Instanz: Mandant und die Labels aus
/// [`crate::ContextraBuilder::with_acl_labels`]. Damit lesen alle Wege der Fassade.
#[must_use]
pub fn principal(db: &Contextra) -> Principal {
    let mut principal = Principal::for_tenant(db.tenant);
    principal.labels.clone_from(&db.acl_labels);
    principal
}

/// Ein `Principal` mit allen Labels der Collection, **nur für Wartung** (etwa das Nachholen
/// von Embeddings), die auch beschränkte Dokumente erfassen muss. Nie für Antworten an
/// Aufrufer verwenden.
///
/// # Errors
/// Wie [`CollectionHandle::source_keys`].
pub fn maintenance_principal(col: &CollectionHandle) -> Result<Principal, ContextraError> {
    let mut principal = Principal::for_tenant(col.tenant());
    for (_, _, labels) in col.source_keys()? {
        principal
            .labels
            .extend(labels.into_iter().map(String::into_boxed_str));
    }
    Ok(principal)
}

/// Wie [`Contextra::ingest_path`], gibt aber allen Dokumenten unter `root` genau diese
/// Labels, auch unveränderten. Eine leere Menge gibt sie ausdrücklich frei.
///
/// Ein beschränktes Verzeichnis ist **stets** so einzulesen: `ingest_path` behält die Labels
/// vorhandener Dokumente und vererbt sie an neue mit unverändertem Inhalt (umbenannt,
/// kopiert). Geänderte neue Dateien und nach einer Abweisung wieder aufgenommene legt es
/// unbeschränkt an.
///
/// # Errors
/// `InvalidInput` bei leeren oder mehr als [`MAX_ACL_LABELS`] Labels, sonst wie
/// [`Contextra::ingest_path`].
pub async fn ingest_path_with_labels(
    db: &Contextra,
    collection: &CollectionName,
    root: impl AsRef<Path>,
    labels: BTreeSet<Box<str>>,
) -> Result<IngestReport, ContextraError> {
    // Vorab: Ein Fehler erst je Datei blendete deren alten Stand aus.
    if labels.len() > MAX_ACL_LABELS || labels.iter().any(|l| l.trim().is_empty()) {
        return Err(ContextraError::InvalidInput(
            format!("höchstens {MAX_ACL_LABELS} nichtleere ACL-Labels").into(),
        ));
    }
    crate::ingest::into_collection(db, collection, root.as_ref(), Some(&labels)).await
}
