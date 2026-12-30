//! Anmeldung und Rechte (`B-1201`, `INV-ACL-1`): Rechtematrix über jede Oberfläche, Token- und
//! Schlüsselprüfung, Ausfall des Ausstellers. Der Aussteller läuft im Test auf Loopback; sein
//! Schlüssel entsteht zur Laufzeit. Oberflächen: REST (`B-1201`, `B-1203`) und MCP in beiden
//! Fassungen; MCP muss genau das liefern, was REST liefert.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod gemeinsam;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use contextra::{Clock, CollectionName, ContextraBuilder, SystemClock};
use contextra_server::{generate_access_key, Config, Server};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use reqwest::StatusCode;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::TlsAcceptor;

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now() -> u64 {
    SystemClock::new().now_unix_nanos() / 1_000_000_000
}

struct Signer {
    kid: &'static str,
    pair: EcdsaKeyPair,
}

impl Signer {
    fn new(kid: &'static str) -> Self {
        let rng = SystemRandom::new();
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref(), &rng)
                .unwrap();
        Self { kid, pair }
    }

    fn jwk(&self) -> Value {
        let point = self.pair.public_key().as_ref();
        json!({"kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": self.kid,
               "x": b64(&point[1..33]), "y": b64(&point[33..65])})
    }

    fn sign(&self, header: &Value, claims: &Value) -> String {
        let message = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let signature = self
            .pair
            .sign(&SystemRandom::new(), message.as_bytes())
            .unwrap();
        format!("{message}.{}", b64(signature.as_ref()))
    }

    fn token(&self, claims: &Value) -> String {
        self.sign(&json!({"alg": "ES256", "kid": self.kid}), claims)
    }
}

#[derive(Default)]
struct Behaviour {
    jwks: Vec<Value>,
    /// Die Discovery nennt diesen statt des eigenen Ausstellers.
    other_issuer: Option<String>,
    down: bool,
    redirect: bool,
    delay: Duration,
    padding: usize,
}

struct IssuerState {
    url: String,
    behaviour: Mutex<Behaviour>,
    jwks_hits: AtomicUsize,
}

/// Aussteller auf Loopback.
struct Issuer {
    state: Arc<IssuerState>,
    signer: Signer,
}

async fn discovery(State(state): State<Arc<IssuerState>>) -> Response {
    let (issuer, down, redirect, delay, padding) = {
        let b = state.behaviour.lock().unwrap();
        let issuer = b.other_issuer.clone().unwrap_or_else(|| state.url.clone());
        (issuer, b.down, b.redirect, b.delay, b.padding)
    };
    tokio::time::sleep(delay).await;
    if down {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if redirect {
        let target = format!("{}/anderswo", state.url);
        return (StatusCode::FOUND, [("location", target)]).into_response();
    }
    axum::Json(json!({
        "issuer": issuer,
        "jwks_uri": format!("{}/jwks", state.url),
        "fuellung": "x".repeat(padding),
    }))
    .into_response()
}

async fn moved(State(state): State<Arc<IssuerState>>) -> Response {
    axum::Json(json!({"issuer": state.url, "jwks_uri": format!("{}/jwks", state.url)}))
        .into_response()
}

async fn jwks(State(state): State<Arc<IssuerState>>) -> Response {
    state.jwks_hits.fetch_add(1, Ordering::SeqCst);
    let b = state.behaviour.lock().unwrap();
    if b.down {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    axum::Json(json!({"keys": b.jwks})).into_response()
}

/// Ohne `axum::serve`: Dessen Feature zöge `axum` in die tokio-Ausnahmen von `deny.toml`.
async fn serve(listener: tokio::net::TcpListener, router: axum::Router, tls: Option<TlsAcceptor>) {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let service = TowerToHyperService::new(router.clone());
        let tls = tls.clone();
        tokio::spawn(async move {
            // Ein abgebrochener Abruf oder abgelehntes Zertifikat ist in diesen Tests gewollt.
            let served = match tls {
                None => http(stream, service).await,
                Some(tls) => match tls.accept(stream).await {
                    Ok(stream) => http(stream, service).await,
                    Err(e) => Err(e.to_string()),
                },
            };
            if let Err(e) = served {
                eprintln!("Test-Aussteller: {e}");
            }
        });
    }
}

async fn http<S>(stream: S, service: TowerToHyperService<axum::Router>) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await
        .map_err(|e| e.to_string())
}

impl Issuer {
    async fn start() -> Self {
        Self::start_with(None).await
    }

    async fn start_with(tls: Option<TlsAcceptor>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let signer = Signer::new("k1");
        let state = Arc::new(IssuerState {
            url: format!(
                "{}://{}",
                if tls.is_some() { "https" } else { "http" },
                listener.local_addr().unwrap()
            ),
            behaviour: Mutex::new(Behaviour {
                jwks: vec![signer.jwk()],
                ..Behaviour::default()
            }),
            jwks_hits: AtomicUsize::new(0),
        });
        let router = axum::Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/anderswo", get(moved))
            .route("/jwks", get(jwks))
            .with_state(Arc::clone(&state));
        tokio::spawn(serve(listener, router, tls));
        Self { state, signer }
    }

    fn set(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.state.behaviour.lock().unwrap());
    }

    fn hits(&self) -> usize {
        self.state.jwks_hits.load(Ordering::SeqCst)
    }

    fn claims(&self, groups: &[&str]) -> Value {
        json!({"iss": self.state.url, "aud": "contextra", "exp": now() + 600,
               "sub": "person", "groups": groups})
    }

    fn token(&self, groups: &[&str]) -> String {
        self.signer.token(&self.claims(groups))
    }

    fn config(&self, extra: &str) -> String {
        format!(
            "[auth.oidc]\nissuer = \"{}\"\naudience = \"contextra\"\nalgorithms = [\"ES256\"]\n{extra}\n",
            self.state.url
        )
    }
}

/// `(Store, Collection, Dokument, Label)`.
const DOCS: [(&str, &str, &str, Option<&str>); 7] = [
    ("akten", "notizen", "offen", None),
    ("akten", "notizen", "alle", Some("alle")),
    ("akten", "notizen", "finanz", Some("finanz")),
    ("akten", "notizen", "vorstand", Some("vorstand")),
    ("akten", "intern", "intern", Some("finanz")),
    ("zweit", "notizen", "zweitalle", Some("alle")),
    ("zweit", "notizen", "zweitfinanz", Some("finanz")),
];

struct Fixture {
    dir: tempfile::TempDir,
    /// Dokumentname → `doc_key`.
    keys: BTreeMap<String, String>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("quelle")).unwrap();
        let mut keys = BTreeMap::new();
        for store in ["akten", "zweit"] {
            std::fs::create_dir(dir.path().join(store)).unwrap();
            let db = ContextraBuilder::new(dir.path().join(store))
                .with_deletion_list(dir.path().join(format!("liste-{store}")))
                .build()
                .await
                .unwrap();
            for (_, collection, name, label) in DOCS.iter().filter(|d| d.0 == store) {
                let path: PathBuf = dir.path().join("quelle").join(format!("datei_{name}.txt"));
                std::fs::write(&path, format!("Bescheid MARKE{name}")).unwrap();
                let collection = CollectionName::try_new((*collection).to_string()).unwrap();
                let labels = label.iter().map(|l| Box::<str>::from(*l)).collect();
                contextra::ingest_path_with_labels(&db, &collection, path, labels)
                    .await
                    .unwrap();
            }
            for name in db.collections().await.unwrap() {
                let handle = db.collection(&name).await.unwrap();
                for (key, source, _) in handle.source_keys().unwrap() {
                    let stem = std::path::Path::new(&source.uri).file_stem().unwrap();
                    let name = stem.to_str().unwrap().replacen("datei_", "", 1);
                    keys.insert(name, contextra::encode_hex(key.as_bytes()));
                }
            }
            db.close().await.unwrap();
        }
        assert_eq!(keys.len(), DOCS.len());
        Self { dir, keys }
    }

    async fn start(&self, auth: &str) -> Server {
        let path = self.dir.path().join("server.toml");
        let text = format!(
            "listen = \"127.0.0.1:0\"\n[access]\npublic_labels = [\"alle\"]\n{auth}\n\
             [[store]]\nname = \"akten\"\ndata_dir = \"akten\"\n\
             [[store]]\nname = \"zweit\"\ndata_dir = \"zweit\"\n"
        );
        std::fs::write(&path, text).unwrap();
        Server::start(Config::load(&path).unwrap()).await.unwrap()
    }
}

fn grant(
    kind: &str,
    head: &str,
    role: &str,
    label: &str,
    store: &str,
    collections: &str,
) -> String {
    let labels = if label.is_empty() {
        String::new()
    } else {
        format!("\"{label}\"")
    };
    format!(
        "[[auth.{kind}]]\n{head}\nroles = [\"{role}\"]\nlabels = [{labels}]\n\
         stores = [\"{store}\"]\ncollections = [{collections}]\n"
    )
}

fn groups() -> String {
    [
        ("finanz", "lesen", "finanz", "akten", ""),
        ("vorstand", "lesen", "vorstand", "akten", ""),
        ("zweitleser", "lesen", "", "zweit", ""),
        ("nurnotizen", "lesen", "finanz", "akten", "\"notizen\""),
        ("verwaltung", "verwaltung", "", "akten", ""),
        ("datenschutz", "datenschutz", "finanz", "akten", ""),
        ("pflege", "pflegen", "finanz", "akten", ""),
    ]
    .iter()
    .map(|(name, role, label, store, col)| {
        grant(
            "group",
            &format!("name = \"{name}\""),
            role,
            label,
            store,
            col,
        )
    })
    .collect()
}

/// Ein Zugriffsschlüssel und seine Konfiguration.
fn key(name: &str, extra: &str, store: &str, collections: &str) -> (String, String) {
    let (secret, hash) = generate_access_key().unwrap();
    let head = format!("name = \"{name}\"\nsha256 = \"{hash}\"\n{extra}");
    (
        secret,
        grant("key", &head, "lesen", "finanz", store, collections),
    )
}

struct Reply {
    status: StatusCode,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }
}

async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    auth: &[&str],
    body: Option<Value>,
) -> Reply {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client.request(method.parse().unwrap(), format!("http://{addr}{path}"));
    for value in auth {
        request = request.header("authorization", *value);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    Reply {
        status: response.status(),
        text: response.text().await.unwrap(),
    }
}

async fn search(addr: SocketAddr, token: &str, store: Option<&str>, col: &str, q: &str) -> Reply {
    let mut body = json!({"collection": col, "query": q, "k": 50});
    if let Some(store) = store {
        body["store"] = json!(store);
    }
    let auth = format!("Bearer {token}");
    let auth: &[&str] = if token.is_empty() { &[] } else { &[&auth] };
    call(addr, "POST", "/v1/search", auth, Some(body)).await
}

async fn status_of(addr: SocketAddr, token: &str) -> StatusCode {
    search(addr, token, Some("akten"), "notizen", "Bescheid")
        .await
        .status
}

fn hits(reply: &Reply) -> BTreeSet<String> {
    reply.json()["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            let source = h["source"].as_str().unwrap();
            let stem = std::path::Path::new(source).file_stem().unwrap();
            stem.to_str().unwrap().replacen("datei_", "", 1)
        })
        .collect()
}

/// Keine Antwort nennt Marke oder Dateiname eines Dokuments außerhalb von `allowed`.
fn assert_no_leak(reply: &Reply, allowed: &[&str], context: &str) {
    for (_, _, name, _) in DOCS {
        if !allowed.contains(&name) {
            for needle in [format!("MARKE{name}"), format!("datei_{name}.")] {
                assert!(!reply.text.contains(&needle), "{context}: {}", reply.text);
            }
        }
    }
}

async fn fetch(addr: SocketAddr, token: &str, path: &str) -> Reply {
    let auth = format!("Bearer {token}");
    let auth: &[&str] = if token.is_empty() { &[] } else { &[&auth] };
    call(addr, "GET", path, auth, None).await
}

async fn context(addr: SocketAddr, token: &str, store: &str, col: &str) -> Reply {
    let body = json!({"store": store, "collection": col, "query": "Bescheid"});
    let auth = format!("Bearer {token}");
    call(addr, "POST", "/v1/context", &[&auth], Some(body)).await
}

/// Ruft das Werkzeug in beiden MCP-Fassungen auf; es muss liefern, was `rest` geliefert hat,
/// Treffer wie Ablehnung.
async fn same_over_mcp(
    addr: SocketAddr,
    token: &str,
    tool: &str,
    arguments: &Value,
    rest: &Reply,
    context: &str,
) {
    for version in [gemeinsam::MODERN, gemeinsam::LEGACY] {
        let context = format!("{context}: {tool} über MCP {version}");
        let (status, text) = gemeinsam::tool(addr, token, version, tool, arguments.clone()).await;
        assert_eq!(status, StatusCode::OK, "{context}: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        let result = &body["result"];
        let expected = rest.json();
        if rest.status == StatusCode::OK {
            assert_eq!(result["isError"], false, "{context}: {text}");
            assert_eq!(result["structuredContent"], expected, "{context}");
            let content: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(content, expected, "{context}");
        } else {
            let error = &expected["error"];
            let expected = format!(
                "{}: {}",
                error["code"].as_str().unwrap(),
                error["message"].as_str().unwrap()
            );
            assert_eq!(result["isError"], true, "{context}: {text}");
            assert_eq!(result["content"][0]["text"], expected, "{context}");
            assert!(result["structuredContent"].is_null(), "{context}");
        }
    }
}

fn stems(entries: &Value) -> BTreeSet<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            let source = h["source"].as_str().unwrap();
            let stem = std::path::Path::new(source).file_stem().unwrap();
            stem.to_str().unwrap().replacen("datei_", "", 1)
        })
        .collect()
}

/// Kontext, Dokumentliste und Einzelabruf einer Person in einer Collection.
async fn reading_surfaces(
    addr: SocketAddr,
    fixture: &Fixture,
    token: &str,
    (store, col): (&str, &str),
    want: Want,
    who: &str,
) {
    let allowed: &[&str] = match want {
        Sees(docs) => docs,
        _ => &[],
    };
    let expected: BTreeSet<String> = allowed.iter().map(ToString::to_string).collect();
    let here = format!("{who} {store}/{col}");

    // Kontext: wie die Suche.
    let reply = context(addr, token, store, col).await;
    match want {
        Sees(_) => {
            assert_eq!(reply.status, StatusCode::OK, "{here}: {}", reply.text);
            assert_eq!(stems(&reply.json()["citations"]), expected, "{here}");
        }
        Forbidden => assert_eq!(reply.status, StatusCode::FORBIDDEN, "{here}"),
        NoStore => assert_eq!(reply.text, context(addr, token, "fehlt", col).await.text),
        NoCollection => assert_eq!(reply.text, context(addr, token, store, "fehlt").await.text),
    }
    assert_no_leak(&reply, allowed, &here);
    let arguments = json!({"store": store, "collection": col, "query": "Bescheid"});
    same_over_mcp(addr, token, "contextra_recall", &arguments, &reply, &here).await;
    let found = search(addr, token, Some(store), col, "Bescheid").await;
    let arguments = json!({"store": store, "collection": col, "query": "Bescheid", "k": 50});
    same_over_mcp(addr, token, "contextra_search", &arguments, &found, &here).await;

    // Dokumentliste: ohne sichtbares Dokument wie eine Collection, die es nicht gibt.
    let path = |c: &str, s: &str| format!("/v1/collections/{c}/documents?store={s}");
    let reply = fetch(addr, token, &path(col, store)).await;
    match want {
        Forbidden => assert_eq!(reply.status, StatusCode::FORBIDDEN, "{here}"),
        Sees(docs) if !docs.is_empty() => {
            assert_eq!(reply.status, StatusCode::OK, "{here}: {}", reply.text);
            assert_eq!(stems(&reply.json()["documents"]), expected, "{here}");
            assert_eq!(reply.json()["next"], Value::Null, "{here}");
        }
        _ => {
            assert_eq!(
                reply.status,
                StatusCode::NOT_FOUND,
                "{here}: {}",
                reply.text
            );
            let (other_store, other_col) = match want {
                NoStore => ("fehlt", col),
                _ => (store, "fehlt"),
            };
            let missing = fetch(addr, token, &path(other_col, other_store)).await;
            assert_eq!(reply.text, missing.text, "{here}");
        }
    }
    assert_no_leak(&reply, allowed, &here);
    let arguments = json!({"store": store, "collection": col});
    same_over_mcp(
        addr,
        token,
        "contextra_documents",
        &arguments,
        &reply,
        &here,
    )
    .await;

    // Einzelabruf jedes Dokuments dieser Collection.
    let path = |key: &str| format!("/v1/collections/{col}/documents/{key}?store={store}");
    let missing = fetch(addr, token, &path("00ff00ff")).await;
    for (_, _, name, _) in DOCS.iter().filter(|d| d.0 == store && d.1 == col) {
        let key = &fixture.keys[*name];
        let here = format!("{here} Dokument {name}");
        let reply = fetch(addr, token, &path(key)).await;
        if allowed.contains(name) {
            assert_eq!(reply.status, StatusCode::OK, "{here}: {}", reply.text);
            assert!(reply.text.contains(&format!("MARKE{name}")), "{here}");
        } else {
            assert_eq!(reply.status, missing.status, "{here}: {}", reply.text);
            assert_eq!(reply.text, missing.text, "{here}");
        }
        assert_no_leak(&reply, allowed, &here);
        let arguments = json!({"store": store, "collection": col, "doc_key": key});
        same_over_mcp(addr, token, "contextra_get", &arguments, &reply, &here).await;
    }
}

/// Die Liste der Collections nennt nur, was sichtbare Dokumente hat, und zählt nur diese.
async fn collection_lists(addr: SocketAddr, token: &str, wants: &[Want; 3], who: &str) {
    for store in ["akten", "zweit", "fehlt"] {
        let here = format!("{who} Collections {store}");
        let areas = || AREAS.iter().zip(wants).filter(|(a, _)| a.0 == store);
        let reply = fetch(addr, token, &format!("/v1/collections?store={store}")).await;
        let forbidden = wants.iter().all(|w| matches!(w, Forbidden));
        let readable = areas().any(|(_, w)| !matches!(w, NoStore | Forbidden));
        if forbidden {
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{here}");
        } else if readable {
            assert_eq!(reply.status, StatusCode::OK, "{here}: {}", reply.text);
            let expected: BTreeMap<&str, u64> = areas()
                .filter_map(|((_, col), want)| match want {
                    Sees(docs) if !docs.is_empty() => Some((*col, docs.len() as u64)),
                    _ => None,
                })
                .collect();
            let body = reply.json();
            let listed: BTreeMap<&str, u64> = body["collections"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| {
                    (
                        c["name"].as_str().unwrap(),
                        c["documents"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(listed, expected, "{here}");
        } else {
            let missing = fetch(addr, token, "/v1/collections?store=fehlt").await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{here}");
            assert_eq!(reply.text, missing.text, "{here}");
        }
        assert_no_leak(&reply, &[], &here);
        let arguments = json!({"store": store});
        same_over_mcp(
            addr,
            token,
            "contextra_collections",
            &arguments,
            &reply,
            &here,
        )
        .await;
    }
}

#[derive(Clone, Copy)]
enum Want {
    /// Kein Leserecht.
    Forbidden,
    /// Wie ein Store, den es nicht gibt.
    NoStore,
    /// Wie eine Collection, die es nicht gibt.
    NoCollection,
    Sees(&'static [&'static str]),
}

use Want::{Forbidden, NoCollection, NoStore, Sees};

const AREAS: [(&str, &str); 3] = [
    ("akten", "notizen"),
    ("akten", "intern"),
    ("zweit", "notizen"),
];

/// Person, Gruppe, Rolle und Schlüssel gegen jede Oberfläche: nichts außerhalb der Rechte.
#[tokio::test(flavor = "multi_thread")]
async fn rechtematrix() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let (crm, crm_config) = key("crm", "", "akten", "\"notizen\"");
    let (other, other_config) = key("anderer", "", "zweit", "");
    let server = fixture
        .start(&format!(
            "{}{}{crm_config}{other_config}",
            issuer.config(""),
            groups()
        ))
        .await;
    let addr = server.local_addr();
    let token = |g: &[&str]| issuer.token(g);
    let matrix: Vec<(&str, String, [Want; 3])> = vec![
        ("ohne Gruppe", token(&[]), [Forbidden; 3]),
        ("fremde Gruppe", token(&["unbekannt"]), [Forbidden; 3]),
        ("Datenschutz", token(&["datenschutz"]), [Forbidden; 3]),
        ("Pflegen", token(&["pflege"]), [Forbidden; 3]),
        (
            "finanz",
            token(&["finanz"]),
            [Sees(&["alle", "finanz"]), Sees(&["intern"]), NoStore],
        ),
        (
            "vorstand",
            token(&["vorstand"]),
            [Sees(&["alle", "vorstand"]), Sees(&[]), NoStore],
        ),
        (
            "finanz und vorstand",
            token(&["finanz", "vorstand"]),
            [
                Sees(&["alle", "finanz", "vorstand"]),
                Sees(&["intern"]),
                NoStore,
            ],
        ),
        (
            "Label wirkt nicht im anderen Store",
            token(&["finanz", "zweitleser"]),
            [
                Sees(&["alle", "finanz"]),
                Sees(&["intern"]),
                Sees(&["zweitalle"]),
            ],
        ),
        (
            "nur eine Collection",
            token(&["nurnotizen"]),
            [Sees(&["alle", "finanz"]), NoCollection, NoStore],
        ),
        (
            "Verwaltung",
            token(&["verwaltung"]),
            [Sees(&["offen", "alle"]), Sees(&[]), NoStore],
        ),
        (
            "Schlüssel crm",
            crm.clone(),
            [Sees(&["alle", "finanz"]), NoCollection, NoStore],
        ),
        (
            "Schlüssel anderer",
            other.clone(),
            [NoStore, NoStore, Sees(&["zweitalle", "zweitfinanz"])],
        ),
    ];

    for (who, token, wants) in &matrix {
        for ((store, col), want) in AREAS.iter().zip(wants) {
            let context = format!("{who} {store}/{col}");
            let allowed: &[&str] = match want {
                Sees(docs) => docs,
                _ => &[],
            };
            let reply = search(addr, token, Some(store), col, "Bescheid").await;
            match want {
                Sees(docs) => {
                    assert_eq!(reply.status, StatusCode::OK, "{context}: {}", reply.text);
                    let expected = docs.iter().map(ToString::to_string).collect();
                    assert_eq!(hits(&reply), expected, "{context}");
                }
                Forbidden => assert_eq!(reply.status, StatusCode::FORBIDDEN, "{context}"),
                NoStore => {
                    let missing = search(addr, token, Some("fehlt"), col, "Bescheid").await;
                    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{context}");
                    assert_eq!(reply.text, missing.text, "{context}");
                }
                NoCollection => {
                    let missing = search(addr, token, Some(store), "fehlt", "Bescheid").await;
                    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{context}");
                    assert_eq!(reply.text, missing.text, "{context}");
                }
            }
            assert_no_leak(&reply, allowed, &context);
            reading_surfaces(addr, &fixture, token, (store, col), *want, who).await;
            // Gezielt nach jedem fremden Dokument suchen.
            for (_, _, name, _) in DOCS {
                if !allowed.contains(&name) {
                    let reply =
                        search(addr, token, Some(store), col, &format!("MARKE{name}")).await;
                    assert_no_leak(&reply, allowed, &context);
                }
            }
        }

        collection_lists(addr, token, wants, who).await;

        // Ohne Angabe des Stores zählen nur die eigenen.
        let visible: BTreeSet<&str> = AREAS
            .iter()
            .zip(wants)
            .filter(|(_, w)| !matches!(w, NoStore | Forbidden))
            .map(|((store, _), _)| *store)
            .collect();
        let reply = search(addr, token, None, "notizen", "Bescheid").await;
        let expected = match visible.len() {
            0 => StatusCode::FORBIDDEN,
            1 => StatusCode::OK,
            _ => StatusCode::BAD_REQUEST,
        };
        assert_eq!(reply.status, expected, "{who}: {}", reply.text);
        if let (Some(store), 1) = (visible.iter().next(), visible.len()) {
            let at = usize::from(*store == "zweit") * 2;
            if let Sees(docs) = wants[at] {
                assert_eq!(
                    hits(&reply),
                    docs.iter().map(ToString::to_string).collect(),
                    "{who}"
                );
            }
        }

        // Zustand: Zähler und Store-Namen nur für die Verwaltung, und nur ihre Stores.
        let auth = format!("Bearer {token}");
        let health = call(addr, "GET", "/v1/health", &[&auth], None).await;
        assert_eq!(health.status, StatusCode::OK, "{who}");
        assert_no_leak(&health, &[], who);
        if *who == "Verwaltung" {
            let stores = health.json()["stores"].clone();
            assert_eq!(stores.as_array().unwrap().len(), 1, "{stores}");
            assert_eq!(stores[0]["name"], "akten");
        } else {
            assert_minimal_health(&health, who);
        }

        let unknown = call(addr, "GET", "/v1/documents", &[&auth], None).await;
        assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{who}");
        assert_no_leak(&unknown, &[], who);
    }

    // Ohne Anmeldung: nur der Gesamtzustand, sonst nichts.
    for (store, col) in AREAS.iter().chain([&("fehlt", "fehlt")]) {
        let reply = search(addr, "", Some(store), col, "Bescheid").await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_no_leak(&reply, &[], "ohne Anmeldung");
    }
    let key = &fixture.keys["offen"];
    for path in [
        "/v1/collections".to_string(),
        "/v1/collections/notizen/documents?store=akten".to_string(),
        format!("/v1/collections/notizen/documents/{key}?store=akten"),
    ] {
        let reply = fetch(addr, "", &path).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_no_leak(&reply, &[], &path);
    }
    for (version, method) in [
        (gemeinsam::MODERN, "server/discover"),
        (gemeinsam::MODERN, "tools/list"),
        (gemeinsam::LEGACY, "initialize"),
    ] {
        let (headers, body) = gemeinsam::message(version, method, json!({}));
        for token in ["", "ctx_falsch"] {
            let (status, text) = gemeinsam::post(addr, token, &headers, body.to_string()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}: {text}");
        }
    }
    let health = call(addr, "GET", "/v1/health", &[], None).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_minimal_health(&health, "ohne Anmeldung");
    server.shutdown().await.unwrap();
}

fn assert_minimal_health(health: &Reply, who: &str) {
    let body = health.json();
    let fields: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        BTreeSet::from(["status", "version", "schedule_running"]),
        "{who}: {body}"
    );
}

/// `*` gilt für jede angemeldete Person, aber nie ohne gültiges Token.
#[tokio::test(flavor = "multi_thread")]
async fn freigabe_fuer_alle_angemeldeten() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let everyone = grant("group", "name = \"*\"", "lesen", "", "akten", "");
    let server = fixture
        .start(&format!("{}{everyone}", issuer.config("")))
        .await;
    let addr = server.local_addr();
    let reply = search(addr, &issuer.token(&[]), None, "notizen", "Bescheid").await;
    assert_eq!(hits(&reply), BTreeSet::from(["alle".to_string()]));
    assert_eq!(status_of(addr, "").await, StatusCode::UNAUTHORIZED);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ungueltige_anmeldung_wird_abgewiesen() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let (good, good_config) = key("gut", "", "akten", "");
    let (old, old_config) = key("alt", "expires_unix_s = 1", "akten", "");
    let config = format!("{}{}{good_config}{old_config}", issuer.config(""), groups());
    // Auch mit erlaubtem Zugang ohne Anmeldung fällt Ungültiges nicht darauf zurück.
    for anonymous in [false, true] {
        let auth = format!("[auth]\nanonymous_loopback = {anonymous}\n{config}");
        let server = fixture.start(&auth).await;
        let addr = server.local_addr();
        let claims = issuer.claims(&["finanz"]);
        let with = |name: &str, value: Value| {
            let mut claims = claims.clone();
            if value.is_null() {
                claims.as_object_mut().unwrap().remove(name);
            } else {
                claims[name] = value;
            }
            issuer.signer.token(&claims)
        };
        let good_token = issuer.signer.token(&claims);
        assert_eq!(status_of(addr, &good_token).await, StatusCode::OK);
        assert_eq!(status_of(addr, &good).await, StatusCode::OK);

        let head = |header: &Value| issuer.signer.sign(header, &claims);
        let unsigned = format!(
            "{}.{}.",
            b64(br#"{"alg":"none","kid":"k1"}"#),
            b64(claims.to_string().as_bytes())
        );
        // Verwechslung der Verfahren: HMAC mit dem öffentlichen Schlüssel.
        let hmac_message = format!(
            "{}.{}",
            b64(br#"{"alg":"HS256","kid":"k1"}"#),
            b64(claims.to_string().as_bytes())
        );
        let secret = ring::hmac::Key::new(
            ring::hmac::HMAC_SHA256,
            issuer.signer.jwk().to_string().as_bytes(),
        );
        let hmac = format!(
            "{hmac_message}.{}",
            b64(ring::hmac::sign(&secret, hmac_message.as_bytes()).as_ref())
        );
        let other_payload = format!(
            "{}.{}.{}",
            good_token.split('.').next().unwrap(),
            b64(issuer.claims(&["vorstand"]).to_string().as_bytes()),
            good_token.split('.').nth(2).unwrap()
        );
        let bad: Vec<(&str, String)> = vec![
            ("abgelaufen", with("exp", json!(now() - 120))),
            ("noch nicht gültig", with("nbf", json!(now() + 120))),
            (
                "falscher Aussteller",
                with("iss", json!("https://a.example")),
            ),
            ("falscher Empfänger", with("aud", json!("anderer"))),
            ("ohne exp", with("exp", Value::Null)),
            ("ohne iss", with("iss", Value::Null)),
            ("ohne aud", with("aud", Value::Null)),
            ("exp als Text", with("exp", json!("4102444800"))),
            ("nbf als Text", with("nbf", json!("4102444800"))),
            ("none", unsigned),
            ("HS256", hmac),
            ("fremder Schlüssel", Signer::new("k1").token(&claims)),
            ("unbekannte Kennung", Signer::new("k9").token(&claims)),
            ("getauschter Inhalt", other_payload),
            (
                "falsches Verfahren",
                head(&json!({"alg": "RS256", "kid": "k1"})),
            ),
            ("kein JWT", "abc".into()),
            ("falscher Schlüssel", format!("ctx_{}", "0".repeat(64))),
            ("abgelaufener Schlüssel", old.clone()),
            ("Schlüssel gekürzt", good[..good.len() - 1].to_string()),
        ];
        for (name, token) in &bad {
            let reply = search(addr, token, Some("akten"), "notizen", "Bescheid").await;
            assert_eq!(
                reply.status,
                StatusCode::UNAUTHORIZED,
                "{name}: {}",
                reply.text
            );
            assert_no_leak(&reply, &[], name);
            assert!(!reply.text.contains(token.as_str()), "{name}");
            let auth = format!("Bearer {token}");
            let health = call(addr, "GET", "/v1/health", &[&auth], None).await;
            assert_eq!(health.status, StatusCode::UNAUTHORIZED, "{name}");
        }
        let bearer = format!("Bearer {good_token}");
        let basic = format!("Basic {good}");
        for (name, values) in [
            ("zweimal", vec![bearer.as_str(), bearer.as_str()]),
            ("Basic", vec![basic.as_str()]),
            ("leer", vec!["Bearer "]),
        ] {
            let body = json!({"store": "akten", "collection": "notizen", "query": "Bescheid"});
            let reply = call(addr, "POST", "/v1/search", &values, Some(body)).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{name}");
        }
        server.shutdown().await.unwrap();
    }
}

/// Ohne bekannten Schlüssel wird abgewiesen, Zugriffsschlüssel bleiben nutzbar.
#[tokio::test(flavor = "multi_thread")]
async fn aussteller_gestoert() {
    let fixture = Fixture::new().await;
    let (secret, key_config) = key("programm", "", "akten", "");
    type Fault = fn(&mut Behaviour);
    let faults: [(&str, Fault); 6] = [
        ("Fehler", |b| b.down = true),
        ("anderer Aussteller", |b| {
            b.other_issuer = Some("https://a.example".into());
        }),
        ("zu groß", |b| b.padding = 100_000),
        ("zu langsam", |b| b.delay = Duration::from_secs(30)),
        ("Umleitung", |b| b.redirect = true),
        ("keine Schlüssel", |b| b.jwks.clear()),
    ];
    for (name, fault) in faults {
        let issuer = Issuer::start().await;
        issuer.set(fault);
        let oidc = issuer.config("fetch_timeout_ms = 300\nfetch_max_bytes = 4096");
        let server = fixture
            .start(&format!("{oidc}{}{key_config}", groups()))
            .await;
        let addr = server.local_addr();
        let reply = search(
            addr,
            &issuer.token(&["finanz"]),
            None,
            "notizen",
            "Bescheid",
        )
        .await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{name}");
        assert_no_leak(&reply, &[], name);
        assert_eq!(status_of(addr, &secret).await, StatusCode::OK, "{name}");
        server.shutdown().await.unwrap();
    }
}

/// Bekannte Schlüssel überbrücken einen Ausfall; erfundene Kennungen lösen keine Abrufe aus.
#[tokio::test(flavor = "multi_thread")]
async fn schluessel_werden_begrenzt_abgerufen() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let server = fixture
        .start(&format!("{}{}", issuer.config(""), groups()))
        .await;
    let addr = server.local_addr();
    let token = issuer.token(&["finanz"]);
    assert_eq!(status_of(addr, &token).await, StatusCode::OK);
    for _ in 0..5 {
        let unknown = Signer::new("erfunden").token(&issuer.claims(&["finanz"]));
        assert_eq!(status_of(addr, &unknown).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(issuer.hits(), 1);
    issuer.set(|b| b.down = true);
    assert_eq!(status_of(addr, &token).await, StatusCode::OK);
    server.shutdown().await.unwrap();
}

/// Neue Schlüssel werden übernommen, entfernte und veraltete gelten nicht mehr.
#[tokio::test(flavor = "multi_thread")]
async fn schluesselwechsel_und_ablauf() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let oidc = issuer.config("keys_min_interval_s = 0\nkeys_refresh_s = 1\nkeys_expire_s = 3");
    let server = fixture.start(&format!("{oidc}{}", groups())).await;
    let addr = server.local_addr();
    let old = issuer.token(&["finanz"]);
    assert_eq!(status_of(addr, &old).await, StatusCode::OK);

    let next = Signer::new("k2");
    let new = next.token(&issuer.claims(&["finanz"]));
    issuer.set(|b| b.jwks = vec![next.jwk()]);
    assert_eq!(status_of(addr, &new).await, StatusCode::OK);
    assert_eq!(status_of(addr, &old).await, StatusCode::UNAUTHORIZED);

    issuer.set(|b| b.down = true);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    // Aufzufrischen, aber noch innerhalb der Höchstdauer.
    assert_eq!(status_of(addr, &new).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(status_of(addr, &new).await, StatusCode::SERVICE_UNAVAILABLE);
    server.shutdown().await.unwrap();
}

/// Ein nicht zugelassenes Verfahren erreicht den Aussteller gar nicht.
#[tokio::test(flavor = "multi_thread")]
async fn nur_zugelassene_verfahren() {
    let fixture = Fixture::new().await;
    let issuer = Issuer::start().await;
    let oidc = issuer.config("").replace("ES256", "RS256");
    let server = fixture.start(&format!("{oidc}{}", groups())).await;
    let reply = status_of(server.local_addr(), &issuer.token(&["finanz"])).await;
    assert_eq!(reply, StatusCode::UNAUTHORIZED);
    assert_eq!(issuer.hits(), 0);
    server.shutdown().await.unwrap();
}

/// Aussteller mit eigener CA: nur mit `ca_file` vertraut.
#[tokio::test(flavor = "multi_thread")]
async fn aussteller_ueber_https() {
    let fixture = Fixture::new().await;
    let signed = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    std::fs::write(fixture.dir.path().join("ca.pem"), signed.cert.pem()).unwrap();
    #[expect(deprecated, reason = "`ring` wie im Server")]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![signed.cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signed.signing_key.serialize_der())),
        )
        .unwrap();
    let issuer = Issuer::start_with(Some(TlsAcceptor::from(Arc::new(tls)))).await;
    for (extra, expected) in [
        ("ca_file = \"ca.pem\"", StatusCode::OK),
        ("", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let server = fixture
            .start(&format!("{}{}", issuer.config(extra), groups()))
            .await;
        let got = status_of(server.local_addr(), &issuer.token(&["finanz"])).await;
        assert_eq!(got, expected, "{extra}");
        server.shutdown().await.unwrap();
    }
}
