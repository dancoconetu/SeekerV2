//! Open-addressing hash table for exact (deterministic) name-lookup.
//!
//! # Design
//!
//! - **Open addressing, linear probing.**  Keys are mapped to slots via
//!   `hash(key) & (capacity - 1)`.  On collision we walk forward one slot
//!   at a time until an empty slot (`u32::MAX` sentinel) is found.
//! - **Fixed, deterministic ahash seeds.**  Both the builder (`ExactIndexBuilder`)
//!   and the reader (`ExactIndexReader`) use identical [`RandomState`] seeds so
//!   that an index built offline produces exactly the same hash values at search
//!   time — essential for memory-mapped, zero-deserialisation reads.
//! - **64‑bit hash fingerprint.**  Each slot stores the upper 32 bits of the
//!   64‑bit ahash value alongside a 32‑bit `NameId`.  The upper hash bits act
//!   as a quick pre-filter before the caller can confirm the match (the full
//!   string is not stored in the index).
//! - **Load factor ≈ 67 %**, capacity rounded up to the next power of two.
//! - **No tombstones.**  Deletion is not supported (append-only index).
//!
//! The on-disk format is:
//!
//! | Offset | Size | Field          |
//! |--------|------|----------------|
//! |  0     | 4    | Magic (`EXT_MAGIC`) |
//! |  4     | 4    | Version             |
//! |  8     | 4    | `num_slots`         |
//! | 12     | 4    | `num_entries`       |
//! | 16     | 4    | `max_probe`         |
//! | 20     | 4    | Reserved            |
//! | 24     | 8    | Reserved seed       |
//! | 32     | ..   | Slot array (`(hash_upper, name_id)` × `num_slots`) |
//!

use std::fs;
use std::io::Write;
use std::path::Path;

use ahash::RandomState;
use byteorder::{WriteBytesExt, ReadBytesExt, LittleEndian};
use memmap2::Mmap;

use crate::error::{Error, Result};
use crate::types::*;

/// Sentinel value indicating an empty slot (no key stored here).
const EMPTY: u32 = u32::MAX;

/// Deterministic ahash seed components (four 64‑bit values).
///
/// Using fixed seeds guarantees that [`ExactIndexBuilder::save`] and
/// [`ExactIndexReader::open`] produce the same hash for the same input,
/// even across process restarts.
const AHASH_K0: u64 = 0x123456789abcdef0;
const AHASH_K1: u64 = 0xfedcba9876543210;
const AHASH_K2: u64 = 0xdeadbeefcafebabe;
const AHASH_K3: u64 = 0xabadcafed00dfeed;

/// Create an [`ahash::RandomState`] with hard-coded deterministic seeds.
///
/// This is used by both the builder (writing) and the reader (reading) so
/// that hash values are reproducible across machines and runs.
fn deterministic_hasher() -> RandomState {
    RandomState::with_seeds(AHASH_K0, AHASH_K1, AHASH_K2, AHASH_K3)
}

/// Builder for an exact-match hash table.
///
/// Collects `(name, NameId)` pairs in memory, then serialises them as an
/// open-addressing hash table to disk (memory-mappable for fast read).
pub struct ExactIndexBuilder {
    entries: Vec<(String, NameId)>,
}

impl ExactIndexBuilder {
    /// Create an empty builder.
    pub fn new() -> Self {
        ExactIndexBuilder {
            entries: Vec::new(),
        }
    }

    /// Insert a single name → ID mapping.
    pub fn add(&mut self, name: &str, id: NameId) {
        self.entries.push((name.to_string(), id));
    }

    /// Insert multiple mappings at once (more efficient than repeated `add`).
    pub fn add_batch(&mut self, items: &[(String, NameId)]) {
        self.entries.extend_from_slice(items);
    }

    /// Number of entries added so far.
    pub fn num_entries(&self) -> u32 {
        self.entries.len() as u32
    }

    /// Write the hash table to `path` as a memory-mappable binary file.
    ///
    /// The table is built with:
    /// - Capacity = next power of two ≥ `num_entries / 0.67`
    /// - Open addressing with linear probing
    /// - Upper 32 bits of the ahash value as the key fingerprint
    ///
    /// Returns an error if the table overflows (probe distance ≥ `num_slots`).
    pub fn save(&self, path: &Path) -> Result<()> {
        let num = self.entries.len() as u32;
        let hasher = deterministic_hasher();

        // Target load factor ~67 % → capacity = ceil(entries / 0.67), then round up to power of two.
        let num_slots = (num as f64 / 0.67).ceil() as u32;
        let num_slots = num_slots.next_power_of_two();

        let mut slots: Vec<(u32, u32)> = vec![(0, EMPTY); num_slots as usize];
        let mut max_probe = 0u32;

        for (name, id) in &self.entries {
            let hash = hasher.hash_one(name.as_bytes());
            let hash_prefix = (hash >> 32) as u32;       // upper 32 bits for quick filtering
            let initial_slot = (hash as u32) & (num_slots - 1);  // power-of-two modulo

            let mut current_slot = initial_slot;
            let mut probe_distance = 0u32;
            loop {
                if slots[current_slot as usize].1 == EMPTY {
                    slots[current_slot as usize] = (hash_prefix, *id);
                    max_probe = max_probe.max(probe_distance);
                    break;
                }
                // Linear probe: walk to next slot (wrap via power-of-two mask).
                current_slot = (current_slot + 1) & (num_slots - 1);
                probe_distance += 1;
                if probe_distance >= num_slots {
                    return Err(Error::Serialize("hash table full".into()));
                }
            }
        }

        let file = fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);

        writer.write_u32::<LittleEndian>(EXT_MAGIC)?;
        writer.write_u32::<LittleEndian>(CURRENT_VERSION)?;
        writer.write_u32::<LittleEndian>(num_slots)?;
        writer.write_u32::<LittleEndian>(num)?;
        writer.write_u32::<LittleEndian>(max_probe)?;
        writer.write_u32::<LittleEndian>(0)?; // reserved
        writer.write_u64::<LittleEndian>(0)?; // reserved seed

        for &(hash_prefix, name_id) in &slots {
            writer.write_u32::<LittleEndian>(hash_prefix)?;
            writer.write_u32::<LittleEndian>(name_id)?;
        }

        writer.flush()?;
        Ok(())
    }
}

/// Memory-mapped reader for an exact-match hash table.
///
/// The file is opened and [`Mmap`]'d once; lookups walk the probe chain
/// comparing hash fingerprints until a match or an empty slot is found.
pub struct ExactIndexReader {
    /// Retained to keep the memory map alive.
    _mmap: Mmap,
    num_slots: u32,
    num_entries: u32,
    /// Maximum probe distance ever recorded (used as a fast upper bound).
    max_probe: u32,
    /// View of the slot array reinterpreted as `(hash_prefix, name_id)` pairs.
    slots: &'static [(u32, u32)],
    hasher: RandomState,
}

/// Extend the lifetime of an [`Mmap`] reference to `'static`.
///
/// # Safety
///
/// The caller must ensure the originating [`Mmap`] is kept alive for the
/// duration of the returned slice's lifetime.  We do this by storing the
/// `Mmap` in [`ExactIndexReader`], guaranteeing it outlives `slots`.
unsafe fn mmap_to_static(mmap: &Mmap) -> &'static [u8] {
    unsafe { std::slice::from_raw_parts(mmap.as_ptr(), mmap.len()) }
}

impl ExactIndexReader {
    /// Open and memory-map an exact index file at `path`.
    ///
    /// Validates the magic number and version header, then reinterprets the
    /// slot region as `&[(u32, u32)]`.
    pub fn open(path: &Path) -> Result<Self> {
        let file = fs::File::open(path)?;
        let mmap = unsafe { Mmap::map(&file)? };
        let buf = unsafe { mmap_to_static(&mmap) };

        // Header is 32 bytes (6× u32 + 1× u64).
        if buf.len() < 32 {
            return Err(Error::Corrupt("exact file too small".into()));
        }

        let magic = (&buf[0..4]).read_u32::<LittleEndian>().unwrap();
        if magic != EXT_MAGIC {
            return Err(Error::Corrupt(format!("bad exact magic: {:#x}", magic)));
        }

        let version = (&buf[4..8]).read_u32::<LittleEndian>().unwrap();
        if version != CURRENT_VERSION {
            return Err(Error::Corrupt(format!("bad exact version: {}", version)));
        }

        let num_slots = (&buf[8..12]).read_u32::<LittleEndian>().unwrap();
        let num_entries = (&buf[12..16]).read_u32::<LittleEndian>().unwrap();
        let max_probe = (&buf[16..20]).read_u32::<LittleEndian>().unwrap();

        // Each slot is a (u32, u32) pair = 8 bytes.
        let slots_size = num_slots as usize * 8;
        if buf.len() < 32 + slots_size {
            return Err(Error::Corrupt("exact slots truncated".into()));
        }

        let slot_bytes = &buf[32..32 + slots_size];
        // SAFETY: the byte layout matches (u32, u32) and the Mmap is held
        // by self, so the memory remains valid for the reader's lifetime.
        let slots: &'static [(u32, u32)] = unsafe {
            std::slice::from_raw_parts(
                slot_bytes.as_ptr() as *const (u32, u32),
                num_slots as usize,
            )
        };

        Ok(ExactIndexReader {
            _mmap: mmap,
            num_slots,
            num_entries,
            max_probe,
            slots,
            hasher: deterministic_hasher(),
        })
    }

    /// Look up `name` and return its associated [`NameId`], or `None`.
    ///
    /// Walks the probe chain starting from `hash(name) & (capacity-1)` until
    /// we either match the hash fingerprint, hit an empty slot (not present),
    /// or exceed `max_probe` (safety bound; in practice we always hit EMPTY
    /// first for a missing key).
    pub fn lookup(&self, name: &str) -> Option<NameId> {
        let hash = self.hasher.hash_one(name.as_bytes());
        let hash_prefix = (hash >> 32) as u32;
        let initial_slot = (hash as u32) & (self.num_slots - 1);

        let mut current_slot = initial_slot;
        for _ in 0..=self.max_probe {
            let slot = &self.slots[current_slot as usize];
            if slot.1 == EMPTY {
                return None;
            }
            if slot.0 == hash_prefix {
                return Some(slot.1);
            }
            current_slot = (current_slot + 1) & (self.num_slots - 1);
        }

        None
    }

    /// Number of entries stored in this exact index.
    pub fn num_entries(&self) -> u32 {
        self.num_entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_exact_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("exact.bin");

        let mut builder = ExactIndexBuilder::new();
        builder.add("hello", 0);
        builder.add("world", 1);
        builder.add("John Smith", 42);
        builder.save(&path).unwrap();

        let reader = ExactIndexReader::open(&path).unwrap();
        assert_eq!(reader.lookup("hello"), Some(0));
        assert_eq!(reader.lookup("world"), Some(1));
        assert_eq!(reader.lookup("John Smith"), Some(42));
        assert_eq!(reader.lookup("nonexistent"), None);
    }

    #[test]
    fn test_empty_table() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("exact.bin");

        let builder = ExactIndexBuilder::new();
        builder.save(&path).unwrap();

        let reader = ExactIndexReader::open(&path).unwrap();
        assert_eq!(reader.num_entries(), 0);
        assert_eq!(reader.lookup("anything"), None);
    }

    #[test]
    fn test_large_batch() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("exact.bin");

        let mut builder = ExactIndexBuilder::new();
        for i in 0..1000 {
            builder.add(&format!("name_{}", i), i);
        }
        builder.save(&path).unwrap();

        let reader = ExactIndexReader::open(&path).unwrap();

        for i in 0..1000 {
            assert_eq!(reader.lookup(&format!("name_{}", i)), Some(i));
        }
    }
}
