//! Retrieval evaluation: index a small labelled corpus, run labelled queries in each search
//! mode and report Recall@k and MRR@10, overall and per query kind.
//!
//! Corpus: a directory of `.md` files. Each file is indexed under the URL `doc:<file stem>`.
//! Queries: JSON Lines, one object per line:
//! `{"query": "...", "relevant": ["<file stem>", ...], "kind": "lexical" | "semantic"}`
//! Ranking is per document: several chunks from one document count as one hit, at the rank
//! of its best chunk.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{Engine, SearchMode};

#[derive(Debug, Clone, Deserialize)]
pub struct EvalQuery {
    pub query: String,
    pub relevant: Vec<String>,
    #[serde(default = "default_kind")]
    pub kind: String,
}

fn default_kind() -> String {
    "all".into()
}

#[derive(Debug, Clone, Default)]
pub struct Metrics {
    pub queries: usize,
    /// Fraction of queries with at least one relevant document in the top k.
    pub recall_at_k: f64,
    /// Mean reciprocal rank of the first relevant document within the top 10.
    pub mrr_at_10: f64,
}

#[derive(Debug, Clone)]
pub struct ModeReport {
    pub mode: SearchMode,
    pub overall: Metrics,
    pub by_kind: BTreeMap<String, Metrics>,
    /// Queries whose relevant documents were not in the top k.
    pub misses: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EvalReport {
    pub k: usize,
    pub documents: usize,
    pub modes: Vec<ModeReport>,
}

pub fn doc_url(stem: &str) -> String {
    format!("doc:{stem}")
}

/// Index every `.md` file in `dir` into `engine`. Returns the number of documents.
pub fn load_corpus(engine: &Engine, dir: &Path) -> Result<usize> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading corpus dir {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    paths.sort();
    for p in &paths {
        let stem = p
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let md = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
        engine.add_markdown(&doc_url(&stem), &stem, &md)?;
    }
    if paths.is_empty() {
        bail!("no .md files in {}", dir.display());
    }
    Ok(paths.len())
}

pub fn load_queries(path: &Path) -> Result<Vec<EvalQuery>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let q: EvalQuery = serde_json::from_str(line)
            .with_context(|| format!("{}:{}: bad query line", path.display(), i + 1))?;
        out.push(q);
    }
    if out.is_empty() {
        bail!("no queries in {}", path.display());
    }
    Ok(out)
}

/// 1-based rank of the first relevant document among the first `limit` distinct documents.
fn first_relevant_rank(
    engine: &Engine,
    q: &EvalQuery,
    mode: SearchMode,
    limit: usize,
) -> Result<Option<usize>> {
    // Ask for extra chunks so `limit` distinct documents are usually available.
    let results = engine.search_with(&q.query, limit * 4, mode)?;
    let relevant: Vec<String> = q.relevant.iter().map(|s| doc_url(s)).collect();
    let mut seen: Vec<String> = Vec::new();
    for r in results {
        if seen.contains(&r.url) {
            continue;
        }
        seen.push(r.url.clone());
        if relevant.contains(&r.url) {
            return Ok(Some(seen.len()));
        }
        if seen.len() >= limit {
            break;
        }
    }
    Ok(None)
}

fn finish(sum_hits: f64, sum_rr: f64, n: usize) -> Metrics {
    let d = n.max(1) as f64;
    Metrics {
        queries: n,
        recall_at_k: sum_hits / d,
        mrr_at_10: sum_rr / d,
    }
}

/// Run `queries` against an already-loaded `engine` in each of `modes`.
pub fn evaluate(
    engine: &Engine,
    queries: &[EvalQuery],
    modes: &[SearchMode],
    k: usize,
    documents: usize,
) -> Result<EvalReport> {
    let mut reports = Vec::new();
    for &mode in modes {
        let (mut hits, mut rr) = (0.0, 0.0);
        let mut kinds: BTreeMap<String, (f64, f64, usize)> = BTreeMap::new();
        let mut misses = Vec::new();
        for q in queries {
            let rank = first_relevant_rank(engine, q, mode, k.max(10))?;
            let hit = rank.is_some_and(|r| r <= k);
            let recip = rank.filter(|r| *r <= 10).map_or(0.0, |r| 1.0 / r as f64);
            if hit {
                hits += 1.0;
            } else {
                misses.push(q.query.clone());
            }
            rr += recip;
            let e = kinds.entry(q.kind.clone()).or_insert((0.0, 0.0, 0));
            e.0 += if hit { 1.0 } else { 0.0 };
            e.1 += recip;
            e.2 += 1;
        }
        reports.push(ModeReport {
            mode,
            overall: finish(hits, rr, queries.len()),
            by_kind: kinds
                .into_iter()
                .map(|(k, (h, r, n))| (k, finish(h, r, n)))
                .collect(),
            misses,
        });
    }
    Ok(EvalReport {
        k,
        documents,
        modes: reports,
    })
}

impl fmt::Display for EvalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.modes.first().map_or(0, |m| m.overall.queries);
        writeln!(
            f,
            "{} documents, {} queries, k = {}\n",
            self.documents, n, self.k
        )?;
        let kinds: Vec<String> = self
            .modes
            .first()
            .map(|m| m.by_kind.keys().cloned().collect())
            .unwrap_or_default();
        write!(
            f,
            "{:<10} {:>10} {:>8}",
            "mode",
            format!("recall@{}", self.k),
            "mrr@10"
        )?;
        for kind in &kinds {
            write!(f, " {:>18}", format!("{kind} recall@{}", self.k))?;
        }
        writeln!(f)?;
        for m in &self.modes {
            write!(
                f,
                "{:<10} {:>10.2} {:>8.2}",
                format!("{:?}", m.mode).to_lowercase(),
                m.overall.recall_at_k,
                m.overall.mrr_at_10
            )?;
            for kind in &kinds {
                let r = m.by_kind.get(kind).map_or(0.0, |x| x.recall_at_k);
                write!(f, " {:>18.2}", r)?;
            }
            writeln!(f)?;
        }
        for m in &self.modes {
            if !m.misses.is_empty() {
                writeln!(f, "\nmissed by {}:", format!("{:?}", m.mode).to_lowercase())?;
                for q in &m.misses {
                    writeln!(f, "  - {q}")?;
                }
            }
        }
        Ok(())
    }
}
