//! Abgleich der Dateifreigabe im laufenden Server (`B-1204`, `SPEC §10.2` P-3): Takt, Zustand,
//! Bestätigung, Ausfall, Ende. Die Schutzregeln selbst prüft `contextra/tests/abgleich.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use contextra_server::ServerError;
use contextra_server::{confirm_removals, Config, Server};
use serde_json::{json, Value};

const ADMIN: &str = "ctx_test-verwaltung";
const MARKER: &str = ".contextra-quelle";

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(fixture.path("daten")).unwrap();
        std::fs::create_dir_all(fixture.path("freigabe/akten")).unwrap();
        std::fs::write(fixture.path("freigabe").join(MARKER), "").unwrap();
        fixture.rights("alle");
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn rights(&self, label: &str) {
        let text = format!("[[regel]]\npfad = \"akten\"\nlabels = [\"{label}\"]\n");
        std::fs::write(self.path("rechte.toml"), text).unwrap();
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path("freigabe/akten").join(name)
    }

    fn write(&self, name: &str) {
        std::fs::write(self.file(name), format!("Bescheid {name}")).unwrap();
    }

    fn config_file(&self, source: &str) -> PathBuf {
        let sha256 = contextra::encode_hex(
            ring::digest::digest(&ring::digest::SHA256, ADMIN.as_bytes()).as_ref(),
        );
        let text = format!(
            "listen = \"127.0.0.1:0\"\n[access]\npublic_labels = [\"alle\"]\n\
             [auth]\nanonymous_loopback = true\n[[auth.key]]\nname = \"admin\"\n\
             sha256 = \"{sha256}\"\nroles = [\"verwaltung\"]\nstores = [\"akten\"]\n\
             [[store]]\nname = \"akten\"\ndata_dir = \"daten\"\ndeletion_list = \"loeschliste\"\n\
             {source}"
        );
        let path = self.path("server.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    fn config(&self) -> Config {
        let source = "[store.source]\nroot = \"freigabe\"\nrights_file = \"rechte.toml\"\n\
                      state_file = \"stand.json\"\ncollection = \"notizen\"\ninterval_ms = 100\n\
                      max_removals = 2\n";
        Config::load(&self.config_file(source)).unwrap()
    }

    async fn start(&self) -> Server {
        Server::start(self.config()).await.unwrap()
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn health(addr: SocketAddr, token: Option<&str>) -> Value {
    let mut request = client().get(format!("http://{addr}/v1/health"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap().json().await.unwrap()
}

/// Wartet, bis der Stand der Quelle `done` erfüllt.
async fn source_until(addr: SocketAddr, done: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..600 {
        last = health(addr, Some(ADMIN)).await;
        if done(&last["stores"][0]["source"]) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("Stand nicht erreicht: {last}");
}

/// Dateinamen der ohne Anmeldung sichtbaren Treffer.
async fn visible(addr: SocketAddr) -> Vec<String> {
    let body: Value = client()
        .post(format!("http://{addr}/v1/search"))
        .json(&json!({"collection": "notizen", "query": "Bescheid"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut names: Vec<String> = body["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let source = Path::new(h["source"].as_str().unwrap());
            source.file_name().unwrap().to_str().unwrap().to_string()
        })
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn takt_gleicht_ab_ausfall_loescht_nichts_und_bestaetigung_gibt_frei() {
    let fixture = Fixture::new();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fixture.write(name);
    }
    let server = fixture.start().await;
    let addr = server.local_addr();
    let body = source_until(addr, |s| s["status"] == "ok").await;
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(visible(addr).await, ["a.txt", "b.txt", "c.txt", "d.txt"]);

    // Rechteentzug ohne Inhaltsänderung.
    fixture.rights("intern");
    source_until(addr, |s| s["last"]["restricted"] == 4).await;
    assert!(visible(addr).await.is_empty());
    fixture.rights("alle");
    for _ in 0..600 {
        if visible(addr).await.len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(visible(addr).await.len(), 4);

    // Ausfall: Markierung und Dateien weg.
    std::fs::remove_file(fixture.path("freigabe").join(MARKER)).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::remove_file(fixture.file(name)).unwrap();
    }
    let body = source_until(addr, |s| s["status"] == "unavailable").await;
    assert_eq!(body["status"], "degraded", "{body}");
    assert_eq!(visible(addr).await.len(), 4);

    // Wieder da: Drei Löschungen sind mehr als erlaubt und warten.
    std::fs::write(fixture.path("freigabe").join(MARKER), "").unwrap();
    let body = source_until(addr, |s| s["status"] == "pending").await;
    let pending = &body["stores"][0]["source"]["pending"];
    assert_eq!(pending["count"], 3, "{body}");
    assert_eq!(visible(addr).await.len(), 4);
    let token = pending["token"].as_str().unwrap().to_string();

    // Ohne Verwaltung nur der Gesamtzustand.
    let open = health(addr, None).await;
    assert_eq!(open["status"], "degraded");
    assert!(open["stores"].is_null(), "{open}");
    let admin = body.to_string();
    for secret in ["freigabe", "a.txt", "Bescheid"] {
        assert!(!admin.contains(secret), "{secret}: {admin}");
    }

    assert!(confirm_removals(&fixture.config(), "akten", "kurz").is_err());
    assert!(confirm_removals(&fixture.config(), "fehlt", &token).is_err());
    confirm_removals(&fixture.config(), "akten", &token).unwrap();
    source_until(addr, |s| s["status"] == "ok" && s["pending"].is_null()).await;
    assert_eq!(visible(addr).await, ["d.txt"]);
    assert!(!fixture.path("stand.json.bestaetigung").exists());
    server.shutdown().await.unwrap();

    // Der Stand übersteht den Neustart; ein Ausfall beim Start hindert ihn nicht.
    std::fs::rename(fixture.path("freigabe"), fixture.path("weg")).unwrap();
    let server = fixture.start().await;
    let body = source_until(server.local_addr(), |s| s["status"] == "unavailable").await;
    assert!(!body["stores"][0]["source"]["last_success_unix_s"].is_null());
    assert_eq!(visible(server.local_addr()).await, ["d.txt"]);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fehlerhafte_rechtedatei_aendert_nichts_und_steht_im_zustand() {
    let fixture = Fixture::new();
    fixture.write("a.txt");
    let server = fixture.start().await;
    let addr = server.local_addr();
    source_until(addr, |s| s["status"] == "ok").await;
    std::fs::write(fixture.path("rechte.toml"), "[[regel]]\npfad = 1\n").unwrap();
    std::fs::remove_file(fixture.file("a.txt")).unwrap();
    let body = source_until(addr, |s| s["status"] == "error").await;
    assert_eq!(body["status"], "degraded");
    assert_eq!(visible(addr).await, ["a.txt"]);
    server.shutdown().await.unwrap();
}

/// Das geordnete Ende wartet auf den laufenden Abgleich und gibt die Stores frei.
#[tokio::test(flavor = "multi_thread")]
async fn ende_wartet_auf_laufenden_abgleich() {
    let fixture = Fixture::new();
    for i in 0..300 {
        fixture.write(&format!("{i}.txt"));
    }
    let server = fixture.start().await;
    source_until(server.local_addr(), |s| s["running"] == true).await;
    server.shutdown().await.unwrap();
    // Die Sperre ist frei, und der nächste Lauf setzt fort.
    let server = fixture.start().await;
    source_until(server.local_addr(), |s| {
        s["status"] == "ok"
            && s["last"]["unchanged"].as_u64().unwrap_or(0)
                + s["last"]["added"].as_u64().unwrap_or(0)
                == 300
    })
    .await;
    server.shutdown().await.unwrap();
}

/// Wer in die Freigabe schreiben kann, darf sich weder Rechte geben noch Löschungen freigeben.
#[tokio::test]
async fn rechte_und_stand_liegen_nie_in_der_freigabe() {
    let fixture = Fixture::new();
    for (rights, state) in [
        ("freigabe/rechte.toml", "stand.json"),
        ("rechte.toml", "freigabe/stand.json"),
        ("daten/rechte.toml", "stand.json"),
    ] {
        let source = format!(
            "[store.source]\nroot = \"freigabe\"\nrights_file = \"{rights}\"\n\
             state_file = \"{state}\"\ncollection = \"notizen\"\n"
        );
        let err = Config::load(&fixture.config_file(&source)).unwrap_err();
        assert!(err.to_string().contains("außerhalb"), "{err}");
    }
    // Über einen Verweis fällt es erst beim Start auf.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(fixture.path("freigabe"), fixture.path("verweis")).unwrap();
        let source = "[store.source]\nroot = \"freigabe\"\nrights_file = \"rechte.toml\"\n\
                      state_file = \"verweis/stand.json\"\ncollection = \"notizen\"\n";
        let config = Config::load(&fixture.config_file(source)).unwrap();
        let err = Server::start(config).await.unwrap_err();
        assert!(matches!(err, ServerError::Config(_)), "{err}");
    }
}
