//! `webrecall serve`: one long-running process that owns the index and serves it to every
//! client at once.
//!
//! - `POST /mcp`             MCP over Streamable HTTP (JSON responses; no SSE stream)
//! - `GET  /api/search`      `?q=...&k=5&mode=auto` local search
//! - `POST /api/web_search`  `{"query": "...", "max_results": 5}` live web search
//! - `GET  /api/stats`       index statistics
//! - `GET  /health`          liveness check (never needs the token)
//!
//! Security: listens on localhost by default; rejects browser requests whose `Origin` is not a
//! local page (MCP spec: prevents DNS-rebinding attacks); optional bearer token, required when
//! listening on a non-loopback address.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Result, bail};
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::SearchMode;
use crate::server::mcp::McpHandler;

pub const DEFAULT_PORT: u16 = 7878;
const MAX_RESULTS: usize = 20;

#[derive(Clone)]
struct AppState {
    handler: Arc<McpHandler>,
    token: Option<Arc<str>>,
}

/// Refuse to listen on a network-reachable address without a token: anyone on the network
/// could otherwise use this machine to fetch web pages and read the index.
pub fn check_bind_security(addr: &SocketAddr, token: Option<&str>) -> Result<()> {
    if !addr.ip().is_loopback() && token.is_none_or(|t| t.trim().is_empty()) {
        bail!(
            "refusing to listen on {addr} without a token: set --token or WEBRECALL_TOKEN \
             (or listen on 127.0.0.1, the default)"
        );
    }
    Ok(())
}

pub fn router(handler: Arc<McpHandler>, token: Option<String>) -> Router {
    let state = AppState {
        handler,
        token: token.filter(|t| !t.trim().is_empty()).map(Arc::from),
    };
    Router::new()
        .route("/health", get(health))
        .route("/mcp", post(mcp_post).get(not_allowed).delete(not_allowed))
        .route("/api/stats", get(stats))
        .route("/api/search", get(search))
        .route("/api/web_search", post(web_search))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Serve on an already-bound listener until `shutdown` completes.
pub async fn serve_on(
    listener: TcpListener,
    handler: Arc<McpHandler>,
    token: Option<String>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    axum::serve(listener, router(handler, token))
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

/// True if a webrecall server answers `GET {base}/health`.
pub async fn is_webrecall_server(base: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let url = format!("{}/health", base.trim_end_matches('/'));
    match client.get(url).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<Value>()
            .await
            .is_ok_and(|v| v["name"] == "webrecall"),
        _ => false,
    }
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": message.into() }))).into_response()
}

/// Browser pages on this machine only: http(s)://localhost, 127.0.0.1 or [::1], any port.
fn is_local_origin(origin: &str) -> bool {
    Url::parse(origin)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "[::1]"))
}

/// Compare without stopping at the first differing byte, so response timing does not reveal
/// how much of a guessed token was right.
fn token_matches(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn add_cors(headers: &mut HeaderMap, origin: &HeaderValue) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("mcp-session-id"),
    );
}

/// Origin check, CORS for local browser tools (e.g. the MCP Inspector), and the bearer token.
async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let origin = req.headers().get(header::ORIGIN).cloned();
    if let Some(o) = &origin
        && !o.to_str().is_ok_and(is_local_origin)
    {
        return error(StatusCode::FORBIDDEN, "origin not allowed");
    }

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        if let Some(o) = &origin {
            let h = resp.headers_mut();
            add_cors(h, o);
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static(
                    "content-type, authorization, mcp-session-id, mcp-protocol-version",
                ),
            );
        }
        return resp;
    }

    if let Some(expected) = &state.token
        && req.uri().path() != "/health"
    {
        let given = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        if !token_matches(given, expected) {
            return error(StatusCode::UNAUTHORIZED, "missing or wrong bearer token");
        }
    }

    let mut resp = next.run(req).await;
    if let Some(o) = &origin {
        add_cors(resp.headers_mut(), o);
    }
    resp
}

async fn health() -> Response {
    axum::Json(json!({
        "status": "ok",
        "name": "webrecall",
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .into_response()
}

/// This server answers every request directly with JSON and offers no server-initiated
/// stream or sessions, so GET (SSE stream) and DELETE (end session) are not supported.
async fn not_allowed() -> Response {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "this server has no SSE stream or sessions; use POST",
    )
}

async fn mcp_post(State(state): State<AppState>, body: String) -> Response {
    match state.handler.handle_line(&body).await {
        Some(json) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json,
        )
            .into_response(),
        // Notifications (and client responses) get 202 with no body, per the spec.
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn stats(State(state): State<AppState>) -> Response {
    let handler = state.handler.clone();
    let res = tokio::task::spawn_blocking(move || {
        let engine = handler.engine();
        Ok::<_, anyhow::Error>((engine.stats()?, engine.pending_embeddings()?))
    })
    .await;
    match res {
        Ok(Ok((s, pending))) => {
            let mut v = serde_json::to_value(s).unwrap_or_default();
            v["pending_embeddings"] = json!(pending);
            axum::Json(v).into_response()
        }
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct SearchParams {
    q: String,
    k: Option<usize>,
    mode: Option<String>,
}

async fn search(State(state): State<AppState>, Query(p): Query<SearchParams>) -> Response {
    let k = p.k.unwrap_or(5).clamp(1, MAX_RESULTS);
    let mode: SearchMode = match p.mode.as_deref().unwrap_or("auto").parse() {
        Ok(m) => m,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    let handler = state.handler.clone();
    // Search may load the embedding model or embed the query: keep it off the async threads.
    let res =
        tokio::task::spawn_blocking(move || handler.engine().search_with(&p.q, k, mode)).await;
    match res {
        Ok(Ok(results)) => axum::Json(json!({ "results": results })).into_response(),
        Ok(Err(e)) => error(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct WebSearchBody {
    query: String,
    max_results: Option<usize>,
}

async fn web_search(State(state): State<AppState>, body: axum::Json<WebSearchBody>) -> Response {
    let query = body.query.trim();
    if query.is_empty() {
        return error(StatusCode::BAD_REQUEST, "query must not be empty");
    }
    let max = body.max_results.unwrap_or(5).clamp(1, 10);
    match state.handler.web_search_report(query, max).await {
        Ok(report) => axum::Json(report).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_origins_only() {
        for ok in [
            "http://localhost:6274",
            "http://127.0.0.1:3000",
            "https://localhost",
            "http://[::1]:8080",
        ] {
            assert!(is_local_origin(ok), "{ok}");
        }
        for bad in [
            "http://evil.example",
            "http://localhost.evil.example",
            "null",
            "file:///x",
            "http://192.168.1.5:7878",
        ] {
            assert!(!is_local_origin(bad), "{bad}");
        }
    }

    #[test]
    fn non_loopback_needs_a_token() {
        let lan: SocketAddr = "0.0.0.0:7878".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:7878".parse().unwrap();
        assert!(check_bind_security(&lan, None).is_err());
        assert!(check_bind_security(&lan, Some("  ")).is_err());
        assert!(check_bind_security(&lan, Some("s3cret")).is_ok());
        assert!(check_bind_security(&local, None).is_ok());
    }

    #[test]
    fn token_comparison() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abd", "abc"));
        assert!(!token_matches("ab", "abc"));
    }
}
