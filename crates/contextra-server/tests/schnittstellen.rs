//! REST und MCP (`B-1203`): Protokollregeln der Fassung `2026-07-28` und ihrer Vorgänger,
//! Herkunftsprüfung, Grenzen, nur lesende Werkzeuge und die OpenAPI-Beschreibung gegen den
//! laufenden Server. Die Rechtematrix steht in `anmeldung.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod gemeinsam;

use std::net::SocketAddr;

use contextra::{CollectionName, ContextraBuilder};
use contextra_server::{Config, Server};
use gemeinsam::{message, post, tool, LEGACY, MODERN};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// Drei Dokumente in `notizen`, eines davon mit vielen Abschnitten.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["akten", "quelle"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let db = ContextraBuilder::new(dir.path().join("akten"))
            .with_deletion_list(dir.path().join("liste"))
            .build()
            .await
            .unwrap();
        let long = "Der Bescheid liegt im Archiv und bleibt dort liegen. ".repeat(300);
        for (name, text) in [
            ("eins", "Bescheid eins"),
            ("zwei", "Bescheid zwei"),
            ("lang", long.as_str()),
        ] {
            let path = dir.path().join("quelle").join(format!("{name}.txt"));
            std::fs::write(&path, text).unwrap();
            let collection = CollectionName::try_new("notizen".to_string()).unwrap();
            db.ingest_path(&collection, path).await.unwrap();
        }
        db.close().await.unwrap();
        Self { dir }
    }

    /// Ohne Anmeldung auf Loopback, mit unbeschrifteten Dokumenten.
    async fn start(&self, top: &str, limits: &str) -> Server {
        let path = self.dir.path().join("server.toml");
        let text = format!(
            "listen = \"127.0.0.1:0\"\n{top}\n[auth]\nanonymous_loopback = true\n\
             [access]\nunlabeled_visible = true\n[limits]\n{limits}\n\
             [[store]]\nname = \"akten\"\ndata_dir = \"akten\"\ndeletion_list = \"liste\"\n"
        );
        std::fs::write(&path, text).unwrap();
        Server::start(Config::load(&path).unwrap()).await.unwrap()
    }
}

async fn send(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client.request(method, format!("http://{addr}{path}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn rpc(addr: SocketAddr, headers: &[(&str, String)], body: &Value) -> (StatusCode, Value) {
    let (status, text) = post(addr, "", headers, body.to_string()).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn request(
    addr: SocketAddr,
    version: &str,
    method: &str,
    params: Value,
) -> (StatusCode, Value) {
    let (headers, body) = message(version, method, params);
    rpc(addr, &headers, &body).await
}

#[tokio::test(flavor = "multi_thread")]
async fn moderne_fassung() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let addr = server.local_addr();

    let (status, body) = request(addr, MODERN, "server/discover", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = &body["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], MODERN);
    assert!(result["capabilities"]["tools"].is_object());
    assert_eq!(result["cacheScope"], "private");
    assert!(result["ttlMs"].is_u64());
    assert!(result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"].is_string());

    let (_, body) = request(addr, MODERN, "tools/list", json!({})).await;
    assert_eq!(body["result"]["cacheScope"], "private", "{body}");

    // Unbekannte Methode: 404 mit -32601; alte Methoden gibt es in dieser Fassung nicht.
    for method in [
        "initialize",
        "ping",
        "resources/list",
        "subscriptions/listen",
    ] {
        let (status, body) = request(addr, MODERN, method, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method}: {body}");
        assert_eq!(body["error"]["code"], -32601, "{method}");
    }

    // Köpfe und Körper müssen übereinstimmen.
    let params = json!({"name": "contextra_collections", "arguments": {}});
    let (headers, body) = message(MODERN, "tools/call", params);
    let (status, reply) = rpc(addr, &headers, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for name in ["mcp-protocol-version", "mcp-method", "mcp-name"] {
        let without: Vec<_> = headers.iter().filter(|h| h.0 != name).cloned().collect();
        let mut wrong = headers.clone();
        wrong.iter_mut().find(|h| h.0 == name).unwrap().1 = "anders".into();
        for changed in [without, wrong] {
            let (status, reply) = rpc(addr, &changed, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {reply}");
            assert_eq!(reply["error"]["code"], -32020, "{name}");
        }
    }
    // Kodierter Name.
    let mut encoded = headers.clone();
    encoded.iter_mut().find(|h| h.0 == "mcp-name").unwrap().1 =
        "=?base64?Y29udGV4dHJhX2NvbGxlY3Rpb25z?=".into();
    assert_eq!(rpc(addr, &encoded, &body).await.0, StatusCode::OK);

    // Fehlende Pflichtfelder in `_meta`.
    for field in [
        "io.modelcontextprotocol/protocolVersion",
        "io.modelcontextprotocol/clientCapabilities",
    ] {
        let mut broken = body.clone();
        broken["params"]["_meta"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        let (status, reply) = rpc(addr, &headers, &broken).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {reply}");
        assert_eq!(reply["error"]["code"], -32602, "{field}");
    }

    let mut unknown = body.clone();
    unknown["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let mut old = headers.clone();
    old[0].1 = "1900-01-01".into();
    let (status, reply) = rpc(addr, &old, &unknown).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"]["code"], -32022);
    assert_eq!(reply["error"]["data"]["requested"], "1900-01-01");
    assert_eq!(reply["error"]["data"]["supported"][0], MODERN);

    // Weder Sitzung noch Rückkanal.
    for method in [Method::GET, Method::DELETE] {
        let (status, _) = send(addr, method.clone(), "/mcp", &[], None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn vorgaengerfassungen() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let addr = server.local_addr();
    for (asked, answered) in [
        (LEGACY, LEGACY),
        ("2025-06-18", "2025-06-18"),
        ("2024-11-05", LEGACY),
    ] {
        let params = json!({"protocolVersion": asked, "capabilities": {},
                            "clientInfo": {"name": "t", "version": "1"}});
        let body = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": params});
        let (status, reply) = rpc(addr, &[], &body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["result"]["protocolVersion"], answered);
        assert!(reply["result"]["resultType"].is_null());
    }
    let header = [("mcp-protocol-version", LEGACY.to_string())];
    let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let (status, text) = post(addr, "", &header, notification.to_string()).await;
    assert_eq!((status, text.as_str()), (StatusCode::ACCEPTED, ""));
    for method in ["ping", "tools/list"] {
        let (status, reply) = request(addr, LEGACY, method, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{method}: {reply}");
        assert!(reply["error"].is_null(), "{method}");
    }
    let (status, reply) = request(addr, LEGACY, "resources/list", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["error"]["code"], -32601);
    let (status, reply) = request(addr, "2024-11-05", "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"]["code"], -32022);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn kaputte_nachrichten() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "max_body_bytes = 2000").await;
    let addr = server.local_addr();
    let header = [("mcp-protocol-version", LEGACY.to_string())];
    let deep = format!("{}{}", "[".repeat(900), "]".repeat(900));
    for (body, code) in [
        ("{".to_string(), -32700),
        (deep, -32700),
        (
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#.into(),
            -32600,
        ),
        (r#"{"id":1,"method":"ping"}"#.into(), -32600),
        (
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#.into(),
            -32600,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":3}"#.into(),
            -32602,
        ),
    ] {
        let (status, text) = post(addr, "", &header, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {text}");
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(reply["error"]["code"], code, "{body}: {text}");
    }
    let (status, _) = post(addr, "", &header, "x".repeat(4000)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "text/plain")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    server.shutdown().await.unwrap();
}

/// DNS-Rebinding: Ein fremder `Origin` wird auf jedem Weg abgewiesen, auch ohne Anmeldung.
#[tokio::test(flavor = "multi_thread")]
async fn herkunft() {
    let fixture = Fixture::new().await;
    let server = fixture
        .start("allowed_origins = [\"https://chat.example.org\"]", "")
        .await;
    let addr = server.local_addr();
    let (headers, body) = message(MODERN, "tools/list", json!({}));
    for origin in [
        "http://evil.example",
        "null",
        "https://chat.example.org.evil.example",
        "https://CHAT.example.org",
    ] {
        let mut with = headers.clone();
        with.push(("origin", origin.to_string()));
        let (status, reply) = rpc(addr, &with, &body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}: {reply}");
        for (method, path) in [
            (Method::GET, "/v1/health"),
            (Method::GET, "/v1/collections"),
            (Method::POST, "/v1/search"),
            (Method::GET, "/mcp"),
        ] {
            let (status, _) = send(addr, method, path, &[("origin", origin)], None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin} {path}");
        }
    }
    let mut with = headers.clone();
    with.push(("origin", "https://chat.example.org".to_string()));
    assert_eq!(rpc(addr, &with, &body).await.0, StatusCode::OK);
    // Fremder `Host` ohne Anmeldung, auch auf `/mcp`.
    let mut with = headers.clone();
    with.push(("host", "evil.example".to_string()));
    assert_eq!(
        rpc(addr, &with, &body).await.0,
        StatusCode::MISDIRECTED_REQUEST
    );
    server.shutdown().await.unwrap();
}

async fn documents(addr: SocketAddr, query: &str) -> Value {
    let path = format!("/v1/collections/notizen/documents{query}");
    let (status, body) = send(addr, Method::GET, &path, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn seiten_und_grenzen() {
    let fixture = Fixture::new().await;
    let server = fixture
        .start(
            "",
            "max_results = 2\nmax_response_bytes = 6000\nmax_context_tokens = 500",
        )
        .await;
    let addr = server.local_addr();

    // Jedes Dokument genau einmal, über zwei Seiten.
    let first = documents(addr, "").await;
    assert_eq!(first["documents"].as_array().unwrap().len(), 2, "{first}");
    let next = first["next"].as_str().unwrap();
    let second = documents(addr, &format!("?after={next}")).await;
    assert_eq!(second["documents"].as_array().unwrap().len(), 1);
    assert!(second["next"].is_null());
    let all: Vec<&Value> = [&first, &second]
        .iter()
        .flat_map(|p| p["documents"].as_array().unwrap())
        .collect();
    let long = all
        .iter()
        .find(|d| d["source"].as_str().unwrap().ends_with("lang.txt"))
        .unwrap()["doc_key"]
        .as_str()
        .unwrap();

    // Ein langes Dokument kommt stückweise, lückenlos und innerhalb der Antwortgrenze.
    let mut offset = 0;
    let mut indices = Vec::new();
    loop {
        let path = format!("/v1/collections/notizen/documents/{long}?offset={offset}");
        let (status, body) = send(addr, Method::GET, &path, &[], None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.to_string().len() <= 6000);
        indices.extend(
            body["chunks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["chunk_index"].as_u64().unwrap()),
        );
        match body["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert!(indices.len() > 2, "{indices:?}");
    assert_eq!(indices, (0..indices.len() as u64).collect::<Vec<_>>());

    for (path, body) in [
        (
            "/v1/search",
            json!({"collection": "notizen", "query": "Bescheid", "k": 3}),
        ),
        (
            "/v1/context",
            json!({"collection": "notizen", "query": "Bescheid", "k": 3}),
        ),
        (
            "/v1/context",
            json!({"collection": "notizen", "query": "Bescheid", "budget_tokens": 501}),
        ),
        (
            "/v1/context",
            json!({"collection": "notizen", "query": "Bescheid", "budget_tokens": 0}),
        ),
        (
            "/v1/context",
            json!({"collection": "notizen", "query": "x".repeat(5000)}),
        ),
    ] {
        let (status, reply) = send(addr, Method::POST, path, &[], Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {reply}");
    }
    for path in [
        "/v1/collections?limit=3",
        "/v1/collections?limit=0",
        "/v1/collections?unbekannt=1",
        "/v1/collections/notizen/documents?after=zz",
    ] {
        let (status, reply) = send(addr, Method::GET, path, &[], None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {reply}");
    }
    server.shutdown().await.unwrap();

    // Zu groß wird abgewiesen, nicht gekürzt, auf beiden Wegen.
    let server = fixture.start("", "max_response_bytes = 100").await;
    let addr = server.local_addr();
    let query = json!({"collection": "notizen", "query": "Bescheid"});
    let (status, reply) = send(addr, Method::POST, "/v1/search", &[], Some(query.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["error"]["code"], "response_too_large");
    let (_, text) = tool(addr, "", MODERN, "contextra_search", query).await;
    assert!(
        text.contains("response_too_large") && !text.contains("Bescheid"),
        "{text}"
    );
    server.shutdown().await.unwrap();
}

/// Über HTTP gibt es nur Lesewerkzeuge; ein Löschversuch ändert nichts (`D-225`, `D-243`).
#[tokio::test(flavor = "multi_thread")]
async fn nur_lesende_werkzeuge() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let addr = server.local_addr();
    let (_, body) = request(addr, MODERN, "tools/list", json!({})).await;
    let tools = body["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "contextra_search",
            "contextra_recall",
            "contextra_collections",
            "contextra_documents",
            "contextra_get"
        ]
    );
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    let before = documents(addr, "").await;
    for name in [
        "contextra_erase",
        "contextra_delete",
        "contextra_purge",
        "contextra_insert",
        "contextra_drop_collection",
    ] {
        for version in [MODERN, LEGACY] {
            let params = json!({"name": name, "arguments": {"collection": "notizen"}});
            let (_, body) = request(addr, version, "tools/call", params).await;
            assert_eq!(body["error"]["code"], -32602, "{name}: {body}");
        }
        let (status, _) = request(addr, LEGACY, name, json!({"collection": "notizen"})).await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(documents(addr, "").await, before);
    server.shutdown().await.unwrap();
}

/// Das Ende wartet auf eine laufende MCP-Anfrage, bevor die Stores schließen (`D-225`: nichts
/// wird mitten in der Arbeit abgerissen).
#[tokio::test(flavor = "multi_thread")]
async fn ende_beantwortet_laufende_mcp_anfrage() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let addr = server.local_addr();
    let params = json!({"name": "contextra_search",
                        "arguments": {"collection": "notizen", "query": "Bescheid"}});
    let (headers, body) = message(MODERN, "tools/call", params);
    let body = body.to_string();
    let head: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n{head}\r\n{body}",
        body.len()
    );
    let (first, rest) = request.split_at(request.len() - 10);
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(first.as_bytes()).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let shutdown = tokio::spawn(server.shutdown());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!shutdown.is_finished());
    stream.write_all(rest.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("\"isError\":false"), "{answer}");
    shutdown.await.unwrap().unwrap();
}

/// Prüft `value` gegen den Ausschnitt von JSON Schema, den die Beschreibung nutzt.
fn check(document: &Value, schema: &Value, value: &Value, at: &str) {
    if let Some(name) = schema["$ref"].as_str() {
        let target = document.pointer(name.trim_start_matches('#')).expect(name);
        return check(document, target, value, at);
    }
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let allowed: Vec<&str> = match &schema["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(t) => t.iter().filter_map(Value::as_str).collect(),
        _ => panic!("{at}: Schema ohne Typ"),
    };
    assert!(
        allowed.contains(&kind) || (kind == "integer" && allowed.contains(&"number")),
        "{at}: {kind} statt {allowed:?}"
    );
    if let Some(object) = value.as_object() {
        for required in schema["required"].as_array().into_iter().flatten() {
            let required = required.as_str().unwrap();
            assert!(object.contains_key(required), "{at}: {required} fehlt");
        }
        let Some(properties) = schema["properties"].as_object() else {
            return;
        };
        for (name, value) in object {
            match properties.get(name) {
                Some(schema) => check(document, schema, value, &format!("{at}.{name}")),
                None => assert_eq!(
                    schema["additionalProperties"], true,
                    "{at}: {name} ist nicht beschrieben"
                ),
            }
        }
    }
    for item in value.as_array().into_iter().flatten() {
        check(document, &schema["items"], item, at);
    }
}

/// Jede beschriebene Route antwortet, und ihre Antworten passen zu den Schemata.
#[tokio::test(flavor = "multi_thread")]
async fn beschreibung_passt_zum_server() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let addr = server.local_addr();
    let (status, document) = send(addr, Method::GET, "/v1/openapi.json", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = documents(addr, "").await;
    let key = listed["documents"][0]["doc_key"].as_str().unwrap();

    let query = json!({"collection": "notizen", "query": "Bescheid"});
    let mut checked = 0;
    for (path, item) in document["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            let url = path
                .replace("{collection}", "notizen")
                .replace("{doc_key}", key);
            let method: Method = method.to_uppercase().parse().unwrap();
            let body = (method == Method::POST).then(|| query.clone());
            // Ein Körper mit nur den Pflichtfeldern genügt laut Beschreibung.
            if body.is_some() {
                let reference =
                    operation["requestBody"]["content"]["application/json"]["schema"].clone();
                check(&document, &reference, &query, path);
            }
            let (status, reply) = send(addr, method.clone(), &url, &[], body).await;
            assert_eq!(status, StatusCode::OK, "{method} {path}: {reply}");
            let schema = &operation["responses"]["200"]["content"]["application/json"]["schema"];
            check(&document, schema, &reply, path);
            checked += 1;
        }
    }
    assert_eq!(checked, 7);
    // Fehler haben auf jedem Weg dieselbe Gestalt.
    let error = json!({"$ref": "#/components/schemas/Error"});
    for url in ["/v1/collections/fehlt/documents", "/v1/collections?limit=0"] {
        let (status, reply) = send(addr, Method::GET, url, &[], None).await;
        assert!(status.is_client_error());
        check(&document, &error, &reply, url);
    }
    server.shutdown().await.unwrap();
}

/// `L-5`: Ein gelöschtes Dokument erscheint weder in der Liste noch im Zähler noch im Abruf.
#[tokio::test(flavor = "multi_thread")]
async fn geloeschtes_bleibt_auf_jedem_weg_weg() {
    let fixture = Fixture::new().await;
    let server = fixture.start("", "").await;
    let (_, body) = send(
        server.local_addr(),
        Method::GET,
        "/v1/collections/notizen/documents",
        &[],
        None,
    )
    .await;
    let documents = body["documents"].as_array().unwrap().clone();
    assert_eq!(documents.len(), 3, "{body}");
    let gone = documents
        .iter()
        .find(|d| d["source"].as_str().unwrap().ends_with("eins.txt"))
        .unwrap()
        .clone();
    server.shutdown().await.unwrap();

    let db = contextra::open(fixture.dir.path().join("akten"))
        .await
        .unwrap();
    let collection = CollectionName::try_new("notizen".to_string()).unwrap();
    db.delete_source(&collection, gone["source"].as_str().unwrap(), true)
        .await
        .unwrap();
    db.close().await.unwrap();

    let server = fixture.start("", "").await;
    let addr = server.local_addr();
    let (_, body) = send(
        addr,
        Method::GET,
        "/v1/collections/notizen/documents",
        &[],
        None,
    )
    .await;
    let left = body["documents"].as_array().unwrap();
    assert_eq!(left.len(), 2, "{body}");
    assert!(
        left.iter().all(|d| d["doc_key"] != gone["doc_key"]),
        "{body}"
    );
    let (_, body) = send(addr, Method::GET, "/v1/collections", &[], None).await;
    assert_eq!(body["collections"][0]["documents"], 2, "{body}");
    let path = format!(
        "/v1/collections/notizen/documents/{}",
        gone["doc_key"].as_str().unwrap()
    );
    let (status, body) = send(addr, Method::GET, &path, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    server.shutdown().await.unwrap();
}
