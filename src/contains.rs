//! Substring search for name screening using two complementary strategies:
//!
//! - **ReverseContains** — "name contains query": filters the name corpus through n-gram
//!   intersection to quickly eliminate names that cannot match, then verifies survivors
//!   with a byte-level substring check via `memchr::memmem`. This is the standard "find
//!   names that contain a substring" search.
//!
//! - **ForwardContains** — "text contains name": scans every name in the corpus to check
//!   whether it appears as a substring inside the given text. Used for "in_text" queries
//!   where the user provides a document and wants to know which known names occur within it.
//!
//! Both paths use case-insensitive matching with a two-tier strategy: when both the query
//! and stored name are already ASCII-lowercase, `memchr::memmem` (SIMD-accelerated) is
//! used directly; otherwise the name is lowered via `to_lowercase()` (which handles Unicode)
//! before scanning. All parallel work uses rayon.

use std::collections::HashSet;

use memchr::memmem;
use rayon::prelude::*;

use crate::error::Result;
use crate::index::NgramIndexReader;
use crate::ngram;
use crate::store::StringStoreReader;
use crate::types::NameId;

/// Finds stored names whose text contains the given query substring.
///
/// Strategy:
/// 1. Lowercase the query and decompose it into character n-grams.
/// 2. Look up the posting list for each n-gram hash and intersect them
///    (starting from the shortest list to minimise work).
/// 3. Verify each surviving candidate with a byte-level substring check.
///
/// For queries shorter than `n` (the n-gram size, typically 3) it falls back to
/// a parallel brute-force scan over every stored string — n-gram intersection
/// is impossible because there are no n-grams to join on.
pub struct ReverseContains<'a> {
    /// The n-gram index used to narrow down candidates via set intersection.
    index: &'a NgramIndexReader,
    /// The memory-mapped string store, providing access to all stored names.
    strings: &'a StringStoreReader,
}

impl<'a> ReverseContains<'a> {
    pub fn new(index: &'a NgramIndexReader, strings: &'a StringStoreReader) -> Self {
        ReverseContains { index, strings }
    }

    /// Returns every `NameId` whose stored name contains `query` as a substring.
    ///
    /// Matching is case-insensitive. The result vector is sorted by `NameId` in
    /// ascending order.
    pub fn search(&self, query: &str) -> Result<Vec<NameId>> {
        let ngram_size = self.index.ngram_size() as usize;
        let ngram_count = ngram::count_ngrams(query, ngram_size);
        let query_lower = query.to_lowercase();

        // Fallback for queries shorter than n: parallel scan all strings
        // because n-gram intersection is not possible — there are no n-grams
        // in the query to serve as join keys.
        if ngram_count == 0 {
            let total_strings = self.strings.num_strings();
            let strings: &StringStoreReader = self.strings;
            let query_lower_ref = &query_lower;
            let mut results: Vec<NameId> = (0..total_strings).into_par_iter()
                .filter_map(|id| {
                    let name = strings.get(id).ok()?;
                    let name_bytes = name.as_bytes();
                    // Mixed-case names must be lowered (handles Unicode folding).
                    if name_bytes.iter().any(|b| b.is_ascii_uppercase()) {
                        if name.to_lowercase().contains(query_lower_ref.as_str()) {
                            return Some(id);
                        }
                        return None;
                    }
                    // Fast path: both are already lowercase — use SIMD memmem.
                    let query_bytes = query_lower_ref.as_bytes();
                    if memmem::find(name_bytes, query_bytes).is_some() {
                        Some(id)
                    } else {
                        None
                    }
                })
                .collect();
            results.par_sort_unstable();
            return Ok(results);
        }

        let query_hashes = ngram::generate_ngram_hashes(query, ngram_size);
        let posting_lists: Vec<Vec<NameId>> = query_hashes.iter()
            .filter_map(|hash| self.index.lookup(*hash))
            .map(|posting_list| posting_list.iter().collect())
            .collect();

        if posting_lists.is_empty() {
            return Ok(Vec::new());
        }

        // Start intersection from the smallest posting list to minimise the
        // candidate set size early in the reduction.
        let smallest_idx = posting_lists.iter()
            .enumerate()
            .min_by_key(|(_, list)| list.len())
            .map(|(idx, _)| idx)
            .unwrap_or(0);

        let mut candidates: HashSet<NameId> = posting_lists[smallest_idx].iter().copied().collect();

        for (idx, list) in posting_lists.iter().enumerate() {
            if idx == smallest_idx { continue; }
            let list_set: HashSet<NameId> = list.iter().copied().collect();
            candidates.retain(|id| list_set.contains(id));
            if candidates.is_empty() {
                break;
            }
        }

        // Verify candidates in parallel — the n-gram intersection is a bloom-like
        // pre-filter so every survivor still needs an exact substring check.
        let strings: &StringStoreReader = self.strings;
        let query_lower_ref = &query_lower;
        let mut results: Vec<NameId> = candidates.into_par_iter()
            .filter_map(|id| {
                let name = strings.get(id).ok()?;
                let name_bytes = name.as_bytes();
                let query_bytes = query_lower_ref.as_bytes();
                if name_bytes.iter().any(|b| b.is_ascii_uppercase()) {
                    if name.to_lowercase().contains(query_lower_ref.as_str()) {
                        return Some(id);
                    }
                    return None;
                }
                if memmem::find(name_bytes, query_bytes).is_some() {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();

        results.par_sort_unstable();
        Ok(results)
    }
}

/// Finds which stored names appear as substrings inside the given text.
///
/// This is the inverse of `ReverseContains`: it brute-force scans every stored
/// name and checks whether `memchr::memmem` can locate it in the text.
/// There is no index we can use here because the "dictionary" is the name
/// corpus (not the query text), so the scan is inherently O(N) in the number
/// of stored names — but each individual check is a fast SIMD substring search.
pub struct ForwardContains<'a> {
    strings: &'a StringStoreReader,
}

impl<'a> ForwardContains<'a> {
    pub fn new(strings: &'a StringStoreReader) -> Self {
        ForwardContains { strings }
    }

    /// Returns every `NameId` whose stored name appears as a substring of `text`.
    ///
    /// Matching is case-insensitive. The result is sorted by `NameId` and
    /// deduplicated (one name can match multiple times).
    pub fn search(&self, text: &str) -> Result<Vec<NameId>> {
        if text.is_empty() {
            return Ok(Vec::new());
        }

        let text_lower = text.to_lowercase();
        let text_bytes = text_lower.as_bytes();

        let total_strings = self.strings.num_strings();
        let strings: &StringStoreReader = self.strings;
        let text_ref = text_bytes;

        let mut results: Vec<NameId> = (0..total_strings).into_par_iter()
            .filter_map(|id| {
                let name = strings.get(id).ok()?;
                let name_bytes = name.as_bytes();
                let lower_name = if name_bytes.iter().any(|b| b.is_ascii_uppercase()) {
                    // Mixed-case name: need full Unicode lowercasing before scan.
                    name.to_lowercase()
                } else {
                    // Fast path: name is already lowercase — SIMD substring check.
                    if memmem::find(text_ref, name_bytes).is_some() {
                        return Some(id);
                    }
                    return None;
                };
                if memmem::find(text_ref, lower_name.as_bytes()).is_some() {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();

        results.par_sort_unstable();
        results.dedup();
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use crate::store::StringStoreWriter;
    use crate::index::NgramIndexBuilder;

    fn setup_test_data() -> (tempfile::TempDir, NgramIndexReader, StringStoreReader) {
        let dir = tempdir().unwrap();
        let strings_path = dir.path().join("strings.dat");
        let idx_path = dir.path().join("ngram.idx");
        let post_path = dir.path().join("ngram.post");

        let mut string_writer = StringStoreWriter::new();
        string_writer.add("John Smith");
        string_writer.add("Jane Doe");
        string_writer.add("Acme Corporation");
        string_writer.add("Robert Johnson");
        string_writer.save(&strings_path).unwrap();

        let mut index_builder = NgramIndexBuilder::new(3);
        index_builder.add(0, "John Smith");
        index_builder.add(1, "Jane Doe");
        index_builder.add(2, "Acme Corporation");
        index_builder.add(3, "Robert Johnson");
        index_builder.save(&idx_path, &post_path).unwrap();

        let string_reader = StringStoreReader::open(&strings_path).unwrap();
        let index_reader = NgramIndexReader::open(&idx_path, &post_path).unwrap();

        (dir, index_reader, string_reader)
    }

    #[test]
    fn test_reverse_contains() {
        let (_dir, index, strings) = setup_test_data();
        let rc = ReverseContains::new(&index, &strings);
        let results = rc.search("John").unwrap();
        assert!(results.contains(&0));
        assert!(!results.contains(&1));
    }

    #[test]
    fn test_reverse_contains_all() {
        let (_dir, index, strings) = setup_test_data();
        let rc = ReverseContains::new(&index, &strings);
        let results = rc.search("o").unwrap();
        assert!(results.contains(&0)); // John Smith
        assert!(results.contains(&1)); // Jane Doe
        assert!(results.contains(&2)); // Acme Corporation
        assert!(results.contains(&3)); // Robert Johnson
    }

    #[test]
    fn test_reverse_contains_no_match() {
        let (_dir, index, strings) = setup_test_data();
        let rc = ReverseContains::new(&index, &strings);
        let results = rc.search("xyz").unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_forward_contains() {
        let (_dir, _index, strings) = setup_test_data();
        let fc = ForwardContains::new(&strings);
        let results = fc.search("Hello John Smith Jr.").unwrap();
        assert!(results.contains(&0)); // "John Smith" appears in text
    }

    #[test]
    fn test_forward_contains_multiple() {
        let (_dir, _index, strings) = setup_test_data();
        let fc = ForwardContains::new(&strings);
        let results = fc.search("John Smith knows Jane Doe").unwrap();
        assert!(results.contains(&0));
        assert!(results.contains(&1));
    }

    #[test]
    fn test_forward_contains_no_match() {
        let (_dir, _index, strings) = setup_test_data();
        let fc = ForwardContains::new(&strings);
        let results = fc.search("Nobody here").unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_forward_contains_empty_text() {
        let (_dir, _index, strings) = setup_test_data();
        let fc = ForwardContains::new(&strings);
        let results = fc.search("").unwrap();
        assert!(results.is_empty());
    }
}
