use std::collections::HashMap;

pub const RRF_K: f64 = 60.0;

/// Reciprocal Rank Fusion of two ranked ID lists.
///
/// Each list contributes `1 / (RRF_K + rank)` for every occurrence of an ID,
/// where rank is 1-based. IDs are sorted by fused score descending, then by
/// best (smallest) rank ascending, then by ID ascending.
pub fn reciprocal_rank_fusion(fts_ids: &[String], vec_ids: &[String]) -> Vec<(String, f64)> {
    let mut scores: HashMap<String, (f64, usize)> = HashMap::new();

    for (rank, id) in fts_ids.iter().enumerate() {
        let r = rank + 1;
        let entry = scores.entry(id.clone()).or_insert((0.0, r));
        entry.0 += 1.0 / (RRF_K + r as f64);
        entry.1 = entry.1.min(r);
    }

    for (rank, id) in vec_ids.iter().enumerate() {
        let r = rank + 1;
        let entry = scores.entry(id.clone()).or_insert((0.0, r));
        entry.0 += 1.0 / (RRF_K + r as f64);
        entry.1 = entry.1.min(r);
    }

    let mut results: Vec<(String, f64, usize)> = scores
        .into_iter()
        .map(|(id, (score, rank))| (id, score, rank))
        .collect();

    // Sort by score descending, then best rank ascending, then id ascending
    results.sort_by(|a, b| {
        let cmp_score = b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal);
        if cmp_score != std::cmp::Ordering::Equal {
            return cmp_score;
        }
        let cmp_rank = a.2.cmp(&b.2);
        if cmp_rank != std::cmp::Ordering::Equal {
            return cmp_rank;
        }
        a.0.cmp(&b.0)
    });

    results
        .into_iter()
        .map(|(id, score, _)| (id, score))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fuses_two_ranked_lists() {
        let fused = reciprocal_rank_fusion(&ids(&["a", "b", "c"]), &ids(&["c", "a", "d"]));
        let order: Vec<&str> = fused.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(order, vec!["a", "c", "b", "d"]);
        assert!((fused[0].1 - (1.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-9);
    }

    #[test]
    fn single_list_preserves_order() {
        let fused = reciprocal_rank_fusion(&ids(&["x", "y"]), &[]);
        assert_eq!(fused[0].0, "x");
        assert_eq!(fused[1].0, "y");
    }

    #[test]
    fn ties_break_by_best_rank_then_id() {
        let fused = reciprocal_rank_fusion(&ids(&["b"]), &ids(&["a"]));
        assert_eq!(fused[0].0, "a");
        assert_eq!(fused[1].0, "b");
    }

    #[test]
    fn empty_lists_fuse_to_nothing() {
        assert!(reciprocal_rank_fusion(&[], &[]).is_empty());
    }
}
