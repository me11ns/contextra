//! Suchtexte und Inhalte erreichen auf keinem Weg ein Protokoll, auch nicht auf der feinsten
//! Stufe (`D-225`, `D-244` Nr. 4). Eigenes Testprogramm, weil der Sammler global ist.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod gemeinsam;

use std::io::Write;
use std::sync::{Arc, Mutex};

use contextra::{CollectionName, ContextraBuilder};
use contextra_server::{Config, Server};
use gemeinsam::{tool, LEGACY, MODERN};
use serde_json::{json, Value};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keine_inhalte_im_protokoll() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["akten", "quelle"] {
        std::fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let db = ContextraBuilder::new(dir.path().join("akten"))
        .with_deletion_list(dir.path().join("liste"))
        .build()
        .await
        .unwrap();
    let path = dir.path().join("quelle").join("akte.txt");
    std::fs::write(&path, "Bescheid GEHEIMERINHALT").unwrap();
    let collection = CollectionName::try_new("notizen".to_string()).unwrap();
    db.ingest_path(&collection, path).await.unwrap();
    db.close().await.unwrap();

    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .init();

    let config = dir.path().join("server.toml");
    std::fs::write(
        &config,
        "listen = \"127.0.0.1:0\"\n[auth]\nanonymous_loopback = true\n\
         [access]\nunlabeled_visible = true\n\
         [[store]]\nname = \"akten\"\ndata_dir = \"akten\"\ndeletion_list = \"liste\"\n",
    )
    .unwrap();
    let server = Server::start(Config::load(&config).unwrap()).await.unwrap();
    let addr = server.local_addr();

    let query = json!({"collection": "notizen", "query": "Bescheid GEHEIMEFRAGE"});
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut answers = String::new();
    for path in ["/v1/search", "/v1/context"] {
        let url = format!("http://{addr}{path}");
        answers += &client
            .post(&url)
            .json(&query)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        // Falsche Typen: Die Ablehnung zitiert den Wert, das Protokoll nicht.
        let wrong = json!({"collection": "notizen", "query": "q", "k": "GEHEIMEFRAGE"});
        let reply = client.post(&url).json(&wrong).send().await.unwrap();
        assert!(reply.status().is_client_error());
    }
    for version in [MODERN, LEGACY] {
        for name in ["contextra_search", "contextra_recall"] {
            answers += &tool(addr, "", version, name, query.clone()).await.1;
            let wrong = json!({"collection": "notizen", "query": "q", "k": "GEHEIMEFRAGE"});
            tool(addr, "", version, name, wrong).await;
        }
        let (_, text) = tool(
            addr,
            "",
            version,
            "contextra_documents",
            json!({"collection": "notizen"}),
        )
        .await;
        let body: Value = serde_json::from_str(&text).unwrap();
        let key = &body["result"]["structuredContent"]["documents"][0]["doc_key"];
        let args = json!({"collection": "notizen", "doc_key": key});
        answers += &tool(addr, "", version, "contextra_get", args).await.1;
    }
    // Positivkontrolle: Die Aufrufe haben den Inhalt wirklich geliefert.
    assert!(answers.matches("GEHEIMERINHALT").count() >= 10, "{answers}");
    server.shutdown().await.unwrap();

    let written = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    // Positivkontrolle: Der Sammler hat mitgeschrieben.
    assert!(
        written.contains("TRACE") || written.contains("DEBUG"),
        "{written}"
    );
    for secret in ["GEHEIMEFRAGE", "GEHEIMERINHALT"] {
        let line = written.lines().find(|l| l.contains(secret));
        assert!(line.is_none(), "{secret}: {line:?}");
    }
}
