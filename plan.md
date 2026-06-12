# namescreen-db — Complete Implementation Plan

## Overview

A Rust library + CLI for high-performance name screening. Handles **14M+ name entries** with:
- **Fuzzy matching** via SimString (cosine, jaccard, dice, overlap)
- **Exact match** forward (string→ID) and reverse (ID→string)
- **Exact contains** bidirectional — which entries contain a query, and which entries appear inside a query
- **Metadata** — attach arbitrary JSON objects to each name

All data persisted in **memory-mapped files** — instant reopen (<1ms), zero deserialization, OS-managed caching.

---

## User-Facing API (What You Write)

```rust
use namescreen_db::prelude::*;

// BUILD: Add names + metadata, save to disk
let mut db = Database::create("./mydb")?;
db.add("John Smith", json!({"type":"PEP","id":1}))?;
db.add_batch(vec![
    ("Jane Doe", json!({"type":"SANCTION","id":2})),
    ("Acme GmbH", json!({"type":"ENTITY","id":3})),
])?;
db.save()?;  // writes all mmap files

// REOPEN (next app start — instant)
let db = Database::open("./mydb")?;

// SEARCH
let r = db.search().exact("John Smith")?;
let r = db.search().fuzzy("Jon Smith", 0.7)?;
let r = db.search().contains("John")?;       // rev contains
let r = db.search().in_text("Mr John Smith")?; // fwd contains

// METADATA
let meta: &MetadataValue = db.get_metadata(0)?;
```

---

## File Layout (Memory-Mapped Storage)

All files live in a single directory, opened via `Database::open(path)`:

```
mydb/
├── header.bin          # Magic, version, counts, config
├── strings.dat         # Raw string bytes, length-prefixed, concatenated
├── exact.bin           # Open-addressing hash table: string_hash → NameId
├── ngram.idx           # NgramIndex: sorted entries [hash→post_offset+count]
├── ngram.post          # Delta-encoded posting lists
└── metadata.bin        # Metadata: B-tree index + serialized blobs
```

**Estimated sizes for 14M entries × 20-byte average:**

| File | Size | Content |
|------|------|---------|
| header.bin | 4 KB | Magic, version, config |
| strings.dat | ~450 MB | Raw string bytes + offset/length index |
| exact.bin | ~336 MB | Open-addressing hash table (21M slots × 16 bytes) |
| ngram.idx | ~50 MB | Sorted ngram hash → posting list pointer (16 bytes × ~3M unique) |
| ngram.post | ~1.0 GB | Delta-encoded posting lists (252M entries × ~4 bytes avg) |
| metadata.bin | variable | NameId → serialized metadata blobs |
| **Total** | **~2 GB** (excl. metadata) | |

---

## Binary Format Specifications

### 1. header.bin

```
Offset  Size  Field
0       4     magic:         0x4E534442  ("NSDB" little-endian)
4       4     version:       1
8       4     num_strings:   u32
12      4     ngram_size:    u32         (default 3)
16      4     flags:         u32         (reserved)
20      4     checksum:      u32         (CRC32 of rest of file)
```
Total: 24 bytes.

### 2. strings.dat

```
Offset  Size  Field
0       4     magic:         0x53545200  ("STR\0")
4       4     version:       1
8       4     num_strings:   u32
12      4     index_offset:  u32         (byte offset where index starts)
16      N*12  index:         [offset: u32, length: u32] × num_strings
                Each entry: offset from start of data section, length in bytes
...           data:          concatenated string bytes (no separators)
```

- `NameId` = index into the index array (0, 1, 2, ...)
- To read string at NameId i: read index[i] = (offset, length), then slice data[offset..offset+length]
- Zero-copy: return `&str` directly from mmap

### 3. exact.bin

Open-addressing hash table with linear probing.

```
Offset  Size  Field
0       4     magic:         0x45585400  ("EXT\0")
4       4     version:       1
8       4     num_slots:     u32         (power of 2, ≈1.5× num_strings)
12      4     num_entries:   u32
16      4     max_probe:     u32         (max probe distance for robin hood)
20      4     reserved:      u32
24      8     seed:          u64         (ahash seed for this table)
32      S*8   slots:         [hash_upper: u32, name_id: u32] × num_slots
                hash_upper = (hash >> 32) as u32
                Empty slot: name_id = 0xFFFFFFFF, hash_upper = 0
```

Lookup:
1. Compute full 64-bit hash: `h = ahash::hash(name)`
2. Start slot = (h as u32) & (num_slots - 1)
3. Linear probe until finding matching hash_upper + verified name
4. Return NameId or None

### 4. ngram.idx + ngram.post

**ngram.idx** (sorted by ngram_hash):
```
Offset  Size  Field
0       4     magic:         0x4E475200  ("NGR\0")
4       4     version:       1
8       4     num_ngrams:    u32         (unique ngrams)
12      4     ngram_size:    u32
16      8     total_postings: u64        (sum of all posting list lengths)
24      N*16  entries:       [hash: u64, post_offset: u32, post_count: u32] × num_ngrams
                post_offset: byte offset into ngram.post
                post_count: number of NameIds in posting list
```

**ngram.post** (delta-encoded posting lists):
```
[posting_data: [u8]]  // concatenated, each list is delta-encoded varint u32s
```

Each posting list:
- First value: absolute NameId (u32 varint)
- Subsequent values: delta from previous (u32 varint)
- List is sorted ascending

### 5. metadata.bin

```
Offset  Size  Field
0       4     magic:         0x4D455400  ("MET\0")
4       4     version:       1
8       4     num_entries:   u32
12      4     index_offset:  u32         (offset to B-tree index)
...           data_block:    serialized metadata blobs
...           btree_index:   B-tree mapping NameId → blob offset
```

For simplicity in v1, the metadata index is a flat sorted array:
```
btree_index: [name_id: u32, blob_offset: u32, blob_len: u32] × num_entries
```

---

## Module Architecture

```
┌──────────────────────────────────────────────────────────────┐
│                       lib.rs                                 │
│  Re-exports: Database, Searcher, Measure, Record, Error      │
└──────────────────────────────────────────────────────────────┘
         │
         ▼
┌──────────────────────────────────────────────────────────────┐
│                       db.rs                                  │
│  Database { create, open, add, add_batch, save, search }     │
│  Owns: StringStore, NgramIndex, ExactIndex, MetadataStore    │
│  On save(): builds all indices from accumulated entries      │
│  On open(): mmaps all files, creates readers                 │
└──────────────────────────────────────────────────────────────┘
         │
         ├──────────────────┬──────────────────┬────────────────┐
         ▼                  ▼                  ▼                ▼
┌───────────────┐  ┌───────────────┐  ┌──────────────┐  ┌──────────┐
│   store.rs    │  │   index.rs    │  │   exact.rs   │  │metadata  │
│  StringStore  │  │  NgramIndex   │  │  ExactIndex  │  │  .rs     │
│  (mmap I/O)   │  │  (mmap I/O)   │  │  (mmap I/O)  │  │MetaStore │
└───────────────┘  └───────────────┘  └──────────────┘  └──────────┘
                           │
          ┌────────────────┼────────────────┐
          ▼                ▼                ▼
   ┌───────────┐    ┌───────────┐    ┌───────────┐
   │ ngram.rs  │    │simstring  │    │contains   │
   │ Extract   │    │  .rs      │    │  .rs      │
   │ n-grams   │    │CPMerge +  │    │Reverse +  │
   │           │    │ Measures  │    │Forward    │
   └───────────┘    └───────────┘    └───────────┘
```

### Dependencies Between Modules

| Module | Depends On |
|--------|-----------|
| `types.rs` | nothing |
| `error.rs` | nothing |
| `ngram.rs` | nothing |
| `store.rs` | types, error |
| `index.rs` | ngram, types, error |
| `simstring.rs` | index, store, ngram, types |
| `exact.rs` | store, types, error |
| `contains.rs` | index, store, ngram, types |
| `metadata.rs` | types, error |
| `db.rs` | all of the above |
| `searcher.rs` | db.rs |
| `lib.rs` | all |

---

## SimString Algorithm Details

### N-gram extraction

```
Input:  "John Smith"
n = 3

Unicode chars: ['J','o','h','n',' ','S','m','i','t','h']
3-grams:      ["Joh","ohn","hn ","n S"," Sm","Smi","mit","ith"]
Hashes:       [hash64("Joh"), hash64("ohn"), ...]
```

### Similarity Measures

Each measure defines:
- `min_match(qty, sty, alpha)`: minimum ngram overlap τ
- `min_size(qty, alpha)`: minimum ngram count in candidate
- `max_size(qty, alpha)`: maximum ngram count in candidate

Where:
- `qty` = number of ngrams in query
- `sty` = number of ngrams in candidate string
- `alpha` = similarity threshold (0.0–1.0)

| Measure | τ = min_match(qty, sty, α) | Size bounds |
|---------|--------------------------|-------------|
| Cosine | ceil(α · √(qty · sty)) | qty·α² ≤ sty ≤ qty/α² |
| Jaccard | ceil(α · (qty+sty) / (1+α)) | qty·α ≤ sty ≤ qty/α |
| Dice | ceil(α · (qty+sty) / 2) | sty in [qty·(2α-1)/(2-3α), ...] |
| Overlap | ceil(α · min(qty, sty)) | sty ≥ qty·α |

### CPMerge Algorithm

```
Input:  query string Q, threshold α, measure M
Output: all strings S where M.similarity(Q, S) ≥ α

1. Generate ngrams X = ngrams(Q)
2. qty = |X|
3. For each length L in feasible range [min_size, max_size]:
   a. candidates = ∅
   b. τ = min_match(qty, L, α)
   c. min_queries = qty - τ + 1
   d. Sort X by posting list size, take smallest min_queries
   e. For each posting list P[i] (i in 0..min_queries):
      For each NameId in P[i]:
         Count = 1
         For j in 0..τ-1 (remaining lists):
            if binary_search(P[j], NameId):
               Count += 1
         if Count ≥ τ:
            candidates.insert(NameId)
   f. For each candidate: verify actual similarity ≥ α
      (avoid hash collisions, check real ngram overlap)
   g. Return verified candidates

4. Return all verified candidates across all lengths
```

### Length Filtering

Before CPMerge, filter candidate strings by ngram count:
- Each string of length L (in Unicode chars) has (L - n + 1) ngrams
- Pre-compute: for each ngram count, list of NameIds with that count
- At query time, only scan posting lists for strings with ngram count in feasible range

---

## Contains Matching

### Reverse Contains: "which entries contain this substring?"

```
Input:  substring "John"
Output: all entries where name contains "John"

Algorithm:
1. Generate ngrams of "John": ["Joh", "ohn"]
2. Look up posting lists for each ngram from NgramIndex
3. Intersect both lists → candidates (entries that have both "Joh" and "ohn")
4. For each candidate, verify: does name actually contain "John"?
5. Return verified NameIds
```

Why verify? An entry might have all the query ngrams without containing the exact substring. E.g., query "John" → ngrams ["Joh","ohn"], candidate "Johann" has both ngrams but doesn't contain "John".

### Forward Contains: "which entries appear inside this input text?"

```
Input:  "Mr. John Smith Jr."
Output: all entries whose name appears as a substring of the input

Algorithm (Parallel SIMD Scan):
1. Input text T = "Mr. John Smith Jr."
2. For each entry name N in StringStore (parallel via rayon):
   - Use memchr::memmem::find(T.as_bytes(), N.as_bytes())
   - If found, add to results
3. Return all matching NameIds

Performance estimate:
- 14M names × average 20 bytes
- SIMD substring search at ~10 GB/s
- With 8 parallel threads: ~50-100ms per query
```

---

## Cargo.toml Dependencies

```toml
[package]
name = "namescreen-db"
version = "0.1.0"
edition = "2021"

[dependencies]
memmap2 = "0.9"               # Memory-mapped file I/O
ahash = "0.8"                 # Fast hashing
rayon = "1"                   # Parallel iteration
serde = { version = "1", features = ["derive"] }
serde_json = "1"              # JSON metadata values
bincode = "1"                 # Binary metadata serialization
byteorder = "1"               # Multi-byte integer I/O
csv = "1"                     # CSV import
clap = { version = "4", features = ["derive"] }  # CLI
log = "0.4"                   # Logging
env_logger = "0.11"           # Env-based logger
memchr = "2"                  # SIMD substring search

[dev-dependencies]
tempfile = "3"                # Temp files for tests
criterion = "0.5"             # Benchmarks
```

---

## Implementation Order (14 Files)

| # | File | What It Does | Lines (est) |
|---|------|-------------|-------------|
| 1 | `Cargo.toml` | Dependencies | 30 |
| 2 | `src/types.rs` | NameId, Record, Measure, Config, SearchResult | 80 |
| 3 | `src/error.rs` | Error enum with Io, Corrupt, NotFound variants | 50 |
| 4 | `src/ngram.rs` | generate_ngrams(), generate_hashes() | 80 |
| 5 | `src/store.rs` | StringStoreWriter + StringStoreReader (mmap) | 200 |
| 6 | `src/index.rs` | NgramIndexBuilder + NgramIndexReader (mmap) | 400 |
| 7 | `src/simstring.rs` | Measures trait + impls + CPMerge Searcher | 350 |
| 8 | `src/exact.rs` | ExactIndexBuilder + ExactIndexReader (mmap) | 300 |
| 9 | `src/contains.rs` | ReverseContains + ForwardContains | 200 |
| 10 | `src/metadata.rs` | MetadataStoreWriter + MetadataStoreReader (mmap) | 200 |
| 11 | `src/db.rs` | Database facade (create, open, add, save, search) | 300 |
| 12 | `src/searcher.rs` | Searcher (exact, fuzzy, contains, in_text) | 150 |
| 13 | `src/lib.rs` | Re-exports + prelude | 30 |
| 14 | `src/bin/build.rs` | CLI: build database from CSV | 120 |
| 15 | `src/bin/query.rs` | CLI: interactive query shell | 180 |
| 16 | `tests/integration.rs` | Full workflow tests | 200 |
| | **Total** | | **~2870** |

---

## Error Handling

```rust
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Corrupt database: {0}")]
    Corrupt(String),
    #[error("Name not found: {0}")]
    NotFound(String),
    #[error("Index out of bounds: {0}")]
    IndexOutOfBounds(u32),
    #[error("Serialization error: {0}")]
    Serialize(String),
    #[error("Database not saved yet")]
    NotSaved,
}
```

(We'll avoid `thiserror` to keep deps minimal — manual impl Display + From instead.)

---

## Testing Strategy

1. **Unit tests** in each module:
   - `ngram.rs`: test extraction with various Unicode inputs
   - `store.rs`: write strings, read them back, verify mmap
   - `index.rs`: build index, query posting lists
   - `simstring.rs`: verify all 4 measures against known results
   - `exact.rs`: insert + lookup, collision handling
   - `contains.rs`: both directions, edge cases
   - `metadata.rs`: round-trip serialization

2. **Integration test** (`tests/integration.rs`):
   - Build DB with 10K synthetic names
   - Save + reopen
   - Test all query types
   - Verify results match expected

3. **Property tests**: random queries, verify `search().exact()` returns the same name that was inserted

---

## Edge Cases

| Scenario | Handling |
|----------|----------|
| Empty name | Reject with error |
| Duplicate name | Overwrite or error (configurable) |
| Very short name (< n chars) | Exact match only, no ngram index entry |
| Unicode (CJK, Arabic, etc.) | Character-level ngram extraction via `.chars()` |
| Hash collision (exact index) | Verify actual string; fall back to linear probe |
| Hash collision (ngram index) | Use full 64-bit hash; astronomically unlikely |
| Corrupt mmap file | Validate magic + CRC32 on open |
| 0 entries | Return empty results, no crash |
| Query shorter than n | Fall back to exact match |
| Very long name (1000+ chars) | Works; may need larger ngram count index |
| Concurrent access | Not supported (single-threaded queries) |

---

## Performance Targets (14M entries, 20-char avg)

| Operation | Target | Method |
|-----------|--------|--------|
| Database open | <1 ms | Just mmap files |
| save() from 14M entries | <10 min | Single-threaded build |
| Exact match | <1 µs | Hash table lookup |
| Reverse exact (ID→string) | <0.1 µs | Direct array index |
| Fuzzy match (cosine 0.7) | <5 ms | CPMerge + length filter |
| Reverse contains (5 chars) | <2 ms | Ngram intersection + verify |
| Forward contains (50-char input) | <100 ms | Parallel SIMD scan |
| Metadata fetch | <1 µs | Direct offset lookup |

---

## Code Style & Conventions

- No `unsafe` code except in well-known crates (memmap2, ahash)
- All public methods documented with doc comments
- Internal functions prefixed with `_` where appropriate
- Error propagation with `Result<T, Error>`
- `NameId = u32` throughout
- All integer encoding: little-endian
- No panicking in library code (unwrap/expect only in tests and CLI)

---

## File-by-File Coding Plan

### File 1: Cargo.toml
Define package, all dependencies.

### File 2: src/types.rs
```rust
pub type NameId = u32;
pub type MetadataValue = serde_json::Value;

#[derive(Debug, Clone)]
pub struct Record {
    pub name: String,
    pub id: NameId,
    pub metadata: Option<MetadataValue>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Measure { Cosine, Jaccard, Dice, Overlap }

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub record: Record,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub ngram_size: u32,       // default 3
    pub exact_capacity: f64,   // load factor for hash table, default 0.67
}
```

### File 3: src/error.rs
Error enum with Io, Corrupt, NotFound, etc. Implements Display + From.

### File 4: src/ngram.rs
```rust
pub fn generate_ngrams(s: &str, n: usize) -> Vec<String>;
pub fn generate_ngram_hashes(s: &str, n: usize) -> Vec<u64>;
pub fn count_ngrams(s: &str, n: usize) -> usize;
```

### File 5: src/store.rs
```rust
pub struct StringStoreWriter { ... }
impl StringStoreWriter {
    pub fn new() -> Self;
    pub fn add(&mut self, s: &str) -> NameId;
    pub fn add_batch(&mut self, strings: &[String]) -> Vec<NameId>;
    pub fn save(&self, path: &Path) -> Result<()>;
}

pub struct StringStoreReader { ... }
impl StringStoreReader {
    pub fn open(path: &Path) -> Result<Self>;
    pub fn get(&self, id: NameId) -> Result<&str>;
    pub fn num_strings(&self) -> u32;
}
```

**Internals (Writer):**
- Stores strings in Vec<String> + Vec<(usize, usize)> offsets during build
- On save: write header, index table (u32 offset + u32 length per string), then concatenated data
- Uses BufWriter for efficient disk I/O

**Internals (Reader):**
- Mmap the file
- Parse header, find index and data regions as byte slices
- get(id): read (offset, length) from index slice, return &str from data slice

### File 6: src/index.rs
```rust
pub struct NgramIndexBuilder { ... }
impl NgramIndexBuilder {
    pub fn new(ngram_size: u32) -> Self;
    pub fn add(&mut self, id: NameId, s: &str);
    pub fn save(&self, path: &Path) -> Result<()>;
}

pub struct NgramIndexReader { ... }
impl NgramIndexReader {
    pub fn open(path: &Path) -> Result<Self>;
    pub fn lookup(&self, ngram_hash: u64) -> Option<PostingList>;
    pub fn lookup_many(&self, hashes: &[u64]) -> Vec<Option<PostingList>>;
    pub fn ngram_size(&self) -> u32;
}

pub struct PostingList<'a> { ... }
impl PostingList<'_> {
    pub fn iter(&self) -> PostingIter<'_>;
    pub fn contains(&self, id: NameId) -> bool;
    pub fn len(&self) -> u32;
}
```

**Internals (Builder):**
1. HashMap<u64, Vec<u32>> — ngram hash → unsorted NameIds
2. On save: sort each Vec, deduplicate, sort by hash, delta-encode, write to file

**Internals (Reader):**
1. Mmap ngram.idx + ngram.post
2. lookup(hash): binary search the sorted index, return slice of ngram.post
3. PostingList: on-demand decode of delta-encoded entries

### File 7: src/simstring.rs
```rust
pub trait Measure: Send + Sync {
    fn min_match(&self, qty: usize, sty: usize, alpha: f64) -> usize;
    fn min_size(&self, qty: usize, alpha: f64) -> usize;
    fn max_size(&self, qty: usize, alpha: f64) -> usize;
    fn similarity(&self, intersection: usize, qty: usize, sty: usize) -> f64;
    fn name(&self) -> &'static str;
}

pub struct Cosine; impl Measure for Cosine { ... }
pub struct Jaccard; impl Measure for Jaccard { ... }
pub struct Dice; impl Measure for Dice { ... }
pub struct Overlap; impl Measure for Overlap { ... }

pub fn create_measure(m: Measure) -> Box<dyn Measure>;

pub struct SimStringSearcher<'a> {
    index: &'a NgramIndexReader,
    strings: &'a StringStoreReader,
}

impl SimStringSearcher<'_> {
    pub fn search(
        &self,
        query: &str,
        alpha: f64,
        measure: &dyn Measure,
    ) -> Result<Vec<SearchResult>>;

    fn cprange(
        &self,
        ngrams: &[u64],
        qty: usize,
        min_sty: usize,
        max_sty: usize,
        tau: usize,
        measure: &dyn Measure,
        query_chars: &[char],
    ) -> Result<Vec<SearchResult>>;
}
```

**CPMerge Implementation:**
1. Generate ngram hashes of query
2. Look up posting lists for each ngram
3. Sort by posting list size
4. For each feasible ngram count (sty range):
   a. Compute τ = measure.min_match(qty, sty, alpha)
   b. first_k = qty - τ + 1 (minimum ngrams that must match)
   c. Take first posting lists (smallest ones)
   d. For each ID in these lists, count overlap across remaining lists
   e. If overlap ≥ τ, add to candidates
5. Verify candidates (compute actual similarity)
6. Return sorted by similarity score

### File 8: src/exact.rs
```rust
pub struct ExactIndexBuilder { ... }
impl ExactIndexBuilder {
    pub fn new(capacity_hint: u32) -> Self;
    pub fn add(&mut self, name: &str, id: NameId);
    pub fn save(&self, path: &Path) -> Result<()>;
}

pub struct ExactIndexReader { ... }
impl ExactIndexReader {
    pub fn open(path: &Path) -> Result<Self>;
    pub fn lookup(&self, name: &str) -> Option<NameId>;
    pub fn num_entries(&self) -> u32;
}
```

### File 9: src/contains.rs
```rust
pub struct ReverseContains<'a> {
    index: &'a NgramIndexReader,
    strings: &'a StringStoreReader,
}

impl ReverseContains<'_> {
    pub fn search(&self, query: &str) -> Result<Vec<NameId>>;
}

pub struct ForwardContains<'a> {
    strings: &'a StringStoreReader,
}

impl ForwardContains<'_> {
    pub fn search(&self, text: &str) -> Result<Vec<NameId>>;
}
```

### File 10: src/metadata.rs
```rust
pub struct MetadataStoreWriter { ... }
impl MetadataStoreWriter {
    pub fn new() -> Self;
    pub fn add(&mut self, id: NameId, value: &MetadataValue);
    pub fn save(&self, path: &Path) -> Result<()>;
}

pub struct MetadataStoreReader { ... }
impl MetadataStoreReader {
    pub fn open(path: &Path) -> Result<Self>;
    pub fn get(&self, id: NameId) -> Result<Option<MetadataValue>>;
    pub fn num_entries(&self) -> u32;
}
```

### File 11: src/db.rs
```rust
pub struct Database {
    path: PathBuf,
    config: Config,
    // Build state
    entries: Option<Vec<(String, Option<MetadataValue>)>>,
    // Reader state
    strings: Option<StringStoreReader>,
    ngram: Option<NgramIndexReader>,
    exact: Option<ExactIndexReader>,
    metadata: Option<MetadataStoreReader>,
    num_entries: u32,
}

impl Database {
    pub fn create(path: impl AsRef<Path>) -> Result<Self>;
    pub fn open(path: impl AsRef<Path>) -> Result<Self>;
    pub fn add(&mut self, name: &str, metadata: Option<MetadataValue>) -> Result<NameId>;
    pub fn add_batch(&mut self, items: &[(&str, Option<MetadataValue>)]) -> Result<Vec<NameId>>;
    pub fn save(&mut self) -> Result<()>;
    pub fn search(&self) -> Result<Searcher<'_>>;
    pub fn get_metadata(&self, id: NameId) -> Result<Option<MetadataValue>>;
    pub fn num_entries(&self) -> u32;
}
```

### File 12: src/searcher.rs
```rust
pub struct Searcher<'a> {
    db: &'a Database,
}

impl Searcher<'_> {
    pub fn exact(&self, name: &str) -> Result<Option<Record>>;
    pub fn fuzzy(&self, name: &str, alpha: f64, measure: Measure) -> Result<Vec<SearchResult>>;
    pub fn contains(&self, substring: &str) -> Result<Vec<Record>>;
    pub fn in_text(&self, text: &str) -> Result<Vec<Record>>;
}
```

### File 13: src/lib.rs
Re-exports public API and provides prelude module.

### File 14: src/bin/build.rs
CLI that reads CSV/JSON and builds a database.

### File 15: src/bin/query.rs
CLI interactive shell for querying an existing database.

---

## Testing Plan

### Unit Tests (in each module file)

**ngram.rs tests:**
```rust
#[test]
fn test_trigram_extraction() {
    let ngrams = generate_ngrams("John", 3);
    assert_eq!(ngrams, vec!["Joh", "ohn"]);
}

#[test]
fn test_unicode_ngrams() {
    let ngrams = generate_ngrams("éα", 2);
    assert_eq!(ngrams.len(), 1);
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
```

**store.rs tests:**
```rust
#[test]
fn test_write_read_roundtrip() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("strings.dat");
    let writer = StringStoreWriter::new();
    writer.add("hello");
    writer.add("world");
    writer.save(&path).unwrap();
    let reader = StringStoreReader::open(&path).unwrap();
    assert_eq!(reader.get(0).unwrap(), "hello");
    assert_eq!(reader.get(1).unwrap(), "world");
    assert_eq!(reader.num_strings(), 2);
}

#[test]
fn test_read_invalid_id() {
    // Should return Error::IndexOutOfBounds
}
```

**index.rs tests:**
```rust
#[test]
fn test_index_build_and_lookup() {
    let dir = tempdir().unwrap();
    let mut builder = NgramIndexBuilder::new(3);
    builder.add(0, "hello world");
    builder.add(1, "world peace");
    builder.save(&dir).unwrap();
    let reader = NgramIndexReader::open(&dir).unwrap();
    let hash = hash_ngram("wor");
    let list = reader.lookup(hash).unwrap();
    let ids: Vec<_> = list.iter().collect();
    assert!(ids.contains(&0));
    assert!(ids.contains(&1));
}
```

**simstring.rs tests:**
```rust
#[test]
fn test_exact_match_at_1_0() {
    // With alpha=1.0, only exact matches should return
    let mut db = Database::create(tempdir()).unwrap();
    db.add("hello", None).unwrap();
    db.save().unwrap();
    let results = db.search().unwrap().fuzzy("hello", 1.0, Measure::Cosine).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].record.name, "hello");
}

#[test]
fn test_cosine_similarity() {
    let qty = 5;  // 5 ngrams in query
    let sty = 5;  // 5 ngrams in candidate
    let alpha = 0.8;
    let cos = Cosine;
    let tau = cos.min_match(qty, sty, alpha);
    assert!(tau <= qty && tau >= 0);
    let sim = cos.similarity(4, qty, sty);
    assert!(sim >= alpha);
}
```

**exact.rs tests:**
```rust
#[test]
fn test_exact_roundtrip() {
    let dir = tempdir().unwrap();
    let mut builder = ExactIndexBuilder::new(10);
    builder.add("hello", 0);
    builder.add("world", 1);
    builder.save(&dir).unwrap();
    let reader = ExactIndexReader::open(&dir).unwrap();
    assert_eq!(reader.lookup("hello"), Some(0));
    assert_eq!(reader.lookup("world"), Some(1));
    assert_eq!(reader.lookup("nonexistent"), None);
}
```

### Integration Tests

```rust
#[test]
fn test_full_workflow() {
    let dir = tempdir().unwrap();
    let mut db = Database::create(dir.path()).unwrap();
    db.add("John Smith", Some(json!({"type":"PEP"}))).unwrap();
    db.add("Jane Doe", Some(json!({"type":"SANCTION"}))).unwrap();
    db.add("Acme Corp", None).unwrap();
    db.save().unwrap();
    
    // Reopen
    let db = Database::open(dir.path()).unwrap();
    
    // Exact
    let r = db.search().unwrap().exact("John Smith").unwrap();
    assert!(r.is_some());
    assert_eq!(r.unwrap().name, "John Smith");
    
    // Fuzzy
    let results = db.search().unwrap()
        .fuzzy("Jon Smith", 0.6, Measure::Cosine).unwrap();
    assert!(results.iter().any(|r| r.record.name == "John Smith"));
    
    // Contains
    let results = db.search().unwrap()
        .contains("John").unwrap();
    assert_eq!(results.len(), 1);
    
    // Metadata
    let meta = db.get_metadata(0).unwrap();
    assert!(meta.is_some());
}
```

---

## Performance Benchmarks (optional, for benches/)

```rust
use criterion::{black_box, criterion_group, criterion_main, Criterion};

fn bench_exact_lookup(c: &mut Criterion) {
    let db = build_test_db(1_000_000);
    c.bench_function("exact_lookup_1M", |b| {
        b.iter(|| db.search().unwrap().exact(black_box("some_name_500000")))
    });
}

fn bench_fuzzy_search(c: &mut Criterion) {
    let db = build_test_db(1_000_000);
    c.bench_function("fuzzy_cosine_0.7_1M", |b| {
        b.iter(|| db.search().unwrap()
            .fuzzy(black_box("Jon Smith"), 0.7, Measure::Cosine))
    });
}
```

---

## Future Enhancements (v2, not in scope for v1)

1. **Incremental add to existing DB** — update indices without full rebuild
2. **Multi-threaded build** — parallel ngram extraction and index building
3. **Aho-Corasick for forward contains** — prebuilt automaton for O(n) matching
4. **Suffix array / FM-index for reverse contains** — faster locate
5. **Concurrent readers** — RwLock for read-while-building
6. **Network API** — gRPC or HTTP interface for remote queries
7. **Python bindings** — PyO3 wrapper for Python access
8. **Compression** — LZ4 or zstd for posting lists and metadata
9. **Custom allocator** — mimalloc for slightly better performance
10. **SIMD-optimized CPMerge** — process multiple candidates at once
