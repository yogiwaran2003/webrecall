//! Reciprocal Rank Fusion (Cormack et al., 2009).
//!
//! `score(d) = Σ 1 / (k + rank_i(d))` over every ranked list `i` that contains `d`, with
//! 1-based ranks. RRF only looks at ranks, so BM25 scores and cosine similarities never have
//! to be put on the same scale.

use std::collections::HashMap;

pub const RRF_K: f32 = 60.0;

/// Fuse ranked lists of `(id, score)` (each sorted best-first). Returns `(id, rrf_score)`
/// sorted best-first, ties broken by id for determinism.
pub fn rrf(lists: &[&[(u64, f32)]], k: f32) -> Vec<(u64, f32)> {
    let mut fused: HashMap<u64, f32> = HashMap::new();
    for list in lists {
        for (rank0, (id, _)) in list.iter().enumerate() {
            *fused.entry(*id).or_insert(0.0) += 1.0 / (k + rank0 as f32 + 1.0);
        }
    }
    let mut v: Vec<_> = fused.into_iter().collect();
    v.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreement_beats_a_single_list() {
        // 7 is 2nd in both lists; 1 is 1st in one list only.
        let bm25 = [(1, 9.0), (7, 5.0), (3, 1.0)];
        let vec = [(4, 0.9), (7, 0.8)];
        let fused = rrf(&[&bm25, &vec], RRF_K);
        assert_eq!(fused[0].0, 7);
        let ids: Vec<u64> = fused.iter().map(|x| x.0).collect();
        assert_eq!(ids.len(), 4);
        assert!(ids.contains(&1) && ids.contains(&3) && ids.contains(&4));
    }

    #[test]
    fn uses_ranks_not_raw_scores() {
        let a = [(1, 1000.0), (2, 999.0)];
        let b = [(2, 0.001), (1, 0.0001)];
        let fused = rrf(&[&a, &b], RRF_K);
        assert!(
            (fused[0].1 - fused[1].1).abs() < 1e-9,
            "symmetric ranks => equal scores"
        );
        assert_eq!(fused[0].0, 1, "tie broken by id");
    }

    #[test]
    fn empty_lists() {
        assert!(rrf(&[], RRF_K).is_empty());
        let only = [(5, 1.0)];
        assert_eq!(rrf(&[&only, &[]], RRF_K)[0].0, 5);
    }
}
