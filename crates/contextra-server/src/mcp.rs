//! # Modul: mcp
//!
//! **Zweck:** MCP über Streamable HTTP unter `/mcp`, zustandslos in der Fassung `2026-07-28`
//! (`D-243` Nr. 2). Daneben dieselben Lesewerkzeuge für `2025-11-25` und `2025-06-18`, ohne
//! Sitzung: Open WebUI spricht bis 0.12 nur diese. Jede Antwort ist ein einzelnes JSON-Objekt.
//!
//! Anmeldung, Herkunft, Grenzen und Frist wirken wie bei REST (`api.rs`), die Werkzeuge sind
//! die Vorgänge aus `ops.rs`. Freigegeben ist nur Lesen. Hier wird nichts protokolliert:
//! Nachrichten tragen Suchtexte (`D-225`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Map, Value};

use crate::api::{rest_error, App};
use crate::auth::Identity;
use crate::ops::{self, Fail};

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];
const SUPPORTED: [&str; 3] = [MODERN, LEGACY[0], LEGACY[1]];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

/// Wie lange ein Client Werkzeugliste und Selbstauskunft behalten darf.
const TTL_MS: u64 = 300_000;

/// Fehler des Protokolls (nicht eines Werkzeugs).
struct Refusal {
    status: StatusCode,
    code: i64,
    message: &'static str,
    data: Option<Value>,
}

impl Refusal {
    fn bad(code: i64, message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code,
            message,
            data: None,
        }
    }

    fn version(requested: &str) -> Self {
        Self {
            data: Some(json!({"supported": SUPPORTED, "requested": requested})),
            ..Self::bad(UNSUPPORTED_VERSION, "Unsupported protocol version")
        }
    }

    fn response(self, id: Value) -> Response {
        let mut error = json!({"code": self.code, "message": self.message});
        if let (Some(data), Some(object)) = (self.data, error.as_object_mut()) {
            object.insert("data".into(), data);
        }
        let body = json!({"jsonrpc": "2.0", "id": id, "error": error});
        (self.status, Json(body)).into_response()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

/// `None`, wenn der Kopf fehlt, mehrfach vorkommt oder kein Text ist.
#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: unlesbar heißt hier „kein Wert“; der Aufrufer weist ab"
)]
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

/// `Mcp-Name` darf als `=?base64?…?=` kommen.
#[expect(
    clippy::disallowed_methods,
    reason = "D-93/none-is-meaning: unlesbar heißt hier „kein Wert“; der Aufrufer weist ab"
)]
fn decoded(value: &str) -> Option<String> {
    let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
    else {
        return Some(value.to_string());
    };
    String::from_utf8(STANDARD.decode(encoded).ok()?).ok()
}

/// Bestimmt die Fassung und prüft, dass Köpfe und Körper dasselbe sagen.
fn era(headers: &HeaderMap, method: &str, params: &Value) -> Result<Era, Refusal> {
    let header = single(headers, "mcp-protocol-version");
    let meta = &params["_meta"];
    let modern = meta.get(META_VERSION).is_some() || header == Some(MODERN);
    if !modern {
        return match header {
            Some(version) if LEGACY.contains(&version) => Ok(Era::Legacy),
            // Die erste Nachricht der alten Fassungen trägt den Kopf noch nicht.
            None if method == "initialize" => Ok(Era::Legacy),
            None => Err(Refusal::bad(
                HEADER_MISMATCH,
                "MCP-Protocol-Version header is missing",
            )),
            Some(other) => Err(Refusal::version(other)),
        };
    }
    let Some(version) = meta.get(META_VERSION).and_then(Value::as_str) else {
        return Err(Refusal::bad(
            INVALID_PARAMS,
            "Missing _meta io.modelcontextprotocol/protocolVersion",
        ));
    };
    if !meta.get(META_CAPABILITIES).is_some_and(Value::is_object) {
        return Err(Refusal::bad(
            INVALID_PARAMS,
            "Missing _meta io.modelcontextprotocol/clientCapabilities",
        ));
    }
    if header != Some(version) {
        return Err(Refusal::bad(
            HEADER_MISMATCH,
            "MCP-Protocol-Version header does not match the body",
        ));
    }
    if version != MODERN {
        return Err(Refusal::version(version));
    }
    if single(headers, "mcp-method") != Some(method) {
        return Err(Refusal::bad(
            HEADER_MISMATCH,
            "Mcp-Method header does not match the body",
        ));
    }
    if method == "tools/call" {
        let name = single(headers, "mcp-name").and_then(decoded);
        if name.is_none() || name.as_deref() != params["name"].as_str() {
            return Err(Refusal::bad(
                HEADER_MISMATCH,
                "Mcp-Name header does not match the body",
            ));
        }
    }
    Ok(Era::Modern)
}

/// Werkzeuge in fester Reihenfolge. Die Namen gleichen denen von `contextra-mcp` (stdio).
fn tools() -> Value {
    let text = |description: &str| json!({"type": "string", "description": description});
    let count =
        |description: &str| json!({"type": "integer", "minimum": 1, "description": description});
    let store = text("Store; entfällt, wenn nur einer zur Wahl steht");
    let collection = text("Name der Collection");
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        })
    };
    json!([
        tool(
            "contextra_search",
            "Sucht im Bestand und liefert Treffer mit Fundstellen.",
            json!({"store": store, "collection": collection, "query": text("Suchtext"),
                   "k": count("Anzahl der Treffer")}),
            &["collection", "query"],
        ),
        tool(
            "contextra_recall",
            "Stellt zu einer Frage einen begrenzten Kontext mit Fundstellen zusammen.",
            json!({"store": store, "collection": collection, "query": text("Frage"),
                   "budget_tokens": count("Größe des Kontexts"), "k": count("Kandidaten")}),
            &["collection", "query"],
        ),
        tool(
            "contextra_collections",
            "Listet die sichtbaren Collections.",
            json!({"store": store, "after": text("Fortsetzung nach diesem Namen"),
                   "limit": count("Seitengröße")}),
            &[],
        ),
        tool(
            "contextra_documents",
            "Listet die sichtbaren Dokumente einer Collection.",
            json!({"store": store, "collection": collection,
                   "after": text("Fortsetzung nach diesem doc_key"),
                   "limit": count("Seitengröße")}),
            &["collection"],
        ),
        tool(
            "contextra_get",
            "Liest ein Dokument abschnittsweise.",
            json!({"store": store, "collection": collection,
                   "doc_key": text("Schlüssel aus Suche oder Liste"),
                   "offset": {"type": "integer", "minimum": 0, "description": "Erster Abschnitt"}}),
            &["collection", "doc_key"],
        ),
    ])
}

/// `None`: Das Werkzeug gibt es nicht. Schreibende Werkzeuge sind nicht darunter.
async fn call(
    app: &App,
    identity: &Identity,
    name: &str,
    args: Value,
) -> Option<Result<Value, Fail>> {
    Some(match name {
        "contextra_search" => match ops::arguments(args) {
            Ok(request) => ops::search(app, identity, request).await,
            Err(e) => Err(e),
        },
        "contextra_recall" => match ops::arguments(args) {
            Ok(request) => ops::context(app, identity, request).await,
            Err(e) => Err(e),
        },
        "contextra_collections" => match ops::arguments(args) {
            Ok(request) => ops::collections(app, identity, request).await,
            Err(e) => Err(e),
        },
        "contextra_documents" => match ops::arguments(args) {
            Ok(request) => ops::documents(app, identity, request).await,
            Err(e) => Err(e),
        },
        "contextra_get" => match ops::arguments(args) {
            Ok(request) => ops::document(app, identity, request).await,
            Err(e) => Err(e),
        },
        _ => return None,
    })
}

/// Ein Werkzeugfehler ist ein Ergebnis mit `isError`, mit denselben Worten wie bei REST.
fn tool_result(outcome: Result<Value, Fail>) -> Map<String, Value> {
    let mut result = Map::new();
    let (text, failed) = match outcome {
        Ok(value) => {
            let text = value.to_string();
            result.insert("structuredContent".into(), value);
            (text, false)
        }
        Err(fail) => (format!("{}: {}", fail.code, fail.message), true),
    };
    result.insert("content".into(), json!([{"type": "text", "text": text}]));
    result.insert("isError".into(), failed.into());
    result
}

fn server_info() -> Value {
    json!({"name": "contextra-server", "version": env!("CARGO_PKG_VERSION")})
}

fn cacheable(mut result: Map<String, Value>, era: Era) -> Map<String, Value> {
    if era == Era::Modern {
        result.insert("ttlMs".into(), TTL_MS.into());
        result.insert("cacheScope".into(), "private".into());
    }
    result
}

fn object(key: &str, value: Value) -> Map<String, Value> {
    Map::from_iter([(key.to_string(), value)])
}

async fn dispatch(
    app: &App,
    identity: &Identity,
    era: Era,
    method: &str,
    params: &mut Value,
) -> Result<Map<String, Value>, Refusal> {
    let capabilities = json!({"tools": {}});
    match (method, era) {
        ("server/discover", Era::Modern) => {
            let mut result = object("supportedVersions", json!(SUPPORTED));
            result.insert("capabilities".into(), capabilities);
            Ok(cacheable(result, era))
        }
        ("initialize", Era::Legacy) => {
            let requested = params["protocolVersion"].as_str().unwrap_or_default();
            let version = LEGACY
                .iter()
                .find(|v| **v == requested)
                .unwrap_or(&LEGACY[0]);
            let mut result = object("protocolVersion", json!(version));
            result.insert("capabilities".into(), capabilities);
            result.insert("serverInfo".into(), server_info());
            Ok(result)
        }
        ("ping", Era::Legacy) => Ok(Map::new()),
        ("tools/list", _) => Ok(cacheable(object("tools", tools()), era)),
        ("tools/call", _) => {
            let args = match params["arguments"].take() {
                Value::Null => json!({}),
                args => args,
            };
            let name = params["name"].as_str().unwrap_or_default();
            match call(app, identity, name, args).await {
                Some(outcome) => Ok(tool_result(outcome)),
                None => Err(Refusal {
                    status: match era {
                        Era::Modern => StatusCode::BAD_REQUEST,
                        Era::Legacy => StatusCode::OK,
                    },
                    ..Refusal::bad(INVALID_PARAMS, "Unknown tool")
                }),
            }
        }
        _ => Err(Refusal {
            status: match era {
                Era::Modern => StatusCode::NOT_FOUND,
                Era::Legacy => StatusCode::OK,
            },
            ..Refusal::bad(METHOD_NOT_FOUND, "Method not found")
        }),
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    single(headers, header::CONTENT_TYPE.as_str()).is_some_and(|v| {
        v.split(';')
            .next()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    })
}

pub(crate) async fn handle(
    State(app): State<Arc<App>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(r) => return rest_error(Fail::new(r.status(), "bad_request", r.body_text())),
    };
    // Verhindert, dass eine Webseite ohne Vorabfrage des Browsers hierher sendet.
    if !is_json(&headers) {
        return rest_error(Fail::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "bad_request",
            "Content-Type muss application/json sein",
        ));
    }
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return Refusal::bad(PARSE_ERROR, "Parse error").response(Value::Null);
    };
    let Value::Object(mut message) = message else {
        return Refusal::bad(INVALID_REQUEST, "A single JSON-RPC message is required")
            .response(Value::Null);
    };
    let id = message.remove("id");
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Refusal::bad(INVALID_REQUEST, "jsonrpc must be \"2.0\"").response(Value::Null);
    }
    let Some(Value::String(method)) = message.remove("method") else {
        // Antworten eines alten Clients auf Fragen, die dieser Server nie stellt.
        if message.contains_key("result") || message.contains_key("error") {
            return StatusCode::ACCEPTED.into_response();
        }
        return Refusal::bad(INVALID_REQUEST, "method is missing").response(Value::Null);
    };
    // Mitteilungen verlangen hier nichts.
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.is_string() || id.is_number()) {
        return Refusal::bad(INVALID_REQUEST, "id must be a string or number")
            .response(Value::Null);
    }
    let mut params = message.remove("params").unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Refusal::bad(INVALID_PARAMS, "params must be an object").response(id);
    }
    let era = match era(&headers, &method, &params) {
        Ok(era) => era,
        Err(refusal) => return refusal.response(id),
    };
    match dispatch(&app, &identity, era, &method, &mut params).await {
        Ok(mut result) => {
            if era == Era::Modern {
                result.insert("resultType".into(), "complete".into());
                result.insert("_meta".into(), json!({ META_SERVER: server_info() }));
            }
            Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
        }
        Err(refusal) => refusal.response(id),
    }
}
