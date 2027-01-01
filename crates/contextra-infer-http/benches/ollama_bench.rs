#![allow(clippy::expect_used)]

use contextra_infer_http::OllamaClient;
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn bench_prompt_building(c: &mut Criterion) {
    let mut group = c.benchmark_group("prompt");
    let doc = "Dies ist ein längeres Dokument für RAG-Kontext. ".repeat(50);
    let chunk = "Spezifischer Chunk-Inhalt für RAG Retrieval.".repeat(5);
    let query = "Was steht im Dokument über RAG?";

    group.bench_function("build_rag_prompt", |b| {
        b.iter(|| {
            black_box(contextra_infer_http::build_rag_prompt(
                black_box(&doc),
                black_box(&chunk),
                black_box(query),
            ))
        })
    });

    group.bench_function("xml_escape", |b| {
        b.iter(|| black_box(contextra_infer_http::xml_escape(black_box(&doc))))
    });

    group.finish();
}

/// Lesen und Prüfen einer großen Antwort von `/api/embed` (`B-663`). Der Server läuft auf
/// Loopback; gemessen wird samt HTTP, bei dieser Größe überwiegt das JSON.
fn bench_embed_antwort(c: &mut Criterion) {
    let vektor: Vec<f32> = (0..768u16).map(|i| f32::from(i) * 0.001_234).collect();
    let body = serde_json::json!({ "embeddings": vec![vektor; 256] }).to_string();
    let antwort = std::sync::Arc::new(format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    let laufzeit = tokio::runtime::Runtime::new().expect("Tokio-Laufzeit");
    let url = laufzeit.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("Loopback-Port");
        let url = format!("http://{}", listener.local_addr().expect("Adresse"));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let antwort = antwort.clone();
                tokio::spawn(async move {
                    // Die Anfrage ist klein und kommt in einem Stück.
                    let mut anfrage = [0u8; 4096];
                    let gelesen = socket.read(&mut anfrage).await.expect("Anfrage");
                    assert!(gelesen > 0, "leere Anfrage");
                    socket.write_all(antwort.as_bytes()).await.expect("Antwort");
                });
            }
        });
        url
    });
    let client = OllamaClient::new(url);
    let texte = ["t"; 256];

    c.bench_function("embed_antwort_256x768", |b| {
        b.iter(|| {
            let vektoren = laufzeit.block_on(client.try_embed_batch("m", &texte));
            black_box(vektoren.expect("Embeddings"))
        })
    });
}

criterion_group!(benches, bench_prompt_building, bench_embed_antwort);
criterion_main!(benches);
