//! Model Context Protocol server over stdio (newline-delimited JSON-RPC 2.0).
//!
//! Exposes two tools:
//! - `web_search`:   live web search -> fetch -> Markdown -> index -> ranked local results
//! - `search_local`: instant search over everything indexed so far
//!
//! Over stdio, stdout carries protocol messages only and all logging goes to stderr; requests
//! are handled one at a time. The same handler also serves MCP over HTTP (see `server::http`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Notify;

use crate::crawler::fetcher::Fetcher;
use crate::crawler::pipeline::{self, LiveReport};
use crate::crawler::web_search::SearchProvider;
use crate::{Engine, SearchResult};

const DEFAULT_PROTOCOL: &str = "2025-06-18";
const DEFAULT_RESULTS: usize = 5;
/// Chunks per background embedding batch. Small batches keep the model lock short, so a
/// search that needs a query embedding never waits long behind background work.
const EMBED_BATCH: usize = 16;
const MAX_RESULTS: usize = 10;

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub struct McpHandler {
    engine: Arc<Engine>,
    fetcher: Fetcher,
    provider: Box<dyn SearchProvider>,
    /// Wakes the background embedding task.
    embed_signal: Arc<Notify>,
    embed_worker_started: AtomicBool,
}

fn tool_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }], "isError": is_error })
}

fn format_results(query: &str, results: &[SearchResult]) -> String {
    if results.is_empty() {
        return format!("No results for \"{query}\" in the local index.");
    }
    let mut out = format!("{} results for \"{query}\":\n", results.len());
    for (i, r) in results.iter().enumerate() {
        out.push_str(&format!(
            "\n[{}] {} — {}\n{}\n{}\n",
            i + 1,
            r.title,
            r.heading,
            r.url,
            r.snippet
        ));
    }
    out
}

/// A search hit that could not be fetched or indexed, with the reason (robots.txt, time budget,
/// not HTML, HTTP error...). Still useful to an agent as a pointer.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub reason: String,
}

/// Everything a web search produced, for the MCP tool (as text) and the REST API (as JSON).
#[derive(Debug, Clone, Serialize)]
pub struct WebSearchReport {
    pub query: String,
    /// Best passages from the local index after the new pages were added.
    pub results: Vec<SearchResult>,
    /// Hits returned by the search provider.
    pub hits: usize,
    /// Pages fetched and indexed by this search.
    pub indexed: usize,
    pub skipped: Vec<SkippedHit>,
    pub elapsed_secs: f32,
    pub search_secs: f32,
    /// Set when the search provider failed; `results` then come from the local index only.
    pub provider_error: Option<String>,
}

fn skipped_hits(live: &LiveReport) -> Vec<SkippedHit> {
    let norm = |s: &str| {
        Url::parse(s)
            .map(|mut u| {
                u.set_fragment(None);
                u.to_string()
            })
            .unwrap_or_else(|_| s.to_string())
    };
    let indexed: Vec<&str> = live.crawl.indexed.iter().map(|p| p.url.as_str()).collect();
    live.hits
        .iter()
        .filter(|h| !indexed.contains(&norm(&h.url).as_str()))
        .map(|h| {
            let key = norm(&h.url);
            let reason = live
                .crawl
                .errors
                .iter()
                .find(|(u, _)| *u == key)
                .map_or("not fetched", |(_, e)| e.as_str());
            SkippedHit {
                title: h.title.clone(),
                url: h.url.clone(),
                snippet: h.snippet.clone(),
                reason: reason.to_string(),
            }
        })
        .collect()
}

fn format_skipped(skipped: &[SkippedHit]) -> String {
    if skipped.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\nSearch hits that could not be indexed (as returned by the search engine):\n",
    );
    for h in skipped.iter().take(5) {
        out.push_str(&format!(
            "- {} — {} ({})\n  {}\n",
            h.title, h.url, h.reason, h.snippet
        ));
    }
    out
}

/// The MCP tool's text for a web search report.
fn format_web_search(report: &WebSearchReport) -> Value {
    if let Some(err) = &report.provider_error {
        if report.results.is_empty() {
            return tool_result(format!("Web search failed: {err}"), true);
        }
        return tool_result(
            format!(
                "Web search failed ({err}); showing results from the local index instead.\n\n{}",
                format_results(&report.query, &report.results)
            ),
            false,
        );
    }
    let mut text = format!(
        "Web search returned {} hits; indexed {} pages, {} could not be indexed \
         ({:.1}s: search {:.1}s, pages {:.1}s).\n\n",
        report.hits,
        report.indexed,
        report.skipped.len(),
        report.elapsed_secs,
        report.search_secs,
        report.elapsed_secs - report.search_secs
    );
    text.push_str(&format_results(&report.query, &report.results));
    text.push_str(&format_skipped(&report.skipped));
    tool_result(text, false)
}

fn tools_list() -> Value {
    let schema = json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "What to search for" },
            "max_results": { "type": "integer", "minimum": 1, "maximum": 10, "default": 5,
                             "description": "Maximum number of results to return" }
        },
        "required": ["query"]
    });
    json!({ "tools": [
        {
            "name": "web_search",
            "description": "Search the live web, fetch the top pages, convert them to clean Markdown, \
                            add them to the local index and return the best-matching passages with source URLs. \
                            Use for current information or anything not already indexed.",
            "inputSchema": schema,
            "annotations": { "title": "Web search", "readOnlyHint": false, "openWorldHint": true }
        },
        {
            "name": "search_local",
            "description": "Search only the local index of pages fetched earlier. Instant, works offline, \
                            makes no network requests. Try this before web_search for topics already looked up.",
            "inputSchema": schema,
            "annotations": { "title": "Search local index", "readOnlyHint": true, "openWorldHint": false }
        }
    ]})
}

impl McpHandler {
    pub fn new(engine: Engine, fetcher: Fetcher, provider: Box<dyn SearchProvider>) -> Self {
        Self {
            engine: Arc::new(engine),
            fetcher,
            provider,
            embed_signal: Arc::new(Notify::new()),
            embed_worker_started: AtomicBool::new(false),
        }
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Ask the background task to embed chunks that have no vector yet. Starts the task on
    /// first use. Does nothing unless the engine defers embeddings. Must be called from within
    /// a Tokio runtime.
    pub fn kick_embedder(&self) {
        if !self.engine.embeds_in_background() {
            return;
        }
        if !self.embed_worker_started.swap(true, Ordering::SeqCst) {
            let engine = self.engine.clone();
            let signal = self.embed_signal.clone();
            tokio::spawn(async move {
                loop {
                    signal.notified().await;
                    let e = engine.clone();
                    // Embedding is CPU-bound: keep it off the async worker threads.
                    let res =
                        tokio::task::spawn_blocking(move || e.embed_missing(EMBED_BATCH, |_| {}))
                            .await;
                    match res {
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => {
                            eprintln!("webrecall: background embedding failed: {err:#}")
                        }
                        Err(err) => eprintln!("webrecall: background embedding crashed: {err}"),
                    }
                }
            });
        }
        // A permit is stored if the task is busy, so no request is ever lost.
        self.embed_signal.notify_one();
    }

    /// Handle one line of input. Returns the JSON response line, or `None` for notifications
    /// and anything that needs no reply.
    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_line(
                    Value::Null,
                    &RpcError::new(-32700, format!("parse error: {e}")),
                ));
            }
        };
        let method = msg.get("method").and_then(Value::as_str)?;
        let id = msg.get("id").cloned()?; // no id => notification => never answered
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools_list()),
            "tools/call" => self.call_tool(&params).await,
            other => Err(RpcError::new(-32601, format!("method not found: {other}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }).to_string(),
            Err(e) => error_line(id, &e),
        })
    }

    async fn call_tool(&self, params: &Value) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(-32602, "missing tool name"))?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let max = args
            .get("max_results")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_RESULTS, |n| (n as usize).clamp(1, MAX_RESULTS));
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty());

        if name != "web_search" && name != "search_local" {
            return Err(RpcError::new(-32602, format!("unknown tool: {name}")));
        }
        let Some(query) = query else {
            return Ok(tool_result(
                "Missing required argument: query (a non-empty string).",
                true,
            ));
        };
        Ok(if name == "web_search" {
            self.web_search(query, max).await
        } else {
            self.search_local(query, max)
        })
    }

    fn search_local(&self, query: &str, max: usize) -> Value {
        match self.engine.search(query, max) {
            Ok(r) => {
                let mut text = format_results(query, &r);
                if r.is_empty() {
                    text.push_str(" Try web_search to fetch fresh pages.");
                }
                tool_result(text, false)
            }
            Err(e) => tool_result(format!("Index error: {e}"), true),
        }
    }

    async fn web_search(&self, query: &str, max: usize) -> Value {
        match self.web_search_report(query, max).await {
            Ok(report) => format_web_search(&report),
            Err(e) => tool_result(format!("Index error: {e}"), true),
        }
    }

    /// Search the web, index what it finds, and rank the local index. A failing search
    /// provider is reported in `provider_error` (with local results), not as an `Err`;
    /// `Err` means the index itself failed.
    pub async fn web_search_report(&self, query: &str, max: usize) -> Result<WebSearchReport> {
        match pipeline::live_search(
            &self.engine,
            &self.fetcher,
            self.provider.as_ref(),
            query,
            max,
        )
        .await
        {
            Ok(live) => {
                // New pages are keyword-searchable now; vectors follow in the background.
                self.kick_embedder();
                let results = self.engine.search(query, max)?;
                Ok(WebSearchReport {
                    query: query.to_string(),
                    results,
                    hits: live.hits.len(),
                    indexed: live.crawl.indexed.len(),
                    skipped: skipped_hits(&live),
                    elapsed_secs: live.elapsed.as_secs_f32(),
                    search_secs: live.search_time.as_secs_f32(),
                    provider_error: None,
                })
            }
            Err(e) => Ok(WebSearchReport {
                query: query.to_string(),
                results: self.engine.search(query, max)?,
                hits: 0,
                indexed: 0,
                skipped: Vec::new(),
                elapsed_secs: 0.0,
                search_secs: 0.0,
                provider_error: Some(format!("{e:#}")),
            }),
        }
    }
}

/// Protocol revisions this server implements. tools/list and tools/call are identical across
/// all of them, so we accept the client's choice if it is one of these.
const SUPPORTED_PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL);
    // Per the spec: if we don't support the requested version, answer with one we do support
    // and let the client decide whether to continue.
    let version = if SUPPORTED_PROTOCOLS.contains(&requested) {
        requested
    } else {
        DEFAULT_PROTOCOL
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "webrecall", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Local-first search. Use search_local first for topics already looked up; \
                         use web_search for current or unseen information. Results are Markdown passages with source URLs."
    })
}

fn error_line(id: Value, e: &RpcError) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": e.code, "message": e.message } })
        .to_string()
}

/// Serve requests from `reader`, writing one response line per request to `writer`.
pub async fn serve<R, W>(handler: &McpHandler, reader: R, mut writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // Catch up on chunks indexed earlier but never embedded (e.g. the last session ended
    // before the background task finished).
    handler.kick_embedder();
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(resp) = handler.handle_line(line).await {
            writer.write_all(resp.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

pub async fn run_stdio(handler: McpHandler) -> Result<()> {
    serve(
        &handler,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}
