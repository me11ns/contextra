//! Zuordnung Quelle → Dokumentschlüssel für Löschen, Prüfen und Legal Hold. Alle Wege der
//! Fassade gehen durch diese Datei, damit sie dieselben Dokumente treffen.

use std::collections::{BTreeMap, BTreeSet};

use contextra_engine::{CollectionHandle, ErasureEvidence, Principal};
use contextra_types::{ContextraError, DocKey};

/// Schema der Quellen-URI für Dokumente, deren Schlüssel der Aufrufer selbst wählt (MCP).
const MCP_SCHEME: &str = "mcp://";

/// Quellen-URI eines MCP-Dokuments mit der Id `id`; der Dokumentschlüssel ist `id` selbst.
/// Einzige Stelle dieser Zuordnung: Löschen, Prüfen und Legal Hold lösen sie zurück auf.
#[must_use]
pub fn mcp_source_uri(id: &str) -> String {
    format!("{MCP_SCHEME}{id}")
}

/// Der Schlüssel hinter einer [`mcp_source_uri`], sofern er nicht nachweislich zu einer
/// anderen Quelle gehört. Ohne bekannte Quelle (nach dem Purge, oder ausgeblendet und neu
/// gestartet) gilt die Zuordnung des Schemas (`B-776`).
async fn mcp_key(col: &CollectionHandle, source: &str) -> Result<Option<DocKey>, ContextraError> {
    let Some(id) = source.strip_prefix(MCP_SCHEME).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let key = DocKey::try_new(id.as_bytes().to_vec())?;
    let stored = col.stored_source_uri(&key).await?;
    Ok(stored.is_none_or(|uri| uri == source).then_some(key))
}

/// Schlüssel, die sich aus `source` ergeben: aus Pfad und Quelle abgeleitet sowie beide selbst
/// als gewählter Schlüssel (`upsert` mit eigenem `DocKey`, `B-763`, `B-1011`), dazu der
/// Schlüssel hinter einer [`mcp_source_uri`]. Der aus dem Pfad abgeleitete steht vorn. Löschen und Prüfen verwenden dieselbe Liste.
async fn key_candidates(
    col: &CollectionHandle,
    source: &str,
    path: &str,
) -> Result<Vec<DocKey>, ContextraError> {
    let mut keys = vec![crate::ingest::doc_key_for(col, path)?];
    for key in [
        crate::ingest::doc_key_for(col, source)?,
        crate::ingest::doc_key(path)?,
        crate::ingest::doc_key(source)?,
    ] {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    if let Some(key) = mcp_key(col, source).await? {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Alle Schlüssel, unter denen `source` liegen kann: [`key_candidates`] und jedes lebende
/// Dokument mit dieser URI.
pub(crate) async fn candidates(
    col: &CollectionHandle,
    source: &str,
) -> Result<Vec<DocKey>, ContextraError> {
    let path = absolute_path(source).await?;
    let mut keys: BTreeSet<DocKey> = key_candidates(col, source, &path)
        .await?
        .into_iter()
        .collect();
    let principal = Principal::for_tenant(col.tenant());
    keys.extend(
        col.sources(&principal)?
            .into_iter()
            .filter(|(_, s)| s.uri == source || s.uri == path)
            .map(|(key, _)| key),
    );
    Ok(keys.into_iter().collect())
}

/// Aufgelöster Pfad zu `source`, ersatzweise nur absolut.
async fn absolute_path(source: &str) -> Result<String, ContextraError> {
    let owned = source.to_string();
    let path = crate::ingest::blocking(move || {
        std::fs::canonicalize(&owned).or_else(|_| std::path::absolute(&owned))
    })
    .await??;
    Ok(path.to_str().unwrap_or(source).to_string())
}

/// Lebende Dokumente je Quellen-URI. Einmal je Auftrag gelesen, nicht je Quelle.
pub(crate) fn keys_by_uri(
    col: &CollectionHandle,
) -> Result<BTreeMap<String, Vec<DocKey>>, ContextraError> {
    let principal = Principal::for_tenant(col.tenant());
    let mut by_uri: BTreeMap<String, Vec<DocKey>> = BTreeMap::new();
    for (key, source) in col.sources(&principal)? {
        by_uri.entry(source.uri).or_default().push(key);
    }
    Ok(by_uri)
}

/// Schlüssel **aller** Dokumente einer Quelle (`B-778`). Mit `hidden` (physisches Löschen und
/// Vorschau) zählen auch ausgeblendete, gesperrte und unbelegt gelöschte Kandidaten (`B-1011`);
/// ohne nur, wenn nichts Lebendes da ist. Nie leer: Eine unbekannte Quelle ergibt den
/// abgeleiteten Schlüssel und damit `NotFound`.
pub(crate) async fn resolve(
    col: &CollectionHandle,
    by_uri: &BTreeMap<String, Vec<DocKey>>,
    source: &str,
    hidden: bool,
) -> Result<Vec<DocKey>, ContextraError> {
    let path = absolute_path(source).await?;
    let candidates = key_candidates(col, source, &path).await?;
    let (mut keys, mut stored, mut receipted) = (Vec::new(), Vec::new(), Vec::new());
    // Die Löschauskunft des Kerns statt `get`: Sie sieht auch Dokumente mit ACL-Label und
    // ganz als verdächtig markierte (`B-773`).
    for key in &candidates {
        match col.erasure_evidence(key).await? {
            ErasureEvidence::Active => keys.push(key.clone()),
            ErasureEvidence::Unknown => {}
            ErasureEvidence::Purged { .. } => receipted.push(key.clone()),
            _ => stored.push(key.clone()),
        }
    }
    for uri in [source, path.as_str()] {
        for key in by_uri.get(uri).into_iter().flatten() {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
    }
    if hidden || keys.is_empty() {
        stored.retain(|key| !keys.contains(key));
        keys.append(&mut stored);
    }
    if keys.is_empty() {
        keys = receipted;
    }
    if keys.is_empty() {
        keys.extend(candidates.into_iter().next());
    }
    Ok(keys)
}
