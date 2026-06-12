//! SeekerV2 – A high-performance name screening database.
//!
//! SeekerV2 is designed for real-time fuzzy and exact matching against
//! large name lists (sanctions, PEPs, watchlists).  It combines four
//! search strategies:
//!
//! * **Exact match** – open-addressing hash table for O(1) lookups.
//! * **Fuzzy match** – SimString algorithm using character-level n-gram
//!   inverted indices with configurable similarity measures (cosine,
//!   Jaccard, dice, overlap).
//! * **Substring / contains** – SIMD-accelerated substring search for
//!   patterns within names.
//! * **Metadata filtering** – optional JSON metadata blobs that can be
//!   queried alongside name matches.
//!
//! The database uses **memory-mapped files** (`mmap`) for persistent
//! storage, which gives instant restart: once built, the database is
//! simply mapped into the process address space with zero deserialisation.

// Public modules – each implements one piece of the screening pipeline.
pub mod types;
pub mod error;
pub mod ngram;
pub mod store;
pub mod index;
pub mod simstring;
pub mod exact;
pub mod contains;
pub mod metadata;
pub mod db;

// C API module (only compiled when building as cdylib)
#[cfg(feature = "capi")]
pub mod capi;

// Re-export the top-level public API so that downstream crates can write
// `use seekerv2::{Database, Result}` instead of deeply nested paths.
pub use db::{Database, Searcher};
pub use error::{Error, Result};
pub use types::*;

/// Convenience prelude for crate users.
///
/// Importing `use seekerv2::prelude::*` brings in the most common types
/// needed when working with a database:
///
/// * [`Database`](crate::db::Database) and [`Searcher`](crate::db::Searcher)
/// * [`Result`](crate::error::Result)
/// * [`Config`](crate::types::Config), [`Measure`](crate::types::Measure),
///   [`NameId`](crate::types::NameId), [`Record`](crate::types::Record),
///   [`SearchResult`](crate::types::SearchResult),
///   [`MetadataValue`](crate::types::MetadataValue)
pub mod prelude {
    pub use crate::db::{Database, Searcher};
    pub use crate::error::Result;
    pub use crate::types::{
        Config, Measure, MetadataValue, NameId, Record, SearchResult,
    };
}
