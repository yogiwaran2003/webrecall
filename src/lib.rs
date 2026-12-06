//! webrecall: a local-first search engine for AI agents.
//!
//! The library is deliberately independent of the CLI / server layers so it can be embedded.

pub mod config;
pub mod crawler;
pub mod eval;
pub mod index;
pub mod models;
#[cfg(feature = "web")]
pub mod server;
pub mod vector;

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Result, bail};

use crate::index::{bm25, storage::Storage, tokenizer::tokenize};
pub use crate::models::{Chunk, SearchResult, Stats};
use crate::vector::{Embedder, hybrid, normalize};

/// How many candidates each ranker contributes before fusion.
const HYBRID_CANDIDATES: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    /// Hybrid when an embedder is configured and vectors exist, keyword otherwise.
    Auto,
    /// BM25 only.
    Keyword,
    /// Vector similarity only.
    Semantic,
    /// BM25 + vectors fused with Reciprocal Rank Fusion.
    Hybrid,
}

impl std::str::FromStr for SearchMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_lowercase().as_str() {
            "auto" => Self::Auto,
            "keyword" | "bm25" => Self::Keyword,
            "semantic" | "vector" => Self::Semantic,
            "hybrid" => Self::Hybrid,
            other => bail!("unknown search mode '{other}' (auto, keyword, semantic, hybrid)"),
        })
    }
}

pub struct Engine {
    storage: Storage,
    embedder: Option<Box<dyn Embedder>>,
    /// Embed new chunks while indexing (true), or leave them for `embed_missing` (false).
    embed_on_insert: bool,
}

impl Engine {
    pub fn open(db_path: &Path) -> Result<Self> {
        Ok(Self {
            storage: Storage::open(db_path)?,
            embedder: None,
            embed_on_insert: true,
        })
    }

    /// Index new pages without embedding them; the caller runs `embed_missing` later (the MCP
    /// server does this in a background task). Pages are keyword-searchable immediately and
    /// join semantic search once their vectors exist.
    pub fn defer_embeddings(mut self) -> Self {
        self.embed_on_insert = false;
        self
    }

    /// True when an embedder is attached and new chunks are left for `embed_missing`.
    pub fn embeds_in_background(&self) -> bool {
        self.embedder.is_some() && !self.embed_on_insert
    }

    /// Chunks that do not have a vector yet (always 0 without an embedder).
    pub fn pending_embeddings(&self) -> Result<u64> {
        if self.embedder.is_none() {
            return Ok(0);
        }
        let s = self.storage.stats()?;
        Ok(s.total_chunks.saturating_sub(s.total_vectors))
    }

    /// Attach an embedder. If the index holds vectors from a different model they are
    /// dropped (they cannot be compared with the new model's vectors); run `embed_missing`
    /// to rebuild them.
    pub fn with_embedder(mut self, embedder: Box<dyn Embedder>) -> Result<Self> {
        if let Some(existing) = self.storage.vector_model()?
            && existing != embedder.model_id()
        {
            eprintln!(
                "webrecall: embedding model changed ({existing} -> {}); clearing old vectors",
                embedder.model_id()
            );
            self.storage.clear_vectors()?;
        }
        self.embedder = Some(embedder);
        Ok(self)
    }

    pub fn has_embedder(&self) -> bool {
        self.embedder.is_some()
    }

    /// Chunk and index a Markdown document. Re-adding the same URL replaces it.
    /// With an embedder attached, the new chunks are embedded too; an embedding failure is
    /// reported on stderr but does not fail indexing (the chunks stay keyword-searchable and
    /// `embed_missing` can fill the gap later).
    pub fn add_markdown(&self, url: &str, title: &str, markdown: &str) -> Result<usize> {
        let chunks: Vec<(String, String)> = crawler::chunker::chunk_markdown(markdown)
            .into_iter()
            .map(|c| (c.heading, c.content))
            .collect();
        let stored = self.storage.replace_document(url, title, &chunks)?;
        if self.embedder.is_some()
            && self.embed_on_insert
            && let Err(e) = self.embed_and_store(&stored)
        {
            eprintln!("webrecall: could not embed {url}: {e:#}");
        }
        Ok(stored.len())
    }

    fn embed_and_store(&self, items: &[(u64, String)]) -> Result<usize> {
        let Some(embedder) = &self.embedder else {
            return Ok(0);
        };
        if items.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = items.iter().map(|(_, t)| t.clone()).collect();
        let vectors = embedder.embed_documents(&texts)?;
        if vectors.len() != items.len() {
            bail!(
                "embedder returned {} vectors for {} texts",
                vectors.len(),
                items.len()
            );
        }
        let pairs: Vec<(u64, Vec<f32>)> = items
            .iter()
            .zip(vectors)
            .map(|((id, _), mut v)| {
                normalize(&mut v);
                (*id, v)
            })
            .collect();
        self.storage.put_vectors(embedder.model_id(), &pairs)
    }

    /// Load the embedding model now (downloading it on first use) instead of on the first
    /// search that needs it. Does nothing without an embedder.
    pub fn warm_up_embedder(&self) -> Result<()> {
        if let Some(embedder) = &self.embedder {
            embedder.embed_query("warm up")?;
        }
        Ok(())
    }

    /// Embed every chunk that has no vector yet (after enabling embeddings on an existing
    /// index, or after a model change). Calls `progress(done)` after each batch.
    pub fn embed_missing(&self, batch: usize, mut progress: impl FnMut(usize)) -> Result<usize> {
        if self.embedder.is_none() {
            bail!("no embedder configured (build with --features embeddings)");
        }
        let mut done = 0;
        loop {
            let todo = self.storage.chunks_missing_vectors(batch.max(1))?;
            if todo.is_empty() {
                break;
            }
            let n = self.embed_and_store(&todo)?;
            if n == 0 {
                break;
            }
            done += n;
            progress(done);
        }
        Ok(done)
    }

    pub fn stats(&self) -> Result<Stats> {
        self.storage.stats()
    }

    /// Search with the best available mode (`SearchMode::Auto`).
    pub fn search(&self, query: &str, k: usize) -> Result<Vec<SearchResult>> {
        self.search_with(query, k, SearchMode::Auto)
    }

    /// Search in the given mode. Results are diversified: the best chunk of each page comes
    /// first, and further chunks from an already-listed page are only used to fill up to `k`
    /// when there are not enough distinct pages.
    pub fn search_with(
        &self,
        query: &str,
        k: usize,
        mode: SearchMode,
    ) -> Result<Vec<SearchResult>> {
        if k == 0 {
            return Ok(vec![]);
        }
        let has_vectors = self.embedder.is_some() && self.storage.stats()?.total_vectors > 0;
        let mode = match mode {
            SearchMode::Auto if has_vectors => SearchMode::Hybrid,
            SearchMode::Auto => SearchMode::Keyword,
            SearchMode::Semantic | SearchMode::Hybrid if self.embedder.is_none() => {
                bail!("semantic/hybrid search needs embeddings (build with --features embeddings)")
            }
            m => m,
        };
        // Rank a wider pool than `k` so diversification has other pages to choose from.
        let pool = (k * 4).max(HYBRID_CANDIDATES);
        let ranked = match mode {
            SearchMode::Keyword => self.keyword_ranked(query, pool)?,
            SearchMode::Semantic => self.vector_ranked(query, pool)?,
            SearchMode::Hybrid => {
                let kw = self.keyword_ranked(query, pool)?;
                // Keyword hits from pages indexed moments ago may have no vector yet (the
                // MCP server embeds in the background). Missing from the vector ranking, they
                // would tie with older chunks that merely look similar, and lose. Embed those
                // few candidates now so both rankings see every candidate.
                if let Err(e) = self.embed_candidates(&kw) {
                    eprintln!("webrecall: could not embed fresh search candidates: {e:#}");
                }
                match self.vector_ranked(query, pool) {
                    Ok(vec) => hybrid::rrf(&[&kw, &vec], hybrid::RRF_K),
                    Err(e) => {
                        // Never fail a search because the model is unavailable.
                        eprintln!(
                            "webrecall: semantic search unavailable ({e:#}); using keyword results"
                        );
                        kw
                    }
                }
            }
            SearchMode::Auto => unreachable!("resolved above"),
        };
        self.to_results(ranked, k)
    }

    /// Embed the given ranked candidates that have no vector yet (at most a search pool's
    /// worth, and usually none once the background task has caught up).
    fn embed_candidates(&self, ranked: &[(u64, f32)]) -> Result<usize> {
        if self.embedder.is_none() || ranked.is_empty() {
            return Ok(0);
        }
        let ids: Vec<u64> = ranked.iter().map(|(id, _)| *id).collect();
        let missing = self.storage.chunks_without_vectors(&ids)?;
        self.embed_and_store(&missing)
    }

    fn keyword_ranked(&self, query: &str, k: usize) -> Result<Vec<(u64, f32)>> {
        let mut seen = HashSet::new();
        let tokens: Vec<String> = tokenize(query)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect();
        if tokens.is_empty() {
            return Ok(vec![]);
        }
        let stats = self.storage.stats()?;
        if stats.total_chunks == 0 {
            return Ok(vec![]);
        }
        let avg_len = stats.total_tokens as f32 / stats.total_chunks as f32;
        let postings = self.storage.postings_for(&tokens)?;
        Ok(bm25::top_k(
            bm25::score(stats.total_chunks, avg_len, &postings),
            k,
        ))
    }

    fn vector_ranked(&self, query: &str, k: usize) -> Result<Vec<(u64, f32)>> {
        let Some(embedder) = &self.embedder else {
            return Ok(vec![]);
        };
        if query.trim().is_empty() {
            return Ok(vec![]);
        }
        let mut q = embedder.embed_query(query)?;
        normalize(&mut q);
        self.storage.vector_top_k(&q, k)
    }

    fn to_results(&self, ranked: Vec<(u64, f32)>, k: usize) -> Result<Vec<SearchResult>> {
        let ids: Vec<u64> = ranked.iter().map(|(id, _)| *id).collect();
        let chunks = self.storage.get_chunks(&ids)?;
        let mut candidates = Vec::with_capacity(ranked.len());
        for (id, score) in ranked {
            if let Some(c) = chunks.iter().find(|c| c.chunk_id == id) {
                candidates.push(SearchResult {
                    url: c.url.clone(),
                    title: c.title.clone(),
                    heading: c.heading.clone(),
                    snippet: snippet(&c.content, 240),
                    score,
                });
            }
        }
        Ok(diversify(candidates, k))
    }
}

/// Best chunk per URL first (in rank order), then remaining chunks in rank order, up to `k`.
fn diversify(ranked: Vec<SearchResult>, k: usize) -> Vec<SearchResult> {
    let mut seen = HashSet::new();
    let (mut firsts, mut rest) = (Vec::new(), Vec::new());
    for r in ranked {
        if seen.insert(r.url.clone()) {
            firsts.push(r);
        } else {
            rest.push(r);
        }
    }
    firsts.truncate(k);
    let missing = k - firsts.len();
    firsts.extend(rest.into_iter().take(missing));
    firsts
}

/// Drop Markdown backslash escapes (`return\_exceptions\=False` -> `return_exceptions=False`).
/// The HTML-to-Markdown converter adds them to keep the Markdown valid; in a one-line preview
/// they are only noise.
fn unescape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// A short, single-line preview of a chunk: links reduced to their text, images dropped,
/// whitespace collapsed, cut at `max_chars`.
fn snippet(content: &str, max_chars: usize) -> String {
    // Code-fence lines (```rust, ```) carry no information in a one-line preview.
    let body: Vec<&str> = content
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("```") || t.starts_with("~~~"))
        })
        .collect();
    let text = unescape_markdown(&crawler::chunker::strip_md_links(&body.join("\n")));
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let cut: String = flat.chars().take(max_chars).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_drop_markdown_escapes_and_links() {
        assert_eq!(
            snippet(
                "asyncio.gather(*\\*aws*, *return\\_exceptions\\=False*)",
                200
            ),
            "asyncio.gather(**aws*, *return_exceptions=False*)"
        );
        assert_eq!(
            snippet("see [docs](https://x.dev/a) now", 200),
            "see docs now"
        );
        assert_eq!(
            snippet("```rust\nnext: middleware::Next\n```", 200),
            "next: middleware::Next"
        );
        // A literal backslash before a letter (Windows paths, regex) is kept.
        assert_eq!(snippet(r"C:\Users\me \d+", 200), r"C:\Users\me \d+");
    }
}
