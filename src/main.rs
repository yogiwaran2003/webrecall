use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use reqwest::Url;

use webrecall::crawler::fetcher::{Fetcher, FetcherConfig};
use webrecall::crawler::pipeline::{self, CrawlOptions, CrawlReport};
use webrecall::crawler::web_search::Chain;
use webrecall::index::storage::IndexLocked;
use webrecall::server::mcp::{self, McpHandler};
use webrecall::server::{bridge, http};
use webrecall::{Engine, SearchMode, SearchResult, config, eval};

#[derive(Parser)]
#[command(
    name = "webrecall",
    version,
    about = "Local-first search engine for AI agents"
)]
struct Cli {
    /// Path to the index file (default: $WEBRECALL_DB or the platform data dir)
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    /// Don't use embeddings even if this build includes them (also: WEBRECALL_EMBEDDINGS=off)
    #[arg(long, global = true)]
    no_embeddings: bool,
    /// SearXNG instance for web search, e.g. http://localhost:8888 (JSON format must be enabled)
    #[arg(long, global = true, env = "SEARXNG_URL")]
    searxng_url: Option<String>,
    /// Brave Search API key for web search
    #[arg(long, global = true, env = "BRAVE_API_KEY", hide_env_values = true)]
    brave_api_key: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Index a local Markdown file
    Add {
        file: PathBuf,
        /// Source URL to record (defaults to the file path)
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },
    /// Crawl a URL (and optionally the pages it links to), or search the web for a query and index the results
    Crawl {
        /// An http(s) URL, or free text to search the web for
        url_or_query: String,
        /// How many link-hops to follow from a URL (0 = just that page)
        #[arg(long, default_value_t = 0)]
        depth: usize,
        #[arg(long, default_value_t = 20)]
        max_pages: usize,
        /// Also follow links to other hosts
        #[arg(long)]
        any_host: bool,
        /// Ignore robots.txt (not recommended)
        #[arg(long)]
        ignore_robots: bool,
    },
    /// Search the local index, or with --live search the web first and index what it finds
    Query {
        text: String,
        #[arg(short = 'k', long, default_value_t = 5)]
        top: usize,
        #[arg(long)]
        live: bool,
        /// auto (hybrid when embeddings are available), keyword, semantic, hybrid
        #[arg(long, default_value = "auto")]
        mode: SearchMode,
        #[arg(long)]
        json: bool,
    },
    /// Download the embedding model (first run) and embed every chunk that has no vector yet
    Embed,
    /// Measure retrieval quality per search mode on a labelled corpus (uses a temporary index)
    Eval {
        #[arg(long, default_value = "eval/corpus")]
        corpus: PathBuf,
        #[arg(long, default_value = "eval/queries.jsonl")]
        queries: PathBuf,
        #[arg(short = 'k', long, default_value_t = 3)]
        top: usize,
    },
    /// Show index statistics
    Stats,
    /// Run as an MCP server over stdio (for Claude Code, Cursor, ...). If another webrecall
    /// process holds the index and `webrecall serve` is running, forwards to that server.
    Mcp {
        /// Forward to a running `webrecall serve` at this URL instead of opening the index,
        /// e.g. http://127.0.0.1:7878
        #[arg(long, env = "WEBRECALL_SERVER")]
        server: Option<String>,
        /// Bearer token for the server (only needed if it was started with one)
        #[arg(long, env = "WEBRECALL_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// Run one shared server: MCP over HTTP at /mcp and a REST API at /api, so every client
    /// uses the same index at the same time
    Serve {
        /// Address to listen on. Anything other than localhost requires --token
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = http::DEFAULT_PORT)]
        port: u16,
        /// Require `Authorization: Bearer <token>` on every request except /health
        #[arg(long, env = "WEBRECALL_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
}

fn print_results(results: &[SearchResult], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(results)?);
    } else if results.is_empty() {
        println!("no results");
    } else {
        for (i, r) in results.iter().enumerate() {
            println!(
                "{}. [{:.3}] {} — {}\n   {}\n   {}\n",
                i + 1,
                r.score,
                r.title,
                r.heading,
                r.url,
                r.snippet
            );
        }
    }
    Ok(())
}

fn report(r: &CrawlReport) {
    let chunks: usize = r.indexed.iter().map(|p| p.chunks).sum();
    eprintln!(
        "indexed {} pages ({chunks} chunks), {} failed",
        r.indexed.len(),
        r.errors.len()
    );
    for (u, e) in &r.errors {
        eprintln!("  ! {u}: {e}");
    }
}

/// Open the index and, in builds with the `embeddings` feature, attach the local model
/// (loaded lazily on first use).
fn open_engine(db: &Path, no_embeddings: bool, show_progress: bool) -> Result<Engine> {
    let engine = Engine::open(db)?;
    #[cfg(feature = "embeddings")]
    if !no_embeddings && !config::embeddings_disabled_by_env() {
        let embedder = webrecall::vector::embedder::FastEmbedder::new(show_progress);
        return engine.with_embedder(Box::new(embedder));
    }
    #[cfg(not(feature = "embeddings"))]
    let _ = (no_embeddings, show_progress);
    Ok(engine)
}

fn run_eval(corpus: &Path, queries: &Path, k: usize, no_embeddings: bool) -> Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!(
        "webrecall-eval-{}-{nanos}.redb",
        std::process::id()
    ));
    let result = (|| {
        let engine = open_engine(&tmp, no_embeddings, true)?;
        let qs = eval::load_queries(queries)?;
        let docs = eval::load_corpus(&engine, corpus)?;
        let modes: Vec<SearchMode> = if engine.has_embedder() && engine.stats()?.total_vectors > 0 {
            vec![
                SearchMode::Keyword,
                SearchMode::Semantic,
                SearchMode::Hybrid,
            ]
        } else {
            eprintln!(
                "(keyword only: build with --features embeddings to compare semantic and hybrid)\n"
            );
            vec![SearchMode::Keyword]
        };
        let report = eval::evaluate(&engine, &qs, &modes, k, docs)?;
        println!("{report}");
        Ok(())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let db = cli.db.unwrap_or_else(config::default_db_path);

    match cli.cmd {
        Cmd::Add { file, url, title } => {
            let engine = open_engine(&db, cli.no_embeddings, true)?;
            let md = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let url = url.unwrap_or_else(|| file.display().to_string());
            let title = title.unwrap_or_else(|| {
                file.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            let n = engine.add_markdown(&url, &title, &md)?;
            println!("indexed {n} chunks from {url}");
        }
        Cmd::Crawl {
            url_or_query,
            depth,
            max_pages,
            any_host,
            ignore_robots,
        } => {
            let engine = open_engine(&db, cli.no_embeddings, true)?;
            let fetcher = Fetcher::new(FetcherConfig {
                respect_robots: !ignore_robots,
                ..Default::default()
            })?;
            match Url::parse(&url_or_query)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https"))
            {
                Some(seed) => {
                    let opts = CrawlOptions {
                        depth,
                        max_pages,
                        same_host: !any_host,
                        ..Default::default()
                    };
                    report(&pipeline::crawl(&engine, &fetcher, vec![seed], &opts).await);
                }
                None => {
                    let provider = Chain::from_config(
                        cli.searxng_url.as_deref(),
                        cli.brave_api_key.as_deref(),
                    )?;
                    let live = pipeline::live_search(
                        &engine,
                        &fetcher,
                        &provider,
                        &url_or_query,
                        max_pages.min(10),
                    )
                    .await?;
                    report(&live.crawl);
                }
            }
        }
        Cmd::Query {
            text,
            top,
            live,
            mode,
            json,
        } => {
            let engine = open_engine(&db, cli.no_embeddings, true)?;
            if live {
                let fetcher = Fetcher::new(FetcherConfig::default())?;
                let provider =
                    Chain::from_config(cli.searxng_url.as_deref(), cli.brave_api_key.as_deref())?;
                let r =
                    pipeline::live_search(&engine, &fetcher, &provider, &text, top.max(5)).await?;
                report(&r.crawl);
            }
            print_results(&engine.search_with(&text, top, mode)?, json)?;
        }
        Cmd::Embed => {
            let engine = open_engine(&db, cli.no_embeddings, true)?;
            if !engine.has_embedder() {
                anyhow::bail!(
                    "this build has no embeddings: reinstall with `--features embeddings`"
                );
            }
            eprintln!("loading the embedding model (about 130 MB is downloaded on first use)...");
            engine.warm_up_embedder()?;
            let n = engine.embed_missing(64, |done| eprint!("\rembedded {done} chunks"))?;
            eprintln!(
                "\rembedded {n} chunks; {} in total",
                engine.stats()?.total_vectors
            );
        }
        Cmd::Eval {
            corpus,
            queries,
            top,
        } => run_eval(&corpus, &queries, top, cli.no_embeddings)?,
        Cmd::Stats => {
            let engine = Engine::open(&db)?;
            println!("{}", serde_json::to_string_pretty(&engine.stats()?)?);
        }
        Cmd::Mcp { server, token } => {
            if let Some(url) = server {
                eprintln!(
                    "webrecall: forwarding MCP to {}",
                    bridge::mcp_endpoint(&url)
                );
                return bridge::run_stdio_bridge(&url, token.as_deref()).await;
            }
            // No download progress bars here: they would interleave with editor logs.
            // Embed in the background so web_search answers as soon as pages are indexed.
            let engine = match open_engine(&db, cli.no_embeddings, false) {
                Ok(e) => e.defer_embeddings(),
                Err(e) if e.downcast_ref::<IndexLocked>().is_some() => {
                    // Someone else owns the index. If it is a webrecall server, share it.
                    let url = format!("http://127.0.0.1:{}", http::DEFAULT_PORT);
                    if http::is_webrecall_server(&url).await {
                        eprintln!(
                            "webrecall: the index is in use by `webrecall serve`; forwarding to {url}"
                        );
                        return bridge::run_stdio_bridge(&url, token.as_deref()).await;
                    }
                    return Err(e);
                }
                Err(e) => return Err(e),
            };
            let fetcher = Fetcher::new(FetcherConfig::default())?;
            let provider =
                Chain::from_config(cli.searxng_url.as_deref(), cli.brave_api_key.as_deref())?;
            let mode = if engine.has_embedder() {
                "hybrid"
            } else {
                "keyword"
            };
            eprintln!(
                "webrecall MCP server ready (index: {}, search: {mode}, web: {})",
                db.display(),
                provider.provider_names().join(" > ")
            );
            mcp::run_stdio(McpHandler::new(engine, fetcher, Box::new(provider))).await?;
        }
        Cmd::Serve { host, port, token } => {
            let ip: IpAddr = if host == "localhost" {
                IpAddr::from([127, 0, 0, 1])
            } else {
                host.parse()
                    .with_context(|| format!("--host must be an IP address, got {host}"))?
            };
            let addr = SocketAddr::new(ip, port);
            http::check_bind_security(&addr, token.as_deref())?;

            let engine = open_engine(&db, cli.no_embeddings, true)?.defer_embeddings();
            let fetcher = Fetcher::new(FetcherConfig::default())?;
            let provider =
                Chain::from_config(cli.searxng_url.as_deref(), cli.brave_api_key.as_deref())?;
            let mode = if engine.has_embedder() {
                "hybrid"
            } else {
                "keyword"
            };
            let web = provider.provider_names().join(" > ");
            let handler = Arc::new(McpHandler::new(engine, fetcher, Box::new(provider)));
            handler.kick_embedder(); // catch up on anything indexed but not yet embedded

            let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| {
                format!("listening on {addr} (is another webrecall server already running?)")
            })?;
            eprintln!(
                "webrecall server listening on http://{addr}\n  \
                 MCP:   http://{addr}/mcp\n  \
                 REST:  http://{addr}/api/search?q=...\n  \
                 index: {}, search: {mode}, web: {web}{}\n\
                 Press Ctrl+C to stop.",
                db.display(),
                if token.is_some() {
                    ", token required"
                } else {
                    ""
                }
            );
            http::serve_on(listener, handler, token, async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
            eprintln!("webrecall server stopped");
        }
    }
    Ok(())
}
