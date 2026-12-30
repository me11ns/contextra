//! MCP-Aufrufe über HTTP, wie ein Client der jeweiligen Fassung sie schickt.

use std::net::SocketAddr;

use serde_json::{json, Value};

pub(crate) const MODERN: &str = "2026-07-28";
pub(crate) const LEGACY: &str = "2025-11-25";

/// Nachricht und Köpfe eines Aufrufs.
pub(crate) fn message(
    version: &str,
    method: &str,
    mut params: Value,
) -> (Vec<(&'static str, String)>, Value) {
    let mut headers = vec![("mcp-protocol-version", version.to_string())];
    if version == MODERN {
        headers.push(("mcp-method", method.to_string()));
        if let Some(name) = params["name"].as_str() {
            headers.push(("mcp-name", name.to_string()));
        }
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": MODERN,
            "io.modelcontextprotocol/clientCapabilities": {},
        });
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    (headers, body)
}

/// `POST /mcp`; `token` leer: ohne Anmeldung.
pub(crate) async fn post(
    addr: SocketAddr,
    token: &str,
    headers: &[(&str, String)],
    body: String,
) -> (reqwest::StatusCode, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body);
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = request.send().await.unwrap();
    (response.status(), response.text().await.unwrap())
}

pub(crate) async fn tool(
    addr: SocketAddr,
    token: &str,
    version: &str,
    name: &str,
    arguments: Value,
) -> (reqwest::StatusCode, String) {
    let params = json!({"name": name, "arguments": arguments});
    let (headers, body) = message(version, "tools/call", params);
    post(addr, token, &headers, body.to_string()).await
}
