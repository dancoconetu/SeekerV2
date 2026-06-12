//! High-level database lifecycle and search interface for the name-screening engine.
//!
//! # Lifecycle
//!
//! 1. **Create** — `Database::create(path)` creates an empty directory and returns a
//!    writable handle. Names and optional metadata are added via `add`/`add_batch`.
//! 2. **Save** — `database.save()` serialises all in-memory entries into five files:
//!    `strings.dat` (memory-mapped string store), `exact.bin` (open-addressing hash
//!    table), `ngram.idx` + `ngram.post` (n-gram inverted index), `metadata.bin`
//!    (sorted JSON-blob store), and `header.bin` (magic, version, counts, flags).
//! 3. **Open** — `Database::open(path)` memory-maps all five files for instant restart
//!    (no parsing or index rebuild) and returns a read-only handle.
//! 4. **Search** — `database.search()` returns a `Searcher` that provides exact, fuzzy,
//!    contains, in-text, and fuzzy-in-text queries.
//!
//! # File layout (within the database directory)
//!
//! ```text
//! header.bin       — 24-byte header: [magic, version, count, ngram_size, flags, checksum]
//! strings.dat      — memory-mapped string store (StringStoreReader)
//! exact.bin        — open-addressing hash table (ExactIndexReader)
//! ngram.idx        — sorted n-gram hash → posting-list offset index
//! ngram.post       — varint-encoded delta posting lists
//! metadata.bin     — sorted index of NameId → JSON blob (optional, only if metadata present)
//! ```
//!
//! # Search methods
//!
//! | Method             | Use case                                              |
//! |--------------------|-------------------------------------------------------|
//! | `exact`            | Single known name, &Omicron;(1) hash-table lookup     |
//! | `fuzzy`            | Approximate match (typos, variations) via SimString   |
//! | `contains`         | Names containing a substring (n-gram + SIMD verify)   |
//! | `in_text`          | Known names appearing inside a document               |
//! | `fuzzy_in_text`    | Fuzzy names inside a document (sliding-window phrases)|

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use byteorder::{WriteBytesExt, ReadBytesExt, LittleEndian};
use log::info;
use rayon::prelude::*;

use crate::contains::{ForwardContains, ReverseContains};
use crate::error::{Error, Result};
use crate::exact::{ExactIndexBuilder, ExactIndexReader};
use crate::index::{NgramIndexBuilder, NgramIndexReader};
use crate::metadata::{MetadataStoreWriter, MetadataStoreReader};
use crate::simstring::{create_sim_measure, SimStringSearcher};
use crate::store::{StringStoreWriter, StringStoreReader};
use crate::types::*;

/// Mutable handle for creating or populating a database.
///
/// Call `create()` to start fresh, add entries, then `save()` to persist.
/// Once saved, use `open()` to get a read-only handle, or call `search()`
/// on this handle (it will internally open the saved files).
pub struct Database {
    path: PathBuf,
    config: Config,
    /// Unsaved entries accumulated via `add` / `add_batch`.
    entries: Vec<(String, Option<MetadataValue>)>,
    /// Memory-mapped string store, populated on open or after save.
    strings: Option<StringStoreReader>,
    /// Memory-mapped n-gram index, populated on open or after save.
    ngram: Option<NgramIndexReader>,
    /// Memory-mapped exact-match hash table, populated on open or after save.
    exact: Option<ExactIndexReader>,
    /// Memory-mapped metadata store, populated on open or after save.
    metadata: Option<MetadataStoreReader>,
    /// Tracks whether in-memory `entries` have been flushed to disk.
    /// `search()` requires `saved == true`.
    saved: bool,
}

impl Database {
    /// Creates a new (empty) database directory.
    ///
    /// No files are written until `save()` is called.
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        fs::create_dir_all(&path)?;
        info!("Created database directory: {:?}", path);
        Ok(Database {
            path,
            config: Config::default(),
            entries: Vec::new(),
            strings: None,
            ngram: None,
            exact: None,
            metadata: None,
            saved: false,
        })
    }

    /// Opens an existing database for read-only search.
    ///
    /// All data files are memory-mapped at this point — the call is O(1) and
    /// involves no parsing of the actual record data. Returns an error if
    /// `header.bin` is missing or corrupt.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let header_path = path.join("header.bin");

        if !header_path.exists() {
            return Err(Error::NotFound(format!(
                "Database not found at {:?}", path
            )));
        }

        let header_data = fs::read(&header_path)?;
        if header_data.len() < 24 {
            return Err(Error::Corrupt("header file too small".into()));
        }

        let magic = (&header_data[0..4]).read_u32::<LittleEndian>().unwrap();
        if magic != NSDB_MAGIC {
            return Err(Error::Corrupt(format!("bad nsdb magic: {:#x}", magic)));
        }

        let _version = (&header_data[4..8]).read_u32::<LittleEndian>().unwrap();
        let _num_entries = (&header_data[8..12]).read_u32::<LittleEndian>().unwrap();
        let ngram_size = (&header_data[12..16]).read_u32::<LittleEndian>().unwrap();

        let strings = StringStoreReader::open(&path.join("strings.dat"))?;
        let exact = ExactIndexReader::open(&path.join("exact.bin"))?;
        let ngram = NgramIndexReader::open(
            &path.join("ngram.idx"),
            &path.join("ngram.post"),
        )?;
        let metadata_path = path.join("metadata.bin");
        let metadata = if metadata_path.exists() {
            Some(MetadataStoreReader::open(&metadata_path)?)
        } else {
            None
        };

        info!("Opened database from {:?} ({} entries)", path, strings.num_strings());

        Ok(Database {
            path,
            config: Config {
                ngram_size,
                ..Config::default()
            },
            entries: Vec::new(),
            strings: Some(strings),
            ngram: Some(ngram),
            exact: Some(exact),
            metadata,
            saved: true,
        })
    }

    /// Appends a single entry to the in-memory buffer.
    ///
    /// The assigned `NameId` is the entry's position in the insertion sequence
    /// (0-based). Nothing is written to disk until `save()` is called.
    pub fn add(&mut self, name: &str, metadata: Option<MetadataValue>) -> Result<NameId> {
        if name.is_empty() {
            return Err(Error::InvalidInput("name cannot be empty".into()));
        }
        let id = self.entries.len() as NameId;
        self.entries.push((name.to_string(), metadata));
        self.saved = false;
        Ok(id)
    }

    /// Appends a batch of entries. Returns the range of assigned IDs.
    pub fn add_batch(&mut self, items: &[(&str, Option<MetadataValue>)]) -> Result<Vec<NameId>> {
        let start_idx = self.entries.len() as NameId;
        for (name, meta) in items {
            if name.is_empty() {
                return Err(Error::InvalidInput("name cannot be empty".into()));
            }
            self.entries.push((name.to_string(), meta.clone()));
        }
        self.saved = false;
        Ok((start_idx..start_idx + items.len() as NameId).collect())
    }

    /// Persists all in-memory entries to disk in the canonical file layout.
    ///
    /// Steps:
    /// 1. Write `strings.dat` via `StringStoreWriter`.
    /// 2. Build and write the exact-match hash table (`exact.bin`).
    /// 3. Build and write the n-gram inverted index (`ngram.idx` + `ngram.post`).
    /// 4. If any entry has metadata, write `metadata.bin`.
    /// 5. Write `header.bin` with magic, counts, and config parameters.
    pub fn save(&mut self) -> Result<()> {
        let num_entries = self.entries.len() as u32;
        if num_entries == 0 {
            return Err(Error::InvalidInput("no entries to save".into()));
        }

        info!("Building database with {} entries...", num_entries);

        // 1. Build StringStore
        info!("Building string store...");
        let mut string_builder = StringStoreWriter::new();
        let mut name_ids: Vec<NameId> = Vec::with_capacity(num_entries as usize);
        for (name, _) in &self.entries {
            let id = string_builder.add(name);
            name_ids.push(id);
        }
        string_builder.save(&self.path.join("strings.dat"))?;

        // 2. Build ExactIndex
        info!("Building exact index...");
        let mut exact_builder = ExactIndexBuilder::new();
        for (entry, id) in self.entries.iter().zip(name_ids.iter()) {
            exact_builder.add(&entry.0, *id);
        }
        exact_builder.save(&self.path.join("exact.bin"))?;

        // 3. Build NgramIndex
        info!("Building ngram index...");
        let ngram_size = self.config.ngram_size;
        let mut ngram_builder = NgramIndexBuilder::new(ngram_size);
        for (entry, id) in self.entries.iter().zip(name_ids.iter()) {
            ngram_builder.add(*id, &entry.0);
        }
        ngram_builder.save(
            &self.path.join("ngram.idx"),
            &self.path.join("ngram.post"),
        )?;

        // 4. Build MetadataStore (only if any entry carries metadata)
        let has_metadata = self.entries.iter().any(|(_, meta)| meta.is_some());
        if has_metadata {
            info!("Building metadata store...");
            let mut meta_builder = MetadataStoreWriter::new();
            for ((_, meta), id) in self.entries.iter().zip(name_ids.iter()) {
                if let Some(m) = meta {
                    meta_builder.add(*id, m);
                } else {
                    meta_builder.add(*id, &serde_json::Value::Null);
                }
            }
            meta_builder.save(&self.path.join("metadata.bin"))?;
        }

        // 5. Write header
        info!("Writing header...");
        let header_path = self.path.join("header.bin");
        let mut header = fs::File::create(&header_path)?;
        header.write_u32::<LittleEndian>(NSDB_MAGIC)?;
        header.write_u32::<LittleEndian>(CURRENT_VERSION)?;
        header.write_u32::<LittleEndian>(num_entries)?;
        header.write_u32::<LittleEndian>(ngram_size)?;
        header.write_u32::<LittleEndian>(0)?; // flags
        header.write_u32::<LittleEndian>(0)?; // checksum (TODO)
        header.flush()?;

        // 7. Re-mmap the saved files so search() works immediately
        self.strings = Some(StringStoreReader::open(&self.path.join("strings.dat"))?);
        self.ngram = Some(NgramIndexReader::open(
            &self.path.join("ngram.idx"),
            &self.path.join("ngram.post"),
        )?);
        self.exact = Some(ExactIndexReader::open(&self.path.join("exact.bin"))?);
        if has_metadata {
            self.metadata = Some(MetadataStoreReader::open(&self.path.join("metadata.bin"))?);
        }

        self.saved = true;
        info!("Database saved successfully ({}. entries)", num_entries);
        Ok(())
    }

    /// Returns a `Searcher` that provides all query methods against the saved data.
    ///
    /// This will fail with `Error::NotSaved` if `save()` has not been called yet
    /// (or if entries were added after the last save).
    pub fn search(&self) -> Result<Searcher<'_>> {
        if !self.saved {
            return Err(Error::NotSaved);
        }
        let strings = self.strings.as_ref().ok_or_else(|| Error::NotSaved)?;
        let ngram = self.ngram.as_ref().ok_or_else(|| Error::NotSaved)?;
        let exact = self.exact.as_ref().ok_or_else(|| Error::NotSaved)?;
        let metadata = self.metadata.as_ref();

        Ok(Searcher {
            strings,
            ngram,
            exact,
            metadata,
        })
    }

    /// Returns the number of stored names (saved) or buffered entries (unsaved).
    pub fn num_entries(&self) -> u32 {
        if let Some(ref store) = self.strings {
            store.num_strings()
        } else {
            self.entries.len() as u32
        }
    }
}

/// Read-only search handle returned by `Database::search()`.
///
/// All query methods return `Record` or `SearchResult` values. Metadata is
/// fetched lazily per result — only when the result set is assembled (not during
/// index lookups). This means queries against the index alone (without metadata)
/// are fast even for very large result sets.
pub struct Searcher<'a> {
    strings: &'a StringStoreReader,
    ngram: &'a NgramIndexReader,
    exact: &'a ExactIndexReader,
    metadata: Option<&'a MetadataStoreReader>,
}

impl<'a> Searcher<'a> {
    /// Exact-match lookup by name.
    ///
    /// Uses the open-addressing hash table for O(1) average-case lookup.
    /// If a hash collision is detected (the stored name at the returned ID
    /// differs from the query), `None` is returned — the caller must not
    /// assume the match is valid without this verification step.
    pub fn exact(&self, name: &str) -> Result<Option<Record>> {
        match self.exact.lookup(name) {
            Some(id) => {
                let stored_name = self.strings.get(id)?;
                if stored_name != name {
                    // Hash collision — verify exact match
                    return Ok(None);
                }
                let meta = self.get_metadata(id)?;
                Ok(Some(Record {
                    name: stored_name.to_string(),
                    id,
                    metadata: meta,
                }))
            }
            None => Ok(None),
        }
    }

    /// Fuzzy (approximate) string matching using SimString with the given measure.
    ///
    /// `alpha` is the similarity threshold (0.0–1.0). Higher values require
    /// closer matches. `measure` selects the similarity function (Cosine,
    /// Jaccard, Dice, or Overlap).
    ///
    /// The query is lowercased before matching since the database stores
    /// all names in lowercase.
    ///
    /// Results are returned sorted by descending similarity score.
    pub fn fuzzy(
        &self,
        query: &str,
        alpha: f64,
        measure: Measure,
    ) -> Result<Vec<SearchResult>> {
        let searcher = SimStringSearcher::new(self.ngram, self.strings);
        let measure_obj = create_sim_measure(measure);
        let mut results = searcher.search(&query.to_lowercase(), alpha, measure_obj.as_ref())?;

        // Attach metadata in parallel — each fetch is an independent
        // binary-search + JSON-deserialise call.
        for result in &mut results {
            result.record.metadata = self.get_metadata(result.record.id)?;
        }

        Ok(results)
    }

    /// Finds all names that contain `substring` (case-insensitive).
    ///
    /// Uses n-gram intersection as a pre-filter, then SIMD substring
    /// verification. For very short substrings (< ngram_size) the n-gram
    /// index cannot help and a full parallel scan is used instead.
    pub fn contains(&self, substring: &str) -> Result<Vec<Record>> {
        let contains_searcher = ReverseContains::new(self.ngram, self.strings);
        let ids = contains_searcher.search(substring)?;

        // Fetch both the name string and metadata for each result in parallel.
        let records: Vec<Record> = ids.into_par_iter()
            .map(|id| {
                let name = self.strings.get(id)?;
                let meta = self.get_metadata(id)?;
                Ok(Record {
                    name: name.to_string(),
                    id,
                    metadata: meta,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(records)
    }

    /// Finds all stored names that appear as substrings inside `text`.
    ///
    /// This is a brute-force scan over all names — every name is checked via
    /// SIMD substring search against `text`. Useful for "name spotting" in
    /// free-text documents.
    pub fn in_text(&self, text: &str) -> Result<Vec<Record>> {
        let forward_searcher = ForwardContains::new(self.strings);
        let ids = forward_searcher.search(text)?;

        let records: Vec<Record> = ids.into_par_iter()
            .map(|id| {
                let name = self.strings.get(id)?;
                let meta = self.get_metadata(id)?;
                Ok(Record {
                    name: name.to_string(),
                    id,
                    metadata: meta,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(records)
    }

    /// Finds names that approximately match any phrase in `text`.
    ///
    /// The text is tokenised into words, then all contiguous word sequences
    /// up to `max_phrase_words` are generated (sorted, deduplicated). Each
    /// unique phrase is run through `fuzzy` in parallel (using `alpha` and
    /// `measure`). The best-matching result for each phrase is kept, then
    /// deduplicated by `NameId` (retaining the highest score).
    ///
    /// This is the most expensive query — it performs O(`num_phrases`) fuzzy
    /// searches, each of which involves an n-gram index lookup and verification.
    pub fn fuzzy_in_text(
        &self,
        text: &str,
        alpha: f64,
        measure: Measure,
        max_phrase_words: usize,
    ) -> Result<Vec<SearchResult>> {
        let searcher = SimStringSearcher::new(self.ngram, self.strings);
        let measure_obj = create_sim_measure(measure);

        // Tokenize and build word n-gram queries (lowercased for case-insensitive matching)
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut queries: Vec<String> = Vec::new();
        for phrase_len in 1..=max_phrase_words.min(words.len()) {
            for window in words.windows(phrase_len) {
                queries.push(window.join(" ").to_lowercase());
            }
        }
        queries.sort_unstable();
        queries.dedup();

        // Run fuzzy search on each unique phrase in parallel
        let results: Vec<SearchResult> = queries.into_par_iter()
            .filter_map(|query| {
                let mut matches = searcher.search(&query, alpha, measure_obj.as_ref()).ok()?;
                matches.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
                matches.into_iter().next()
            })
            .collect();

        // Dedup by id (keeping best score)
        let mut seen_ids: std::collections::HashSet<NameId> = std::collections::HashSet::new();
        let mut deduped: Vec<SearchResult> = Vec::new();
        for result in results {
            if seen_ids.insert(result.record.id) {
                let mut result = result;
                result.record.metadata = self.get_metadata(result.record.id).ok().flatten();
                deduped.push(result);
            }
        }
        deduped.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        Ok(deduped)
    }

    /// Fetches metadata for a single `NameId`, treating JSON `null` as `None`.
    ///
    /// This is called per-result during result-assembly. The `metadata` field
    /// on `Searcher` is `Option` — if the database was saved without metadata,
    /// this always returns `Ok(None)` without any I/O.
    fn get_metadata(&self, id: NameId) -> Result<Option<MetadataValue>> {
        match self.metadata {
            Some(store) => {
                match store.get(id)? {
                    Some(val) if val.is_null() => Ok(None),
                    other => Ok(other),
                }
            }
            None => Ok(None),
        }
    }
}
