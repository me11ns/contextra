//! # Modul: api
//!
//! **Zweck:** Routen und Schutzschichten: REST unter `/v1` mit seiner OpenAPI-Beschreibung und
//! der MCP-Endpunkt `/mcp`, mit den Grenzen je Anfrage (`B-45f`, `D-243` Nr. 2). Innerhalb von
//! `/v1` wird nur ergänzt. Die Vorgänge selbst stehen in `ops.rs`, damit beide Wege dieselben
//! Rechte haben. Suchtexte und Inhalte stehen in keinem Protokoll (`D-244` Nr. 4).
//!
//! Herkunft (`Origin`) und Anmeldung wirken vor dem Lesen des Körpers.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Extension, Json, Router};
use contextra::ProviderStatus;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::auth::{Auth, AuthError, Identity};
use crate::config::{Access, Limits};
use crate::ops::{self, Fail};
use crate::schedule::{Store, StoreState};
use crate::source::{SourceState, Status};

/// Die Beschreibung der REST-Schnittstelle; Tests prüfen sie gegen [`REST`] und die Antworten.
const OPENAPI: &str = include_str!("openapi.json");

#[derive(Clone, Copy)]
enum Endpoint {
    Health,
    Openapi,
    Search,
    Context,
    Collections,
    Documents,
    Document,
}

/// Alle REST-Routen: Methode, Pfad in der Schreibweise von OpenAPI, Behandlung.
const REST: [(&str, &str, Endpoint); 7] = [
    ("get", "/v1/health", Endpoint::Health),
    ("get", "/v1/openapi.json", Endpoint::Openapi),
    ("post", "/v1/search", Endpoint::Search),
    ("post", "/v1/context", Endpoint::Context),
    ("get", "/v1/collections", Endpoint::Collections),
    (
        "get",
        "/v1/collections/{collection}/documents",
        Endpoint::Documents,
    ),
    (
        "get",
        "/v1/collections/{collection}/documents/{doc_key}",
        Endpoint::Document,
    ),
];

pub(crate) struct App {
    pub(crate) stores: Arc<Vec<Store>>,
    pub(crate) access: Access,
    pub(crate) allowed_origins: BTreeSet<String>,
    pub(crate) auth: Auth,
    pub(crate) limits: Limits,
    pub(crate) clock: Arc<dyn contextra::Clock>,
    pub(crate) searches: Arc<Semaphore>,
    /// Plätze für das Auflisten auf blockierenden Threads. Der Platz bleibt belegt, bis die
    /// Arbeit fertig ist, auch wenn die Anfrage schon verworfen wurde.
    pub(crate) scans: Arc<Semaphore>,
    /// `false`, sobald der Fristtakt nicht mehr läuft.
    pub(crate) schedule_alive: Arc<AtomicBool>,
}

/// Anmeldung, Frist und Gleichzeitigkeit für alles, was Bestand liest.
fn guarded(app: &Arc<App>, route: MethodRouter<Arc<App>>) -> MethodRouter<Arc<App>> {
    route
        .layer(DefaultBodyLimit::max(app.limits.max_body_bytes))
        .layer(middleware::from_fn_with_state(
            Arc::clone(app),
            authenticate,
        ))
        .layer(middleware::from_fn_with_state(Arc::clone(app), deadline))
        .layer(middleware::from_fn_with_state(Arc::clone(app), admission))
}

pub(crate) fn router(app: Arc<App>) -> Router {
    let mut router = Router::new();
    for (_, path, endpoint) in REST {
        let route = match endpoint {
            Endpoint::Health => get(health),
            Endpoint::Openapi => get(openapi),
            Endpoint::Search => guarded(&app, post(search)),
            Endpoint::Context => guarded(&app, post(context)),
            Endpoint::Collections => guarded(&app, get(collections)),
            Endpoint::Documents => guarded(&app, get(documents)),
            Endpoint::Document => guarded(&app, get(document)),
        };
        router = router.route(path, route);
    }
    router
        // Nur `POST`; `GET` und `DELETE` ergeben 405 (keine Sitzungen, kein Rückkanal).
        .route("/mcp", guarded(&app, post(crate::mcp::handle)))
        .fallback(|| async { failure(StatusCode::NOT_FOUND, "not_found", "Unbekannter Pfad") })
        .layer(middleware::from_fn_with_state(Arc::clone(&app), host))
        .layer(middleware::from_fn_with_state(Arc::clone(&app), origin))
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

pub(crate) fn rest_error(fail: Fail) -> Response {
    failure(fail.status, fail.code, fail.message)
}

fn answer(result: Result<Value, Fail>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(fail) => rest_error(fail),
    }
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

/// Browser schicken `Origin`; eine nicht freigegebene Herkunft ist ein fremder Webinhalt, auch
/// wenn sein Name auf diesen Server aufgelöst wird (DNS-Rebinding). Programme schicken keinen.
fn allowed_origin(headers: &HeaderMap, allowed: &BTreeSet<String>) -> bool {
    let mut values = headers.get_all(header::ORIGIN).iter();
    match (values.next(), values.next()) {
        (None, _) => true,
        (Some(origin), None) => origin.to_str().is_ok_and(|o| allowed.contains(o)),
        _ => false,
    }
}

async fn origin(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if !allowed_origin(request.headers(), &app.allowed_origins) {
        return failure(
            StatusCode::FORBIDDEN,
            "foreign_origin",
            "Herkunft nicht freigegeben",
        );
    }
    next.run(request).await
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
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<SourceState>,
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
        let source = match &store.source {
            Some(source) => Some(source.state.read().await.clone()),
            None => None,
        };
        if let Some(source) = &source {
            degraded |= source.degraded();
            starting |= source.status == Status::Never;
        }
        if !identity.administers(&store.name) {
            continue;
        }
        stores.push(StoreHealth {
            name: store.name.clone(),
            embedding,
            text_index_incomplete,
            state,
            source,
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

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI).into_response()
}

/// Ablehnung eines Körpers, mit dem Status von `axum` (400, 413, 415, 422).
fn body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Fail> {
    body.map(|Json(value)| value)
        .map_err(|r| Fail::new(r.status(), "bad_request", r.body_text()))
}

fn parameters<T>(query: Result<Query<T>, QueryRejection>) -> Result<T, Fail> {
    query
        .map(|Query(value)| value)
        .map_err(|r| Fail::bad_request(r.body_text()))
}

async fn search(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    request: Result<Json<ops::SearchRequest>, JsonRejection>,
) -> Response {
    answer(match body(request) {
        Ok(request) => ops::search(&app, &identity, request).await,
        Err(e) => Err(e),
    })
}

async fn context(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    request: Result<Json<ops::ContextRequest>, JsonRejection>,
) -> Response {
    answer(match body(request) {
        Ok(request) => ops::context(&app, &identity, request).await,
        Err(e) => Err(e),
    })
}

async fn collections(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    query: Result<Query<ops::CollectionsRequest>, QueryRejection>,
) -> Response {
    answer(match parameters(query) {
        Ok(request) => ops::collections(&app, &identity, request).await,
        Err(e) => Err(e),
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    store: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
}

async fn documents(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    Path(collection): Path<String>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    answer(match parameters(query) {
        Ok(page) => {
            let request = ops::DocumentsRequest {
                store: page.store,
                collection,
                after: page.after,
                limit: page.limit,
            };
            ops::documents(&app, &identity, request).await
        }
        Err(e) => Err(e),
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkQuery {
    store: Option<String>,
    offset: Option<usize>,
}

async fn document(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    Path((collection, doc_key)): Path<(String, String)>,
    query: Result<Query<ChunkQuery>, QueryRejection>,
) -> Response {
    answer(match parameters(query) {
        Ok(chunks) => {
            let request = ops::DocumentRequest {
                store: chunks.store,
                collection,
                doc_key,
                offset: chunks.offset,
            };
            ops::document(&app, &identity, request).await
        }
        Err(e) => Err(e),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::collections::BTreeSet;

    use super::{is_loopback_host, OPENAPI, REST};

    /// Die Beschreibung nennt genau die Routen des Servers.
    #[test]
    fn beschreibung_nennt_genau_die_routen() {
        let document: serde_json::Value = serde_json::from_str(OPENAPI).unwrap();
        assert_eq!(document["openapi"], "3.1.0");
        let described: BTreeSet<(String, String)> = document["paths"]
            .as_object()
            .unwrap()
            .iter()
            .flat_map(|(path, item)| {
                item.as_object()
                    .unwrap()
                    .keys()
                    .map(move |method| (method.clone(), path.clone()))
            })
            .collect();
        let routed = REST
            .iter()
            .map(|(method, path, _)| ((*method).to_string(), (*path).to_string()))
            .collect();
        assert_eq!(described, routed);
    }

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
