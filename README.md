# webrecall

A local-first search engine for AI agents, written in Rust. It crawls pages into clean Markdown,
indexes them in an embedded database, and serves ranked results to your editor over MCP, a CLI,
or (soon) a REST API. No API keys, no per-query cost, nothing leaves your machine.

**Pitch:** every page your agent reads becomes part of a private, persistent, millisecond-fast
index it can search again later.

> **Status: Milestone 2 (live web).** Working today: web search (SearXNG / Brave / DuckDuckGo),
> polite concurrent crawler (robots.txt, per-domain rate limit, size/time caps), HTML to Markdown,
> header-aware chunking, BM25 ranking, persistent `redb` index.
> Not yet built: MCP server (M3), hybrid vector search (M4), REST API (M5).

## Try it

```bash
# index a page and what it links to on the same site
cargo run -- crawl https://doc.rust-lang.org/book/ --depth 1 --max-pages 15

# search the web for a query, index the results, then rank them locally
cargo run -- query "tokio spawn vs spawn_blocking" --live

# query only the local index (works offline)
cargo run -- query "spawn_blocking" --json
```

Search backends are tried in order: `SEARXNG_URL` (e.g. `http://localhost:8888`, JSON format must
be enabled), `BRAVE_API_KEY`, then DuckDuckGo's HTML endpoint. DuckDuckGo is best-effort scraping
and can start returning bot checks at any time, so prefer SearXNG or Brave for daily use.

The index lives at `$WEBRECALL_DB` or your platform data dir. Override with `--db <path>`.
Build without networking code (embeddable core only): `cargo build --no-default-features --lib`.

## Crawler behaviour

- Honours `robots.txt` (longest-match, wildcards, `$`); a 5xx or unreachable robots.txt means the
  origin is skipped for that run. `--ignore-robots` exists for your own sites.
- At most 8 requests in flight, 500 ms between requests to the same origin, 10 s timeout, 2 MB cap.
- Known limitations: redirects to a different host are not re-checked against that host's
  robots.txt; `Crawl-delay` is ignored; no JavaScript rendering; non-UTF-8 pages are decoded lossily.

## Design notes

- **Postings use composite keys** `(token, chunk_id) -> tf`, so indexing a chunk never rewrites a
  whole posting list.
- **Tokenizer is code-aware:** `tokio::spawn` is indexed as `tokio::spawn`, `tokio`, and `spawn`,
  so both exact-identifier and partial queries work.
- **Chunker is header-aware:** each chunk carries its heading breadcrumb (`Guide > Install`) and
  fenced code blocks are never split.
- Re-adding a URL atomically replaces its previous chunks.

## Roadmap

- [x] M2: search providers (SearXNG, Brave, DuckDuckGo), concurrent fetcher, robots.txt, per-domain rate limits, HTML to Markdown
- [ ] M3: MCP server (`web_search`, `search_local`) over stdio
- [ ] M4: optional local embeddings (`embeddings` feature) + reciprocal rank fusion, with an eval script
- [ ] M5: REST API, `cargo-dist` binaries, npx wrapper

## License

MIT OR Apache-2.0. Add the standard Apache-2.0 text as `LICENSE-APACHE` before publishing.
