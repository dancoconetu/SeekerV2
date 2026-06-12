/// Memory-mapped string storage for the name screening database.
///
/// Strings are stored in a compact binary format with a header, index, and data section.
/// The reader uses a read-only memory map for instant loading and thread-safe access.
///
/// # Binary format
///
/// ```text
/// [magic: u32le] [version: u32le] [count: u32le] [data_offset: u32le]
/// [index: (rel_offset: u32le, length: u32le) × count]
/// [string_data: bytes...]
/// ```
///
/// Relative offsets in the index are from the start of the string_data section,
/// making the file safe to memory-map at any base address (position-independent).
use std::fs;
use std::io::{Seek, Write};
use std::path::Path;

use byteorder::{WriteBytesExt, ReadBytesExt, LittleEndian};
use memmap2::Mmap;

use crate::error::{Error, Result};
use crate::types::*;

/// Builder for writing a string store file.
///
/// Collects strings in memory, then writes them out in a compact
/// mmap-friendly binary format via [`save`](StringStoreWriter::save).
/// Strings are stored as raw UTF-8 bytes with an index of (offset, length) pairs.
pub struct StringStoreWriter {
    strings: Vec<String>,
}

impl StringStoreWriter {
    /// Creates an empty string store writer.
    pub fn new() -> Self {
        StringStoreWriter {
            strings: Vec::new(),
        }
    }

    /// Adds a single string and returns its assigned `NameId`.
    ///
    /// IDs are assigned sequentially starting from 0.
    pub fn add(&mut self, s: &str) -> NameId {
        let id = self.strings.len() as NameId;
        self.strings.push(s.to_string());
        id
    }

    /// Adds multiple strings at once, returning their assigned `NameId`s.
    ///
    /// More efficient than calling [`add`](StringStoreWriter::add) in a loop
    /// because it avoids repeated bounds checks on the underlying vector.
    pub fn add_batch(&mut self, strings: &[String]) -> Vec<NameId> {
        let start = self.strings.len() as NameId;
        self.strings.extend_from_slice(strings);
        (start..start + strings.len() as NameId).collect()
    }

    /// Returns the number of strings added so far.
    pub fn num_strings(&self) -> u32 {
        self.strings.len() as u32
    }

    /// Writes the collected strings to `path` in the binary string-store format.
    ///
    /// The file layout is:
    ///
    /// | Offset | Size | Field |
    /// |--------|------|-------|
    /// | 0 | 4 | magic (`STR_MAGIC`) |
    /// | 4 | 4 | version (`CURRENT_VERSION`) |
    /// | 8 | 4 | number of strings |
    /// | 12 | 4 | byte offset where string data section starts |
    /// | 16 | count×8 | index entries: `(relative_offset, length)` pairs |
    /// | data_start | ... | concatenated string bytes |
    ///
    /// Relative offsets in the index are from `data_start`, not from the file start.
    /// This makes the file position-independent: it can be memory-mapped at any address.
    pub fn save(&self, path: &Path) -> Result<()> {
        let file = fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);

        let num = self.strings.len() as u32;

        // ── Header ──────────────────────────────────────────────────────
        writer.write_u32::<LittleEndian>(STR_MAGIC)?;
        writer.write_u32::<LittleEndian>(CURRENT_VERSION)?;
        writer.write_u32::<LittleEndian>(num)?;

        // Reserve space for the data_start field; we'll fill it in later
        // once we know where the string data section actually begins.
        let data_start_field_pos = writer.stream_position()?;
        writer.write_u32::<LittleEndian>(0)?;

        // ── Build in-memory index ───────────────────────────────────────
        // Pre-compute offsets so we can write the index and data in one pass.
        let mut offsets: Vec<u32> = Vec::with_capacity(num as usize);
        let mut lengths: Vec<u32> = Vec::with_capacity(num as usize);
        let mut total_data: u32 = 0;

        for s in &self.strings {
            offsets.push(total_data);
            let len = s.len() as u32;
            lengths.push(len);
            total_data += len;
        }

        // ── Write index: pairs of (relative_offset, length) ─────────────
        // The index sits between the header (16 bytes) and the data section.
        let _index_start = writer.stream_position()? as u32;
        for i in 0..num as usize {
            writer.write_u32::<LittleEndian>(offsets[i])?;
            writer.write_u32::<LittleEndian>(lengths[i])?;
        }

        // ── Write raw string bytes ──────────────────────────────────────
        let data_start = writer.stream_position()? as u32;
        for s in &self.strings {
            writer.write_all(s.as_bytes())?;
        }

        // ── Patch the data_start field ──────────────────────────────────
        // We now know where the data section began, so go back and write it.
        let end_pos = writer.stream_position()?;
        writer.seek(std::io::SeekFrom::Start(data_start_field_pos))?;
        writer.write_u32::<LittleEndian>(data_start)?;
        writer.seek(std::io::SeekFrom::Start(end_pos))?;

        writer.flush()?;
        Ok(())
    }
}

/// Reader for memory-mapped string store files.
///
/// Opens a file written by [`StringStoreWriter`] as a read-only memory map.
/// All string data is accessed through the mmap, so no heap allocation or
/// deserialization is needed at startup.
///
/// # Thread safety
///
/// `StringStoreReader` is `Send` and `Sync` because the underlying mmap is
/// read-only. Multiple threads may call [`get`](StringStoreReader::get) concurrently.
pub struct StringStoreReader {
    /// Kept alive to prevent the mmap from being dropped.
    _mmap: Mmap,
    num_strings: u32,
    /// Pointer into the mmap at the start of the index section.
    index: &'static [u8],
    /// Pointer into the mmap at the start of the string data section.
    data: &'static [u8],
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

impl StringStoreReader {
    /// Opens a string store file and memory-maps it for read access.
    ///
    /// Validates the magic number, version, and structural integrity
    /// of the file header.
    pub fn open(path: &Path) -> Result<Self> {
        let file = fs::File::open(path)?;
        let mmap = unsafe { Mmap::map(&file)? };
        // Extend lifetime to static; the Mmap handle keeps the mapping alive.
        let file_data = unsafe { mmap_to_static(&mmap) };

        // Minimum size: magic(4) + version(4) + count(4) + data_start(4) = 16
        if file_data.len() < 16 {
            return Err(Error::Corrupt("file too small".into()));
        }

        let magic = (&file_data[0..4]).read_u32::<LittleEndian>().unwrap();
        if magic != STR_MAGIC {
            return Err(Error::Corrupt(format!("bad magic: expected {:#x}, got {:#x}", STR_MAGIC, magic)));
        }

        let version = (&file_data[4..8]).read_u32::<LittleEndian>().unwrap();
        if version != CURRENT_VERSION {
            return Err(Error::Corrupt(format!("bad version: {}", version)));
        }

        let num_strings = (&file_data[8..12]).read_u32::<LittleEndian>().unwrap();
        let data_start = (&file_data[12..16]).read_u32::<LittleEndian>().unwrap() as usize;

        if data_start > file_data.len() {
            return Err(Error::Corrupt("data_start out of bounds".into()));
        }

        if num_strings > 0 {
            // Each index entry is 8 bytes: (relative_offset: u32, length: u32)
            let index_size = num_strings as usize * 8;
            let index_end = 16 + index_size;
            if index_end > data_start {
                return Err(Error::Corrupt("index exceeds data_start".into()));
            }

            // Split the mmap into index and data views at compile-known boundaries.
            let index = &file_data[16..index_end];
            let data = &file_data[data_start..];

            Ok(StringStoreReader {
                _mmap: mmap,
                num_strings,
                index,
                data,
            })
        } else {
            Ok(StringStoreReader {
                _mmap: mmap,
                num_strings: 0,
                index: &[],
                data: &[],
            })
        }
    }

    /// Retrieves the string associated with `id`.
    ///
    /// The string is read directly from the memory-mapped buffer and returned
    /// as a `&str` referencing the mmap — no copying or allocation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::IndexOutOfBounds`] if `id` >= `num_strings`.
    /// Returns [`Error::Corrupt`] if the stored string data is invalid UTF-8
    /// or the index points outside the data section.
    pub fn get(&self, id: NameId) -> Result<&str> {
        if id >= self.num_strings {
            return Err(Error::IndexOutOfBounds(id));
        }

        // Locate the index entry: each entry is 8 bytes (rel_offset + length).
        let entry_start_byte = (id as usize) * 8;
        let string_data_offset = (&self.index[entry_start_byte..entry_start_byte + 4])
            .read_u32::<LittleEndian>().unwrap() as usize;
        let len = (&self.index[entry_start_byte + 4..entry_start_byte + 8])
            .read_u32::<LittleEndian>().unwrap() as usize;

        // Bounds check: the offset + length must not exceed the data section.
        if string_data_offset + len > self.data.len() {
            return Err(Error::Corrupt("string data out of bounds".into()));
        }

        let bytes = &self.data[string_data_offset..string_data_offset + len];
        let s = std::str::from_utf8(bytes)
            .map_err(|e| Error::Corrupt(format!("invalid utf-8: {}", e)))?;
        Ok(s)
    }

    /// Returns the total number of strings in the store.
    pub fn num_strings(&self) -> u32 {
        self.num_strings
    }

    /// Returns an iterator over all `(NameId, &str)` entries in the store.
    pub fn entries(&self) -> StringStoreIter<'_> {
        StringStoreIter {
            reader: self,
            pos: 0,
        }
    }
}

/// Iterator over all entries in a [`StringStoreReader`].
///
/// Yields `(NameId, &str)` pairs in sequential ID order.
pub struct StringStoreIter<'a> {
    reader: &'a StringStoreReader,
    pos: u32,
}

impl<'a> Iterator for StringStoreIter<'a> {
    type Item = (NameId, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.reader.num_strings {
            return None;
        }
        let id = self.pos;
        self.pos += 1;
        let s = self.reader.get(id).ok()?;
        Some((id, s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_write_read_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("strings.dat");

        let mut writer = StringStoreWriter::new();
        writer.add("hello");
        writer.add("world");
        writer.add("John Smith");
        writer.save(&path).unwrap();

        let reader = StringStoreReader::open(&path).unwrap();
        assert_eq!(reader.num_strings(), 3);
        assert_eq!(reader.get(0).unwrap(), "hello");
        assert_eq!(reader.get(1).unwrap(), "world");
        assert_eq!(reader.get(2).unwrap(), "John Smith");
    }

    #[test]
    fn test_empty_store() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("strings.dat");

        let writer = StringStoreWriter::new();
        writer.save(&path).unwrap();

        let reader = StringStoreReader::open(&path).unwrap();
        assert_eq!(reader.num_strings(), 0);
    }

    #[test]
    fn test_invalid_id() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("strings.dat");

        let mut writer = StringStoreWriter::new();
        writer.add("test");
        writer.save(&path).unwrap();

        let reader = StringStoreReader::open(&path).unwrap();
        assert!(reader.get(0).is_ok());
        assert!(reader.get(1).is_err());
    }

    #[test]
    fn test_unicode() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("strings.dat");

        let mut writer = StringStoreWriter::new();
        writer.add("café");
        writer.add("日本語");
        writer.save(&path).unwrap();

        let reader = StringStoreReader::open(&path).unwrap();
        assert_eq!(reader.get(0).unwrap(), "café");
        assert_eq!(reader.get(1).unwrap(), "日本語");
    }
}
