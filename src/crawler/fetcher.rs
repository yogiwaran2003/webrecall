//! Polite concurrent HTTP fetcher: robots.txt, per-domain rate limiting, global concurrency
//! cap, size cap and timeouts.
//!
//! Known limitation: redirects are followed by the HTTP client, so robots.txt is checked for
//! the requested URL, not for a redirect target on a different host.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::Url;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::crawler::robots::Robots;

pub const AGENT_TOKEN: &str = "webrecall";

#[derive(Clone, Debug)]
pub struct FetcherConfig {
    /// Max simultaneous in-flight requests.
    pub concurrency: usize,
    pub timeout: Duration,
    /// Minimum gap between requests to the same origin.
    pub per_domain_delay: Duration,
    pub max_bytes: usize,
    pub respect_robots: bool,
    pub user_agent: String,
}

impl Default for FetcherConfig {
    fn default() -> Self {
        Self {
            concurrency: 8,
            timeout: Duration::from_secs(10),
            per_domain_delay: Duration::from_millis(500),
            max_bytes: 2 * 1024 * 1024,
            respect_robots: true,
            user_agent: format!(
                "{AGENT_TOKEN}/{} (local-first crawler; honours robots.txt)",
                env!("CARGO_PKG_VERSION")
            ),
        }
    }
}

#[derive(Debug)]
pub struct Fetched {
    /// Final URL after redirects.
    pub url: Url,
    /// Lower-cased media type without parameters, e.g. `text/html` (empty if not sent).
    pub content_type: String,
    pub body: String,
}

impl Fetched {
    /// HTML pages go through the HTML parser; anything else is plain text.
    pub fn is_html(&self) -> bool {
        self.content_type.is_empty() || self.content_type.contains("html")
    }
}

/// HTML, plus the plain-text types raw files are served as.
fn is_indexable(content_type: &str) -> bool {
    content_type.is_empty()
        || content_type.contains("html")
        || content_type == "text/plain"
        || content_type.contains("markdown")
}

pub struct Fetcher {
    client: reqwest::Client,
    cfg: FetcherConfig,
    permits: Semaphore,
    next_slot: Mutex<HashMap<String, Instant>>,
    robots: Mutex<HashMap<String, Arc<Robots>>>,
}

async fn read_capped(mut resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        buf.extend_from_slice(&chunk);
        if buf.len() >= max {
            buf.truncate(max);
            break;
        }
    }
    Ok(buf)
}

impl Fetcher {
    pub fn new(cfg: FetcherConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(cfg.user_agent.clone())
            .timeout(cfg.timeout)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()?;
        Ok(Self {
            client,
            permits: Semaphore::new(cfg.concurrency.max(1)),
            cfg,
            next_slot: Mutex::new(HashMap::new()),
            robots: Mutex::new(HashMap::new()),
        })
    }

    /// Reserve the next request slot for `origin` and sleep until it arrives. Slots are handed
    /// out in order, so concurrent callers for one origin are spaced `per_domain_delay` apart.
    async fn wait_turn(&self, origin: &str) {
        let slot = {
            let mut m = self.next_slot.lock().unwrap();
            let now = Instant::now();
            let slot = m.get(origin).map_or(now, |t| (*t).max(now));
            m.insert(origin.to_string(), slot + self.cfg.per_domain_delay);
            slot
        };
        tokio::time::sleep_until(slot).await;
    }

    async fn robots_for(&self, url: &Url) -> Arc<Robots> {
        let origin = url.origin().ascii_serialization();
        if let Some(r) = self.robots.lock().unwrap().get(&origin) {
            return r.clone();
        }
        let robots = Arc::new(self.load_robots(url, &origin).await);
        self.robots.lock().unwrap().insert(origin, robots.clone());
        robots
    }

    /// 2xx -> parse; 4xx -> everything allowed; 5xx / network error -> be conservative and
    /// treat the origin as disallowed for this session.
    async fn load_robots(&self, url: &Url, origin: &str) -> Robots {
        let Ok(robots_url) = url.join("/robots.txt") else {
            return Robots::allow_all();
        };
        self.wait_turn(origin).await;
        match self.client.get(robots_url).send().await {
            Ok(resp) if resp.status().is_success() => match read_capped(resp, 512 * 1024).await {
                Ok(b) => Robots::parse(&String::from_utf8_lossy(&b), AGENT_TOKEN),
                Err(_) => Robots::disallow_all(),
            },
            Ok(resp) if resp.status().is_client_error() => Robots::allow_all(),
            _ => Robots::disallow_all(),
        }
    }

    /// Whether robots.txt lets us fetch `url` (always true with `respect_robots: false`).
    pub async fn allowed_by_robots(&self, url: &Url) -> bool {
        if !self.cfg.respect_robots {
            return true;
        }
        let mut pq = url.path().to_string();
        if let Some(q) = url.query() {
            pq.push('?');
            pq.push_str(q);
        }
        self.robots_for(url).await.is_allowed(&pq)
    }

    pub async fn fetch(&self, url: &Url) -> Result<Fetched> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("unsupported scheme: {}", url.scheme());
        }
        if !self.allowed_by_robots(url).await {
            bail!("blocked by robots.txt");
        }
        let origin = url.origin().ascii_serialization();
        self.wait_turn(&origin).await;
        let _permit = self.permits.acquire().await?;

        let resp = self.client.get(url.clone()).send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {}", status.as_u16());
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or("").trim().to_lowercase())
            .unwrap_or_default();
        if !is_indexable(&content_type) {
            bail!("not HTML or text (content-type: {content_type})");
        }
        let final_url = resp.url().clone();
        let bytes = read_capped(resp, self.cfg.max_bytes).await?;
        Ok(Fetched {
            url: final_url,
            content_type,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }
}
