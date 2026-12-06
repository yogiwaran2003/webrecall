use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chunk {
    pub chunk_id: u64,
    pub url: String,
    pub title: String,
    pub heading: String,
    pub content: String,
    pub token_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    pub heading: String,
    pub snippet: String,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Stats {
    pub total_chunks: u64,
    pub total_tokens: u64,
    pub total_documents: u64,
    /// Chunks that have an embedding vector (0 when embeddings are not used).
    pub total_vectors: u64,
    /// Embedding model the stored vectors came from.
    pub vector_model: Option<String>,
}
