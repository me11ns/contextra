//! # Modul: ops
//!
//! **Zweck:** Die lesenden Vorgänge hinter allen Oberflächen. REST (`api.rs`) und MCP (`mcp.rs`)
//! rufen dieselben Funktionen; Rechte, Grenzen und Fehlertexte sind damit je Weg gleich
//! (`D-243` Nr. 2 und 3). Außerhalb der Rechte antwortet jeder Vorgang wie bei etwas, das es
//! nicht gibt (`INV-ACL-1`). Suchtexte und Inhalte stehen in keinem Protokoll.

use std::time::Duration;

use axum::http::StatusCode;
use contextra::{
    CollectionHandle, CollectionName, ContextraError, DocKey, Principal, RecallOptions, ScopeOpts,
    SearchBudget, TokioDeadlineTimer,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::App;
use crate::auth::Identity;
use crate::schedule::Store;

const DEFAULT_K: usize = 10;
const DEFAULT_BUDGET_TOKENS: usize = 4096;
const DEFAULT_CANDIDATES: usize = 50;

/// Abgewiesener Vorgang, unabhängig vom Weg, auf dem er kam.
#[derive(Debug)]
pub(crate) struct Fail {
    pub(crate) status: StatusCode,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl Fail {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    fn not_found(message: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }
}

/// Dieselbe Antwort für „gibt es nicht“ und „außerhalb der Rechte“.
fn unknown_collection() -> Fail {
    Fail::not_found("Collection unbekannt")
}

/// Wie [`unknown_collection`]; beim Einzelabruf auch für die Collection, damit nicht erkennbar
/// ist, woran es liegt.
fn unknown_document() -> Fail {
    Fail::not_found("Dokument unbekannt")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchRequest {
    /// Entfällt, wenn der Aufrufer genau einen Store sieht.
    store: Option<String>,
    collection: String,
    query: String,
    k: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContextRequest {
    store: Option<String>,
    collection: String,
    query: String,
    /// Obergrenze des gepackten Kontexts in geschätzten Tokens.
    budget_tokens: Option<usize>,
    /// Kandidaten, aus denen gepackt wird.
    k: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CollectionsRequest {
    pub(crate) store: Option<String>,
    /// Name der letzten Collection der vorigen Seite.
    after: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentsRequest {
    pub(crate) store: Option<String>,
    pub(crate) collection: String,
    /// `doc_key` des letzten Dokuments der vorigen Seite.
    pub(crate) after: Option<String>,
    pub(crate) limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentRequest {
    pub(crate) store: Option<String>,
    pub(crate) collection: String,
    pub(crate) doc_key: String,
    /// Erster Abschnitt (Zählung der sichtbaren Abschnitte ab 0).
    pub(crate) offset: Option<usize>,
}

/// Liest Argumente; der Grund der Ablehnung geht nur an den Aufrufer.
pub(crate) fn arguments<T: DeserializeOwned>(value: Value) -> Result<T, Fail> {
    serde_json::from_value(value).map_err(|e| Fail::bad_request(e.to_string()))
}

#[derive(Serialize)]
struct SearchReply {
    hits: Vec<Hit>,
    degraded: bool,
    degraded_signals: Vec<String>,
    deadline_hit: bool,
}

#[derive(Serialize)]
struct Hit {
    doc_key: String,
    chunk_index: u32,
    text: String,
    score: f64,
    source: String,
    page: Option<u32>,
    section_id: String,
    tainted: bool,
}

#[derive(Serialize)]
struct ContextReply {
    context: String,
    citations: Vec<Citation>,
    used_tokens: usize,
    omitted: usize,
    degraded: bool,
    degraded_signals: Vec<String>,
    deadline_hit: bool,
}

/// Fundstelle zu einem Block des Kontexts.
#[derive(Serialize)]
struct Citation {
    handle: String,
    doc_key: String,
    chunk_index: u32,
    source: String,
    page: Option<u32>,
    section: Vec<String>,
    score: f64,
    tainted: bool,
}

/// Begrenzt die Antwort; eine zu große wird abgewiesen, nie still gekürzt.
fn reply<T: Serialize>(app: &App, value: &T) -> Result<Value, Fail> {
    let internal = |_| {
        Fail::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Antwort nicht darstellbar",
        )
    };
    let bytes = serde_json::to_vec(value).map_err(internal)?.len();
    if bytes > app.limits.max_response_bytes {
        return Err(Fail::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "response_too_large",
            format!(
                "Antwort größer als {} Byte; weniger anfordern",
                app.limits.max_response_bytes
            ),
        ));
    }
    serde_json::to_value(value).map_err(internal)
}

/// Stores ohne Leserecht gibt es für diesen Aufrufer nicht.
fn store<'a>(app: &'a App, identity: &Identity, name: Option<&str>) -> Result<&'a Store, Fail> {
    if !identity.may_search() {
        return Err(Fail::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Kein Leserecht",
        ));
    }
    let mut visible = app.stores.iter().filter(|s| identity.sees_store(&s.name));
    let store = match name {
        Some(name) => visible.find(|s| s.name == name),
        None => {
            let first = visible.next();
            if visible.next().is_some() {
                return Err(Fail::bad_request(
                    "'store' angeben: Es stehen mehrere zur Wahl",
                ));
            }
            first
        }
    };
    store.ok_or_else(|| Fail::not_found("Store unbekannt"))
}

/// Die einzige Stelle, an der aus Rechten ein `Principal` wird. `None`: außerhalb des Bereichs.
fn principal(
    app: &App,
    identity: &Identity,
    store: &Store,
    collection: &CollectionName,
) -> Option<Principal> {
    let view = identity.view(&store.name, collection.as_str(), &app.access)?;
    let mut principal = Principal::for_tenant(store.db.tenant());
    principal.require_label = !view.unlabeled;
    principal.labels = view.labels;
    Some(principal)
}

fn collection_name(name: String) -> Result<CollectionName, Fail> {
    CollectionName::try_new(name)
        .map_err(|_| Fail::bad_request("'collection' ist kein gültiger Name"))
}

fn check_query(app: &App, query: &str) -> Result<(), Fail> {
    if query.trim().is_empty() || query.len() > app.limits.max_query_bytes {
        return Err(Fail::bad_request(format!(
            "'query': 1 bis {} Byte",
            app.limits.max_query_bytes
        )));
    }
    Ok(())
}

/// `value` zwischen 1 und `max`, ohne Angabe `default` (höchstens `max`).
fn bounded(name: &str, value: Option<usize>, default: usize, max: usize) -> Result<usize, Fail> {
    let value = value.unwrap_or(default.min(max));
    if value == 0 || value > max {
        return Err(Fail::bad_request(format!("'{name}': 1 bis {max}")));
    }
    Ok(value)
}

/// Fehler der Engine; `missing` ist die Antwort für „nicht gefunden“.
fn engine(store: &Store, error: ContextraError, missing: Fail) -> Fail {
    match error {
        ContextraError::NotFound(_) => missing,
        ContextraError::InvalidInput(why) => Fail::bad_request(why.to_string()),
        e => {
            tracing::error!(store = %store.name, error = %e, "Lesen gescheitert");
            Fail::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("Lesen gescheitert (Klasse {:?})", e.class()),
            )
        }
    }
}

/// Bricht die Rechenphasen ab, wenn die Anfrage verworfen wird.
struct CancelOnDrop(SearchBudget);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Früher als die harte Grenze, damit ein Teilergebnis noch ankommt.
fn budget(app: &App) -> CancelOnDrop {
    let timeout = app.limits.request_timeout();
    let reserve = (timeout / 10).min(Duration::from_millis(200));
    CancelOnDrop(SearchBudget::new(
        app.clock.monotonic_nanos(),
        timeout - reserve,
    ))
}

// Leer hieße in beiden Fällen „nichts vorhanden“, obwohl niemand nachgesehen hat.
fn rebuilding() -> Fail {
    Fail::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "index_rebuilding",
        "Die Zugriffssichten werden noch aufgebaut",
    )
}

fn unknown_result() -> Fail {
    Fail::new(
        StatusCode::GATEWAY_TIMEOUT,
        "timeout",
        "Zeitgrenze erreicht, Ergebnis unbekannt",
    )
}

fn signals<T: std::fmt::Debug>(signals: impl IntoIterator<Item = T>) -> Vec<String> {
    signals.into_iter().map(|s| format!("{s:?}")).collect()
}

pub(crate) async fn search(
    app: &App,
    identity: &Identity,
    request: SearchRequest,
) -> Result<Value, Fail> {
    let store = store(app, identity, request.store.as_deref())?;
    check_query(app, &request.query)?;
    let k = bounded("k", request.k, DEFAULT_K, app.limits.max_results)?;
    let collection = collection_name(request.collection)?;
    let principal = principal(app, identity, store, &collection).ok_or_else(unknown_collection)?;

    let budget = budget(app);
    let timer = TokioDeadlineTimer::new(app.clock.clone());
    let found = contextra::search_within(
        &store.db,
        &collection,
        &request.query,
        k,
        principal,
        &budget.0,
        &timer,
    )
    .await
    .map_err(|e| engine(store, e, unknown_collection()))?;
    if found.security_index_rebuilding {
        return Err(rebuilding());
    }
    if found.deadline_hit && found.hits.is_empty() {
        return Err(unknown_result());
    }
    reply(
        app,
        &SearchReply {
            degraded: found.degraded,
            degraded_signals: signals(&found.degraded_signals),
            deadline_hit: found.deadline_hit,
            hits: found
                .hits
                .into_iter()
                .map(|h| Hit {
                    doc_key: contextra::encode_hex(h.doc_key.as_bytes()),
                    chunk_index: h.chunk_index,
                    text: h.text,
                    score: h.score,
                    source: h.source,
                    page: h.page,
                    section_id: h.section_id,
                    tainted: h.taint,
                })
                .collect(),
        },
    )
}

/// Gepackter Kontext mit Fundstellen (`recall`).
pub(crate) async fn context(
    app: &App,
    identity: &Identity,
    request: ContextRequest,
) -> Result<Value, Fail> {
    let store = store(app, identity, request.store.as_deref())?;
    check_query(app, &request.query)?;
    let options = RecallOptions {
        budget_tokens: bounded(
            "budget_tokens",
            request.budget_tokens,
            DEFAULT_BUDGET_TOKENS,
            app.limits.max_context_tokens,
        )?,
        candidate_k: bounded("k", request.k, DEFAULT_CANDIDATES, app.limits.max_results)?,
        ..RecallOptions::default()
    };
    let collection = collection_name(request.collection)?;
    let principal = principal(app, identity, store, &collection).ok_or_else(unknown_collection)?;

    let budget = budget(app);
    let timer = TokioDeadlineTimer::new(app.clock.clone());
    let found = contextra::recall_within(
        &store.db,
        &collection,
        &request.query,
        options,
        principal.clone(),
        &budget.0,
        &timer,
    )
    .await
    .map_err(|e| engine(store, e, unknown_collection()))?;
    if found.evidence.is_empty() {
        if found.deadline_hit {
            return Err(unknown_result());
        }
        // Der Packer reicht den Stand der Zugriffssichten nicht durch.
        let probe = contextra::search_within(
            &store.db,
            &collection,
            &request.query,
            1,
            principal,
            &budget.0,
            &timer,
        )
        .await
        .map_err(|e| engine(store, e, unknown_collection()))?;
        if probe.security_index_rebuilding {
            return Err(rebuilding());
        }
    }
    reply(
        app,
        &ContextReply {
            used_tokens: found.used_tokens,
            omitted: found.omitted,
            degraded: found.degraded,
            degraded_signals: signals(&found.degraded_signals),
            deadline_hit: found.deadline_hit,
            citations: found
                .evidence
                .into_iter()
                .map(|e| Citation {
                    handle: e.handle,
                    doc_key: contextra::encode_hex(e.doc_key.as_bytes()),
                    chunk_index: e.chunk_index,
                    source: e.source,
                    page: e.page,
                    section: e.heading_path,
                    score: e.score,
                    tainted: e.taint,
                })
                .collect(),
            context: found.context,
        },
    )
}

/// Sichtbare Dokumente einer Collection. Liest alle Manifeste, deshalb abseits des Executors
/// (`D-198`).
async fn visible(
    app: &App,
    store: &Store,
    handle: CollectionHandle,
    principal: Principal,
) -> Result<Vec<(DocKey, contextra::ManifestSource)>, Fail> {
    let permit = app.scans.clone().try_acquire_owned().map_err(|_| {
        Fail::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "too_busy",
            "Zu viele gleichzeitige Anfragen",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle.sources(&principal)
    })
    .await
    .map_err(|_| {
        Fail::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Lesen abgebrochen",
        )
    })?
    .map_err(|e| engine(store, e, unknown_collection()))
}

/// Collections mit mindestens einem sichtbaren Dokument; Zahlen zählen nur Sichtbares.
pub(crate) async fn collections(
    app: &App,
    identity: &Identity,
    request: CollectionsRequest,
) -> Result<Value, Fail> {
    let store = store(app, identity, request.store.as_deref())?;
    let max = app.limits.max_results;
    let limit = bounded("limit", request.limit, max, max)?;
    let mut names = store
        .db
        .collections()
        .await
        .map_err(|e| engine(store, e, unknown_collection()))?;
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let mut found = Vec::new();
    let mut next = None;
    for name in names {
        if request.after.as_deref().is_some_and(|a| name.as_str() <= a) {
            continue;
        }
        let Some(principal) = principal(app, identity, store, &name) else {
            continue;
        };
        let handle = store
            .db
            .collection(&name)
            .await
            .map_err(|e| engine(store, e, unknown_collection()))?;
        let documents = visible(app, store, handle, principal).await?.len();
        if documents == 0 {
            continue;
        }
        if found.len() == limit {
            next = found.last().map(|c: &Value| c["name"].clone());
            break;
        }
        found.push(json!({"name": name.as_str(), "documents": documents}));
    }
    reply(app, &json!({"collections": found, "next": next}))
}

#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: unlesbar heißt hier „kein Wert“; der Aufrufer weist ab"
)]
fn parse_doc_key(hex: &str) -> Option<DocKey> {
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Nach der Prüfung sind alle Zeichen Hexziffern.
    let digit = |b: u8| match b {
        b'0'..=b'9' => b - b'0',
        _ => b.to_ascii_lowercase() - b'a' + 10,
    };
    let bytes = hex
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| pair.iter().fold(0, |sum, b| sum * 16 + digit(*b)))
        .collect::<Vec<u8>>();
    DocKey::try_new(bytes).ok()
}

/// Sichtbare Dokumente, seitenweise nach Schlüssel. Ohne sichtbares Dokument gibt es die
/// Collection für diesen Aufrufer nicht.
pub(crate) async fn documents(
    app: &App,
    identity: &Identity,
    request: DocumentsRequest,
) -> Result<Value, Fail> {
    let store = store(app, identity, request.store.as_deref())?;
    let max = app.limits.max_results;
    let limit = bounded("limit", request.limit, max, max)?;
    let after = match &request.after {
        Some(hex) => Some(
            parse_doc_key(hex)
                .ok_or_else(|| Fail::bad_request("'after' ist kein gültiger Dokumentschlüssel"))?,
        ),
        None => None,
    };
    let collection = collection_name(request.collection)?;
    let principal = principal(app, identity, store, &collection).ok_or_else(unknown_collection)?;
    let handle = store
        .db
        .collection(&collection)
        .await
        .map_err(|e| engine(store, e, unknown_collection()))?;
    let all = visible(app, store, handle, principal).await?;
    if all.is_empty() {
        return Err(unknown_collection());
    }
    let mut rest = all
        .into_iter()
        .filter(|(key, _)| after.as_ref().is_none_or(|a| key.as_bytes() > a.as_bytes()));
    let page: Vec<Value> = rest
        .by_ref()
        .take(limit)
        .map(|(key, source)| {
            json!({
                "doc_key": contextra::encode_hex(key.as_bytes()),
                "source": source.uri,
                "mime": source.mime,
                "pages": source.pages,
            })
        })
        .collect();
    let next = if rest.next().is_some() {
        page.last().map(|d| d["doc_key"].clone())
    } else {
        None
    };
    reply(app, &json!({"documents": page, "next": next}))
}

/// Ein Dokument mit seinen Abschnitten, seitenweise.
pub(crate) async fn document(
    app: &App,
    identity: &Identity,
    request: DocumentRequest,
) -> Result<Value, Fail> {
    let store = store(app, identity, request.store.as_deref())?;
    let collection = collection_name(request.collection)?;
    let principal = principal(app, identity, store, &collection).ok_or_else(unknown_document)?;
    let key = parse_doc_key(&request.doc_key).ok_or_else(unknown_document)?;
    let handle = store
        .db
        .collection(&collection)
        .await
        .map_err(|e| engine(store, e, unknown_document()))?;
    let found = handle
        .get(&key, &principal, ScopeOpts::default())
        .await
        .map_err(|e| engine(store, e, unknown_document()))?;

    let offset = request.offset.unwrap_or(0);
    let total = found.chunks.len();
    // Die Hälfte bleibt für Umschlag und Maskierung in JSON.
    let budget = app.limits.max_response_bytes / 2;
    let mut bytes = 0;
    let mut chunks = Vec::new();
    for chunk in found.chunks.into_iter().skip(offset) {
        bytes += chunk.text.len() + chunk.section_id.len();
        if chunks.len() == app.limits.max_results || (bytes > budget && !chunks.is_empty()) {
            break;
        }
        chunks.push(json!({
            "chunk_index": chunk.chunk_index,
            "section_id": chunk.section_id,
            "text": chunk.text,
        }));
    }
    let end = offset.saturating_add(chunks.len());
    reply(
        app,
        &json!({
            "doc_key": contextra::encode_hex(found.doc_key.as_bytes()),
            "source": found.manifest.source.uri,
            "mime": found.manifest.source.mime,
            "pages": found.manifest.source.pages,
            "version": found.version,
            "chunks": chunks,
            "next_offset": (end < total).then_some(end),
        }),
    )
}
