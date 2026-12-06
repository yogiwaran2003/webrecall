//! Embeddings and hybrid ranking.
//!
//! The `Embedder` trait keeps the engine independent of any particular model runtime. The
//! default implementation (`embedder::FastEmbedder`, behind the `embeddings` feature) runs
//! BGE-small locally via ONNX; tests use small deterministic embedders.

pub mod hybrid;

#[cfg(feature = "embeddings")]
pub mod embedder;

use anyhow::Result;

pub trait Embedder: Send + Sync {
    /// Stable identifier of the model, stored alongside vectors so models are never mixed.
    fn model_id(&self) -> &str;
    /// Embed passages for indexing.
    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Embed a search query (some models use a different prompt for queries).
    fn embed_query(&self, text: &str) -> Result<Vec<f32>>;
}

/// Scale `v` to unit length in place (no-op for the zero vector).
pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_makes_unit_length() {
        let mut v = vec![3.0, 4.0];
        normalize(&mut v);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        let mut z = vec![0.0, 0.0];
        normalize(&mut z);
        assert_eq!(z, vec![0.0, 0.0]);
    }
}
