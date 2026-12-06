//! BM25 scoring math. Pure functions: storage is responsible for fetching postings.

use std::collections::HashMap;

pub const K1: f32 = 1.2;
pub const B: f32 = 0.75;

/// One posting for a term: (chunk_id, term_frequency, chunk_token_count).
pub type Posting = (u64, u32, u32);

pub fn idf(n_docs: u64, doc_freq: u64) -> f32 {
    let n = n_docs as f32;
    let df = doc_freq as f32;
    (((n - df + 0.5) / (df + 0.5)) + 1.0).ln()
}

/// Score all chunks that match at least one query term.
pub fn score(n_docs: u64, avg_doc_len: f32, term_postings: &[Vec<Posting>]) -> HashMap<u64, f32> {
    let mut scores: HashMap<u64, f32> = HashMap::new();
    for postings in term_postings {
        if postings.is_empty() {
            continue;
        }
        let idf = idf(n_docs, postings.len() as u64);
        for &(chunk_id, tf, doc_len) in postings {
            let tf = tf as f32;
            let norm = 1.0 - B + B * (doc_len as f32 / avg_doc_len.max(1.0));
            let s = idf * (tf * (K1 + 1.0)) / (tf + K1 * norm);
            *scores.entry(chunk_id).or_insert(0.0) += s;
        }
    }
    scores
}

/// Sort descending by score (ties broken by chunk id for determinism), keep top `k`.
pub fn top_k(scores: HashMap<u64, f32>, k: usize) -> Vec<(u64, f32)> {
    let mut v: Vec<_> = scores.into_iter().collect();
    v.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    v.truncate(k);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rarer_terms_have_higher_idf() {
        assert!(idf(100, 1) > idf(100, 50));
    }

    #[test]
    fn higher_tf_scores_higher_at_equal_length() {
        let s = score(10, 10.0, &[vec![(1, 1, 10), (2, 5, 10)]]);
        assert!(s[&2] > s[&1]);
    }

    #[test]
    fn shorter_chunk_wins_at_equal_tf() {
        let s = score(10, 55.0, &[vec![(1, 2, 10), (2, 2, 100)]]);
        assert!(s[&1] > s[&2]);
    }
}
