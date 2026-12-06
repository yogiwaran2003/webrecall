# webrecall

**Web search that remembers.** A local-first search engine and MCP server that gives AI coding
assistants a memory of everything they read on the web.

[![CI](https://github.com/yogiwaran2003/webrecall/actions/workflows/ci.yml/badge.svg)](https://github.com/yogiwaran2003/webrecall/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
![Rust](https://img.shields.io/badge/rust-2024%20edition-orange.svg)

When Claude Code, Cursor or another assistant searches the web, it reads a page, uses it once and
forgets it. Ask a related question tomorrow and it searches, fetches and parses the same pages
again.

webrecall keeps them. Every page your assistant fetches is cleaned into Markdown, split into
sections and stored in a local index with both keyword and semantic search. The next question on
the same topic is answered from that index in milliseconds, offline, with source links.

- **One binary.** No Docker, Node, Python or database server. Rust, with an embedded database.
- **No API keys, no per-query cost.** Search goes through your own SearXNG instance (or Brave's
  API if you prefer); everything else runs on your machine.
- **Hybrid search.** BM25 keyword ranking plus local embeddings (BGE-small on CPU), fused with
  reciprocal rank fusion, so both `tokio::spawn` and "run work in the background" find the right
  passage.
- **A polite crawler.** robots.txt, per-site rate limits, size caps and a time budget by default.
- **Works with any MCP client**, over stdio or HTTP, plus a small REST API for scripts.

```text
> web_search "tokio select macro"

Web search returned 5 hits; indexed 3 pages, 2 could not be indexed (17.4s).

[1] select.rs · tokio-rs/tokio — select.rs · tokio-rs/tokio > Lines 1–27
https://github.com/tokio-rs/tokio/blob/master/tokio/src/macros/select.rs
macro_rules! doc { ($select:item) => { /// Waits on multiple concurrent branches, returning when the **first** branch…

[2] select in tokio - Rust — Macro select > Examples > Avoid racy `if` preconditions
https://docs.rs/tokio/latest/tokio/macro.select.html
use tokio::time::{self, Duration}; async fn some_async_work() { // do work } let sleep = time::sleep(…

[3] Select | Tokio - An asynchronous Rust runtime — Loops
https://tokio.rs/tokio/tutorial/select
The `select!` macro is often used in loops. This section will go over some examples to show common ways…

Search hits that could not be indexed (as returned by the search engine):
- select in tokio - Rust — https://cseweb.ucsd.edu/… (blocked by robots.txt)
- tokio/macros/select.rs — https://docs.rs/tokio/latest/src/… (skipped: time budget exceeded)
```

> **Status: early (v0.1).** It works end to end and is tested (76 tests on Linux, macOS and
> Windows CI), but it has not been used widely yet. Bug reports, especially pages that extract
> badly, are very welcome.

---

## Contents

- [Quick start](#quick-start)
- [Connect your AI assistant](#connect-your-ai-assistant)
- [How it works](#how-it-works)
- [Search quality](#search-quality)
- [Engineering notes](#engineering-notes)
- [CLI and REST reference](#cli-and-rest-reference)
- [Configuration](#configuration)
- [When to use something else](#when-to-use-something-else)
- [Limitations and roadmap](#limitations-and-roadmap)
- [Project layout](#project-layout)
- [Contributing](#contributing) · [License](#license)

---

## Quick start

### 1. Install

Prebuilt binaries are on the roadmap. For now, install from source with Rust (via
[rustup](https://rustup.rs)):

```bash
# Keyword search only (Rust 1.88+)
cargo install --git https://github.com/yogiwaran2003/webrecall

# With local embeddings for hybrid search (recommended, Rust 1.92+)
cargo install --git https://github.com/yogiwaran2003/webrecall --features embeddings
```

With embeddings, run `webrecall embed` once: it downloads the BGE-small model (about 130 MB) into
`~/.local/share/webrecall/models`.

### 2. Give it a search backend

webrecall needs something to find pages with. The best option is
[SearXNG](https://docs.searxng.org), a free, open-source metasearch engine you run yourself:

```bash
mkdir -p ~/searxng
cat > ~/searxng/settings.yml <<EOF
use_default_settings: true
server:
  secret_key: "$(openssl rand -hex 32)"
  limiter: false
search:
  formats:
    - html
    - json
EOF

docker run -d --name searxng --restart unless-stopped \
  -p 8888:8080 -v ~/searxng:/etc/searxng searxng/searxng
```

Alternatives: a Brave Search API key (`--brave-api-key` or `BRAVE_API_KEY`), or nothing at all,
in which case webrecall falls back to DuckDuckGo's HTML page on a best-effort basis (it often
returns bot checks, so don't rely on it).

### 3. Try it

```bash
# Search the web, index what it finds, rank it locally
webrecall --searxng-url http://localhost:8888 query "tokio spawn vs spawn_blocking" --live

# Ask again later: answered from the local index, no network
webrecall query "run blocking code without stalling the runtime"

# Index a documentation site and the pages it links to
webrecall crawl https://doc.rust-lang.org/book/ --depth 1 --max-pages 30
```

---

## Connect your AI assistant

webrecall exposes two MCP tools:

| Tool | What it does |
|---|---|
| `web_search` | Searches the web, fetches the top pages, indexes them and returns the best passages with source URLs |
| `search_local` | Searches only what has been indexed before. Instant, offline, no network requests |

**Option A: one process per editor (simplest).** The editor starts webrecall itself:

```bash
# Claude Code
claude mcp add --scope user webrecall -- webrecall --searxng-url http://localhost:8888 mcp
```

```jsonc
// Cursor: ~/.cursor/mcp.json. Claude Desktop and others use the same shape.
{
  "mcpServers": {
    "webrecall": {
      "command": "webrecall",
      "args": ["--searxng-url", "http://localhost:8888", "mcp"]
    }
  }
}
```

**Option B: one shared server (several editors at once).** The index is a single file that one
process owns, so if you use more than one editor, run a shared server and point everything at it:

```bash
webrecall --searxng-url http://localhost:8888 serve     # http://127.0.0.1:7878
```

```bash
claude mcp add --transport http --scope user webrecall http://127.0.0.1:7878/mcp
```

```jsonc
// Cursor
{ "mcpServers": { "webrecall": { "url": "http://127.0.0.1:7878/mcp" } } }
```

Editors configured with Option A keep working: when `webrecall mcp` finds the index in use by a
running server, it forwards to that server automatically.

To test without an editor, use the official
[MCP Inspector](https://modelcontextprotocol.io/docs/tools/inspector):
`npx @modelcontextprotocol/inspector webrecall mcp`.

---

## How it works

```mermaid
flowchart LR
    A[AI assistant] -- "MCP (stdio or HTTP)" --> S[webrecall]
    S --> P["Search provider<br/>SearXNG · Brave · DuckDuckGo"]
    P -- URLs --> F["Fetcher<br/>robots.txt · rate limits · 8 s budget"]
    F --> X["Extractor<br/>HTML → clean Markdown<br/>GitHub files → raw code"]
    X --> C["Chunker<br/>by heading, code kept whole"]
    C --> I[("Local index (redb)<br/>chunks · BM25 postings · vectors")]
    E["Embedder<br/>BGE-small, background"] -.-> I
    S -- query --> R["Hybrid ranking<br/>BM25 + vectors → RRF → one passage per page first"]
    R --> I
```

1. **Find.** The query goes to the search providers in order (SearXNG, then Brave, then
   DuckDuckGo) until one answers.
2. **Fetch politely.** Pages are downloaded concurrently, at most 8 at a time and at most one
   request per 500 ms per site, honouring robots.txt. Each search waits at most 8 seconds for
   downloads; slow sites are skipped and reported, never waited on.
3. **Extract.** Navigation, footers, scripts, copy buttons and heading anchors are removed, and
   the main content becomes Markdown with code blocks intact. GitHub file pages (which render
   their content with JavaScript) are fetched as raw files instead, if GitHub's robots.txt allows
   the page.
4. **Chunk.** Pages are split at headings, so each passage carries a breadcrumb such as
   `Macro select > Examples`. Code blocks are never split; source files are cut into ~40-line
   pieces labelled `Lines 120–160`.
5. **Index.** Each chunk goes into an embedded [redb](https://github.com/cberner/redb) database
   with a BM25 inverted index. Embeddings are computed in the background, so `web_search` answers
   as soon as pages are indexed.
6. **Rank.** BM25 and vector similarity each produce a ranking; reciprocal rank fusion combines
   them. Results show the best passage from each page before a second passage from any page.

---

## Search quality

Measured with the built-in evaluation (`webrecall eval`): 8 short Rust documentation pages and 16
labelled queries. Half the queries use exact terms from the page (`spawn_blocking`); half are
paraphrases that share no keywords with it ("how do I do expensive number crunching without
stalling everything else").

| Mode | Recall@3 | MRR@10 | Exact-term queries | Paraphrased queries |
|---|---|---|---|---|
| Keyword (BM25) | 0.69 | 0.60 | 1.00 | 0.38 |
| Semantic (BGE-small) | 0.88 | 0.84 | 1.00 | 0.75 |
| **Hybrid (BM25 + semantic, RRF)** | **0.88** | **0.82** | **1.00** | **0.75** |

Adding embeddings doubled the paraphrase hit rate without losing any exact-term query. Hybrid
ties pure semantic search here because this small corpus repeats every identifier in plain words;
on real documentation, exact names buried in long pages are where BM25 earns its place.

This is a small test set, so read it as a direction rather than a benchmark. Run it yourself
with `webrecall eval`, or extend `eval/` with your own pages and queries.

---

## Engineering notes

Some decisions, and some bugs that real use turned up.

**Posting lists that never get rewritten.** A naive inverted index stores each word's postings
as one list and rewrites it on every insert, which gets slower as the index grows. webrecall
keys postings as `(token, chunk_id) → term frequency`, so adding a chunk touches only its own
words, and reading a word's postings is a range scan.

**A tokenizer that understands code.** `tokio::spawn` is indexed as `tokio::spawn`, `tokio` and
`spawn`, and `async_trait` as `async_trait`, `async` and `trait`, so exact identifiers and their
parts both match.

**Embeddings off the critical path, and the bug that caused.** Embedding a 1,500-line source
file takes seconds, so the MCP server indexes pages immediately and embeds them in the
background. That introduced a subtle ranking bug: a page fetched moments ago had no vector yet,
so it appeared only in the keyword ranking, tied under RRF (1/61 each) with an older chunk that
appeared only in the vector ranking, and lost the tie. A query for "rust axum middleware" put a
tokio macro file first. The fix: before fusing, hybrid search embeds any of its (at most 30)
candidates that lack a vector. There is a regression test reproducing the original case.

**Python docs and `# comments` that became headings.** Sphinx (docs.python.org and many others)
emits code as `<pre>` without `<code>`, which the HTML converter turned into indented text. The
chunker then read the Python comment `# this is also valid:` as a section heading. Now bare
`<pre>` blocks are wrapped before conversion, and the chunker follows CommonMark: a line indented
four or more spaces is code, never a heading.

**Code fences inside code.** Rust doc comments contain ```` ``` ```` examples. Source files are
therefore wrapped in a fence longer than any inside them, and the chunker tracks fences the
CommonMark way (a fence closes only with the same character and at least as many of them).

**Respecting robots.txt, including for GitHub.** Rewriting `github.com/.../blob/...` to the raw
file would be an easy way around GitHub's rules, so webrecall first checks github.com's
robots.txt for the original page and fetches the raw file only if that page is allowed.

**A local server that a web page cannot reach.** `webrecall serve` listens on 127.0.0.1 only,
rejects browser requests whose `Origin` is not a local page (the MCP specification's protection
against DNS-rebinding attacks), compares tokens in constant time, and refuses to listen on a
network address without a token.

**Testing without the internet.** The crawler, MCP server and HTTP server are tested end to end
against small local HTTP servers started inside the tests: robots.txt, rate limiting, time
budgets, background embedding, the stdio bridge and the HTTP transport rules. CI runs formatting,
clippy with warnings as errors, and all tests on Linux, macOS and Windows.

---

## CLI and REST reference

```text
webrecall query <text> [--live] [--mode auto|keyword|semantic|hybrid] [-k N] [--json]
webrecall crawl <url | text> [--depth N] [--max-pages N] [--any-host] [--ignore-robots]
webrecall add <file.md> [--url URL] [--title TITLE]
webrecall embed                  # download the model (first run) and embed missing chunks
webrecall eval                   # retrieval quality per search mode
webrecall stats
webrecall mcp [--server URL]     # MCP over stdio (forwards to a running server if needed)
webrecall serve [--host 127.0.0.1] [--port 7878] [--token TOKEN]
```

`webrecall serve` endpoints:

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/mcp` | MCP over Streamable HTTP (JSON responses) |
| `GET` | `/api/search?q=…&k=5&mode=auto` | Local search |
| `POST` | `/api/web_search` | `{"query": "…", "max_results": 5}`: live web search |
| `GET` | `/api/stats` | Index size, vectors, pending embeddings |
| `GET` | `/health` | Liveness check (no token needed) |

```bash
curl -s -X POST localhost:7878/api/web_search \
  -H 'content-type: application/json' -d '{"query":"rust axum middleware"}'
```

---

## Configuration

| Setting | Flag | Environment variable | Default |
|---|---|---|---|
| Index file | `--db` | `WEBRECALL_DB` | `~/.local/share/webrecall/index.redb` |
| Model cache | | `WEBRECALL_MODELS` | `~/.local/share/webrecall/models` |
| Disable embeddings | `--no-embeddings` | `WEBRECALL_EMBEDDINGS=off` | on, if built with `embeddings` |
| SearXNG | `--searxng-url` | `SEARXNG_URL` | none |
| Brave Search | `--brave-api-key` | `BRAVE_API_KEY` | none |
| Server token | `--token` | `WEBRECALL_TOKEN` | none (required off-localhost) |
| Server to forward to | `mcp --server` | `WEBRECALL_SERVER` | auto-detect on port 7878 |

On Windows the data directory is `%LOCALAPPDATA%\webrecall`.

---

## When to use something else

webrecall's niche is web search that is remembered automatically, in one dependency-free
binary. Other good projects make different trade-offs:

- **[Grounded Docs](https://github.com/arabold/docs-mcp-server)** if you want version-specific
  documentation for the libraries you use, indexed deliberately from websites, npm, PyPI and
  local files, with a web UI.
- **[mcp-searxng](https://github.com/ihor-sokoliuk/mcp-searxng)** if you only need web search and
  page reading through SearXNG, without a local index.
- **[gnosis-mcp](https://pypi.org/project/gnosis-mcp/)** if you want to search your own
  documentation folders, in a Python tool with a PostgreSQL option.

---

## Limitations and roadmap

Known limitations:

- No JavaScript rendering: pages that build their content in the browser extract poorly.
- One process per index file (use `webrecall serve` to share it).
- Vector search is a brute-force scan, fine up to roughly 100k chunks.
- A large page arriving just before the time budget can push a search a few seconds past 8 s.
- Redirects to another host are not re-checked against that host's robots.txt; `Crawl-delay`
  is ignored.
- Snippets may still contain Markdown emphasis (`**bold**`) and list markers.

Roadmap:

- [ ] Prebuilt binaries for macOS, Linux and Windows; `npx webrecall` and `cargo install webrecall`
- [ ] A public benchmark against other MCP search tools on real documentation sites
- [ ] Sitemap-based crawling for whole documentation sites
- [ ] An approximate-nearest-neighbour index for large collections
- [ ] Optional reranking of the top results

---

## Project layout

```text
src/
  main.rs              CLI
  lib.rs               Engine: indexing, hybrid search, result diversification
  index/               redb storage, BM25 scoring, code-aware tokenizer
  crawler/             search providers, fetcher, robots.txt, HTML/text extraction,
                       GitHub raw files, chunker, crawl pipeline
  vector/              Embedder trait, local BGE-small embeddings, reciprocal rank fusion
  server/              MCP (stdio), HTTP server (MCP + REST), stdio-to-HTTP bridge
  eval.rs              retrieval evaluation
tests/                 end-to-end tests against local HTTP servers
eval/                  evaluation corpus and labelled queries
```

```bash
cargo test                                   # all tests, no internet needed
cargo clippy --all-targets -- -D warnings
cargo build --no-default-features --lib      # the embeddable core, without networking
```

---

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for how to run the
checks and for good first issues. The most useful bug report is a URL that extracts badly, with
what you expected to see.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

Built by [S Yogeswaran](https://github.com/yogiwaran2003).
