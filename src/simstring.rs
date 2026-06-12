//! SimString — a fast approximate string similarity search using n-gram indexes.
//!
//! Implements the core algorithm described in "SimString: A Fast String Similarity
//! Search Algorithm" by Wei et al.  The approach is:
//!
//! 1. **Encode** every query string as a set of n-gram hash values.
//! 2. **CPMerge** (candidate-priority merge): for each possible candidate size,
//!    derive a minimum intersection τ (tau) from the chosen similarity measure,
//!    then collect candidates from the smallest posting lists — an application
//!    of the pigeonhole / tau-overlap join principle.
//! 3. **Score** all surviving candidates in parallel (rayon) by computing actual
//!    similarity and filtering against the threshold α.
//!
//! Four similarity measures are provided: Cosine, Jaccard, Dice, Overlap.

use std::cmp::Ordering;
use std::collections::HashSet;

use rayon::prelude::*;

use crate::error::Result;
use crate::index::NgramIndexReader;
use crate::ngram;
use crate::store::StringStoreReader;
use crate::types::{Measure, NameId, Record, SearchResult};

/// Trait for a similarity measure used by the SimString searcher.
///
/// Each measure defines:
/// - `min_match` — the minimum intersection size required to reach α.
/// - `min_size` / `max_size` — the n-gram size range a candidate must fall into.
/// - `similarity` — the actual similarity score given the intersection count
///   and both set sizes.
pub trait SimMeasure: Send + Sync {
    /// Minimum number of n-grams that must intersect for candidate of size
    /// `candidate_ngram_count` to have a chance of meeting threshold α.
    fn min_match(&self, query_ngram_count: usize, candidate_ngram_count: usize, alpha: f64) -> usize;
    /// Smallest candidate n-gram count that can possibly reach α.
    fn min_size(&self, query_ngram_count: usize, alpha: f64) -> usize;
    /// Largest candidate n-gram count that can possibly reach α.
    fn max_size(&self, query_ngram_count: usize, alpha: f64) -> usize;
    /// Actual similarity from intersection and both set sizes.
    fn similarity(&self, intersection: usize, query_ngram_count: usize, candidate_ngram_count: usize) -> f64;
    /// Human-readable name of this measure.
    fn name(&self) -> &'static str;
}

/// Cosine similarity: `cos(A,B) = |A ∩ B| / sqrt(|A|·|B|)`.
pub struct Cosine;
/// Jaccard similarity: `J(A,B) = |A ∩ B| / |A ∪ B|`.
pub struct Jaccard;
/// Dice (Sørensen–Dice) coefficient: `D(A,B) = 2·|A ∩ B| / (|A| + |B|)`.
pub struct Dice;
/// Overlap coefficient: `O(A,B) = |A ∩ B| / min(|A|, |B|)`.
pub struct Overlap;

impl SimMeasure for Cosine {
    fn min_match(&self, query_ngram_count: usize, candidate_ngram_count: usize, alpha: f64) -> usize {
        // τ = α · sqrt(|Q|·|C|), derived from inverting cos(A,B) ≥ α
        let min_intersection = alpha * ((query_ngram_count * candidate_ngram_count) as f64).sqrt();
        (min_intersection.ceil() as usize).max(1)
    }

    fn min_size(&self, query_ngram_count: usize, alpha: f64) -> usize {
        // Smallest candidate: α²·|Q|  (from intersection ≤ min(|Q|,|C|) = |C|)
        ((query_ngram_count as f64) * alpha * alpha).ceil() as usize
    }

    fn max_size(&self, query_ngram_count: usize, alpha: f64) -> usize {
        // Largest candidate: |Q| / α²
        if alpha == 0.0 { return usize::MAX; }
        ((query_ngram_count as f64) / (alpha * alpha)).floor() as usize
    }

    fn similarity(&self, intersection: usize, query_ngram_count: usize, candidate_ngram_count: usize) -> f64 {
        if query_ngram_count == 0 || candidate_ngram_count == 0 { return 0.0; }
        intersection as f64 / ((query_ngram_count * candidate_ngram_count) as f64).sqrt()
    }

    fn name(&self) -> &'static str { "cosine" }
}

impl SimMeasure for Jaccard {
    fn min_match(&self, query_ngram_count: usize, candidate_ngram_count: usize, alpha: f64) -> usize {
        // τ = α·(|Q|+|C|) / (1+α), derived from J(A,B) = |Q∩C|/(|Q|+|C|-|Q∩C|) ≥ α
        let min_intersection = alpha * (query_ngram_count + candidate_ngram_count) as f64 / (1.0 + alpha);
        (min_intersection.ceil() as usize).max(1)
    }

    fn min_size(&self, query_ngram_count: usize, alpha: f64) -> usize {
        ((query_ngram_count as f64) * alpha).ceil() as usize
    }

    fn max_size(&self, query_ngram_count: usize, alpha: f64) -> usize {
        if alpha == 0.0 { return usize::MAX; }
        ((query_ngram_count as f64) / alpha).floor() as usize
    }

    fn similarity(&self, intersection: usize, query_ngram_count: usize, candidate_ngram_count: usize) -> f64 {
        let union = query_ngram_count + candidate_ngram_count - intersection;
        if union == 0 { return 0.0; }
        intersection as f64 / union as f64
    }

    fn name(&self) -> &'static str { "jaccard" }
}

impl SimMeasure for Dice {
    fn min_match(&self, query_ngram_count: usize, candidate_ngram_count: usize, alpha: f64) -> usize {
        // τ = α·(|Q|+|C|) / 2, derived from D(A,B) = 2·|Q∩C|/(|Q|+|C|) ≥ α
        let min_intersection = alpha * (query_ngram_count + candidate_ngram_count) as f64 / 2.0;
        (min_intersection.ceil() as usize).max(1)
    }

    fn min_size(&self, _query_ngram_count: usize, _alpha: f64) -> usize {
        1
    }

    fn max_size(&self, query_ngram_count: usize, alpha: f64) -> usize {
        if alpha >= 1.0 { return query_ngram_count; }
        if alpha <= 0.0 { return usize::MAX; }
        ((query_ngram_count as f64) * (2.0 - alpha) / alpha).floor() as usize
    }

    fn similarity(&self, intersection: usize, query_ngram_count: usize, candidate_ngram_count: usize) -> f64 {
        if query_ngram_count + candidate_ngram_count == 0 { return 0.0; }
        2.0 * intersection as f64 / (query_ngram_count + candidate_ngram_count) as f64
    }

    fn name(&self) -> &'static str { "dice" }
}

impl SimMeasure for Overlap {
    fn min_match(&self, query_ngram_count: usize, candidate_ngram_count: usize, alpha: f64) -> usize {
        // τ = α·min(|Q|,|C|), derived from O(A,B) = |Q∩C|/min(|Q|,|C|) ≥ α
        let min_intersection = alpha * (query_ngram_count.min(candidate_ngram_count)) as f64;
        (min_intersection.ceil() as usize).max(1)
    }

    fn min_size(&self, _query_ngram_count: usize, _alpha: f64) -> usize {
        1
    }

    fn max_size(&self, _query_ngram_count: usize, _alpha: f64) -> usize {
        usize::MAX
    }

    fn similarity(&self, intersection: usize, query_ngram_count: usize, candidate_ngram_count: usize) -> f64 {
        let denominator = query_ngram_count.min(candidate_ngram_count);
        if denominator == 0 { return 0.0; }
        intersection as f64 / denominator as f64
    }

    fn name(&self) -> &'static str { "overlap" }
}

/// Construct a boxed [`SimMeasure`] from the serialisable [`Measure`] enum.
pub fn create_sim_measure(m: Measure) -> Box<dyn SimMeasure> {
    match m {
        Measure::Cosine => Box::new(Cosine),
        Measure::Jaccard => Box::new(Jaccard),
        Measure::Dice => Box::new(Dice),
        Measure::Overlap => Box::new(Overlap),
    }
}

/// SimString searcher backed by a pre-built n-gram index and string store.
///
/// Generic over query string → n-gram hash generation, posting-list lookup,
/// candidate collection (CPMerge), and parallel scoring.
pub struct SimStringSearcher<'a> {
    index: &'a NgramIndexReader,
    strings: &'a StringStoreReader,
}

impl<'a> SimStringSearcher<'a> {
    /// Attach the searcher to a persisted index and string store.
    pub fn new(index: &'a NgramIndexReader, strings: &'a StringStoreReader) -> Self {
        SimStringSearcher { index, strings }
    }

    /// Search for strings whose similarity to `query` is ≥ `alpha` under `measure`.
    ///
    /// # Algorithm walk-through
    ///
    /// 1. N-gram the query, sort the hash values.
    /// 2. Look up each query n-gram in the inverted index → posting lists.
    /// 3. Sort posting lists ascending by size (CPMerge heuristic).
    /// 4. **Phase 1** (sequential): for each feasible candidate size, compute τ,
    ///    take the first `|Q| - τ + 1` posting lists (pigeonhole principle), and
    ///    collect their distinct `NameId`s into a candidate set.
    /// 5. **Phase 2** (parallel rayon): for each candidate, compute the real
    ///    intersection via two-pointer merge on sorted hash arrays, calculate
    ///    actual similarity, and keep those meeting the threshold.
    /// 6. Sort results descending by score.
    pub fn search(
        &self,
        query: &str,
        alpha: f64,
        measure: &dyn SimMeasure,
    ) -> Result<Vec<SearchResult>> {
        let ngram_size = self.index.ngram_size() as usize;
        let query_ngram_count = ngram::count_ngrams(query, ngram_size);

        if query_ngram_count == 0 {
            return Ok(Vec::new());
        }

        let query_ngram_hashes = ngram::generate_ngram_hashes(query, ngram_size);
        let mut sorted_query_hashes = query_ngram_hashes.clone();
        sorted_query_hashes.sort_unstable();

        // Build posting lists: (ngram_hash, list_length, vector_of_NameIds)
        let mut query_posting_lists: Vec<(u64, usize, Vec<NameId>)> = query_ngram_hashes.iter()
            .map(|hash| {
                let ids: Vec<NameId> = self.index.lookup(*hash)
                    .map(|posting_list| posting_list.iter().collect())
                    .unwrap_or_default();
                (*hash, ids.len(), ids)
            })
            .collect();

        // CPMerge: sort by ascending posting-list size so the first K lists
        // contribute the fewest candidates, keeping the seed set small.
        query_posting_lists.sort_by(|a, b| a.1.cmp(&b.1));

        let min_candidate_size = measure.min_size(query_ngram_count, alpha);
        let max_candidate_size = measure.max_size(query_ngram_count, alpha);
        // Guard against degenerate bounds and cap at 10× query size for speed.
        let search_upper_bound = max_candidate_size.min(query_ngram_count * 10).max(min_candidate_size);

        // -- Phase 1: seed candidate set from smallest posting lists ----------
        let mut candidates_set: HashSet<NameId> = HashSet::new();

        for candidate_size in min_candidate_size..=search_upper_bound {
            let min_intersection = measure.min_match(query_ngram_count, candidate_size, alpha);

            // Tau-overlap pruning: intersection can't exceed |Q|.
            if min_intersection > query_ngram_count || min_intersection == 0 { continue; }

            // Pigeonhole principle: at least (|Q| - τ + 1) query n-grams must
            // each share at least one n-gram with the candidate.
            let required_seed_count = query_ngram_count - min_intersection + 1;
            if required_seed_count > query_posting_lists.len() { continue; }

            // Take the first K posting lists (smallest entries) to seed candidates.
            let seed_lists = &query_posting_lists[..required_seed_count];

            for (_, _, ids) in seed_lists {
                for &id in ids {
                    if !candidates_set.contains(&id) {
                        candidates_set.insert(id);
                    }
                }
            }
        }

        // -- Phase 2: score all candidates in parallel ------------------------
        let candidates: Vec<NameId> = candidates_set.into_iter().collect();

        let results: Vec<SearchResult> = candidates.into_par_iter()
            .filter_map(|id| {
                let candidate_string = self.strings.get(id).ok()?;
                let candidate_ngram_count = ngram::count_ngrams(candidate_string, ngram_size);
                if candidate_ngram_count < min_candidate_size || candidate_ngram_count > max_candidate_size {
                    return None;
                }

                let candidate_hashes = ngram::generate_ngram_hashes(candidate_string, ngram_size);
                let intersection = ngram_intersection_sorted(&sorted_query_hashes, &candidate_hashes);

                let actual_similarity = measure.similarity(intersection, query_ngram_count, candidate_ngram_count);
                if actual_similarity >= alpha - 1e-10 {
                    Some(SearchResult {
                        record: Record {
                            name: candidate_string.to_string(),
                            id,
                            metadata: None,
                        },
                        score: actual_similarity,
                    })
                } else {
                    None
                }
            })
            .collect();

        // Sort by descending score so the best matches appear first.
        let mut results = results;
        results.par_sort_unstable_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
        Ok(results)
    }
}

/// Count hash values common to two sorted n-gram hash arrays.
///
/// Both slices should be sorted in ascending order (e.g. via `sort_unstable`).
/// Uses a standard two-pointer merge (O(m+n)) to walk both arrays in lockstep.
fn ngram_intersection_sorted(sorted_query_hashes: &[u64], candidate_hashes: &[u64]) -> usize {
    if sorted_query_hashes.is_empty() || candidate_hashes.is_empty() {
        return 0;
    }
    let mut sorted_candidate_hashes: Vec<u64> = candidate_hashes.to_vec();
    sorted_candidate_hashes.sort_unstable();

    let mut query_idx = 0;
    let mut candidate_idx = 0;
    let mut count = 0;

    while query_idx < sorted_query_hashes.len() && candidate_idx < sorted_candidate_hashes.len() {
        match sorted_query_hashes[query_idx].cmp(&sorted_candidate_hashes[candidate_idx]) {
            Ordering::Less => query_idx += 1,
            Ordering::Greater => candidate_idx += 1,
            Ordering::Equal => {
                count += 1;
                query_idx += 1;
                candidate_idx += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cosine_basics() {
        let cos = Cosine;
        assert_eq!(cos.name(), "cosine");
        let sim = cos.similarity(3, 5, 5);
        assert!((sim - 0.6).abs() < 1e-10);
    }

    #[test]
    fn test_jaccard_basics() {
        let jac = Jaccard;
        let sim = jac.similarity(3, 5, 5);
        assert!((sim - 0.42857).abs() < 1e-4);
    }

    #[test]
    fn test_dice_basics() {
        let dice = Dice;
        let sim = dice.similarity(3, 5, 5);
        assert!((sim - 0.6).abs() < 1e-10);
    }

    #[test]
    fn test_overlap_basics() {
        let ov = Overlap;
        let sim = ov.similarity(3, 5, 5);
        assert!((sim - 0.6).abs() < 1e-10);
    }

    #[test]
    fn test_min_match_increasing_with_alpha() {
        let cos = Cosine;
        let low = cos.min_match(10, 10, 0.5);
        let high = cos.min_match(10, 10, 0.9);
        assert!(low <= high);
    }

    #[test]
    fn test_intersection() {
        // sorted_query_hashes is ascending (as produced by sort_unstable() in search)
        let a = vec![1, 2, 3, 4, 5];
        let b = vec![3, 4, 5, 6, 7];
        assert_eq!(ngram_intersection_sorted(&a, &b), 3);
        assert_eq!(ngram_intersection_sorted(&a, &a), 5);
        assert_eq!(ngram_intersection_sorted(&a, &[6, 7, 8]), 0);
    }

    #[test]
    fn test_measure_cosine_sim() {
        let cos = Cosine;
        let sim1 = cos.similarity(5, 5, 5);
        assert!((sim1 - 1.0).abs() < 1e-10);
        let sim2 = cos.similarity(0, 5, 5);
        assert!((sim2 - 0.0).abs() < 1e-10);
    }
}
