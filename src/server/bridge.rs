//! `webrecall mcp --server URL`: a stdio MCP server that forwards every message to a running
//! `webrecall serve`. Editors that can only launch local commands (stdio) then share the one
//! index the server owns, instead of fighting over the index file.

use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// `http://127.0.0.1:7878` or `http://127.0.0.1:7878/mcp` -> the `/mcp` endpoint.
pub fn mcp_endpoint(server: &str) -> String {
    let base = server.trim_end_matches('/');
    if base.ends_with("/mcp") {
        base.to_string()
    } else {
        format!("{base}/mcp")
    }
}

/// JSON-RPC bodies from a Server-Sent Events response (`data:` lines), for servers that
/// stream; webrecall's own server always answers with plain JSON.
fn sse_messages(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect()
}

fn bridge_error(id: Value, message: String) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": message } })
        .to_string()
}

/// Forward one message. Returns the response lines to write back to the client.
async fn forward(
    client: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    line: &str,
) -> Vec<String> {
    // Only requests (with an id) get an answer; notifications never do, even on failure.
    let id = serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| v.get("id").cloned());

    let mut req = client
        .post(endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(line.to_string());
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let fail = |msg: String| {
        id.clone()
            .map(|i| bridge_error(i, msg))
            .into_iter()
            .collect()
    };

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return fail(format!(
                "webrecall server unreachable at {endpoint}: {e}. Is `webrecall serve` running?"
            ));
        }
    };
    let status = resp.status();
    let is_sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/event-stream"));
    let body = resp.text().await.unwrap_or_default();
    if status.as_u16() == 202 {
        return Vec::new();
    }
    if !status.is_success() {
        return fail(format!(
            "webrecall server returned HTTP {}: {}",
            status.as_u16(),
            body.trim()
        ));
    }
    if is_sse {
        sse_messages(&body)
    } else if body.trim().is_empty() {
        Vec::new()
    } else {
        vec![body.trim().to_string()]
    }
}

/// Read MCP messages line by line from `reader`, forward each to `server`, and write the
/// answers to `writer`, one per line.
pub async fn bridge<R, W>(server: &str, token: Option<&str>, reader: R, mut writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let endpoint = mcp_endpoint(server);
    // web_search can take a while (search + fetch budget); generous, but not forever.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        for out in forward(&client, &endpoint, token, line).await {
            writer.write_all(out.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.flush().await?;
    }
    Ok(())
}

pub async fn run_stdio_bridge(server: &str, token: Option<&str>) -> Result<()> {
    bridge(
        server,
        token,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_sse() {
        assert_eq!(
            mcp_endpoint("http://127.0.0.1:7878"),
            "http://127.0.0.1:7878/mcp"
        );
        assert_eq!(
            mcp_endpoint("http://127.0.0.1:7878/"),
            "http://127.0.0.1:7878/mcp"
        );
        assert_eq!(mcp_endpoint("http://h:1/mcp"), "http://h:1/mcp");
        assert_eq!(
            sse_messages("event: message\ndata: {\"id\":1}\n\ndata: {\"id\":2}\n"),
            vec!["{\"id\":1}", "{\"id\":2}"]
        );
    }
}
