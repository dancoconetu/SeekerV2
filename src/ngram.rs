/// Character-level n-gram extraction and hashing for fuzzy string matching.
///
/// # What are n-grams?
///
/// An *n-gram* is a contiguous subsequence of *n* tokens drawn from a
/// larger sequence.  Here the tokens are Unicode **characters** (not bytes),
/// so the n-grams of `"café"` with `n=3` are `["caf", "afé"]`.
///
/// # Why character-level?
///
/// Byte-level n-grams would break on multi-byte UTF-8 sequences, producing
/// fragments like `["caf", "af\xC3", "f\xA9"]` that bear no semantic
/// relationship to the original text.  Char-level extraction guarantees
/// correct Unicode handling for the international names this database is
/// designed to screen.
///
/// # Why hash the n-grams?
///
/// The SimString algorithm treats strings as *sets* of n-gram features and
/// compares them with set-similarity measures (cosine, Jaccard, dice,
/// overlap).  Hashing the raw n-gram strings to `u64` values lets us:
///
///   - Store fixed-size keys in the inverted index (predictable memory
///     layout, friendlier for cache lines).
///   - Compare features with cheap integer equality instead of string
///     comparison.
///   - Use the hash as the key for open-addressing hash tables.
///
/// The hash functions in this module use Rust's `DefaultHasher` (SipHash-2-4)
/// which provides a good balance of speed and collision resistance for this
/// workload.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Extracts character-level n-grams from a string as owned `String` values.
///
/// Returns an empty `Vec` when the string is shorter than `n` characters
/// (or when `n == 0`).
pub fn generate_ngrams(s: &str, n: usize) -> Vec<String> {
    // Guard: no possible n-grams if the byte length or char count is < n.
    if n == 0 || s.len() < n {
        return Vec::new();
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < n {
        return Vec::new();
    }
    // Slide a window of size `n` over the character array, collecting each
    // window into a fresh `String`.
    chars.windows(n).map(|w| w.iter().collect::<String>()).collect()
}

/// Extracts n-grams and returns them as hashed `u64` values (SipHash).
///
/// The input is lowercased before n-gram extraction so that the resulting
/// hash values are **case-insensitive** — "John" and "john" produce the
/// same set of hashes. This is the primary feature-extraction function
/// used during both index building and querying.
///
/// Each n-gram is hashed individually with a fresh `DefaultHasher`.
pub fn generate_ngram_hashes(s: &str, n: usize) -> Vec<u64> {
    if n == 0 || s.len() < n {
        return Vec::new();
    }
    let lower = s.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    if chars.len() < n {
        return Vec::new();
    }
    chars.windows(n).map(|w| {
        let mut hasher = DefaultHasher::new();
        w.hash(&mut hasher);
        hasher.finish()
    }).collect()
}

/// Like [`generate_ngram_hashes`] but mixes a caller-supplied `seed` into
/// every hash.
///
/// Seeding is useful when the same n-grams must produce different hashes
/// across independent index instances (e.g. for testing or multi-tenant
/// isolation).  The seed is hashed **first**, followed by the window
/// contents, so that the final digest depends on both.
pub fn generate_ngram_hashes_with_seed(s: &str, n: usize, seed: u64) -> Vec<u64> {
    if n == 0 || s.len() < n {
        return Vec::new();
    }
    let lower = s.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    if chars.len() < n {
        return Vec::new();
    }
    chars.windows(n).map(|w| {
        let mut hasher = DefaultHasher::new();
        // Hash the seed first so that identical n-grams in different index
        // instances produce different hash values when different seeds are
        // used.
        seed.hash(&mut hasher);
        w.hash(&mut hasher);
        hasher.finish()
    }).collect()
}

/// Returns the number of n-grams of size `n` that a string would produce,
/// without actually allocating them.
///
/// This is an O(n) length calculation:
///   `count = max(0, char_len - n + 1)`
pub fn count_ngrams(s: &str, n: usize) -> usize {
    let char_count: usize = s.chars().count();
    // For a string of length L (in characters), there are L - n + 1
    // contiguous windows of size n.  If L < n the result is zero.
    if char_count < n { 0 } else { char_count - n + 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trigram_extraction() {
        let ngrams = generate_ngrams("John", 3);
        assert_eq!(ngrams, vec!["Joh", "ohn"]);
    }

    #[test]
    fn test_unicode_ngrams() {
        // Verify that multi-byte UTF-8 characters are handled correctly.
        // 'é' (U+00E9) is 2 bytes in UTF-8; byte-level n-grams would
        // break at the wrong boundary.
        let ngrams = generate_ngrams("café", 3);
        assert_eq!(ngrams, vec!["caf", "afé"]);
    }

    #[test]
    fn test_short_string() {
        let ngrams = generate_ngrams("ab", 3);
        assert!(ngrams.is_empty());
    }

    #[test]
    fn test_empty_string() {
        let ngrams = generate_ngrams("", 3);
        assert!(ngrams.is_empty());
    }

    #[test]
    fn test_ngram_count() {
        assert_eq!(count_ngrams("hello", 3), 3);
        assert_eq!(count_ngrams("hi", 3), 0);
        assert_eq!(count_ngrams("", 3), 0);
        assert_eq!(count_ngrams("a", 1), 1);
    }

    #[test]
    fn test_hash_consistency() {
        // Hashing is deterministic: same input → same hash.
        let h1 = generate_ngram_hashes("hello", 3);
        let h2 = generate_ngram_hashes("hello", 3);
        assert_eq!(h1, h2);
    }
}
