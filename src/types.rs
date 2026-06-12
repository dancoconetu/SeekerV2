/// Core type definitions for the SeekerV2 name screening database.
///
/// This module defines the fundamental data types used throughout the
/// system, including record storage, similarity measurement, configuration,
/// and magic constants for memory-mapped file format identification.
use serde::{Deserialize, Serialize};

/// A compact identifier assigned to each unique name record.
///
/// Stored as `u32` to minimise memory footprint in hash tables and
/// inverted index postings lists. The database supports up to ~4 billion
/// distinct names.
pub type NameId = u32;

/// Arbitrary JSON metadata attached to a record.
///
/// Examples: country codes, risk categories, date of birth, aliases.
/// The value is stored as raw JSON and deserialised on demand by the
/// caller.
pub type MetadataValue = serde_json::Value;

/// A single name record in the database.
///
/// Each record pairs a human-readable `name` with a dense numeric `id`
/// and optional `metadata` blob.  Records are the atomic unit of storage
/// and search results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    /// The canonical name string (e.g. "John Smith").
    pub name: String,
    /// Dense, auto-assigned identifier unique within the database.
    pub id: NameId,
    /// Optional semi-structured metadata associated with this record.
    pub metadata: Option<MetadataValue>,
}

/// A single search result, pairing a matched record with its relevance score.
///
/// Higher scores indicate stronger similarity.  The exact semantics of the
/// score value depend on the `Measure` that was used during the search.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    /// The matched record.
    pub record: Record,
    /// Similarity score in `[0, 1]` (higher = more similar).
    pub score: f64,
}

/// Similarity measures supported by the SimString n-gram index.
///
/// Each measure defines a different set-theoretic similarity function over
/// the n-gram feature sets of two strings.  All measures produce values
/// normalised to `[0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Measure {
    /// Cosine similarity: `|A ∩ B| / sqrt(|A| * |B|)`.
    Cosine,
    /// Jaccard similarity: `|A ∩ B| / |A ∪ B|`.
    Jaccard,
    /// Dice (F1) coefficient: `2|A ∩ B| / (|A| + |B|)`.
    Dice,
    /// Overlap coefficient: `|A ∩ B| / min(|A|, |B|)`.
    Overlap,
}

impl Measure {
    /// Returns a static slice of every supported similarity measure.
    ///
    /// Useful for iterating over all measures during exhaustive search or
    /// for CLI help text generation.
    pub fn all() -> &'static [Measure] {
        &[Measure::Cosine, Measure::Jaccard, Measure::Dice, Measure::Overlap]
    }

    /// Parses a measure from its lowercased string name.
    ///
    /// Accepts `"cosine"`, `"jaccard"`, `"dice"`, or `"overlap"`.
    /// Returns `None` for unrecognised inputs.
    pub fn from_str(name: &str) -> Option<Measure> {
        // Normalise to lowercase so that user input is case-insensitive.
        match name.to_lowercase().as_str() {
            "cosine" => Some(Measure::Cosine),
            "jaccard" => Some(Measure::Jaccard),
            "dice" => Some(Measure::Dice),
            "overlap" => Some(Measure::Overlap),
            _ => None,
        }
    }
}

/// Runtime configuration for creating or opening a database.
///
/// Controls the n-gram size used for fuzzy indexing and the load factor
/// of the exact-match hash table.
#[derive(Debug, Clone)]
pub struct Config {
    /// Character-level n-gram length for the SimString index (default: `3`).
    ///
    /// Larger values yield more precise but less sensitive fuzzy matching.
    pub ngram_size: u32,
    /// Target load factor for the open-addressing hash table (default: `0.67`).
    ///
    /// Lower values reduce collisions at the cost of more memory.
    pub exact_load_factor: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            // 3-grams (trigrams) offer a good accuracy/performance trade-off
            // for most name-screening workloads.
            ngram_size: 3,
            // 67 % load factor balances lookup speed against memory footprint.
            exact_load_factor: 0.67,
        }
    }
}

// ── Magic constants for memory-mapped file format identification ─────────
//
// Each section of the mmap'd file starts with a unique 4-byte magic value
// that acts as both a format marker and a corruption canary.  The constants
// are ASCII-encoded four-character codes stored as native-endian u32.
//
//   NSDB  →  root header
//   STR\0 →  string table
//   EXT\0 →  exact-match hash table
//   NGR\0 →  n-gram inverted index
//   MET\0 →  metadata blob store

/// Magic value for the root database header section (`"NSDB"`).
pub const NSDB_MAGIC: u32 = 0x4E534442;
/// Magic value for the string intern table section (`"STR\0"`).
pub const STR_MAGIC: u32 = 0x53545200;
/// Magic value for the exact-match hash table section (`"EXT\0"`).
pub const EXT_MAGIC: u32 = 0x45585400;
/// Magic value for the n-gram inverted index section (`"NGR\0"`).
pub const NGR_MAGIC: u32 = 0x4E475200;
/// Magic value for the metadata store section (`"MET\0"`).
pub const MET_MAGIC: u32 = 0x4D455400;
/// Current on-disk format version number.
///
/// Increment when breaking changes are introduced to the mmap layout.
pub const CURRENT_VERSION: u32 = 1;
