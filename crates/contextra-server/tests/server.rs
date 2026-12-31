//! Tests gegen den laufenden Server (`B-1202`): Zustand, Suche, TLS, Ende, Grenzen, Fristlauf,
//! Abweisung fremder Adressen. Anmeldung und Rechte prüft `anmeldung.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
#[cfg(unix)]
use std::io::BufRead;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use contextra::{Clock, CollectionName, ContextraBuilder, SystemClock};
use contextra_server::{Config, Server, ServerError};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Zugriffsschlüssel der Verwaltung: Nur sie sieht den Zustand der Stores.
const ADMIN: &str = "ctx_test-verwaltung";

/// Bestand mit einem unbeschrifteten, einem freigegebenen und einem beschränkten Dokument.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(fixture.data()).unwrap();
        std::fs::create_dir(fixture.dir.path().join("quelle")).unwrap();
        // Der Server verlangt eine Löschliste (`D-193`); der Bestand merkt sich ihren Pfad.
        let db = ContextraBuilder::new(fixture.data())
            .with_deletion_list(fixture.dir.path().join("loeschliste"))
            .build()
            .await
            .unwrap();
        let col = collection();
        db.ingest_path(&col, fixture.source("offen", "Bescheid ohne Etikett"))
            .await
            .unwrap();
        for (file, label) in [("alle", "alle"), ("geheim", "vorstand")] {
            let path = fixture.source(file, &format!("Bescheid {file}"));
            let labels = BTreeSet::from([Box::<str>::from(label)]);
            contextra::ingest_path_with_labels(&db, &col, path, labels)
                .await
                .unwrap();
        }
        db.close().await.unwrap();
        fixture
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("daten")
    }

    fn source(&self, name: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join("quelle").join(format!("{name}.txt"));
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Schreibt die Konfiguration; `top` steht vor den Abschnitten, `tables` danach.
    fn config_file(&self, top: &str, tables: &str) -> PathBuf {
        let path = self.dir.path().join("server.toml");
        let sha256 = contextra::encode_hex(
            ring::digest::digest(&ring::digest::SHA256, ADMIN.as_bytes()).as_ref(),
        );
        let tables = format!(
            "{tables}\n[auth]\nanonymous_loopback = true\n[[auth.key]]\nname = \"admin\"\n\
             sha256 = \"{sha256}\"\nroles = [\"verwaltung\"]\nstores = [\"akten\"]"
        );
        let text = format!(
            "listen = \"127.0.0.1:0\"\n{top}\n{tables}\n[[store]]\nname = \"akten\"\ndata_dir = \"daten\"\n"
        );
        let text = if top.contains("listen =") {
            text.replacen("listen = \"127.0.0.1:0\"\n", "", 1)
        } else {
            text
        };
        std::fs::write(&path, text).unwrap();
        path
    }

    fn config(&self, top: &str, tables: &str) -> Config {
        Config::load(&self.config_file(top, tables)).unwrap()
    }

    async fn start(&self, tables: &str) -> Server {
        Server::start(self.config("", tables)).await.unwrap()
    }
}

fn collection() -> CollectionName {
    CollectionName::try_new("notizen".to_string()).unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn search(addr: SocketAddr, body: Value) -> (StatusCode, Value) {
    let response = client()
        .post(format!("http://{addr}/v1/search"))
        .json(&body)
        .send()
        .await
        .unwrap();
    (response.status(), response.json().await.unwrap())
}

fn query() -> Value {
    json!({"collection": "notizen", "query": "Bescheid"})
}

/// Dateinamen der Treffer.
async fn visible(addr: SocketAddr) -> BTreeSet<String> {
    let (status, body) = search(addr, query()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            let source = h["source"].as_str().unwrap();
            let stem = Path::new(source).file_stem().unwrap();
            stem.to_str().unwrap().to_string()
        })
        .collect()
}

async fn health(addr: SocketAddr) -> Value {
    let response = client()
        .get(format!("http://{addr}/v1/health"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

/// Wartet, bis der erste Lauf des Fristtakts im Zustand steht.
async fn checked_health(addr: SocketAddr) -> Value {
    for _ in 0..600 {
        let body = health(addr).await;
        if !body["stores"][0]["last_check_unix_s"].is_null() {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("kein Fristlauf im Zustand");
}

#[tokio::test(flavor = "multi_thread")]
async fn zustand_und_unbekannte_wege() {
    let fixture = Fixture::new().await;
    let server = fixture.start("").await;
    let addr = server.local_addr();
    assert!(addr.ip().is_loopback());
    let body = checked_health(addr).await;
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["schedule_running"], true);
    assert_eq!(body["stores"][0]["name"], "akten");
    assert_eq!(body["stores"][0]["embedding"], "disabled");
    assert!(body["stores"][0]["purge_failure"].is_null());
    let status = client()
        .get(format!("http://{addr}/v1/documents"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NOT_FOUND);
    server.shutdown().await.unwrap();
}

/// Ohne Recht unsichtbar (`D-243` Nr. 3): Unbeschriftetes nur auf Einstellung, Beschränktes nie.
#[tokio::test(flavor = "multi_thread")]
async fn suche_zeigt_nur_freigegebenes() {
    let fixture = Fixture::new().await;
    for (access, expected) in [
        ("", vec![]),
        ("[access]\npublic_labels = [\"alle\"]", vec!["alle"]),
        ("[access]\nunlabeled_visible = true", vec!["offen"]),
        (
            "[access]\nunlabeled_visible = true\npublic_labels = [\"alle\"]",
            vec!["alle", "offen"],
        ),
    ] {
        let server = fixture.start(access).await;
        let expected: BTreeSet<String> = expected.into_iter().map(String::from).collect();
        assert_eq!(visible(server.local_addr()).await, expected, "{access}");
        server.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn suche_meldet_unbekanntes() {
    let fixture = Fixture::new().await;
    let server = fixture.start("").await;
    let addr = server.local_addr();
    for (body, status) in [
        (
            json!({"collection": "fehlt", "query": "x"}),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({"store": "fehlt", "collection": "notizen", "query": "x"}),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({"collection": "notizen", "query": " "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"collection": "notizen", "query": "x", "k": 0}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"collection": "notizen", "query": "x", "unbekannt": 1}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (got, reply) = search(addr, body.clone()).await;
        assert_eq!(got, status, "{body} -> {reply}");
        assert!(reply["error"]["code"].is_string(), "{reply}");
    }
    // Ohne Anmeldung nur Anfragen an localhost (DNS-Rebinding).
    let foreign = client()
        .post(format!("http://{addr}/v1/search"))
        .header("host", "angreifer.example")
        .json(&query())
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::MISDIRECTED_REQUEST);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn grenzen_je_anfrage() {
    let fixture = Fixture::new().await;
    let server = fixture
        .start(
            "[limits]\nmax_body_bytes = 200\nmax_query_bytes = 20\nmax_results = 3\n\
             max_concurrent_requests = 1\nrequest_timeout_ms = 1500",
        )
        .await;
    let addr = server.local_addr();
    let big = json!({"collection": "notizen", "query": "x".repeat(300)});
    assert_eq!(search(addr, big).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    let long = json!({"collection": "notizen", "query": "x".repeat(21)});
    assert_eq!(search(addr, long).await.0, StatusCode::BAD_REQUEST);
    let many = json!({"collection": "notizen", "query": "x", "k": 4});
    assert_eq!(search(addr, many).await.0, StatusCode::BAD_REQUEST);

    // Eine Anfrage, deren Körper nie vollständig kommt, belegt den einzigen Platz.
    let body = query().to_string();
    let mut slow = send_half(addr, &body).await;
    let (status, reply) = search(addr, query()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    assert_eq!(reply["error"]["code"], "too_busy");
    // Der Zustand antwortet auch unter Last.
    assert_eq!(health(addr).await["schedule_running"], true);
    let reply = read_response(&mut slow, "}}").await;
    assert!(reply.starts_with("HTTP/1.1 504"), "{reply}");
    drop(slow);
    assert_eq!(search(addr, query()).await.0, StatusCode::OK);
    server.shutdown().await.unwrap();
}

/// Schickt Kopf und halben Körper.
async fn send_half(addr: SocketAddr, body: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /v1/search HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{}",
        body.len(),
        &body[..body.len() / 2]
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    stream
}

async fn read_response(stream: &mut TcpStream, end: &str) -> String {
    let mut reply = Vec::new();
    let mut buffer = [0u8; 4096];
    let read = async {
        while !String::from_utf8_lossy(&reply).contains(end) {
            let n = stream.read(&mut buffer).await.unwrap();
            if n == 0 {
                break;
            }
            reply.extend_from_slice(&buffer[..n]);
        }
    };
    tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .unwrap();
    String::from_utf8(reply).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ende_beantwortet_laufende_anfragen() {
    let fixture = Fixture::new().await;
    let server = fixture.start("[access]\nunlabeled_visible = true").await;
    let addr = server.local_addr();
    let body = query().to_string();
    let mut running = send_half(addr, &body).await;
    let shutdown = tokio::spawn(server.shutdown());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!shutdown.is_finished(), "Ende wartet nicht auf die Anfrage");
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "nimmt beim Beenden noch an"
    );
    running
        .write_all(&body.as_bytes()[body.len() / 2..])
        .await
        .unwrap();
    let reply = read_response(&mut running, "deadline_hit").await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("offen.txt"), "{reply}");
    shutdown.await.unwrap().unwrap();
    // Die Verzeichnissperre ist frei.
    contextra::open(fixture.data())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
}

/// Eine hängende Verbindung hält das Ende nicht länger als die Frist auf.
#[tokio::test(flavor = "multi_thread")]
async fn ende_bricht_nach_der_frist_ab() {
    let fixture = Fixture::new().await;
    let server = fixture
        .start("[limits]\nshutdown_grace_ms = 300\nrequest_timeout_ms = 60000")
        .await;
    let _hanging = send_half(server.local_addr(), &query().to_string()).await;
    tokio::time::timeout(Duration::from_secs(20), server.shutdown())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tls() {
    let fixture = Fixture::new().await;
    let signed =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".into()])
            .unwrap();
    std::fs::write(fixture.dir.path().join("cert.pem"), signed.cert.pem()).unwrap();
    std::fs::write(
        fixture.dir.path().join("key.pem"),
        signed.signing_key.serialize_pem(),
    )
    .unwrap();
    let server = fixture
        .start("[tls]\ncert = \"cert.pem\"\nkey = \"key.pem\"")
        .await;
    let addr = server.local_addr();
    let trusting = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(signed.cert.pem().as_bytes()).unwrap())
        .build()
        .unwrap();
    let url = format!("https://{addr}/v1/health");
    let response = trusting.get(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // Ohne Vertrauen in das Zertifikat und im Klartext gibt es keine Antwort.
    assert!(client().get(&url).send().await.is_err());
    assert!(client()
        .get(format!("http://{addr}/v1/health"))
        .send()
        .await
        .is_err());
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fremde_adresse_und_fehlender_bestand() {
    let fixture = Fixture::new().await;
    let remote = fixture.config_file("listen = \"0.0.0.0:0\"", "");
    let err = Config::load(&remote).unwrap_err().to_string();
    assert!(err.contains("nur auf Loopback"), "{err}");
    // Auch eine im Programm gebaute Konfiguration wird abgewiesen.
    let mut config = fixture.config("", "");
    config.listen = SocketAddr::from(([0, 0, 0, 0], 0));
    let err = Server::start(config).await.unwrap_err();
    assert!(matches!(err, ServerError::Config(_)), "{err}");

    let mut config = fixture.config("", "");
    config.stores[0].data_dir = fixture.dir.path().join("vertippt");
    let err = Server::start(config).await.unwrap_err();
    assert!(err.to_string().contains("vertippt"), "{err}");
    assert!(!fixture.dir.path().join("vertippt").exists());
}

/// `P-2`, `D-193`: Ohne Löschliste startet der Server nicht und nennt den Grund.
#[tokio::test(flavor = "multi_thread")]
async fn ohne_loeschliste_kein_start() {
    let fixture = Fixture::new().await;
    std::fs::remove_file(fixture.dir.path().join("loeschliste")).unwrap();
    let err = Server::start(fixture.config("", "")).await.unwrap_err();
    assert!(err.to_string().contains("Löschliste"), "{err:?}");
}

/// Wanduhr, zehn Tage voraus: Jede Löschfrist ist überschritten.
struct LaterClock(SystemClock);

impl Clock for LaterClock {
    fn now_unix_nanos(&self) -> u64 {
        self.0.now_unix_nanos() + 10 * 24 * 3600 * 1_000_000_000
    }

    fn monotonic_nanos(&self) -> u64 {
        self.0.monotonic_nanos()
    }
}

/// Blendet ein Dokument aus und liefert die Zahl der noch vorhandenen Fassungen.
async fn retire(fixture: &Fixture) -> u64 {
    let db = contextra::open(fixture.data()).await.unwrap();
    let source = fixture.dir.path().join("quelle/offen.txt");
    db.delete_source(&collection(), source.to_str().unwrap(), true)
        .await
        .unwrap();
    let retired = db.doctor().await.unwrap().retired_records;
    db.close().await.unwrap();
    retired
}

async fn start_later(fixture: &Fixture) -> Server {
    let clock = Arc::new(LaterClock(SystemClock::new()));
    Server::start_with_clock(fixture.config("purge_check_ms = 100", ""), clock)
        .await
        .unwrap()
}

/// `B-761`: Der Server hält die Löschfrist ohne Zutun eines anderen Prozesses.
#[tokio::test(flavor = "multi_thread")]
async fn fristlauf_bereinigt() {
    let fixture = Fixture::new().await;
    assert!(retire(&fixture).await > 0);
    let server = start_later(&fixture).await;
    let body = checked_health(server.local_addr()).await;
    let store = &body["stores"][0];
    assert!(store["purge_failure"].is_null(), "{body}");
    assert!(!store["last_purge_unix_s"].is_null(), "{body}");
    assert_eq!(store["retired_records"], 0, "{body}");
    server.shutdown().await.unwrap();
    let db = ContextraBuilder::new(fixture.data()).build().await.unwrap();
    assert_eq!(db.doctor().await.unwrap().retired_records, 0);
    db.close().await.unwrap();
}

/// Ein Fristlauf, der `Purged` nicht nachweisen kann, steht im Zustand.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn gescheiterter_fristlauf_ist_sichtbar() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    assert!(retire(&fixture).await > 0);
    let sealed = fixture.data().join("unlesbar.bin");
    std::fs::write(&sealed, b"x").unwrap();
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        std::fs::read(&sealed).is_err(),
        "Test braucht einen Nutzer ohne root"
    );
    let server = start_later(&fixture).await;
    let body = checked_health(server.local_addr()).await;
    assert_eq!(body["status"], "degraded", "{body}");
    let why = body["stores"][0]["purge_failure"].as_str().unwrap_or("");
    assert!(why.contains("Bereinigung"), "{body}");
    assert!(body["stores"][0]["last_purge_unix_s"].is_null(), "{body}");
    // Ein späterer Takt darf den Befund nicht ohne Behebung verschwinden lassen.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let later = health(server.local_addr()).await;
    assert_eq!(later["status"], "degraded", "{later}");
    assert!(later["stores"][0]["purge_failure"].is_string(), "{later}");
    // Der Abschluss kann scheitern; wichtig ist nur, dass das Ende zurückkehrt.
    if let Err(e) = server.shutdown().await {
        assert!(matches!(e, ServerError::Close { .. }), "{e}");
    }
}

#[cfg(unix)]
#[test]
fn binary_endet_bei_signal_mit_null() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = runtime.block_on(Fixture::new());
    let config = fixture.config_file("", "");
    for signal in ["-TERM", "-INT"] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_contextra-server"))
            .arg(&config)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("lauscht auf 127.0.0.1:"), "{line}");
        let killed = std::process::Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(0), "{signal}: {status}");
        runtime.block_on(async {
            contextra::open(fixture.data())
                .await
                .unwrap()
                .close()
                .await
                .unwrap();
        });
    }
}

/// Ein gefundener Rest bleibt über die Wiederholungsläufe im Zustand.
#[tokio::test(flavor = "multi_thread")]
async fn gefundener_rest_bleibt_sichtbar() {
    let fixture = Fixture::new().await;
    assert!(retire(&fixture).await > 0);
    std::fs::write(fixture.data().join("rest.bin"), "Bescheid ohne Etikett").unwrap();
    let server = start_later(&fixture).await;
    let first = checked_health(server.local_addr()).await;
    assert_eq!(first["status"], "degraded", "{first}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let later = health(server.local_addr()).await;
    assert_eq!(later["status"], "degraded", "{later}");
    let why = later["stores"][0]["purge_failure"].as_str().unwrap_or("");
    assert!(why.contains("gescheitert"), "{later}");
    if let Err(e) = server.shutdown().await {
        assert!(matches!(e, ServerError::Close { .. }), "{e}");
    }
}

/// `B-786`: Ein Lauf, der wegen geteilten Texts nicht prüfen konnte, bleibt als Fehlschlag
/// stehen; kein Wiederholungslauf macht daraus `Purged`.
#[tokio::test(flavor = "multi_thread")]
async fn unvollstaendiger_lauf_bleibt_nachlesbar() {
    let fixture = Fixture::new().await;
    let db = contextra::open(fixture.data()).await.unwrap();
    for name in ["a", "b"] {
        let path = fixture.source(name, "wortgleicher Inhalt in zwei Dateien");
        db.ingest_path(&collection(), path).await.unwrap();
    }
    let source = fixture.dir.path().join("quelle/a.txt");
    db.delete_source(&collection(), source.to_str().unwrap(), true)
        .await
        .unwrap();
    db.close().await.unwrap();
    let server = start_later(&fixture).await;
    checked_health(server.local_addr()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let later = health(server.local_addr()).await;
    let store = &later["stores"][0];
    assert_eq!(later["status"], "degraded", "{later}");
    assert!(store["purge_failure"].is_string(), "{later}");
    let last = store["last_failure"].as_str().unwrap_or("");
    assert!(last.contains("SharedText"), "{later}");
    server.shutdown().await.unwrap();
}
