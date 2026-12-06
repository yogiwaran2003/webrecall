//! Local ONNX embeddings via `fastembed` (BGE-small-en-v1.5, 384 dimensions).
//!
//! The model (~130 MB) is downloaded on first use into `config::model_cache_dir()` and loaded
//! lazily, so `webrecall mcp` starts instantly and only pays the load cost on the first
//! search that needs vectors. Run `webrecall embed` once to download it ahead of time.

use std::sync::Mutex;

use anyhow::{Result, anyhow};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};

use crate::config;
use crate::vector::Embedder;

/// BGE v1.5 recommends this instruction for short queries retrieving passages.
const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
const MODEL_ID: &str = "bge-small-en-v1.5";
const BATCH: usize = 32;

pub struct FastEmbedder {
    model: Mutex<Option<TextEmbedding>>,
    show_progress: bool,
}

impl FastEmbedder {
    /// `show_progress`: print download progress to stderr (keep it off under MCP).
    pub fn new(show_progress: bool) -> Self {
        Self {
            model: Mutex::new(None),
            show_progress,
        }
    }

    fn with_model<T>(&self, f: impl FnOnce(&mut TextEmbedding) -> Result<T>) -> Result<T> {
        let mut guard = self
            .model
            .lock()
            .map_err(|_| anyhow!("embedding model lock poisoned"))?;
        if guard.is_none() {
            let dir = config::model_cache_dir();
            std::fs::create_dir_all(&dir)?;
            let opts = TextInitOptions::new(EmbeddingModel::BGESmallENV15)
                .with_cache_dir(dir.clone())
                .with_show_download_progress(self.show_progress);
            let model = TextEmbedding::try_new(opts).map_err(|e| {
                anyhow!(
                    "loading embedding model {MODEL_ID} (cache: {}): {e}",
                    dir.display()
                )
            })?;
            *guard = Some(model);
        }
        f(guard.as_mut().expect("model initialised above"))
    }
}

impl Embedder for FastEmbedder {
    fn model_id(&self) -> &str {
        MODEL_ID
    }

    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        self.with_model(|m| {
            m.embed(texts, Some(BATCH))
                .map_err(|e| anyhow!("embedding failed: {e}"))
        })
    }

    fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let q = format!("{QUERY_PREFIX}{text}");
        let mut v = self.with_model(|m| {
            m.embed([q], Some(1))
                .map_err(|e| anyhow!("embedding failed: {e}"))
        })?;
        v.pop()
            .ok_or_else(|| anyhow!("embedding returned no vector"))
    }
}
