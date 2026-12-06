//! `webrecall serve` end to end: REST API, MCP over HTTP, Origin/CORS/token rules and the
//! stdio bridge, against a local test site. No internet needed.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use webrecall::Engine;
use webrecall::crawler::fetcher::{Fetcher, FetcherConfig};
use webrecall::crawler::web_search::{SearchHit, SearchProvider};
use webrecall::server::bridge::bridge;
use webrecall::server::http::{is_webrecall_server, serve_on};
use webrecall::server::mcp::McpHandler;

async fn serve_site() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, ctype, body) = match path.as_str() {
                    "/robots.txt" => (404, "text/plain", "none"),
                    "/docs" => (
                        200,
                        "text/html",
                        "<html><head><title>Tokio Docs</title></head><body><main><h1>Spawning</h1><p>Use tokio::spawn to run an async task on the runtime.</p></main></body></html>",
                    ),
                    _ => (404, "text/plain", "not found"),
                };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

struct Stub(u16);

impl SearchProvider for Stub {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn search<'a>(
        &'a self,
        _q: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, anyhow::Result<Vec<SearchHit>>> {
        Box::pin(async move {
            Ok(vec![
                SearchHit {
                    title: "Tokio Docs".into(),
                    url: format!("http://127.0.0.1:{}/docs", self.0),
                    snippet: "docs".into(),
                },
                SearchHit {
                    title: "Missing".into(),
                    url: format!("http://127.0.0.1:{}/gone", self.0),
                    snippet: "dead link".into(),
                },
            ])
        })
    }
}

/// A fresh index path for one test. A counter (not the clock) makes names unique: tests run in
/// parallel, and macOS and Windows clocks are too coarse to tell them apart.
fn temp_db() -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("webrecall-http-{}-{n}.redb", std::process::id()));
    // A crashed earlier run with the same process id may have left this file behind.
    let _ = std::fs::remove_file(&path);
    path
}

/// Start `webrecall serve` on a random port. Returns its base URL.
async fn start_server(token: Option<&str>) -> (String, std::path::PathBuf) {
    let site = serve_site().await;
    let db = temp_db();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let handler = Arc::new(McpHandler::new(
        Engine::open(&db).unwrap(),
        fetcher,
        Box::new(Stub(site)),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let token = token.map(str::to_string);
    tokio::spawn(serve_on(listener, handler, token, std::future::pending()));
    (base, db)
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

async fn mcp(base: &str, body: Value) -> reqwest::Response {
    client()
        .post(format!("{base}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn health_and_detection() {
    let (base, db) = start_server(None).await;
    let v: Value = client()
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["name"], "webrecall");
    assert!(is_webrecall_server(&base).await);
    assert!(!is_webrecall_server("http://127.0.0.1:1").await);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn rest_api_web_search_then_local_search_and_stats() {
    let (base, db) = start_server(None).await;

    let r = client()
        .post(format!("{base}/api/web_search"))
        .json(&json!({"query": "tokio spawn"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["indexed"], 1, "{v}");
    assert_eq!(v["hits"], 2);
    assert!(v["results"][0]["url"].as_str().unwrap().ends_with("/docs"));
    assert_eq!(v["skipped"][0]["reason"], "HTTP 404");
    assert!(v["provider_error"].is_null());

    let v: Value = client()
        .get(format!("{base}/api/search?q=spawn&k=3"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["results"][0]["heading"], "Spawning", "{v}");

    let v: Value = client()
        .get(format!("{base}/api/stats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["total_documents"], 1, "{v}");
    assert_eq!(v["pending_embeddings"], 0);

    // Bad input is a 400 with a JSON error, not a crash.
    let r = client()
        .get(format!("{base}/api/search?q=x&mode=psychic"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = client()
        .post(format!("{base}/api/web_search"))
        .json(&json!({"query": "  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn mcp_over_http_follows_the_transport_rules() {
    let (base, db) = start_server(None).await;

    let r = mcp(
        &base,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    )
    .await;
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-11-25");

    // Notifications: 202 Accepted with no body.
    let r = mcp(
        &base,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(r.status(), 202);
    assert!(r.text().await.unwrap().is_empty());

    let v: Value = mcp(
        &base,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"web_search","arguments":{"query":"tokio spawn"}}}),
    )
    .await
    .json()
    .await
    .unwrap();
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("indexed 1 pages") && text.contains("/docs"),
        "{text}"
    );

    // No SSE stream or sessions: GET and DELETE are 405.
    let r = client().get(format!("{base}/mcp")).send().await.unwrap();
    assert_eq!(r.status(), 405);
    let r = client().delete(format!("{base}/mcp")).send().await.unwrap();
    assert_eq!(r.status(), 405);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn origin_is_checked_and_local_pages_get_cors() {
    let (base, db) = start_server(None).await;

    // A web page from another site must not reach the server (DNS rebinding protection).
    let r = client()
        .post(format!("{base}/mcp"))
        .header("origin", "http://evil.example")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // A local tool in the browser (e.g. the MCP Inspector) works, with CORS headers.
    let r = client()
        .post(format!("{base}/mcp"))
        .header("origin", "http://localhost:6274")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["access-control-allow-origin"],
        "http://localhost:6274"
    );

    let r = client()
        .request(reqwest::Method::OPTIONS, format!("{base}/mcp"))
        .header("origin", "http://localhost:6274")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert!(
        r.headers()["access-control-allow-headers"]
            .to_str()
            .unwrap()
            .contains("mcp-protocol-version")
    );
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn token_is_required_except_for_health() {
    let (base, db) = start_server(Some("s3cret")).await;
    let r = client()
        .get(format!("{base}/api/stats"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = client()
        .get(format!("{base}/api/stats"))
        .bearer_auth("wrong!")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = client()
        .get(format!("{base}/api/stats"))
        .bearer_auth("s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = client().get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn stdio_bridge_forwards_to_the_server() {
    let (base, db) = start_server(Some("s3cret")).await;
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
    );
    let mut out: Vec<u8> = Vec::new();
    bridge(
        &base,
        Some("s3cret"),
        BufReader::new(input.as_bytes()),
        &mut out,
    )
    .await
    .unwrap();
    let lines: Vec<Value> = std::str::from_utf8(&out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines.len(),
        2,
        "one answer per request, none for the notification"
    );
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "webrecall");
    assert_eq!(lines[1]["result"]["tools"][0]["name"], "web_search");
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn bridge_reports_an_unreachable_server_as_errors() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
    );
    let mut out: Vec<u8> = Vec::new();
    bridge(
        "http://127.0.0.1:1",
        None,
        BufReader::new(input.as_bytes()),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let v: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["id"], 7);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("webrecall serve")
    );
}
