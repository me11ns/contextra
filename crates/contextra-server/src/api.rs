//! # Modul: api
//!
//! **Zweck:** `GET /v1/health` und `POST /v1/search` mit den Grenzen je Anfrage (`B-45f`,
//! `D-243` Nr. 2). Innerhalb von `/v1` wird nur ergänzt. Suchtexte und Inhalte stehen in keinem
//! Protokoll (`D-244` Nr. 4).
//!
//! Die Anmeldung wirkt vor dem Lesen des Körpers. Was außerhalb der Rechte liegt, antwortet wie
//! etwas, das es nicht gibt (`INV-ACL-1`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use contextra::{
    CollectionName, ContextraError, Principal, ProviderStatus, SearchBudget, TokioDeadlineTimer,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::auth::{Auth, AuthError, Identity};
use crate::config::{Access, Limits};
use crate::schedule::{Store, StoreState};

const DEFAULT_K: usize = 10;

pub(crate) struct App {
    pub(crate) stores: Arc<Vec<Store>>,
    pub(crate) access: Access,
    pub(crate) auth: Auth,
    pub(crate) limits: Limits,
    pub(crate) clock: Arc<dyn contextra::Clock>,
    pub(crate) searches: Arc<Semaphore>,
    /// `false`, sobald der Fristtakt nicht mehr läuft.
    pub(crate) schedule_alive: Arc<AtomicBool>,
}

pub(crate) fn router(app: Arc<App>) -> Router {
    let search = post(search)
        .layer(DefaultBodyLimit::max(app.limits.max_body_bytes))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            authenticate,
        ))
        .layer(middleware::from_fn_with_state(Arc::clone(&app), deadline))
        .layer(middleware::from_fn_with_state(Arc::clone(&app), admission));
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/search", search)
        .fallback(|| async { failure(StatusCode::NOT_FOUND, "not_found", "Unbekannter Pfad") })
        .layer(middleware::from_fn_with_state(Arc::clone(&app), host))
        .with_state(app)
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
}

fn failure(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    let body = ErrorBody {
        error: ErrorDetail {
            code,
            message: message.into(),
        },
    };
    (status, Json(body)).into_response()
}

fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split_once(']').map_or("", |(name, _)| name)
    } else {
        host.split_once(':').map_or(host, |(name, _)| name)
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

async fn host(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    // Ohne Anmeldung muss der `Host` selbst Loopback sein (DNS-Rebinding).
    if app.auth.anonymous_allowed() {
        let ok = request
            .headers()
            .get(header::HOST)
            .is_some_and(|h| h.to_str().is_ok_and(is_loopback_host));
        if !ok {
            return failure(
                StatusCode::MISDIRECTED_REQUEST,
                "foreign_host",
                "Ohne Anmeldung beantwortet der Server nur Anfragen an localhost",
            );
        }
    }
    next.run(request).await
}

/// Inhalt von `Authorization: Bearer`; alles andere in diesem Kopf ist eine ungültige
/// Anmeldung, kein Zugang ohne Anmeldung.
fn bearer(headers: &HeaderMap) -> Result<Option<&str>, AuthError> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), more) = (values.next(), values.next()) else {
        return Ok(None);
    };
    let text = value.to_str().map_err(|_| AuthError::Unauthorized)?;
    text.split_once(' ')
        .filter(|(scheme, token)| {
            more.is_none() && scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()
        })
        .map(|(_, token)| Some(token))
        .ok_or(AuthError::Unauthorized)
}

async fn identify(app: &App, headers: &HeaderMap) -> Result<Identity, AuthError> {
    app.auth.identify(bearer(headers)?).await
}

fn rejected(error: AuthError) -> Response {
    match error {
        AuthError::Unauthorized => {
            let mut response = failure(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Anmeldung fehlt oder ist ungültig",
            );
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
            response
        }
        AuthError::Unavailable => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "issuer_unavailable",
            "Anmeldung zurzeit nicht prüfbar",
        ),
    }
}

async fn authenticate(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    match identify(&app, request.headers()).await {
        Ok(identity) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        Err(e) => rejected(e),
    }
}

/// Begrenzt gleichzeitige Suchen ohne Warteschlange.
async fn admission(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let Ok(_permit) = Arc::clone(&app.searches).try_acquire_owned() else {
        let mut response = failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "too_busy",
            "Zu viele gleichzeitige Anfragen",
        );
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
        return response;
    };
    next.run(request).await
}

/// Obergrenze je Anfrage einschließlich Empfang des Körpers.
async fn deadline(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    match tokio::time::timeout(app.limits.request_timeout(), next.run(request)).await {
        Ok(response) => response,
        Err(_) => failure(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "Zeitgrenze der Anfrage überschritten",
        ),
    }
}

#[derive(Serialize)]
struct Health {
    /// `ok`, `starting` (noch keine Prüfung) oder `degraded`.
    status: &'static str,
    version: &'static str,
    schedule_running: bool,
    /// Nur für die Rolle Verwaltung: Die Zähler verraten, was im Bestand geschieht.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stores: Vec<StoreHealth>,
}

#[derive(Serialize)]
struct StoreHealth {
    name: String,
    embedding: &'static str,
    text_index_incomplete: bool,
    #[serde(flatten)]
    state: StoreState,
}

/// Ohne Anmeldung nur der Gesamtzustand, für die Überwachung.
async fn health(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let identity = match bearer(&headers) {
        Ok(None) => Identity::default(),
        _ => match identify(&app, &headers).await {
            Ok(identity) => identity,
            Err(e) => return rejected(e),
        },
    };
    let schedule_running = app.schedule_alive.load(Ordering::Acquire);
    let mut stores = Vec::with_capacity(app.stores.len());
    let mut degraded = !schedule_running;
    let mut starting = false;
    for store in app.stores.iter() {
        let state = store.state.read().await.clone();
        let embedding = match store.db.provider() {
            ProviderStatus::Disabled => "disabled",
            ProviderStatus::Ready { .. } => "ready",
            ProviderStatus::Unreachable(_) => "unreachable",
        };
        let text_index_incomplete = contextra::text_index_incomplete(&store.db);
        if state.last_check_unix_s.is_none() {
            starting = true;
        } else {
            degraded |= !state.healthy;
        }
        degraded |= state.purge_failure.is_some() || text_index_incomplete;
        if !identity.administers(&store.name) {
            continue;
        }
        stores.push(StoreHealth {
            name: store.name.clone(),
            embedding,
            text_index_incomplete,
            state,
        });
    }
    let status = if degraded {
        "degraded"
    } else if starting {
        "starting"
    } else {
        "ok"
    };
    Json(Health {
        status,
        version: env!("CARGO_PKG_VERSION"),
        schedule_running,
        stores,
    })
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequest {
    /// Entfällt, wenn der Server genau einen Store hat.
    store: Option<String>,
    collection: String,
    query: String,
    k: Option<usize>,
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

/// Bricht die Rechenphasen ab, wenn die Anfrage verworfen wird.
struct CancelOnDrop(SearchBudget);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn search(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    body: Result<Json<SearchRequest>, JsonRejection>,
) -> Response {
    if !identity.may_search() {
        return failure(StatusCode::FORBIDDEN, "forbidden", "Kein Leserecht");
    }
    let request = match body {
        Ok(Json(request)) => request,
        Err(rejection) => return failure(rejection.status(), "bad_request", rejection.body_text()),
    };
    // Stores ohne Leserecht gibt es für diesen Aufrufer nicht.
    let mut visible = app.stores.iter().filter(|s| identity.sees_store(&s.name));
    let store = match &request.store {
        Some(name) => visible.find(|s| &s.name == name),
        None => {
            let first = visible.next();
            if visible.next().is_some() {
                return failure(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "'store' angeben: Es stehen mehrere zur Wahl",
                );
            }
            first
        }
    };
    let Some(store) = store else {
        return failure(StatusCode::NOT_FOUND, "not_found", "Store unbekannt");
    };
    if request.query.trim().is_empty() || request.query.len() > app.limits.max_query_bytes {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("'query': 1 bis {} Byte", app.limits.max_query_bytes),
        );
    }
    let k = request.k.unwrap_or(DEFAULT_K.min(app.limits.max_results));
    if k == 0 || k > app.limits.max_results {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("'k': 1 bis {}", app.limits.max_results),
        );
    }
    let Ok(collection) = CollectionName::try_new(request.collection) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "'collection' ist kein gültiger Name",
        );
    };

    let Some(view) = identity.view(&store.name, collection.as_str(), &app.access) else {
        return unknown_collection();
    };
    let mut principal = Principal::for_tenant(store.db.tenant());
    principal.require_label = !view.unlabeled;
    principal.labels = view.labels;

    // Früher als die harte Grenze, damit ein Teilergebnis noch ankommt.
    let timeout = app.limits.request_timeout();
    let reserve = (timeout / 10).min(Duration::from_millis(200));
    let budget = SearchBudget::new(app.clock.monotonic_nanos(), timeout - reserve);
    let _cancel = CancelOnDrop(budget.clone());
    let timer = TokioDeadlineTimer::new(Arc::clone(&app.clock));
    let found = contextra::search_within(
        &store.db,
        &collection,
        &request.query,
        k,
        principal,
        &budget,
        &timer,
    )
    .await;
    match found {
        // Leer hieße hier „nichts vorhanden“, obwohl niemand nachgesehen hat.
        Ok(found) if found.security_index_rebuilding => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "index_rebuilding",
            "Die Zugriffssichten werden noch aufgebaut",
        ),
        Ok(found) if found.deadline_hit && found.hits.is_empty() => failure(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "Zeitgrenze erreicht, Ergebnis unbekannt",
        ),
        Ok(found) => Json(SearchReply {
            degraded: found.degraded,
            degraded_signals: found
                .degraded_signals
                .iter()
                .map(|s| format!("{s:?}"))
                .collect(),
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
        })
        .into_response(),
        Err(ContextraError::NotFound(_)) => unknown_collection(),
        Err(ContextraError::InvalidInput(why)) => {
            failure(StatusCode::BAD_REQUEST, "bad_request", why.to_string())
        }
        Err(e) => {
            tracing::error!(store = %store.name, error = %e, "Suche gescheitert");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("Suche gescheitert (Klasse {:?})", e.class()),
            )
        }
    }
}

/// Dieselbe Antwort für „gibt es nicht“ und „außerhalb der Rechte“.
fn unknown_collection() -> Response {
    failure(StatusCode::NOT_FOUND, "not_found", "Collection unbekannt")
}

#[cfg(test)]
mod tests {
    use super::is_loopback_host;

    #[test]
    fn nur_loopback_hosts() {
        for ok in [
            "localhost",
            "localhost:8480",
            "127.0.0.1:1",
            "[::1]:2",
            "127.9.9.9",
        ] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for fremd in [
            "",
            "example.com",
            "127.0.0.1.example.com:80",
            "10.0.0.1",
            "[::2]:1",
        ] {
            assert!(!is_loopback_host(fremd), "{fremd}");
        }
    }
}
