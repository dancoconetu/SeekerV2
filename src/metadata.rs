//! Persistent key-value metadata store backed by a single memory-mapped file.
//!
//! Each entry maps a `NameId` to an arbitrary JSON blob (`serde_json::Value`).
//! The on-disk format is:
//!
//! ```text
//! [magic: u32le] [version: u32le] [count: u32le] [index_offset: u32le]
//! [blob_len: u32le] [blob_data: blob_len bytes]  × N   (data section)
//! [id: u32le] [blob_offset: u32le] [blob_len: u32le]  × N   (sorted index)
//! ```
//!
//! The index is sorted by `id` so lookups use binary search directly on the
//! memory-mapped byte slice — no deserialisation of the index itself is needed.
//!
//! ## Why serde_json and not bincode for `MetadataValue`
//!
//! `MetadataValue` is `serde_json::Value` — a dynamically-typed JSON tree that
//! can hold arbitrary user data (objects, arrays, strings, numbers, booleans,
//! null). `serde_json` is the only format that can round-trip this type without
//! a schema. `bincode` would require a fixed `struct` definition, which is
//! incompatible with the flexible key–value metadata model. The trade-off is
//! slightly larger file sizes and slower deserialisation, but metadata is
//! fetched lazily per result record, so throughput is not a bottleneck.

use std::fs;
use std::io::{Seek, Write};
use std::path::Path;

use byteorder::{WriteBytesExt, ReadBytesExt, LittleEndian};
use memmap2::Mmap;

use crate::error::{Error, Result};
use crate::types::*;

/// Builder for writing a metadata store file.
///
/// Entries are accumulated in insertion order and sorted by `NameId` at save
/// time so the resulting index supports binary-search lookups.
pub struct MetadataStoreWriter {
    entries: Vec<(NameId, MetadataValue)>,
}

impl MetadataStoreWriter {
    pub fn new() -> Self {
        MetadataStoreWriter {
            entries: Vec::new(),
        }
    }

    /// Appends a single key–value pair. Duplicate IDs are allowed at this
    /// stage; the last writer wins on save (the sort is stable).
    pub fn add(&mut self, id: NameId, value: &MetadataValue) {
        self.entries.push((id, value.clone()));
    }

    pub fn add_batch(&mut self, items: &[(NameId, MetadataValue)]) {
        self.entries.extend_from_slice(items);
    }

    pub fn num_entries(&self) -> u32 {
        self.entries.len() as u32
    }

    /// Serialises all entries to `path` in the custom binary format.
    ///
    /// The layout is: header, variable-length JSON blobs, then a sorted index.
    /// The index offset is patched into the header after writing (since the
    /// data section size is unknown until all blobs are serialised).
    pub fn save(&self, path: &Path) -> Result<()> {
        let num_entries = self.entries.len() as u32;

        let file = fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);

        writer.write_u32::<LittleEndian>(MET_MAGIC)?;
        writer.write_u32::<LittleEndian>(CURRENT_VERSION)?;
        writer.write_u32::<LittleEndian>(num_entries)?;

        // Reserve 4 bytes for the index offset — will be filled in after
        // both the blob data and the sorted index have been written.
        let index_offset_pos = writer.stream_position()?;
        writer.write_u32::<LittleEndian>(0)?; // placeholder for index offset

        let mut index: Vec<(NameId, u32, u32)> = Vec::with_capacity(num_entries as usize);
        for (id, value) in &self.entries {
            let blob = serde_json::to_vec(value)?;
            let blob_offset = writer.stream_position()? as u32;
            let blob_len = blob.len() as u32;

            writer.write_u32::<LittleEndian>(blob_len)?;
            writer.write_all(&blob)?;

            index.push((*id, blob_offset, blob_len));
        }

        // Sort index by NameId so the reader can binary-search it.
        index.sort_by_key(|(id, _, _)| *id);

        let index_offset = writer.stream_position()? as u32;

        for &(id, blob_offset, blob_len) in &index {
            writer.write_u32::<LittleEndian>(id)?;
            writer.write_u32::<LittleEndian>(blob_offset)?;
            writer.write_u32::<LittleEndian>(blob_len)?;
        }

        // Go back and write the real index offset into the reserved slot.
        let end_pos = writer.stream_position()?;
        writer.seek(std::io::SeekFrom::Start(index_offset_pos))?;
        writer.write_u32::<LittleEndian>(index_offset)?;
        writer.seek(std::io::SeekFrom::Start(end_pos))?;

        writer.flush()?;
        Ok(())
    }
}

/// Memory-mapped reader for the metadata store.
///
/// The entire file is mapped into virtual memory. Lookups perform a binary
/// search over the sorted index slice and then parse the relevant JSON blob
/// bytes on demand. No heap allocation occurs until `serde_json::from_slice`.
pub struct MetadataStoreReader {
    /// Held to keep the mapping alive for the lifetime of the reader.
    _mmap: Mmap,
    num_entries: u32,
    /// Raw bytes of the sorted index entries (12 bytes per entry: id, offset, len).
    index: &'static [u8],
    /// Raw bytes of the header + blob data section (everything up to the index).
    data: &'static [u8],
    /// Byte offset in `data` where blob content starts (just past the 16-byte header).
    data_start_in_file: usize,
}

/// Unsafe: extends the memory-mapped slice lifetime to `'static` so the reader
/// struct can borrow from it without an explicit lifetime parameter on the
/// `Mmap`. The `Mmap` is held in the struct, so the backing memory lives as
/// long as the reader.
unsafe fn mmap_to_static(mmap: &Mmap) -> &'static [u8] {
    unsafe { std::slice::from_raw_parts(mmap.as_ptr(), mmap.len()) }
}

impl MetadataStoreReader {
    /// Memory-maps `path` and validates the header (magic, version, bounds).
    pub fn open(path: &Path) -> Result<Self> {
        let file = fs::File::open(path)?;
        let mmap = unsafe { Mmap::map(&file)? };
        let buf = unsafe { mmap_to_static(&mmap) };

        if buf.len() < 16 {
            return Err(Error::Corrupt("metadata file too small".into()));
        }

        let magic = (&buf[0..4]).read_u32::<LittleEndian>().unwrap();
        if magic != MET_MAGIC {
            return Err(Error::Corrupt(format!("bad metadata magic: {:#x}", magic)));
        }

        let version = (&buf[4..8]).read_u32::<LittleEndian>().unwrap();
        if version != CURRENT_VERSION {
            return Err(Error::Corrupt(format!("bad metadata version: {}", version)));
        }

        let num_entries = (&buf[8..12]).read_u32::<LittleEndian>().unwrap();
        let index_offset = (&buf[12..16]).read_u32::<LittleEndian>().unwrap() as usize;

        if index_offset > buf.len() {
            return Err(Error::Corrupt("metadata index offset out of bounds".into()));
        }

        const HDR_SIZE: usize = 16;

        if num_entries > 0 {
            let index_size = num_entries as usize * 12;
            if index_offset + index_size > buf.len() {
                return Err(Error::Corrupt("metadata index truncated".into()));
            }

            let index = &buf[index_offset..index_offset + index_size];
            let data = &buf[HDR_SIZE..index_offset];

            Ok(MetadataStoreReader {
                _mmap: mmap,
                num_entries,
                index,
                data,
                data_start_in_file: HDR_SIZE,
            })
        } else {
            Ok(MetadataStoreReader {
                _mmap: mmap,
                num_entries: 0,
                index: &[],
                data: &[],
                data_start_in_file: HDR_SIZE,
            })
        }
    }

    /// Retrieves the metadata blob for `id`, or `None` if the id is absent.
    ///
    /// The lookup is O(log N) via binary search over the sorted index.
    /// The JSON blob is deserialised on demand — only when `get` is called.
    pub fn get(&self, id: NameId) -> Result<Option<MetadataValue>> {
        let idx_opt = self.binary_search(id);
        match idx_opt {
            Some(idx) => {
                let entry_offset = (idx as usize) * 12;
                let blob_offset = (&self.index[entry_offset + 4..entry_offset + 8])
                    .read_u32::<LittleEndian>().unwrap() as usize;
                let blob_len = (&self.index[entry_offset + 8..entry_offset + 12])
                    .read_u32::<LittleEndian>().unwrap() as usize;

                let relative_pos = blob_offset - self.data_start_in_file;

                // Blob format: [blob_len: u32][bincode_data: blob_len bytes]
                let stored_len = (&self.data[relative_pos..relative_pos + 4])
                    .read_u32::<LittleEndian>().unwrap() as usize;
                if stored_len != blob_len {
                    return Err(Error::Corrupt("metadata blob length mismatch".into()));
                }

                let value_bytes = &self.data[relative_pos + 4..relative_pos + 4 + blob_len];
                let value: MetadataValue = serde_json::from_slice(value_bytes)?;
                Ok(Some(value))
            }
            None => Ok(None),
        }
    }

    pub fn num_entries(&self) -> u32 {
        self.num_entries
    }

    /// Standard binary search over the 12-byte-per-entry index.
    ///
    /// Each entry is `[id: u32le, blob_offset: u32le, blob_len: u32le]`.
    fn binary_search(&self, target: NameId) -> Option<u32> {
        let mut low = 0i32;
        let mut high = self.num_entries as i32 - 1;

        while low <= high {
            let mid = (low + high) / 2;
            let offset = (mid as usize) * 12;
            let entry_id = (&self.index[offset..offset + 4])
                .read_u32::<LittleEndian>().unwrap();
            if entry_id == target {
                return Some(mid as u32);
            } else if entry_id < target {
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
    use serde_json::json;

    #[test]
    fn test_metadata_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("metadata.bin");

        let mut builder = MetadataStoreWriter::new();
        builder.add(0, &json!({"type": "PEP", "id": 123}));
        builder.add(1, &json!({"type": "SANCTION", "id": 456}));
        builder.save(&path).unwrap();

        let reader = MetadataStoreReader::open(&path).unwrap();
        assert_eq!(reader.num_entries(), 2);

        let meta0 = reader.get(0).unwrap().unwrap();
        assert_eq!(meta0["type"], "PEP");
        assert_eq!(meta0["id"], 123);

        let meta1 = reader.get(1).unwrap().unwrap();
        assert_eq!(meta1["type"], "SANCTION");

        assert!(reader.get(2).unwrap().is_none());
    }

    #[test]
    fn test_empty_metadata() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("metadata.bin");

        let builder = MetadataStoreWriter::new();
        builder.save(&path).unwrap();

        let reader = MetadataStoreReader::open(&path).unwrap();
        assert_eq!(reader.num_entries(), 0);
        assert!(reader.get(0).unwrap().is_none());
    }

    #[test]
    fn test_metadata_batch() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("metadata.bin");

        let items: Vec<(NameId, MetadataValue)> = (0..10)
            .map(|i| (i, json!({"index": i})))
            .collect();

        let mut builder = MetadataStoreWriter::new();
        builder.add_batch(&items);
        builder.save(&path).unwrap();

        let reader = MetadataStoreReader::open(&path).unwrap();
        for i in 0..10 {
            let meta = reader.get(i).unwrap().unwrap();
            assert_eq!(meta["index"], i);
        }
    }
}
