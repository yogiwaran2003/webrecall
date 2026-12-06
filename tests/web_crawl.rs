//! End-to-end test against a local HTTP server: robots.txt, link following, rate limiting,
//! indexing and search. No internet needed.

use std::time::{Duration, Instant};

use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use webrecall::Engine;
use webrecall::crawler::fetcher::{Fetcher, FetcherConfig};
use webrecall::crawler::pipeline::{BUDGET_EXCEEDED, CrawlOptions, crawl};

fn route(path: &str) -> (u16, &'static str, &'static str) {
    match path {
        "/robots.txt" => (200, "text/plain", "User-agent: *\nDisallow: /private\n"),
        "/" => (
            200,
            "text/html",
            r#"<html><head><title>Home</title></head><body><main>
            <h1>Welcome</h1><p>Landing page with links to the documentation.</p>
            <a href="/docs">Docs</a> <a href="/private/page">Private</a> <a href="/data.json">Data</a>
            <a href="http://elsewhere.invalid/x">Elsewhere</a></main></body></html>"#,
        ),
        "/docs" => (
            200,
            "text/html",
            r#"<html><head><title>Docs</title></head><body>
            <nav>NAVNOISE</nav><main><h1>Spawning</h1>
            <p>Use tokio::spawn to run an async task on the runtime.</p></main></body></html>"#,
        ),
        "/private/page" => (
            200,
            "text/html",
            "<html><body><main><p>secret secret secret secret secret</p></main></body></html>",
        ),
        "/data.json" => (200, "application/json", "{\"a\":1}"),
        "/notes.md" => (
            200,
            "text/markdown; charset=utf-8",
            "# Release notes\n\nThe frobnicator now supports streaming.",
        ),
        "/lib.rs" => (
            200,
            "text/plain; charset=utf-8",
            "/// Adds two numbers.\npub fn add_numbers(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        ),
        "/fast" => (
            200,
            "text/html",
            "<html><head><title>Fast</title></head><body><main><p>The fast page answers immediately with useful content.</p></main></body></html>",
        ),
        "/slow" => (
            200,
            "text/html",
            "<html><head><title>Slow</title></head><body><main><p>The slow page took far too long to arrive here.</p></main></body></html>",
        ),
        _ => (404, "text/plain", "not found"),
    }
}

async fn serve() -> u16 {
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
                if path == "/slow" {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                let (status, ctype, body) = route(&path);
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

/// A fresh index path for one test. A counter (not the clock) makes names unique: tests run in
/// parallel, and macOS and Windows clocks are too coarse to tell them apart.
fn temp_db() -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("webrecall-web-{}-{n}.redb", std::process::id()));
    // A crashed earlier run with the same process id may have left this file behind.
    let _ = std::fs::remove_file(&path);
    path
}

#[tokio::test]
async fn crawl_respects_robots_follows_links_and_indexes() {
    let port = serve().await;
    let db = temp_db();
    let engine = Engine::open(&db).unwrap();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(150),
        ..Default::default()
    })
    .unwrap();

    let seed = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let started = Instant::now();
    let report = crawl(
        &engine,
        &fetcher,
        vec![seed],
        &CrawlOptions {
            depth: 1,
            max_pages: 10,
            same_host: true,
            ..Default::default()
        },
    )
    .await;

    let indexed: Vec<&str> = report.indexed.iter().map(|p| p.url.as_str()).collect();
    assert!(
        indexed.iter().any(|u| u.ends_with("/docs")),
        "indexed: {indexed:?}"
    );
    assert!(
        indexed.iter().any(|u| u.ends_with(&format!(":{port}/"))),
        "indexed: {indexed:?}"
    );

    let errs: String = report
        .errors
        .iter()
        .map(|(u, e)| format!("{u} {e}\n"))
        .collect();
    assert!(
        errs.contains("/private/page") && errs.contains("blocked by robots.txt"),
        "errors: {errs}"
    );
    assert!(
        errs.contains("/data.json") && errs.contains("not HTML"),
        "errors: {errs}"
    );
    assert!(
        !errs.contains("elsewhere.invalid"),
        "other hosts must not be followed: {errs}"
    );

    // robots + home + docs + private(blocked, no request) + data.json  =>  >= 4 spaced requests.
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "rate limit not applied: {:?}",
        started.elapsed()
    );

    let hits = engine.search("spawn", 3).unwrap();
    assert!(hits[0].url.ends_with("/docs"));
    assert!(
        engine.search("NAVNOISE", 3).unwrap().is_empty(),
        "nav text must be stripped"
    );
    assert!(
        engine.search("secret", 3).unwrap().is_empty(),
        "blocked page must not be indexed"
    );
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn max_pages_caps_fetching() {
    let port = serve().await;
    let db = temp_db();
    let engine = Engine::open(&db).unwrap();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let seed = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let report = crawl(
        &engine,
        &fetcher,
        vec![seed],
        &CrawlOptions {
            depth: 2,
            max_pages: 1,
            same_host: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(report.indexed.len() + report.errors.len(), 1);
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn time_budget_skips_slow_pages_without_waiting_for_them() {
    let port = serve().await;
    let db = temp_db();
    let engine = Engine::open(&db).unwrap();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let seeds = vec![
        Url::parse(&format!("http://127.0.0.1:{port}/slow")).unwrap(),
        Url::parse(&format!("http://127.0.0.1:{port}/fast")).unwrap(),
    ];
    let opts = CrawlOptions {
        budget: Some(Duration::from_millis(800)),
        ..Default::default()
    };
    let started = Instant::now();
    let report = crawl(&engine, &fetcher, seeds, &opts).await;
    let took = started.elapsed();

    assert!(
        took < Duration::from_millis(2000),
        "waited for the slow page: {took:?}"
    );
    assert_eq!(report.indexed.len(), 1);
    assert!(report.indexed[0].url.ends_with("/fast"));
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].0.ends_with("/slow") && report.errors[0].1 == BUDGET_EXCEEDED,
        "{:?}",
        report.errors
    );
    assert!(engine.search("slow", 3).unwrap().is_empty());
    let _ = std::fs::remove_file(db);
}

#[tokio::test]
async fn plain_text_and_markdown_files_are_indexed() {
    let port = serve().await;
    let db = temp_db();
    let engine = Engine::open(&db).unwrap();
    let fetcher = Fetcher::new(FetcherConfig {
        per_domain_delay: Duration::from_millis(1),
        ..Default::default()
    })
    .unwrap();
    let seeds = vec![
        Url::parse(&format!("http://127.0.0.1:{port}/notes.md")).unwrap(),
        Url::parse(&format!("http://127.0.0.1:{port}/lib.rs")).unwrap(),
    ];
    let report = crawl(&engine, &fetcher, seeds, &CrawlOptions::default()).await;
    assert_eq!(report.indexed.len(), 2, "errors: {:?}", report.errors);

    let md = engine.search("frobnicator", 3).unwrap();
    assert!(
        md[0].url.ends_with("/notes.md") && md[0].heading == "Release notes",
        "{md:?}"
    );

    let code = engine.search("add_numbers", 3).unwrap();
    assert!(code[0].url.ends_with("/lib.rs"), "{code:?}");
    assert_eq!(code[0].title, "lib.rs");
    assert_eq!(code[0].heading, "lib.rs > Lines 1–4");
    assert!(
        code[0].snippet.contains("pub fn add_numbers") && !code[0].snippet.contains("```"),
        "{}",
        code[0].snippet
    );
    let _ = std::fs::remove_file(db);
}
