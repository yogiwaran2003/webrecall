//! Live web search providers. All providers return plain URL hits; fetching and indexing the
//! pages is the pipeline's job.
//!
//! Reliability, best to worst: SearXNG (self-hosted) > Brave API (key) > DuckDuckGo HTML
//! (best-effort scraping; can be rate limited or bot-checked at any time).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::future::BoxFuture;
use reqwest::Url;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub trait SearchProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>>;
}

fn client(user_agent: &str) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(user_agent)
        .timeout(Duration::from_secs(10))
        .build()?)
}

fn url_with_query(base: &str, params: &[(&str, &str)]) -> Result<Url> {
    let mut u = Url::parse(base).with_context(|| format!("bad URL: {base}"))?;
    u.query_pairs_mut().extend_pairs(params);
    Ok(u)
}

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector is valid")
}

// ---------------------------------------------------------------- DuckDuckGo (HTML)

pub struct DuckDuckGo {
    client: reqwest::Client,
}

impl DuckDuckGo {
    pub fn new() -> Result<Self> {
        // The HTML endpoint targets plain browsers, so it expects a browser-style UA.
        Ok(Self {
            client: client(
                "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0",
            )?,
        })
    }
}

pub fn parse_ddg_html(html: &str) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let base = Url::parse("https://duckduckgo.com/").unwrap();
    let (result, link, snip) = (
        sel("div.result"),
        sel("a.result__a"),
        sel(".result__snippet"),
    );
    let mut hits = Vec::new();
    for r in doc.select(&result) {
        if r.value().classes().any(|c| c == "result--ad") {
            continue;
        }
        let Some(a) = r.select(&link).next() else {
            continue;
        };
        let Some(href) = a.value().attr("href") else {
            continue;
        };
        let Ok(mut u) = base.join(href) else { continue };
        // Result links are redirects: /l/?uddg=<real url>
        if u.host_str().is_some_and(|h| h.ends_with("duckduckgo.com")) && u.path() == "/l/" {
            let Some(real) = u
                .query_pairs()
                .find(|(k, _)| k == "uddg")
                .map(|(_, v)| v.into_owned())
            else {
                continue;
            };
            let Ok(real) = Url::parse(&real) else {
                continue;
            };
            u = real;
        }
        if !matches!(u.scheme(), "http" | "https") {
            continue;
        }
        hits.push(SearchHit {
            title: a.text().collect::<String>().trim().to_string(),
            url: u.to_string(),
            snippet: r
                .select(&snip)
                .next()
                .map(|s| {
                    s.text()
                        .collect::<String>()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default(),
        });
    }
    hits
}

impl SearchProvider for DuckDuckGo {
    fn name(&self) -> &'static str {
        "duckduckgo"
    }
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
        Box::pin(async move {
            let url = url_with_query("https://html.duckduckgo.com/html/", &[("q", query)])?;
            let resp = self.client.get(url).send().await?;
            let status = resp.status();
            let body = resp.text().await?;
            let mut hits = parse_ddg_html(&body);
            if hits.is_empty() {
                if status.as_u16() == 202
                    || body.contains("anomaly")
                    || body.to_lowercase().contains("captcha")
                {
                    bail!(
                        "DuckDuckGo returned a bot-check page; set SEARXNG_URL or BRAVE_API_KEY for reliable search"
                    );
                }
                bail!(
                    "DuckDuckGo returned no parsable results (HTTP {})",
                    status.as_u16()
                );
            }
            hits.truncate(limit);
            Ok(hits)
        })
    }
}

// ---------------------------------------------------------------- Brave Search API

pub struct Brave {
    client: reqwest::Client,
    key: String,
}

impl Brave {
    pub fn new(key: String) -> Result<Self> {
        Ok(Self {
            client: client("webrecall")?,
            key,
        })
    }
}

pub fn parse_brave_json(body: &str) -> Result<Vec<SearchHit>> {
    let v: serde_json::Value = serde_json::from_str(body)?;
    let results = v["web"]["results"].as_array().cloned().unwrap_or_default();
    Ok(results
        .iter()
        .filter_map(|r| {
            Some(SearchHit {
                title: r["title"].as_str()?.to_string(),
                url: r["url"].as_str()?.to_string(),
                snippet: r["description"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect())
}

impl SearchProvider for Brave {
    fn name(&self) -> &'static str {
        "brave"
    }
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
        Box::pin(async move {
            let count = limit.clamp(1, 20).to_string();
            let url = url_with_query(
                "https://api.search.brave.com/res/v1/web/search",
                &[("q", query), ("count", &count)],
            )?;
            let resp = self
                .client
                .get(url)
                .header("X-Subscription-Token", &self.key)
                .header("Accept", "application/json")
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("Brave API returned HTTP {}", resp.status().as_u16());
            }
            let mut hits = parse_brave_json(&resp.text().await?)?;
            hits.truncate(limit);
            Ok(hits)
        })
    }
}

// ---------------------------------------------------------------- SearXNG

pub struct SearxNg {
    client: reqwest::Client,
    base: String,
}

impl SearxNg {
    pub fn new(base: String) -> Result<Self> {
        Ok(Self {
            client: client("webrecall")?,
            base: base.trim_end_matches('/').to_string(),
        })
    }
}

pub fn parse_searxng_json(body: &str) -> Result<Vec<SearchHit>> {
    let v: serde_json::Value = serde_json::from_str(body)?;
    let results = v["results"].as_array().cloned().unwrap_or_default();
    Ok(results
        .iter()
        .filter_map(|r| {
            Some(SearchHit {
                title: r["title"].as_str().unwrap_or("").to_string(),
                url: r["url"].as_str()?.to_string(),
                snippet: r["content"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect())
}

impl SearchProvider for SearxNg {
    fn name(&self) -> &'static str {
        "searxng"
    }
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
        Box::pin(async move {
            let url = url_with_query(
                &format!("{}/search", self.base),
                &[("q", query), ("format", "json")],
            )?;
            let resp = self.client.get(url).send().await?;
            if !resp.status().is_success() {
                bail!(
                    "SearXNG returned HTTP {} (is the json format enabled in settings.yml?)",
                    resp.status().as_u16()
                );
            }
            let mut hits = parse_searxng_json(&resp.text().await?)?;
            hits.truncate(limit);
            Ok(hits)
        })
    }
}

// ---------------------------------------------------------------- Chain

/// Tries providers in order and returns the first non-empty answer.
pub struct Chain(pub Vec<Box<dyn SearchProvider>>);

impl Chain {
    /// Build the provider chain: SearXNG (if a URL is given), then Brave (if a key is given),
    /// then DuckDuckGo as a best-effort last resort.
    pub fn from_config(searxng_url: Option<&str>, brave_api_key: Option<&str>) -> Result<Self> {
        let mut v: Vec<Box<dyn SearchProvider>> = Vec::new();
        if let Some(u) = searxng_url.map(str::trim).filter(|u| !u.is_empty()) {
            v.push(Box::new(SearxNg::new(u.to_string())?));
        }
        if let Some(k) = brave_api_key.map(str::trim).filter(|k| !k.is_empty()) {
            v.push(Box::new(Brave::new(k.to_string())?));
        }
        v.push(Box::new(DuckDuckGo::new()?));
        Ok(Self(v))
    }

    /// Same as `from_config`, reading `SEARXNG_URL` and `BRAVE_API_KEY`.
    pub fn from_env() -> Result<Self> {
        let searxng = std::env::var("SEARXNG_URL").ok();
        let brave = std::env::var("BRAVE_API_KEY").ok();
        Self::from_config(searxng.as_deref(), brave.as_deref())
    }

    /// Names of the providers, in the order they are tried.
    pub fn provider_names(&self) -> Vec<&'static str> {
        self.0.iter().map(|p| p.name()).collect()
    }
}

impl SearchProvider for Chain {
    fn name(&self) -> &'static str {
        "chain"
    }
    fn search<'a>(&'a self, query: &'a str, limit: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
        Box::pin(async move {
            let mut errors = Vec::new();
            for p in &self.0 {
                match p.search(query, limit).await {
                    Ok(h) if !h.is_empty() => return Ok(h),
                    Ok(_) => errors.push(format!("{}: no results", p.name())),
                    Err(e) => errors.push(format!("{}: {e}", p.name())),
                }
            }
            Err(anyhow!(
                "all search providers failed: {}",
                errors.join("; ")
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duckduckgo_html_and_unwraps_redirects() {
        let html = r##"<div class="results">
<div class="result results_links"><h2 class="result__title">
 <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Ftokio%2Flatest&amp;rut=abc">Tokio docs</a></h2>
 <a class="result__snippet">Rust   async runtime.</a></div>
<div class="result result--ad"><a class="result__a" href="https://ads.example">AD</a></div>
<div class="result"><a class="result__a" href="https://serde.rs/">Serde</a></div></div>"##;
        let hits = parse_ddg_html(html);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://docs.rs/tokio/latest");
        assert_eq!(hits[0].title, "Tokio docs");
        assert_eq!(hits[0].snippet, "Rust async runtime.");
        assert_eq!(hits[1].url, "https://serde.rs/");
    }

    #[test]
    fn parses_brave_json() {
        let body = r#"{"web":{"results":[{"title":"A","url":"https://a.dev","description":"da"},{"title":"no url"}]}}"#;
        let hits = parse_brave_json(body).unwrap();
        assert_eq!(
            hits,
            vec![SearchHit {
                title: "A".into(),
                url: "https://a.dev".into(),
                snippet: "da".into()
            }]
        );
    }

    #[test]
    fn parses_searxng_json() {
        let body = r#"{"results":[{"title":"B","url":"https://b.dev","content":"cb"}]}"#;
        assert_eq!(parse_searxng_json(body).unwrap()[0].snippet, "cb");
    }

    struct Fail;
    impl SearchProvider for Fail {
        fn name(&self) -> &'static str {
            "fail"
        }
        fn search<'a>(&'a self, _: &'a str, _: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
            Box::pin(async { bail!("boom") })
        }
    }
    struct Ok1;
    impl SearchProvider for Ok1 {
        fn name(&self) -> &'static str {
            "ok"
        }
        fn search<'a>(&'a self, _: &'a str, _: usize) -> BoxFuture<'a, Result<Vec<SearchHit>>> {
            Box::pin(async {
                Ok(vec![SearchHit {
                    title: "t".into(),
                    url: "https://x.dev".into(),
                    snippet: String::new(),
                }])
            })
        }
    }

    #[test]
    fn from_config_orders_providers_and_ignores_blanks() {
        let c = Chain::from_config(Some("http://localhost:8888/"), Some("key")).unwrap();
        assert_eq!(c.provider_names(), vec!["searxng", "brave", "duckduckgo"]);
        let c = Chain::from_config(Some("  "), None).unwrap();
        assert_eq!(c.provider_names(), vec!["duckduckgo"]);
    }

    #[tokio::test]
    async fn chain_falls_back_to_next_provider() {
        let c = Chain(vec![Box::new(Fail), Box::new(Ok1)]);
        assert_eq!(c.search("q", 5).await.unwrap().len(), 1);
        let all_fail = Chain(vec![Box::new(Fail)]);
        assert!(
            all_fail
                .search("q", 5)
                .await
                .unwrap_err()
                .to_string()
                .contains("boom")
        );
    }
}
