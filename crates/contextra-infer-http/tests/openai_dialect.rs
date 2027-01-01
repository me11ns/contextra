//! Dialekt `openai` gegen einen Fake-Server (`D-48`).
#![cfg(feature = "client")]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use contextra_infer_http::{Dialect, OllamaClient, OllamaConfig, OllamaError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Beantwortet genau eine Anfrage; liefert die Anfragezeile zurück.
async fn serve_once(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap()
            .to_string()
    });
    (url, handle)
}

fn client(base_url: String) -> OllamaClient {
    OllamaClient::with_config(OllamaConfig {
        base_url,
        dialect: Dialect::OpenAi,
        max_retries: 1,
        ..Default::default()
    })
}

#[tokio::test]
async fn batch_uses_v1_embeddings_and_restores_order() {
    let (url, server) =
        serve_once(r#"{"data":[{"index":1,"embedding":[2.0]},{"index":0,"embedding":[1.0]}]}"#)
            .await;
    let out = client(url).embed_batch("m", &["a", "b"]).await.unwrap();
    assert_eq!(out, vec![vec![1.0], vec![2.0]]);
    assert_eq!(server.await.unwrap(), "POST /v1/embeddings HTTP/1.1");
}

#[tokio::test]
async fn single_embed_rejects_gap_in_indices() {
    let (url, _server) = serve_once(r#"{"data":[{"index":3,"embedding":[1.0]}]}"#).await;
    assert!(client(url).try_embed("m", "a").await.is_err());
}

#[tokio::test]
async fn modellliste_kommt_von_v1_models() {
    for basis_mit_v1 in [true, false] {
        let (url, server) = serve_once(r#"{"data":[{"id":"org/a"},{"id":"b"}]}"#).await;
        let url = if basis_mit_v1 {
            url
        } else {
            url.trim_end_matches("/v1").to_string()
        };
        assert_eq!(client(url).list_models().await.unwrap(), ["org/a", "b"]);
        assert_eq!(server.await.unwrap(), "GET /v1/models HTTP/1.1");
    }
}

#[tokio::test]
async fn modellpruefung_und_anzeige_nutzen_die_liste() {
    let (url, _server) = serve_once(r#"{"data":[{"id":"b"}]}"#).await;
    client(url).ensure_model_available("b").await.unwrap();

    let (url, server) = serve_once(r#"{"data":[{"id":"b"}]}"#).await;
    let info = client(url).show_model("b").await.unwrap();
    assert!(info.modelfile.is_none());
    assert_eq!(server.await.unwrap(), "GET /v1/models HTTP/1.1");

    let (url, _server) = serve_once(r#"{"data":[{"id":"b"}]}"#).await;
    let err = client(url).show_model("fehlt").await.unwrap_err();
    assert!(matches!(err, OllamaError::ModelNotFound(_)), "{err}");
}

const ANTWORT: &str = r#"{"choices":[{"message":{"content":" Hallo "}}]}"#;

#[tokio::test]
async fn textgenerierung_nutzt_chat_completions() {
    let (url, server) = serve_once(ANTWORT).await;
    assert_eq!(
        client(url).try_generate_text("m", "p").await.unwrap(),
        "Hallo"
    );
    assert_eq!(server.await.unwrap(), "POST /v1/chat/completions HTTP/1.1");

    let (url, server) = serve_once(ANTWORT).await;
    assert_eq!(client(url).try_generate("m", "p").await.unwrap(), " Hallo ");
    assert_eq!(server.await.unwrap(), "POST /v1/chat/completions HTTP/1.1");
}

#[tokio::test]
async fn strom_liest_server_sent_events() {
    // Mit `[DONE]` und, wie bei manchen Servern, nur mit `finish_reason`.
    for body in [
        concat!(
            ": ping\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Ha\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"llo\"}}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        ),
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hallo\"},\"finish_reason\":\"stop\"}]}\n",
    ] {
        let (url, server) = serve_once(body).await;
        let text = client(url)
            .generate_text_stream("m", "p", |_| std::future::ready(true))
            .await
            .unwrap();
        assert_eq!(text, "Hallo");
        assert_eq!(server.await.unwrap(), "POST /v1/chat/completions HTTP/1.1");
    }
}

#[tokio::test]
async fn abgeschnittener_oder_fehlerhafter_strom_ist_ein_fehler() {
    for body in [
        "data: {\"choices\":[{\"delta\":{\"content\":\"halb\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"GEHEIMTEXT\"}}\n\ndata: [DONE]\n",
        "{\"error\":{\"message\":\"GEHEIMTEXT\"}}\n",
    ] {
        let (url, _server) = serve_once(body).await;
        let err = client(url)
            .generate_text_stream("m", "p", |_| std::future::ready(true))
            .await
            .unwrap_err();
        assert!(matches!(err, OllamaError::Server(_)), "{err}");
        assert!(!err.to_string().contains("GEHEIMTEXT"), "{err}");
    }
}
