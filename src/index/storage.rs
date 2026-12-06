//! Persistent storage on `redb`.
//!
//! Postings use a composite key `(token, chunk_id) -> tf` instead of one serialized list
//! per token, so adding a chunk is O(terms in chunk), never O(size of the posting list).
//! Reading a term's postings is a cheap range scan.
//!
//! Embedding vectors are stored per chunk as little-endian f32 bytes, together with the id of
//! the model that produced them, so vectors from different models are never mixed.

use anyhow::{Result, bail};
use redb::{Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::index::bm25::Posting;
use crate::index::tokenizer::tokenize;
use crate::models::{Chunk, Stats};

const CHUNKS: TableDefinition<u64, &[u8]> = TableDefinition::new("chunks");
const POSTINGS: TableDefinition<(&str, u64), u32> = TableDefinition::new("postings");
const DOC_LENGTHS: TableDefinition<u64, u32> = TableDefinition::new("doc_lengths");
const META: TableDefinition<&str, u64> = TableDefinition::new("meta");
/// url -> JSON Vec<u64> of chunk ids, so re-indexing a URL replaces its old chunks.
const URL_CHUNKS: TableDefinition<&str, &[u8]> = TableDefinition::new("url_chunks");
/// chunk_id -> embedding (f32 little-endian bytes, L2-normalized).
const VECTORS: TableDefinition<u64, &[u8]> = TableDefinition::new("vectors");
/// "model" -> id of the embedding model that produced every vector in VECTORS.
const VECTOR_INFO: TableDefinition<&str, &str> = TableDefinition::new("vector_info");

const TOTAL_CHUNKS: &str = "total_chunks";
const TOTAL_TOKENS: &str = "total_tokens";
const TOTAL_DOCS: &str = "total_documents";
const NEXT_ID: &str = "next_chunk_id";
const MODEL_KEY: &str = "model";

/// Another process has the index open (redb allows one process per file). Callers can
/// detect it with `err.downcast_ref::<IndexLocked>()`, e.g. to connect to a running
/// `webrecall serve` instead.
#[derive(Debug)]
pub struct IndexLocked(pub PathBuf);

impl fmt::Display for IndexLocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the index {} is in use by another webrecall process (one process at a time). \
             Run `webrecall serve` once and let every client share it, close the other process, \
             or point this one at a separate index with WEBRECALL_DB or --db",
            self.0.display()
        )
    }
}

impl std::error::Error for IndexLocked {}

pub struct Storage {
    db: Database,
}

/// The text a chunk is indexed and embedded under: heading breadcrumb plus content.
pub fn chunk_text(heading: &str, content: &str) -> String {
    format!("{heading}\n{content}")
}

fn vec_to_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn bytes_to_vec(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| anyhow::anyhow!("creating {}: {e}", parent.display()))?;
        }
        let db = Database::create(path).map_err(|e| match e {
            redb::DatabaseError::DatabaseAlreadyOpen => {
                anyhow::Error::new(IndexLocked(path.to_path_buf()))
            }
            other => anyhow::Error::new(other).context(format!("opening {}", path.display())),
        })?;
        // Make sure every table exists so read transactions never fail on a fresh DB.
        let txn = db.begin_write()?;
        {
            txn.open_table(CHUNKS)?;
            txn.open_table(POSTINGS)?;
            txn.open_table(DOC_LENGTHS)?;
            txn.open_table(META)?;
            txn.open_table(URL_CHUNKS)?;
            txn.open_table(VECTORS)?;
            txn.open_table(VECTOR_INFO)?;
        }
        txn.commit()?;
        Ok(Self { db })
    }

    /// Replace everything stored for `url` with the given `(heading, content)` chunks,
    /// in a single atomic transaction. Returns `(chunk_id, text)` for every stored chunk,
    /// so the caller can embed them.
    pub fn replace_document(
        &self,
        url: &str,
        title: &str,
        chunks: &[(String, String)],
    ) -> Result<Vec<(u64, String)>> {
        let txn = self.db.begin_write()?;
        let mut stored = Vec::new();
        {
            let mut chunks_t = txn.open_table(CHUNKS)?;
            let mut postings = txn.open_table(POSTINGS)?;
            let mut lens = txn.open_table(DOC_LENGTHS)?;
            let mut meta = txn.open_table(META)?;
            let mut url_chunks = txn.open_table(URL_CHUNKS)?;
            let mut vectors = txn.open_table(VECTORS)?;

            let mut total_chunks = meta.get(TOTAL_CHUNKS)?.map(|g| g.value()).unwrap_or(0);
            let mut total_tokens = meta.get(TOTAL_TOKENS)?.map(|g| g.value()).unwrap_or(0);
            let mut total_docs = meta.get(TOTAL_DOCS)?.map(|g| g.value()).unwrap_or(0);
            let mut next_id = meta.get(NEXT_ID)?.map(|g| g.value()).unwrap_or(1);

            // 1. Remove the previous version of this URL, if any.
            let old: Option<Vec<u64>> = url_chunks
                .get(url)?
                .map(|g| serde_json::from_slice(g.value()))
                .transpose()?;
            if old.is_none() {
                total_docs += 1;
            }
            for id in old.unwrap_or_default() {
                let bytes = chunks_t.remove(id)?.map(|g| g.value().to_vec());
                if let Some(bytes) = bytes {
                    let old_chunk: Chunk = serde_json::from_slice(&bytes)?;
                    let uniq: HashSet<String> =
                        tokenize(&chunk_text(&old_chunk.heading, &old_chunk.content))
                            .into_iter()
                            .collect();
                    for t in &uniq {
                        postings.remove((t.as_str(), id))?;
                    }
                    lens.remove(id)?;
                    vectors.remove(id)?;
                    total_chunks = total_chunks.saturating_sub(1);
                    total_tokens = total_tokens.saturating_sub(old_chunk.token_count as u64);
                }
            }

            // 2. Insert the new chunks.
            let mut new_ids = Vec::new();
            for (heading, content) in chunks {
                let text = chunk_text(heading, content);
                let tokens = tokenize(&text);
                if tokens.is_empty() {
                    continue;
                }
                let id = next_id;
                next_id += 1;
                let mut tf: HashMap<&str, u32> = HashMap::new();
                for t in &tokens {
                    *tf.entry(t.as_str()).or_insert(0) += 1;
                }
                for (t, f) in &tf {
                    postings.insert((*t, id), *f)?;
                }
                let chunk = Chunk {
                    chunk_id: id,
                    url: url.to_string(),
                    title: title.to_string(),
                    heading: heading.clone(),
                    content: content.clone(),
                    token_count: tokens.len() as u32,
                };
                let bytes = serde_json::to_vec(&chunk)?;
                chunks_t.insert(id, bytes.as_slice())?;
                lens.insert(id, chunk.token_count)?;
                total_chunks += 1;
                total_tokens += chunk.token_count as u64;
                new_ids.push(id);
                stored.push((id, text));
            }
            let ids_bytes = serde_json::to_vec(&new_ids)?;
            url_chunks.insert(url, ids_bytes.as_slice())?;

            meta.insert(TOTAL_CHUNKS, total_chunks)?;
            meta.insert(TOTAL_TOKENS, total_tokens)?;
            meta.insert(TOTAL_DOCS, total_docs)?;
            meta.insert(NEXT_ID, next_id)?;
        }
        txn.commit()?;
        Ok(stored)
    }

    pub fn stats(&self) -> Result<Stats> {
        let txn = self.db.begin_read()?;
        let meta = txn.open_table(META)?;
        let get = |k: &str| -> Result<u64> { Ok(meta.get(k)?.map(|g| g.value()).unwrap_or(0)) };
        let vectors = txn.open_table(VECTORS)?.len()?;
        let info = txn.open_table(VECTOR_INFO)?;
        let model = info.get(MODEL_KEY)?.map(|g| g.value().to_string());
        Ok(Stats {
            total_chunks: get(TOTAL_CHUNKS)?,
            total_tokens: get(TOTAL_TOKENS)?,
            total_documents: get(TOTAL_DOCS)?,
            total_vectors: vectors,
            vector_model: model,
        })
    }

    /// For each query token, fetch `(chunk_id, tf, chunk_len)` postings in one read transaction.
    pub fn postings_for(&self, tokens: &[String]) -> Result<Vec<Vec<Posting>>> {
        let txn = self.db.begin_read()?;
        let postings = txn.open_table(POSTINGS)?;
        let lens = txn.open_table(DOC_LENGTHS)?;
        let mut out = Vec::with_capacity(tokens.len());
        for tok in tokens {
            let mut v = Vec::new();
            let lo = (tok.as_str(), 0u64);
            let hi = (tok.as_str(), u64::MAX);
            for entry in postings.range(lo..=hi)? {
                let (k, tf) = entry?;
                let id = k.value().1;
                let dl = lens.get(id)?.map(|g| g.value()).unwrap_or(0);
                v.push((id, tf.value(), dl));
            }
            out.push(v);
        }
        Ok(out)
    }

    pub fn get_chunks(&self, ids: &[u64]) -> Result<Vec<Chunk>> {
        let txn = self.db.begin_read()?;
        let chunks = txn.open_table(CHUNKS)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(g) = chunks.get(*id)? {
                out.push(serde_json::from_slice(g.value())?);
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ vectors

    /// The embedding model whose vectors are stored, if any.
    pub fn vector_model(&self) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let info = txn.open_table(VECTOR_INFO)?;
        Ok(info.get(MODEL_KEY)?.map(|g| g.value().to_string()))
    }

    /// Delete every stored vector (e.g. after switching embedding models).
    pub fn clear_vectors(&self) -> Result<()> {
        let txn = self.db.begin_write()?;
        txn.delete_table(VECTORS)?;
        txn.delete_table(VECTOR_INFO)?;
        txn.open_table(VECTORS)?;
        txn.open_table(VECTOR_INFO)?;
        txn.commit()?;
        Ok(())
    }

    /// Store vectors produced by `model`. Vectors for chunks that no longer exist are skipped.
    /// Fails if the index already holds vectors from a different model.
    pub fn put_vectors(&self, model: &str, items: &[(u64, Vec<f32>)]) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut written = 0;
        {
            let mut info = txn.open_table(VECTOR_INFO)?;
            let existing = info.get(MODEL_KEY)?.map(|g| g.value().to_string());
            match existing {
                Some(m) if m != model => {
                    bail!("index holds vectors from model '{m}', refusing to mix in '{model}'")
                }
                Some(_) => {}
                None => {
                    info.insert(MODEL_KEY, model)?;
                }
            }
            let chunks = txn.open_table(CHUNKS)?;
            let mut vectors = txn.open_table(VECTORS)?;
            for (id, v) in items {
                if chunks.get(*id)?.is_some() {
                    vectors.insert(*id, vec_to_bytes(v).as_slice())?;
                    written += 1;
                }
            }
        }
        txn.commit()?;
        Ok(written)
    }

    /// Of the given chunk ids, those that exist but have no vector yet, as `(chunk_id, text)`.
    pub fn chunks_without_vectors(&self, ids: &[u64]) -> Result<Vec<(u64, String)>> {
        let txn = self.db.begin_read()?;
        let chunks = txn.open_table(CHUNKS)?;
        let vectors = txn.open_table(VECTORS)?;
        let mut out = Vec::new();
        for &id in ids {
            if vectors.get(id)?.is_none()
                && let Some(g) = chunks.get(id)?
            {
                let c: Chunk = serde_json::from_slice(g.value())?;
                out.push((id, chunk_text(&c.heading, &c.content)));
            }
        }
        Ok(out)
    }

    /// Up to `limit` chunks that have no vector yet, as `(chunk_id, text)`.
    pub fn chunks_missing_vectors(&self, limit: usize) -> Result<Vec<(u64, String)>> {
        let txn = self.db.begin_read()?;
        let chunks = txn.open_table(CHUNKS)?;
        let vectors = txn.open_table(VECTORS)?;
        let mut out = Vec::new();
        for entry in chunks.iter()? {
            let (k, v) = entry?;
            let id = k.value();
            if vectors.get(id)?.is_none() {
                let c: Chunk = serde_json::from_slice(v.value())?;
                out.push((id, chunk_text(&c.heading, &c.content)));
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Brute-force nearest neighbours by dot product (vectors are normalized, so this is
    /// cosine similarity). Fine up to ~100k chunks; an ANN index can replace it later.
    pub fn vector_top_k(&self, query: &[f32], k: usize) -> Result<Vec<(u64, f32)>> {
        let txn = self.db.begin_read()?;
        let vectors = txn.open_table(VECTORS)?;
        let mut scored = Vec::new();
        for entry in vectors.iter()? {
            let (id, bytes) = entry?;
            let v = bytes_to_vec(bytes.value());
            if v.len() == query.len() {
                scored.push((id.value(), dot(query, &v)));
            }
        }
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        scored.truncate(k);
        Ok(scored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_bytes_round_trip() {
        let v = vec![0.5f32, -1.25, 3.0];
        assert_eq!(bytes_to_vec(&vec_to_bytes(&v)), v);
    }
}
