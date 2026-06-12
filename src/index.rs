/// N-gram index for fuzzy string matching (SimString-style).
///
/// Maps n-gram hashes to posting lists of `NameId`s that contain that n-gram.
/// Posting lists are sorted, delta-encoded, and varint-compressed for space efficiency.
///
/// # Binary format
///
/// ## Index file (.idx)
///
/// | Offset | Size | Field |
/// |--------|------|-------|
/// | 0 | 4 | magic (`NGR_MAGIC`) |
/// | 4 | 4 | version (`CURRENT_VERSION`) |
/// | 8 | 4 | number of unique n-grams |
/// | 12 | 4 | n-gram size (e.g. 3 for trigrams) |
/// | 16 | 8 | total posting entries across all n-grams |
/// | 24 | count×16 | index entries: `(hash: u64, post_offset: u32, post_count: u32)` |
///
/// ## Postings file (.post)
///
/// Concatenated, varint-encoded posting lists (one per n-gram, in hash order):
///
/// ```text
/// [first_id: varint_u32] [delta: varint_u32] [delta: varint_u32] ...
/// ```
///
/// # Why delta encoding + varint
///
/// Name IDs within a posting list are sorted ascending and usually clustered
/// (e.g. 100, 101, 102 → deltas: 100, 1, 1). Varint encoding uses only
/// 1 byte for values < 128, making common small deltas extremely compact.
/// This reduces the posting file size by ~4× compared to raw u32 storage.
///
/// # Lookup strategy
///
/// The index entries are sorted by hash, allowing binary search to locate
/// a posting list without an in-memory hash table. This keeps the index
/// file small at the cost of O(log n) lookup per n-gram.
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use byteorder::{WriteBytesExt, ReadBytesExt, LittleEndian};
use memmap2::Mmap;

use crate::error::{Error, Result};
use crate::ngram;
use crate::types::*;

/// Builder for constructing and serializing an n-gram index.
///
/// Collects n-gram → posting list associations in memory, then writes
/// them to a pair of files (.idx + .post) in a compact format.
pub struct NgramIndexBuilder {
    ngram_size: u32,
    /// Maps n-gram hash → list of `NameId`s containing that n-gram.
    postings: HashMap<u64, Vec<NameId>>,
}

impl NgramIndexBuilder {
    /// Creates a new builder for n-grams of the given size.
    ///
    /// `ngram_size` should match the value used at query time (e.g. 3 for trigrams).
    pub fn new(ngram_size: u32) -> Self {
        NgramIndexBuilder {
            ngram_size,
            postings: HashMap::new(),
        }
    }

    /// Associates `id` with every n-gram extracted from `s`.
    ///
    /// The same `id` may be added multiple times (e.g. across different strings);
    /// duplicates are deduplicated during [`save`](NgramIndexBuilder::save).
    pub fn add(&mut self, id: NameId, s: &str) {
        let hashes = ngram::generate_ngram_hashes(s, self.ngram_size as usize);
        for hash in hashes {
            self.postings.entry(hash).or_default().push(id);
        }
    }

    /// Adds multiple `(NameId, string)` entries at once.
    pub fn add_batch(&mut self, entries: &[(NameId, &str)]) {
        for &(id, s) in entries {
            self.add(id, s);
        }
    }

    /// Returns the n-gram size used for indexing.
    pub fn ngram_size(&self) -> u32 {
        self.ngram_size
    }

    /// Returns the total number of `(ngram, NameId)` associations.
    ///
    /// This is the sum of all posting list lengths.
    pub fn total_postings(&self) -> u64 {
        self.postings.values().map(|posting_list| posting_list.len() as u64).sum()
    }

    /// Returns the number of unique n-grams in the index.
    pub fn num_ngrams(&self) -> u32 {
        self.postings.len() as u32
    }

    /// Serializes the index to `idx_path` and posting lists to `post_path`.
    ///
    /// Posting lists are sorted, deduplicated, delta-encoded, and varint-compressed.
    /// Index entries are written sorted by hash to enable binary search at query time.
    pub fn save(&self, idx_path: &Path, post_path: &Path) -> Result<()> {
        // Collect entries into a sortable vec; we need sorted-by-hash for binary search.
        let mut entries: Vec<(u64, Vec<NameId>)> = self.postings.iter()
            .map(|(hash, ids)| (*hash, ids.clone()))
            .collect();

        // Each posting list must be sorted ascending and deduplicated
        // before delta encoding, since varint delta assumes sorted input.
        for (_, list) in &mut entries {
            list.sort_unstable();
            list.dedup();
        }
        entries.sort_by_key(|(hash, _)| *hash);

        // ── Serialize posting lists (delta-encoded + varint) ───────────
        let mut post_data: Vec<u8> = Vec::new();
        let mut idx_entries: Vec<(u64, u32, u32)> = Vec::with_capacity(entries.len());

        for (hash, list) in &entries {
            let post_offset = post_data.len() as u32;
            let post_count = list.len() as u32;

            // Delta encoding: store first ID as-is, then store differences.
            // Since IDs are sorted ascending, most deltas are tiny (often 1).
            if let Some(first) = list.first() {
                write_varint_u32(&mut post_data, *first)?;
                let mut prev = *first;
                for &id in &list[1..] {
                    let delta = id - prev;
                    write_varint_u32(&mut post_data, delta)?;
                    prev = id;
                }
            }

            idx_entries.push((*hash, post_offset, post_count));
        }

        // ── Write index file ───────────────────────────────────────────
        let idx_file = fs::File::create(idx_path)?;
        let mut idx_writer = std::io::BufWriter::new(idx_file);

        idx_writer.write_u32::<LittleEndian>(NGR_MAGIC)?;
        idx_writer.write_u32::<LittleEndian>(CURRENT_VERSION)?;
        idx_writer.write_u32::<LittleEndian>(idx_entries.len() as u32)?;
        idx_writer.write_u32::<LittleEndian>(self.ngram_size)?;
        idx_writer.write_u64::<LittleEndian>(self.total_postings())?;

        for &(hash, offset, count) in &idx_entries {
            idx_writer.write_u64::<LittleEndian>(hash)?;
            idx_writer.write_u32::<LittleEndian>(offset)?;
            idx_writer.write_u32::<LittleEndian>(count)?;
        }
        idx_writer.flush()?;

        // ── Write posting lists file ───────────────────────────────────
        fs::write(post_path, &post_data)?;

        Ok(())
    }
}

/// Writes a u32 in unsigned LEB128 (varint) format.
///
/// Uses 1–5 bytes depending on the magnitude. Values < 128 use only 1 byte.
fn write_varint_u32<W: Write>(writer: &mut W, mut value: u32) -> Result<()> {
    loop {
        if value < 128 {
            // High bit clear = final byte.
            writer.write_all(&[value as u8])?;
            break;
        } else {
            // High bit set = more bytes follow; stash the low 7 bits.
            writer.write_all(&[(value & 0x7F) as u8 | 0x80])?;
            value >>= 7;
        }
    }
    Ok(())
}

/// Reads a varint-encoded u32 from `data` starting at `pos`.
///
/// Advances `pos` past the consumed bytes. Returns `None` if the data
/// is truncated or the varint exceeds 5 bytes (overflow > 28-bit shift).
fn read_varint_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0;
    loop {
        if *pos >= data.len() {
            return None;
        }
        let byte = data[*pos];
        *pos += 1;
        result |= ((byte & 0x7F) as u32) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        // Prevent shift overflow: max 5 bytes × 7 bits = 35 bits, but we use u32 (max 28+7).
        if shift > 28 {
            return None;
        }
    }
}

/// A decoded posting list backed by a varint-encoded byte slice.
///
/// Created by [`NgramIndexReader::lookup`] and provides iteration
/// and membership testing without allocating.
pub struct PostingList<'a> {
    /// Varint-encoded, delta-compressed posting data.
    data: &'a [u8],
    /// Number of entries in this posting list.
    count: u32,
}

impl<'a> PostingList<'a> {
    fn new(data: &'a [u8], count: u32) -> Self {
        PostingList { data, count }
    }

    /// Returns the number of `NameId`s in this posting list.
    pub fn len(&self) -> u32 {
        self.count
    }

    /// Returns an iterator over the decoded `NameId`s in this posting list.
    pub fn iter(&self) -> PostingIter<'a> {
        PostingIter {
            data: self.data,
            pos: 0,
            remaining: self.count,
            current: 0,
        }
    }

    /// Checks whether `target` is in this posting list without decoding
    /// the entire list.
    ///
    /// Exploits the sorted nature of the list: stops early if the
    /// decoded value exceeds `target`.
    pub fn contains(&self, target: NameId) -> bool {
        let mut pos = 0usize;
        let mut current = 0u32;
        let mut remaining = self.count;

        // Decode deltas in order, accumulating until we pass the target.
        // Sequential scan is required because delta encoding prevents
        // random access — each value depends on the previous one.
        while remaining > 0 && pos < self.data.len() {
            match read_varint_u32(self.data, &mut pos) {
                Some(delta) => {
                    current += delta;
                    if current == target {
                        return true;
                    }
                    // Since the list is sorted, we can bail early
                    // once the accumulated ID exceeds the target.
                    if current > target {
                        return false;
                    }
                    remaining -= 1;
                }
                None => return false,
            }
        }
        false
    }
}

/// Iterator over decoded `NameId`s in a [`PostingList`].
///
/// Decodes varint deltas on the fly, reconstructing the original IDs.
pub struct PostingIter<'a> {
    data: &'a [u8],
    pos: usize,
    remaining: u32,
    /// Accumulated current ID (reconstructed from deltas).
    current: u32,
}

impl<'a> Iterator for PostingIter<'a> {
    type Item = NameId;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let delta = read_varint_u32(self.data, &mut self.pos)?;
        self.current += delta;
        self.remaining -= 1;
        Some(self.current)
    }
}

/// Reader for a serialized n-gram index backed by memory-mapped files.
///
/// Opens `.idx` and `.post` files via `mmap` for zero-copy access.
/// Lookups use binary search over the sorted hash index entries.
///
/// # Thread safety
///
/// Read-only mmaps are `Send + Sync`, so `NgramIndexReader` can be shared
/// across threads without synchronization.
pub struct NgramIndexReader {
    _idx_mmap: Mmap,
    _post_mmap: Mmap,
    num_ngrams: u32,
    ngram_size: u32,
    /// Pointer into the idx mmap at the start of the sorted entry array.
    entries: &'static [u8],
    /// Pointer into the post mmap at the start of the posting data.
    post_data: &'static [u8],
}

/// Reinterpret an `Mmap` reference as a `&'static [u8]` slice.
///
/// # Safety
///
/// The caller must ensure the mmap outlives all references derived from
/// the returned slice. This is guaranteed by keeping the `Mmap` alongside
/// the derived references in the owning struct.
unsafe fn mmap_to_static(mmap: &Mmap) -> &'static [u8] {
    unsafe { std::slice::from_raw_parts(mmap.as_ptr(), mmap.len()) }
}

impl NgramIndexReader {
    /// Opens `.idx` and `.post` files and memory-maps them for read access.
    ///
    /// Validates the magic number, version, and structural integrity.
    pub fn open(idx_path: &Path, post_path: &Path) -> Result<Self> {
        let idx_file = fs::File::open(idx_path)?;
        let post_file = fs::File::open(post_path)?;

        let idx_mmap = unsafe { Mmap::map(&idx_file)? };
        let post_mmap = unsafe { Mmap::map(&post_file)? };

        let idx_data = unsafe { mmap_to_static(&idx_mmap) };
        let post_data = unsafe { mmap_to_static(&post_mmap) };

        // Minimum size: magic(4) + version(4) + count(4) + ngram_size(4) + total_postings(8) = 24
        if idx_data.len() < 24 {
            return Err(Error::Corrupt("ngram idx file too small".into()));
        }

        let magic = (&idx_data[0..4]).read_u32::<LittleEndian>().unwrap();
        if magic != NGR_MAGIC {
            return Err(Error::Corrupt(format!("bad ngram magic: {:#x}", magic)));
        }

        let version = (&idx_data[4..8]).read_u32::<LittleEndian>().unwrap();
        if version != CURRENT_VERSION {
            return Err(Error::Corrupt(format!("bad ngram version: {}", version)));
        }

        let num_ngrams = (&idx_data[8..12]).read_u32::<LittleEndian>().unwrap();
        let ngram_size = (&idx_data[12..16]).read_u32::<LittleEndian>().unwrap();
        let _total_postings = (&idx_data[16..24]).read_u64::<LittleEndian>().unwrap();

        // Each index entry is 16 bytes: hash(8) + post_offset(4) + post_count(4)
        let entry_size = num_ngrams as usize * 16;
        if idx_data.len() < 24 + entry_size {
            return Err(Error::Corrupt("ngram idx truncated".into()));
        }

        let entries = &idx_data[24..24 + entry_size];

        Ok(NgramIndexReader {
            _idx_mmap: idx_mmap,
            _post_mmap: post_mmap,
            num_ngrams,
            ngram_size,
            entries,
            post_data,
        })
    }

    /// Looks up the posting list for a given n-gram hash.
    ///
    /// Uses binary search over the sorted hash entries in the index file.
    /// Returns `None` if the hash is not present.
    pub fn lookup(&self, ngram_hash: u64) -> Option<PostingList<'_>> {
        let idx = self.binary_search(ngram_hash)?;
        let entry_offset = Self::entry_offset(idx);
        // We already validated the hash matches via binary_search; skip re-reading it.
        let _hash = (&self.entries[entry_offset..entry_offset + 8])
            .read_u64::<LittleEndian>().unwrap();
        let post_offset = (&self.entries[entry_offset + 8..entry_offset + 12])
            .read_u32::<LittleEndian>().unwrap() as usize;
        let post_count = (&self.entries[entry_offset + 12..entry_offset + 16])
            .read_u32::<LittleEndian>().unwrap();

        // Guard against a corrupt post_offset that exceeds the posting file.
        if post_offset > self.post_data.len() {
            return None;
        }

        Some(PostingList::new(&self.post_data[post_offset..], post_count))
    }

    /// Looks up multiple n-gram hashes in a single call.
    ///
    /// Returns a `Vec` of results parallel to the input slice.
    pub fn lookup_many(&self, hashes: &[u64]) -> Vec<Option<PostingList<'_>>> {
        hashes.iter().map(|hash| self.lookup(*hash)).collect()
    }

    /// Returns the n-gram size this index was built with.
    pub fn ngram_size(&self) -> u32 {
        self.ngram_size
    }

    /// Returns the number of unique n-grams in the index.
    pub fn num_ngrams(&self) -> u32 {
        self.num_ngrams
    }

    /// Returns the byte offset of the index entry at position `idx`.
    ///
    /// Each entry is 16 bytes: hash(8) + post_offset(4) + post_count(4).
    fn entry_offset(idx: u32) -> usize {
        idx as usize * 16
    }

    /// Binary searches the sorted hash entries for `target`.
    ///
    /// Returns the index of the matching entry, or `None` if not found.
    /// Entries are stored in ascending hash order in the index file.
    fn binary_search(&self, target: u64) -> Option<u32> {
        let mut low = 0i32;
        let mut high = self.num_ngrams as i32 - 1;

        while low <= high {
            let mid = (low + high) / 2;
            let offset = Self::entry_offset(mid as u32);
            let hash = (&self.entries[offset..offset + 8])
                .read_u64::<LittleEndian>().unwrap();
            if hash == target {
                return Some(mid as u32);
            } else if hash < target {
                low = mid + 1;
            } else {
                high = mid - 1;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_build_and_lookup() {
        let dir = tempdir().unwrap();
        let idx_path = dir.path().join("ngram.idx");
        let post_path = dir.path().join("ngram.post");

        let mut builder = NgramIndexBuilder::new(3);
        builder.add(0, "hello world");
        builder.add(1, "world peace");
        builder.save(&idx_path, &post_path).unwrap();

        let reader = NgramIndexReader::open(&idx_path, &post_path).unwrap();
        assert_eq!(reader.ngram_size(), 3);
        assert!(reader.num_ngrams() > 0);

        let hashes = ngram::generate_ngram_hashes("hello", 3);
        for h in &hashes {
            if let Some(list) = reader.lookup(*h) {
                let ids: Vec<NameId> = list.iter().collect();
                assert!(ids.contains(&0), "expected id 0 in posting list for hash {}", h);
            }
        }
    }

    #[test]
    fn test_posting_contains() {
        let dir = tempdir().unwrap();
        let idx_path = dir.path().join("ngram.idx");
        let post_path = dir.path().join("ngram.post");

        let mut builder = NgramIndexBuilder::new(3);
        builder.add(0, "alpha");
        builder.add(1, "beta");
        builder.add(5, "gamma");
        builder.save(&idx_path, &post_path).unwrap();

        let reader = NgramIndexReader::open(&idx_path, &post_path).unwrap();
        let hashes = ngram::generate_ngram_hashes("alpha", 3);
        for h in hashes {
            if let Some(list) = reader.lookup(h) {
                assert!(list.contains(0));
                assert!(!list.contains(2));
            }
        }
    }

    #[test]
    fn test_empty_index() {
        let dir = tempdir().unwrap();
        let idx_path = dir.path().join("ngram.idx");
        let post_path = dir.path().join("ngram.post");

        let builder = NgramIndexBuilder::new(3);
        builder.save(&idx_path, &post_path).unwrap();

        let reader = NgramIndexReader::open(&idx_path, &post_path).unwrap();
        assert_eq!(reader.num_ngrams(), 0);
    }

    #[test]
    fn test_varint_roundtrip() {
        let mut data = Vec::new();
        write_varint_u32(&mut data, 0).unwrap();
        write_varint_u32(&mut data, 127).unwrap();
        write_varint_u32(&mut data, 128).unwrap();
        write_varint_u32(&mut data, 16383).unwrap();
        write_varint_u32(&mut data, 16384).unwrap();
        write_varint_u32(&mut data, 2097151).unwrap();
        write_varint_u32(&mut data, 2097152).unwrap();
        write_varint_u32(&mut data, 268435455).unwrap();
        write_varint_u32(&mut data, 268435456).unwrap();

        let mut pos = 0;
        assert_eq!(read_varint_u32(&data, &mut pos), Some(0));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(127));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(128));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(16383));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(16384));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(2097151));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(2097152));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(268435455));
        assert_eq!(read_varint_u32(&data, &mut pos), Some(268435456));
    }
}
