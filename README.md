# SeekerV2 — High-Performance Name Screening Database

Fast fuzzy + exact matching against large name lists (sanctions, PEPs, watchlists). Built with Rust, queryable from Python.

## Quick Start

### 1. Build

```bash
cargo build --release
```

### 2. Generate a test database

```bash
# 100k entries (default) — auto-downloads name lists from names.io on first run
cargo run --release --bin generate -- --output names_db_100k

# Custom size
cargo run --release --bin generate -- --output names_db_100k --total 50000

# With existing name files (skips download)
cargo run --release --bin generate ^
    --first-names "%TEMP%\first_names.all.txt" ^
    --last-names "%TEMP%\last_names.all.txt" ^
    --output names_db_100k --total 100000

# 14M entries (production-scale)
cargo run --release --bin generate ^
    --output names_db_14m --total 14000000
```

### 3. Query (command line)

```bash
# Exact
.\target\release\query --db names_db_50k --exact "stevette mctigue"

# Fuzzy
.\target\release\query --db names_db_50k --fuzzy "stevette" --threshold 0.5

# Contains
.\target\release\query --db names_db_50k --contains "mcti"

# In-text
.\target\release\query --db names_db_50k --in-text "Hello stevette mctigue was here"

# Fuzzy in text
.\target\release\query --db names_db_50k --fuzzy-in-text "stevet mctig was here" --threshold 0.5

# Interactive mode
.\target\release\query --db names_db_50k -i
```

### 4. Query (Python)

Build the C API DLL first:

```bash
cargo build --release --features capi
```

Then use from Python:

```python
import sys
sys.path.append(r"python")
import namescreen

ns = namescreen.Database(r"names_db_50k")

# Exact
rec = ns.exact("stevette mctigue")
print(rec["name"] if rec else "not found")

# Fuzzy
for r in ns.fuzzy("stevette", alpha=0.5):
    print(f"{r['score']:.4f}  {r['record']['name']}")

# Contains
for r in ns.contains("mcti"):
    print(r["name"])

# In-text
for r in ns.in_text("Hello stevette mctigue was here"):
    print(r["name"])

# Fuzzy in text
for r in ns.fuzzy_in_text("stevet mctig was here", alpha=0.5):
    print(f"{r['score']:.4f}  {r['record']['name']}")

ns.close()
```

## Search Methods

| Method | Description | Use Case |
|--------|-------------|----------|
| **exact** | Exact string match via hash table (O(1)) | Verifying a known name |
| **fuzzy** | Approximate match via SimString n-gram index | Catching misspellings and variants |
| **contains** | Case-insensitive substring search | Partial name lookup |
| **in-text** | Find any stored name within free text | Document scanning |
| **fuzzy-in-text** | Find near-matches of any phrase in text | Misspelled name spotting in documents |

## Similarity Measures

| Measure | Range | Behavior |
|---------|-------|----------|
| **cosine** | [0, 1] | Good default; balances precision/recall |
| **jaccard** | [0, 1] | Stricter; penalises length differences |
| **dice** | [0, 1] | Between cosine and jaccard |
| **overlap** | [0, 1] | Lenient; ignores candidate length |

## Threshold Guide

| Threshold | Behavior |
|-----------|----------|
| 0.9+ | Almost exact (single char difference) |
| 0.7 | Typical fuzzy match |
| 0.5 | Lenient; catches transpositions |
| 0.3 | Very broad; many false positives |

## Benchmark (50k DB)

Results from the 50k entry database (100 runs each):

```
Query Type                     Count   P50(ms)  P90(ms)  P99(ms)
exact                            100    0.0µs    0.1µs    0.1µs
fuzzy (α=0.5)                   100    0.402    0.538    0.653
contains (len=3)                100    0.364    0.466    0.602
in-text                         100    0.449    0.587    0.676
fuzzy-in-text (α=0.5)           100    2.961    3.341    3.768
```

## Database Files

| File | Contents |
|------|----------|
| `header.bin` | Magic, version, entry count, flags |
| `strings.dat` | Memory-mapped string storage |
| `exact.bin` | Open-addressing hash table |
| `ngram.idx` | Sorted n-gram hash index |
| `ngram.post` | Varint-encoded posting lists |
| `metadata.bin` | JSON blob store with B-tree index |

## Project Structure

```
src/
  lib.rs          — crate root, public API re-exports
  types.rs        — core types (Record, SearchResult, Measure, NameId)
  error.rs        — typed error enum
  ngram.rs        — character-level n-gram extraction & hashing
  store.rs        — memory-mapped string storage
  index.rs        — n-gram inverted index (delta encoding, varint)
  simstring.rs    — SimString fuzzy search with 4 similarity measures
  exact.rs        — open-addressing exact hash table
  contains.rs     — reverse + forward substring search
  metadata.rs     — JSON metadata blob store
  db.rs           — Database and Searcher facades
  capi.rs         — C API for Python bindings (feature = "capi")
  bin/
    query.rs      — CLI query tool (one-shot + interactive)
    generate.rs   — Database generator from name files
    import.rs     — CSV import tool
    bench.rs      — Performance benchmark
python/
  namescreen.py   — Python wrapper using ctypes
tests/
  integration.rs  — End-to-end tests
```
