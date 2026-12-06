//! MCP protocol tests: handshake, tool listing, tool calls against a local web server,
//! fallback behaviour and the stdio line loop. No internet needed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::bail;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use webrecall::Engine;
use webrecall::crawler::fetcher::{Fetcher, FetcherConfig};
use webrecall::crawler::web_search::{SearchHit, SearchProvider};
use webrecall::server::mcp::{McpHandler, serve};
use webrecall::vector::Embedder;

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

struct Stub {
    port: u16,
    fail: Arc<AtomicBool>,
}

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
            if self.fail.load(Ordering::SeqCst) {
                bail!("provider offline");
            }
            Ok(vec![
                SearchHit {
                    title: "Tokio Docs".into(),
                    url: format!("http://127.0.0.1:{}/docs", self.port),
                    snippet: "docs".into(),
                },
                SearchHit {
                    title: "Missing".into(),
                    url: format!("http://127.0.0.1:{}/gone", self.port),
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
    let path = std::env::temp_dir().join(format!("webrecall-mcp-{}-{n}.redb", std::process::id()));
    // A crashed earlier run with the same process id may have left this file behind.
    let _ = std::fs::remove_file(&path);
    path
}

async fn handler() -> (McpHandler, Arc<AtomicBool>, std::path::PathBuf) {
    let port = serve_site().await;
    let db = temp_db();
    let fail = Arc::new(AtomicBool::new(false));
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let h = McpHandler::new(
        Engine::open(&db).unwrap(),
        fetcher,
        Box::new(Stub {
            port,
            fail: fail.clone(),
        }),
    );
    (h, fail, db)
}

async fn rpc(h: &McpHandler, req: Value) -> Value {
    serde_json::from_str(
        &h.handle_line(&req.to_string())
            .await
            .expect("expected a response"),
    )
    .unwrap()
}

fn call(id: u64, name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})
}

fn text(resp: &Value) -> String {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn handshake_ping_and_tool_listing() {
    let (h, _, db) = handler().await;
    let init = rpc(&h, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}})).await;
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "webrecall");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    assert!(
        h.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none()
    );
    assert_eq!(
        rpc(&h, json!({"jsonrpc":"2.0","id":"p","method":"ping"})).await["result"],
        json!({})
    );

    let list = rpc(&h, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["web_search", "search_local"]);
    assert_eq!(
        list["result"]["tools"][0]["inputSchema"]["required"][0],
        "query"
    );
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn protocol_errors() {
    let (h, _, db) = handler().await;
    let bad: Value = serde_json::from_str(&h.handle_line("{not json").await.unwrap()).unwrap();
    assert_eq!(bad["error"]["code"], -32700);
    assert_eq!(bad["id"], Value::Null);
    let unknown = rpc(
        &h,
        json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}),
    )
    .await;
    assert_eq!(unknown["error"]["code"], -32601);
    let tool = rpc(&h, call(4, "nope", json!({}))).await;
    assert_eq!(tool["error"]["code"], -32602);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn missing_query_is_a_tool_error_not_a_protocol_error() {
    let (h, _, db) = handler().await;
    let r = rpc(&h, call(5, "search_local", json!({"query": "  "}))).await;
    assert!(r.get("error").is_none());
    assert_eq!(r["result"]["isError"], true);
    assert!(text(&r).contains("query"));
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn web_search_indexes_then_search_local_finds_it_and_fallback_works() {
    let (h, fail, db) = handler().await;

    // Nothing indexed yet: local search is empty, and a failing provider is a tool error.
    assert!(
        text(&rpc(&h, call(1, "search_local", json!({"query":"spawn"}))).await)
            .contains("No results")
    );
    fail.store(true, Ordering::SeqCst);
    let r = rpc(&h, call(2, "web_search", json!({"query":"tokio spawn"}))).await;
    assert_eq!(r["result"]["isError"], true);
    assert!(text(&r).contains("provider offline"));
    fail.store(false, Ordering::SeqCst);

    // Live search: indexes /docs, reports /gone as not indexable.
    let r = rpc(
        &h,
        call(
            3,
            "web_search",
            json!({"query":"tokio spawn","max_results":5}),
        ),
    )
    .await;
    assert_eq!(r["result"]["isError"], false);
    let t = text(&r);
    assert!(t.contains("indexed 1 pages"), "{t}");
    assert!(t.contains("/docs") && t.contains("tokio::spawn"), "{t}");
    assert!(
        t.contains("could not be indexed") && t.contains("/gone"),
        "{t}"
    );
    assert!(
        t.contains("/gone (HTTP 404)"),
        "skip reason must be shown: {t}"
    );

    // Now the local tool answers instantly from the index.
    let t = text(&rpc(&h, call(4, "search_local", json!({"query":"spawn"}))).await);
    assert!(t.contains("/docs") && t.contains("Spawning"), "{t}");

    // Provider down again: web_search falls back to the local index instead of failing.
    fail.store(true, Ordering::SeqCst);
    let r = rpc(&h, call(5, "web_search", json!({"query":"spawn"}))).await;
    assert_eq!(r["result"]["isError"], false);
    assert!(text(&r).contains("local index instead"));
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn stdio_loop_answers_one_line_per_request() {
    let (h, _, db) = handler().await;
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
        "\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
    );
    let mut out: Vec<u8> = Vec::new();
    serve(&h, BufReader::new(input.as_bytes()), &mut out)
        .await
        .unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("\"id\":1"));
    assert!(lines[1].contains("web_search"));
    let _ = std::fs::remove_file(db);
}

#[test]
fn second_process_gets_a_clear_error_when_the_index_is_locked() {
    let db = temp_db();
    let _first = Engine::open(&db).unwrap();
    let err = Engine::open(&db)
        .err()
        .expect("second open must fail")
        .to_string();
    assert!(err.contains("in use by another webrecall process"), "{err}");
    let _ = std::fs::remove_file(db);
}

/// Embeds slowly, to prove `web_search` does not wait for embeddings.
struct SlowEmbedder;

impl Embedder for SlowEmbedder {
    fn model_id(&self) -> &str {
        "slow-test"
    }
    fn embed_documents(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        std::thread::sleep(Duration::from_millis(400));
        Ok(texts.iter().map(|t| vec![1.0, t.len() as f32]).collect())
    }
    fn embed_query(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(vec![1.0, text.len() as f32])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_search_answers_first_and_embeds_in_the_background() {
    let port = serve_site().await;
    let db = temp_db();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let engine = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(SlowEmbedder))
        .unwrap()
        .defer_embeddings();
    let fail = Arc::new(AtomicBool::new(false));
    let h = McpHandler::new(engine, fetcher, Box::new(Stub { port, fail }));

    let r = rpc(&h, call(1, "web_search", json!({"query": "tokio spawn"}))).await;
    let t = text(&r);
    assert!(
        t.contains("/docs") && t.contains("search ") && t.contains("pages "),
        "{t}"
    );
    let s = h.engine().stats().unwrap();
    assert!(s.total_chunks > 0);
    assert_eq!(
        s.total_vectors, 0,
        "the answer must not wait for embeddings"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while h.engine().pending_embeddings().unwrap() > 0 {
        assert!(
            Instant::now() < deadline,
            "background embedding never finished"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let s = h.engine().stats().unwrap();
    assert_eq!(s.total_vectors, s.total_chunks);
    let _ = std::fs::remove_file(db);
}
