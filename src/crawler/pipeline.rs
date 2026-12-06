//! Orchestration: discover URLs, fetch concurrently, convert to Markdown, chunk, index.
//!
//! Pages are processed in the order they finish downloading, so a slow site does not hold up
//! the others, and an optional time budget stops waiting for stragglers altogether.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::FutureExt;
use futures::stream::{FuturesUnordered, StreamExt};
use reqwest::Url;

use crate::Engine;
use crate::crawler::fetcher::{Fetched, Fetcher};
use crate::crawler::parser::parse_page;
use crate::crawler::web_search::{SearchHit, SearchProvider};
use crate::crawler::{github, text};

/// How long a live search waits for pages before answering with what it has.
pub const DEFAULT_LIVE_BUDGET: Duration = Duration::from_secs(8);

pub const BUDGET_EXCEEDED: &str = "skipped: time budget exceeded";

#[derive(Debug, Clone)]
pub struct CrawlOptions {
    /// 0 = only the seed URLs; 1 = also pages they link to; ...
    pub depth: usize,
    /// Hard cap on pages fetched in total.
    pub max_pages: usize,
    /// Only follow links to hosts that appear among the seeds.
    pub same_host: bool,
    /// Stop waiting for downloads after this long; unfinished pages are reported as skipped.
    pub budget: Option<Duration>,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self {
            depth: 0,
            max_pages: 20,
            same_host: true,
            budget: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndexedPage {
    pub url: String,
    pub title: String,
    pub chunks: usize,
}

#[derive(Debug, Default)]
pub struct CrawlReport {
    pub indexed: Vec<IndexedPage>,
    pub errors: Vec<(String, String)>,
}

fn normalize(mut u: Url) -> Url {
    u.set_fragment(None);
    u
}

/// Turn a downloaded response into `(title, markdown, links)`.
fn extract(url: &Url, fetched: &Fetched) -> Result<(String, String, Vec<Url>), String> {
    if fetched.is_html() {
        let page =
            parse_page(&fetched.body, &fetched.url).map_err(|e| format!("parse error: {e}"))?;
        let title = if page.title.is_empty() {
            url.to_string()
        } else {
            page.title
        };
        return Ok((title, page.markdown, page.links));
    }
    // Plain text: raw source or Markdown file. Title and language come from the URL we were
    // asked for (the GitHub page), the path from the URL actually fetched (the raw file).
    let title = github::file_title(url).unwrap_or_else(|| text::file_name(url));
    let markdown = text::to_markdown(
        &title,
        fetched.url.path(),
        &fetched.content_type,
        &fetched.body,
    );
    Ok((title, markdown, Vec::new()))
}

/// Parse and index one downloaded page. Returns its outgoing links on success.
fn process(
    engine: &Engine,
    url: &Url,
    res: Result<Fetched>,
    report: &mut CrawlReport,
) -> Option<Vec<Url>> {
    let fetched = match res {
        Ok(f) => f,
        Err(e) => {
            report.errors.push((url.to_string(), e.to_string()));
            return None;
        }
    };
    let (title, markdown, links) = match extract(url, &fetched) {
        Ok(x) if x.1.trim().len() >= 20 => x,
        Ok(_) => {
            report
                .errors
                .push((url.to_string(), "no extractable content".into()));
            return None;
        }
        Err(e) => {
            report.errors.push((url.to_string(), e));
            return None;
        }
    };
    match engine.add_markdown(url.as_str(), &title, &markdown) {
        Ok(n) => {
            report.indexed.push(IndexedPage {
                url: url.to_string(),
                title,
                chunks: n,
            });
            Some(links)
        }
        Err(e) => {
            report
                .errors
                .push((url.to_string(), format!("index error: {e}")));
            None
        }
    }
}

/// Fetch `url`, or for a GitHub file page its raw file, provided github.com's robots.txt
/// allows the page itself. Either way the result is indexed under `url`.
async fn fetch_source(fetcher: &Fetcher, url: &Url) -> Result<Fetched> {
    if let Some(raw) = github::raw_url(url)
        && fetcher.allowed_by_robots(url).await
    {
        return fetcher.fetch(&raw).await;
    }
    fetcher.fetch(url).await
}

pub async fn crawl(
    engine: &Engine,
    fetcher: &Fetcher,
    seeds: Vec<Url>,
    opts: &CrawlOptions,
) -> CrawlReport {
    let mut report = CrawlReport::default();
    let mut visited: HashSet<String> = HashSet::new();
    let seed_hosts: HashSet<String> = seeds
        .iter()
        .filter_map(|u| u.host_str().map(str::to_string))
        .collect();
    let deadline = opts.budget.map(|b| tokio::time::Instant::now() + b);
    let mut frontier: Vec<Url> = Vec::new();
    for s in seeds {
        let s = normalize(s);
        if visited.insert(s.to_string()) {
            frontier.push(s);
        }
    }
    let mut fetched_count = 0usize;

    for level in 0..=opts.depth {
        let budget = opts.max_pages.saturating_sub(fetched_count);
        frontier.truncate(budget);
        if frontier.is_empty() {
            break;
        }
        fetched_count += frontier.len();

        let mut pending: HashSet<String> = frontier.iter().map(|u| u.to_string()).collect();
        let mut downloads: FuturesUnordered<_> = frontier
            .iter()
            .cloned()
            .map(|u| async move {
                let r = fetch_source(fetcher, &u).await;
                (u, r)
            })
            .collect();
        let mut next: Vec<Url> = Vec::new();
        let mut out_of_time = false;

        loop {
            let item = match deadline {
                Some(d) => match tokio::time::timeout_at(d, downloads.next()).await {
                    Ok(item) => item,
                    Err(_) => {
                        out_of_time = true;
                        // Take anything that finished while we were busy indexing.
                        downloads.next().now_or_never().flatten()
                    }
                },
                None => downloads.next().await,
            };
            let Some((url, res)) = item else { break };
            pending.remove(url.as_str());
            if let Some(links) = process(engine, &url, res, &mut report)
                && level < opts.depth
            {
                for l in links {
                    let l = normalize(l);
                    let host_ok =
                        !opts.same_host || l.host_str().is_some_and(|h| seed_hosts.contains(h));
                    if host_ok && visited.insert(l.to_string()) {
                        next.push(l);
                    }
                }
            }
            if out_of_time && pending.is_empty() {
                break;
            }
        }
        drop(downloads);

        if out_of_time {
            for u in frontier.iter().filter(|u| pending.contains(u.as_str())) {
                report.errors.push((u.to_string(), BUDGET_EXCEEDED.into()));
            }
            break;
        }
        frontier = next;
    }
    report
}

#[derive(Debug)]
pub struct LiveReport {
    pub hits: Vec<SearchHit>,
    pub crawl: CrawlReport,
    /// Wall-clock time for search + fetch + index.
    pub elapsed: Duration,
    /// Part of `elapsed` spent waiting for the search provider.
    pub search_time: Duration,
}

/// Discover URLs for `query` via `provider`, then fetch and index them (depth 0), waiting at
/// most `DEFAULT_LIVE_BUDGET` for downloads.
pub async fn live_search(
    engine: &Engine,
    fetcher: &Fetcher,
    provider: &dyn SearchProvider,
    query: &str,
    limit: usize,
) -> Result<LiveReport> {
    live_search_with_budget(
        engine,
        fetcher,
        provider,
        query,
        limit,
        Some(DEFAULT_LIVE_BUDGET),
    )
    .await
}

pub async fn live_search_with_budget(
    engine: &Engine,
    fetcher: &Fetcher,
    provider: &dyn SearchProvider,
    query: &str,
    limit: usize,
    budget: Option<Duration>,
) -> Result<LiveReport> {
    let started = Instant::now();
    let hits = provider.search(query, limit).await?;
    let search_time = started.elapsed();
    let seeds: Vec<Url> = hits
        .iter()
        .filter_map(|h| Url::parse(&h.url).ok())
        .collect();
    let opts = CrawlOptions {
        depth: 0,
        max_pages: limit.max(1),
        same_host: false,
        budget,
    };
    let crawl = crawl(engine, fetcher, seeds, &opts).await;
    Ok(LiveReport {
        hits,
        crawl,
        elapsed: started.elapsed(),
        search_time,
    })
}
