//! Compact index of one volume.
//!
//! It has two forms. While the MFT is scanned it is a plain mutable
//! structure, about `name + 8 + 3` bytes per entry:
//! - `arena`: names (UTF-8) back to back, in 256 KiB chunks;
//! - `entries`: one packed `u64` per item (offset, parent, length, folder
//!   flag), in chunks of 16 Ki entries;
//! - `map`: MFT record index -> entry index, 3 bytes per record.
//!
//! [`VolumeIndex::shrink_to_fit`] then packs it into an immutable blob (see
//! `base.rs`: each name once, a record bitmap instead of the map) mapped from
//! a private file, so it costs no private memory. Later changes go to a small
//! overlay with the same mutable structures (a hash map instead of the dense
//! map), plus one bit per superseded blob entry. When the overlay grows too
//! big it is merged into a new blob.
//!
//! Chunks never move once allocated, so growing the index never reallocates
//! and copies a big buffer.
//!
//! Parents are stored as MFT records (entry numbers in the blob), so records
//! can arrive in any order during the scan. Full paths are rebuilt by walking
//! parents, only for the handful of results that are shown.
//!
//! An entry is named by a `usize` handle: 0 is the root, then the entries of
//! the blob, then the slots of the mutable structures.
//!
//! Folders the user excluded are dropped from the index itself (see
//! [`VolumeIndex::exclude`]), so they cost no memory and no search time.
//!
//! Limits per volume: 256 MiB of names while scanning, 32 Mi MFT records,
//! 16 Mi entries. Items beyond them are skipped.

pub(crate) mod base;
pub(crate) mod cache;

use std::collections::HashMap;

use parking_lot::{RwLock, RwLockUpgradableReadGuard};

use crate::usn::{REASON_FILE_DELETE, REASON_RENAME_NEW_NAME, REASON_RENAME_OLD_NAME, UsnRecord};
use base::{Base, Parent};

/// MFT record of the root folder on every NTFS volume.
pub const ROOT_RECORD: u32 = 5;
/// Guard against parent cycles in corrupt data.
const MAX_DEPTH: usize = 512;

pub const ARENA_SHIFT: u32 = 18;
const ARENA_CHUNK: usize = 1 << ARENA_SHIFT;
pub const ENTRY_SHIFT: u32 = 14;
const ENTRY_CHUNK: usize = 1 << ENTRY_SHIFT;

const OFF_BITS: u32 = 28;
const PARENT_BITS: u32 = 25;
const LEN_BITS: u32 = 10;
const OFF_MASK: u64 = (1 << OFF_BITS) - 1;
const PARENT_MASK: u64 = (1 << PARENT_BITS) - 1;
const LEN_MASK: u64 = (1 << LEN_BITS) - 1;
const DIR_BIT: u64 = 1 << 63;
const MAX_ARENA: usize = 1 << OFF_BITS;
/// Highest MFT record number we can store.
const MAX_RECORD: u64 = PARENT_MASK;
/// Longest name in bytes (NTFS allows 255 UTF-16 units = 765 UTF-8 bytes).
const MAX_NAME: usize = LEN_MASK as usize;
/// Map slot value meaning "not indexed"; also bounds the entry count.
const NO_ENTRY: u32 = (1 << 24) - 1;
/// The overlay is merged into a new blob once it has this many slots, or
/// 1/64 of the blob if that is more.
const REBASE_SLOTS: usize = 32 * 1024;

/// One file or folder, packed in 8 bytes:
/// bits 0..28 name offset, 28..53 parent MFT record, 53..63 name length,
/// 63 folder flag. A length of 0 marks a deleted slot (tombstone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Entry(u64);

impl Entry {
    fn new(off: usize, parent: u32, len: usize, dir: bool) -> Entry {
        Entry(
            (off as u64 & OFF_MASK)
                | (parent as u64 & PARENT_MASK) << OFF_BITS
                | (len as u64 & LEN_MASK) << (OFF_BITS + PARENT_BITS)
                | if dir { DIR_BIT } else { 0 },
        )
    }
    #[inline]
    pub fn off(self) -> usize {
        (self.0 & OFF_MASK) as usize
    }
    #[inline]
    pub fn parent(self) -> u32 {
        (self.0 >> OFF_BITS & PARENT_MASK) as u32
    }
    #[inline]
    pub fn name_len(self) -> usize {
        (self.0 >> (OFF_BITS + PARENT_BITS) & LEN_MASK) as usize
    }
    /// Offset just past the name.
    #[cfg(test)]
    #[inline]
    pub fn end(self) -> usize {
        self.off() + self.name_len()
    }
    #[inline]
    pub fn is_dir(self) -> bool {
        self.0 & DIR_BIT != 0
    }
    #[inline]
    pub fn is_deleted(self) -> bool {
        self.name_len() == 0
    }
    fn tombstoned(self) -> Entry {
        Entry(self.0 & !(LEN_MASK << (OFF_BITS + PARENT_BITS)))
    }
}

/// Names in fixed-capacity chunks; a name never straddles two chunks.
/// Offsets are global: `chunk << ARENA_SHIFT | position`.
#[derive(Debug, Default)]
struct Arena {
    chunks: Vec<Vec<u8>>,
}

impl Arena {
    fn push(&mut self, name: &[u8]) -> Option<usize> {
        let fits = self
            .chunks
            .last()
            .is_some_and(|c| c.len() + name.len() <= ARENA_CHUNK);
        if !fits {
            if (self.chunks.len() + 1) * ARENA_CHUNK > MAX_ARENA {
                return None;
            }
            self.chunks.push(Vec::with_capacity(ARENA_CHUNK));
        }
        let c = self.chunks.len() - 1;
        let last = &mut self.chunks[c];
        if last.capacity() < last.len() + name.len() {
            // The last chunk was shrunk after the scan: grow it once to full size.
            last.reserve_exact(ARENA_CHUNK - last.len());
        }
        let off = c << ARENA_SHIFT | last.len();
        last.extend_from_slice(name);
        Some(off)
    }

    #[inline]
    fn get(&self, off: usize, len: usize) -> &[u8] {
        let pos = off & (ARENA_CHUNK - 1);
        &self.chunks[off >> ARENA_SHIFT][pos..pos + len]
    }

    fn get_mut(&mut self, off: usize, len: usize) -> &mut [u8] {
        let pos = off & (ARENA_CHUNK - 1);
        &mut self.chunks[off >> ARENA_SHIFT][pos..pos + len]
    }

    fn len_bytes(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum()
    }

    fn cap_bytes(&self) -> usize {
        self.chunks.iter().map(Vec::capacity).sum::<usize>()
            + self.chunks.capacity() * size_of::<Vec<u8>>()
    }

    fn shrink_to_fit(&mut self) {
        if let Some(last) = self.chunks.last_mut() {
            last.shrink_to_fit();
        }
        self.chunks.shrink_to_fit();
    }
}

/// Entries in fixed-capacity chunks of `ENTRY_CHUNK`.
#[derive(Debug, Default)]
struct Entries {
    chunks: Vec<Vec<Entry>>,
    len: usize,
}

impl Entries {
    fn push(&mut self, e: Entry) -> Option<usize> {
        if self.len >= NO_ENTRY as usize {
            return None;
        }
        if self.chunks.last().is_none_or(|c| c.len() == ENTRY_CHUNK) {
            self.chunks.push(Vec::with_capacity(ENTRY_CHUNK));
        }
        let last = self.chunks.last_mut()?;
        if last.capacity() == last.len() {
            last.reserve_exact(ENTRY_CHUNK - last.len());
        }
        last.push(e);
        self.len += 1;
        Some(self.len - 1)
    }

    #[inline]
    fn get(&self, i: usize) -> Entry {
        self.chunks[i >> ENTRY_SHIFT][i & (ENTRY_CHUNK - 1)]
    }

    fn set(&mut self, i: usize, e: Entry) {
        self.chunks[i >> ENTRY_SHIFT][i & (ENTRY_CHUNK - 1)] = e;
    }

    fn truncate(&mut self, n: usize) {
        self.chunks.truncate(n.div_ceil(ENTRY_CHUNK));
        if let Some(last) = self.chunks.last_mut() {
            last.truncate(n - (n - 1) / ENTRY_CHUNK * ENTRY_CHUNK);
        }
        self.len = n;
    }

    fn cap(&self) -> usize {
        self.chunks.iter().map(Vec::capacity).sum()
    }

    fn shrink_to_fit(&mut self) {
        if let Some(last) = self.chunks.last_mut() {
            last.shrink_to_fit();
        }
        self.chunks.shrink_to_fit();
    }
}

/// MFT record -> entry slot.
#[derive(Debug)]
enum RecordMap {
    /// 3 bytes per record (little-endian u24), while scanning.
    Dense(Vec<u8>),
    /// Only the records of the overlay.
    Sparse(HashMap<u32, u32>),
}

impl Default for RecordMap {
    fn default() -> Self {
        RecordMap::Dense(Vec::new())
    }
}

impl RecordMap {
    /// Records covered by the dense form.
    fn len(&self) -> usize {
        match self {
            RecordMap::Dense(b) => b.len() / 3,
            RecordMap::Sparse(_) => 0,
        }
    }

    #[inline]
    fn get(&self, record: usize) -> Option<usize> {
        match self {
            RecordMap::Dense(bytes) => {
                let b = bytes.get(record * 3..record * 3 + 3)?;
                let v = u32::from_le_bytes([b[0], b[1], b[2], 0]);
                (v != NO_ENTRY).then_some(v as usize)
            }
            RecordMap::Sparse(m) => m.get(&(record as u32)).map(|&v| v as usize),
        }
    }

    fn set(&mut self, record: usize, entry: u32) {
        match self {
            RecordMap::Dense(bytes) => {
                let need = (record + 1) * 3;
                if need > bytes.len() {
                    if need > bytes.capacity() {
                        // Grow by 1/16 at least, not by doubling.
                        let target = need.max(bytes.len() + bytes.len() / 16);
                        bytes.reserve_exact(target - bytes.len());
                    }
                    bytes.resize(need, 0xFF);
                }
                bytes[record * 3..need].copy_from_slice(&entry.to_le_bytes()[..3]);
            }
            RecordMap::Sparse(m) if entry == NO_ENTRY => {
                m.remove(&(record as u32));
            }
            RecordMap::Sparse(m) => {
                m.insert(record as u32, entry);
            }
        }
    }

    /// Point every slot to `remap[slot]`, after the entries moved.
    fn remap(&mut self, remap: &[u32]) {
        match self {
            RecordMap::Dense(_) => {
                for r in 0..self.len() {
                    if let Some(i) = self.get(r) {
                        self.set(r, remap[i]);
                    }
                }
            }
            RecordMap::Sparse(m) => {
                for v in m.values_mut() {
                    *v = remap[*v as usize];
                }
            }
        }
    }
}

/// Index of one volume.
///
/// Invariant of the mutable form: entries appear in the arena in entry order
/// (offsets never decrease with the entry index), so compaction can free the
/// old chunks as it goes. New entries and renames that need more room are
/// therefore appended (the old slot becomes a tombstone) instead of reusing
/// freed slots.
#[derive(Debug)]
pub struct VolumeIndex {
    arena: Arena,
    entries: Entries,
    map: RecordMap,
    /// Live files and folders, blob and mutable entries together.
    live: u32,
    dead_entries: u32,
    dead_bytes: usize,
    /// The packed entries, after [`VolumeIndex::shrink_to_fit`]. The fields
    /// above then hold only what changed since (slot 0 is still the root).
    base: Option<Box<Base>>,
    /// Superseded blob entries, one bit each; empty until the first one.
    gone: Vec<u64>,
    gone_count: u32,
    gone_bytes: usize,
    /// Highest MFT record ever indexed.
    max_record: u32,
    /// Excluded paths of this volume; empty until [`VolumeIndex::exclude`].
    excludes: Vec<Exclusion>,
}

/// One excluded path: lowercase, `\`-separated, no trailing `\`.
#[derive(Debug)]
struct Exclusion {
    prefix: String,
    /// Last component of `prefix` (the name to look for).
    name: String,
}

/// A set of bits, 1 bit per entry (scratch space of [`VolumeIndex::exclude`]).
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)])
    }
    fn get(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 != 0
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
}

/// Does `name` (UTF-8 bytes) lowercase to `lower`?
fn lowers_to(name: &[u8], lower: &str) -> bool {
    if lower.is_ascii() {
        // A non-ASCII name could only match through exotic case folds (the
        // Kelvin sign); not worth a Unicode lowercase of every name.
        name.eq_ignore_ascii_case(lower.as_bytes())
    } else {
        !name.is_ascii()
            && String::from_utf8_lossy(name)
                .chars()
                .flat_map(char::to_lowercase)
                .eq(lower.chars())
    }
}

impl VolumeIndex {
    /// New index whose root folder is called `root` (e.g. `"C:"`).
    #[cfg(test)]
    pub fn new(root: &str) -> Self {
        Self::with_capacity(root, 0)
    }

    /// Like [`VolumeIndex::new`], sizing the record map for `records` MFT
    /// records up front (no reallocation during the scan).
    pub fn with_capacity(root: &str, records: usize) -> Self {
        let mut idx = VolumeIndex {
            arena: Arena::default(),
            entries: Entries::default(),
            map: RecordMap::Dense(Vec::with_capacity(records.min(MAX_RECORD as usize + 1) * 3)),
            live: 0,
            dead_entries: 0,
            dead_bytes: 0,
            excludes: Vec::new(),
            base: None,
            gone: Vec::new(),
            gone_count: 0,
            gone_bytes: 0,
            max_record: ROOT_RECORD,
        };
        let off = idx.arena.push(root.as_bytes()).unwrap_or(0);
        idx.entries
            .push(Entry::new(off, ROOT_RECORD, root.len(), true));
        idx.map.set(ROOT_RECORD as usize, 0);
        idx
    }

    /// Files and folders indexed (root excluded).
    pub fn len(&self) -> usize {
        self.live as usize
    }

    /// Private heap bytes held (sum of capacities). Cheap: it only adds up
    /// capacities. The mapped blob is file-backed and not counted.
    pub fn approx_bytes(&self) -> usize {
        self.memory().total_bytes()
    }

    /// Per-component memory figures. Lengths describe the whole index,
    /// capacities the private memory.
    pub fn memory(&self) -> crate::IndexMemory {
        let mut m = crate::IndexMemory {
            live: self.live as u64,
            tombstones: self.dead_entries as u64,
            arena_len_bytes: self.arena.len_bytes(),
            arena_cap_bytes: self.arena.cap_bytes(),
            arena_dead_bytes: self.dead_bytes,
            entries_len: self.base_len() + self.entries.len,
            entries_cap: self.entries.cap()
                + self.entries.chunks.capacity() * size_of::<Vec<Entry>>() / size_of::<Entry>(),
            entry_size: size_of::<Entry>(),
            map_len: self.map.len(),
            map_cap: 0,
            map_slot_size: 3,
            // A high-water mark: no need to walk looking for the last one.
            max_record: u64::from(self.max_record),
            mft_records: 0,
        };
        match &self.map {
            RecordMap::Dense(b) => m.map_cap = b.capacity() / 3,
            RecordMap::Sparse(map) => {
                // Here "map" is every other private byte, counted one by one.
                m.map_len = self.max_record as usize + 1;
                m.map_slot_size = 1;
                m.map_cap = map.capacity() * (size_of::<(u32, u32)>() + 1)
                    + self.gone.capacity() * size_of::<u64>()
                    + self.base.as_ref().map_or(0, |b| b.heap_bytes());
            }
        }
        if let Some(b) = &self.base {
            m.arena_len_bytes += b.entry_name_bytes() as usize - self.gone_bytes;
        }
        m
    }

    /// Call once after the initial scan: packs the index into its compact,
    /// file-backed form. Later calls only release spare capacity.
    pub fn shrink_to_fit(&mut self) {
        if self.base.is_none() {
            self.seal();
        } else {
            self.arena.shrink_to_fit();
            self.entries.shrink_to_fit();
        }
    }

    pub fn root_name(&self) -> &str {
        std::str::from_utf8(self.slot_name(self.entries.get(0))).unwrap_or("")
    }

    /// Path of the root folder, e.g. `C:\` or `/home/me/`.
    pub fn root_path(&self) -> String {
        let mut p = String::new();
        self.full_path(0, &mut p);
        p
    }

    /// Number of blob entries (0 before [`VolumeIndex::shrink_to_fit`]).
    #[inline]
    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |b| b.len())
    }

    /// Handles in use: `0..slots()`, tombstones included.
    pub fn slots(&self) -> usize {
        self.base_len() + self.entries.len
    }

    /// The packed part, if any: its entry `i` has handle `i + 1`.
    pub fn base(&self) -> Option<&Base> {
        self.base.as_deref()
    }

    /// Was blob entry `i` deleted or replaced since the blob was built?
    #[inline]
    pub fn is_gone(&self, i: usize) -> bool {
        self.gone
            .get(i / 64)
            .is_some_and(|w| w >> (i % 64) & 1 != 0)
    }

    /// Mutable entries, in chunks; chunk `c` starts at slot
    /// `c << ENTRY_SHIFT`. Slot 0 is the root.
    pub fn loose_chunks(&self) -> &[Vec<Entry>] {
        &self.entries.chunks
    }

    /// `record -> slot` of the entries changed since the index was packed;
    /// `None` if it never was (then [`VolumeIndex::loose_chunks`] is all).
    pub fn overlay(&self) -> Option<&HashMap<u32, u32>> {
        match &self.map {
            RecordMap::Sparse(m) => Some(m),
            RecordMap::Dense(_) => None,
        }
    }

    /// Handle of mutable slot `slot`.
    #[inline]
    pub fn loose_handle(&self, slot: usize) -> usize {
        if slot == 0 { 0 } else { self.base_len() + slot }
    }

    /// Name of a mutable entry.
    #[inline]
    pub fn slot_name(&self, e: Entry) -> &[u8] {
        self.arena.get(e.off(), e.name_len())
    }

    /// The blob entry of handle `h`, if it is one.
    #[inline]
    fn base_entry(&self, h: usize) -> Option<(&Base, usize)> {
        let base = self.base.as_deref()?;
        (h >= 1 && h <= base.len()).then(|| (base, h - 1))
    }

    /// The mutable entry of a handle that is not in the blob.
    #[inline]
    fn loose(&self, h: usize) -> Entry {
        self.entries
            .get(if h == 0 { 0 } else { h - self.base_len() })
    }

    /// MFT record of the parent of blob entry `i`.
    fn base_parent_record(&self, base: &Base, i: usize) -> u32 {
        match base.parent(i) {
            Parent::Root => ROOT_RECORD,
            Parent::Entry(p) => base.record_of(p),
            Parent::Orphan(r) => r,
        }
    }

    /// The entry of handle `h`. Its name offset is meaningless.
    #[cfg(test)]
    pub fn entry(&self, h: usize) -> Entry {
        match self.base_entry(h) {
            Some((b, i)) => {
                let len = b.name(b.name_id(i)).len();
                let e = Entry::new(0, self.base_parent_record(b, i), len, b.is_dir(i));
                if self.is_gone(i) { e.tombstoned() } else { e }
            }
            None => self.loose(h),
        }
    }

    #[inline]
    pub fn is_dir(&self, h: usize) -> bool {
        match self.base_entry(h) {
            Some((b, i)) => b.is_dir(i),
            None => self.loose(h).is_dir(),
        }
    }

    #[inline]
    pub fn name_bytes(&self, h: usize) -> &[u8] {
        match self.base_entry(h) {
            Some((b, i)) => b.name(b.name_id(i)),
            None => self.slot_name(self.loose(h)),
        }
    }

    pub fn name(&self, h: usize) -> &str {
        std::str::from_utf8(self.name_bytes(h)).unwrap_or("")
    }

    /// Handle of the parent of a live entry other than the root; `None` if it
    /// is not indexed.
    fn parent_handle(&self, h: usize) -> Option<usize> {
        match self.base_entry(h) {
            Some((b, i)) => match b.parent(i) {
                Parent::Root => Some(0),
                Parent::Entry(p) if !self.is_gone(p) => Some(p + 1),
                // The folder was replaced: look for its current entry.
                Parent::Entry(p) => self.lookup(u64::from(b.record_of(p))),
                Parent::Orphan(r) => self.lookup(u64::from(r)),
            },
            None => self.lookup(u64::from(self.loose(h).parent())),
        }
    }

    fn is_live(&self, h: usize) -> bool {
        match self.base_entry(h) {
            Some((_, i)) => !self.is_gone(i),
            None => !self.loose(h).is_deleted(),
        }
    }

    /// Handle of the entry of an MFT record, if indexed.
    pub fn lookup(&self, record: u64) -> Option<usize> {
        let r = usize::try_from(record).ok()?;
        if let Some(slot) = self.map.get(r) {
            return Some(self.loose_handle(slot));
        }
        let base = self.base.as_ref()?;
        if record == u64::from(ROOT_RECORD) {
            return Some(0);
        }
        base.rank(r).filter(|&i| !self.is_gone(i)).map(|i| i + 1)
    }

    /// The live blob entry of `record`.
    fn base_record(&self, record: u32) -> Option<usize> {
        let i = self.base.as_ref()?.rank(record as usize)?;
        (!self.is_gone(i)).then_some(i)
    }

    /// Mark blob entry `i` deleted or replaced.
    fn supersede(&mut self, i: usize) {
        let Some(base) = &self.base else { return };
        if self.gone.is_empty() {
            self.gone = vec![0; base.len().div_ceil(64)];
        }
        self.gone[i / 64] |= 1 << (i % 64);
        self.gone_count += 1;
        self.gone_bytes += base.name(base.name_id(i)).len();
    }

    /// Append a new entry (and its name) at the end.
    fn push(&mut self, record: u32, parent: u32, name: &str, dir: bool) -> bool {
        if self.entries.len >= NO_ENTRY as usize {
            return false;
        }
        let Some(off) = self.arena.push(name.as_bytes()) else {
            return false;
        };
        let Some(i) = self.entries.push(Entry::new(off, parent, name.len(), dir)) else {
            return false;
        };
        self.map.set(record as usize, i as u32);
        self.max_record = self.max_record.max(record);
        true
    }

    fn tombstone(&mut self, i: usize) {
        let e = self.entries.get(i);
        self.dead_bytes += e.name_len();
        self.dead_entries += 1;
        self.entries.set(i, e.tombstoned());
    }

    /// Insert or update a file. Returns `true` if the index changed.
    pub fn upsert(&mut self, record: u64, parent: u64, name: &str, is_dir: bool) -> bool {
        if record > MAX_RECORD || parent > MAX_RECORD || name.is_empty() {
            return false;
        }
        let (record, parent) = (record as u32, parent as u32);
        if record == ROOT_RECORD {
            return false;
        }
        let name = truncate_utf8(name, MAX_NAME);
        let Some(i) = self.map.get(record as usize) else {
            if let Some(i) = self.base_record(record) {
                return self.replace(i, record, parent, name, is_dir);
            }
            if self.push(record, parent, name, is_dir) {
                self.live += 1;
                // New files grow the overlay too.
                self.maybe_compact();
                return true;
            }
            eprintln!("lince-source-files: index full, entry skipped");
            return false;
        };
        let e = self.entries.get(i);
        let same_name = self.slot_name(e) == name.as_bytes();
        if same_name && e.parent() == parent && e.is_dir() == is_dir {
            return false;
        }
        if name.len() <= e.name_len() {
            // Fits in place: arena order is preserved.
            self.arena
                .get_mut(e.off(), name.len())
                .copy_from_slice(name.as_bytes());
            self.dead_bytes += e.name_len() - name.len();
            self.entries
                .set(i, Entry::new(e.off(), parent, name.len(), is_dir));
        } else {
            self.tombstone(i);
            if !self.push(record, parent, name, is_dir) {
                self.map.set(record as usize, NO_ENTRY);
                self.live -= 1;
            }
        }
        self.maybe_compact();
        true
    }

    /// Update a record that lives in the blob: supersede it if it changed.
    fn replace(&mut self, i: usize, record: u32, parent: u32, name: &str, dir: bool) -> bool {
        let Some(b) = &self.base else { return false };
        if b.name(b.name_id(i)) == name.as_bytes()
            && b.is_dir(i) == dir
            && self.base_parent_record(b, i) == parent
        {
            return false;
        }
        self.supersede(i);
        if !self.push(record, parent, name, dir) {
            self.live -= 1;
        }
        self.maybe_compact();
        true
    }

    /// Remove a file (tombstones its entry). Returns `true` if it was indexed.
    pub fn remove(&mut self, record: u64) -> bool {
        if record == ROOT_RECORD as u64 {
            return false;
        }
        let Ok(record) = u32::try_from(record) else {
            return false;
        };
        if let Some(i) = self.map.get(record as usize) {
            self.tombstone(i);
            self.map.set(record as usize, NO_ENTRY);
        } else if let Some(i) = self.base_record(record) {
            self.supersede(i);
        } else {
            return false;
        }
        self.live -= 1;
        self.maybe_compact();
        true
    }

    /// Leave out of the index everything at or below `prefixes` (this
    /// volume's paths, lowercase with `\`, no trailing `\`, as
    /// [`crate::search::volume_excludes`] returns them), and remember them so
    /// that journal records inside them are ignored from now on. Call it once
    /// after the initial scan, which cannot skip them while it runs: a record
    /// may arrive before its parent. Returns how many entries were dropped.
    pub fn exclude(&mut self, prefixes: &[String]) -> usize {
        self.set_excludes(prefixes);
        if self.excludes.is_empty() {
            return 0;
        }
        if self.base.is_none() {
            return self.exclude_loose();
        }
        // Already packed: unpack only if some name could be excluded.
        if !self.may_exclude_something() {
            return 0;
        }
        self.unseal();
        let removed = self.exclude_loose();
        self.seal();
        removed
    }

    fn may_exclude_something(&self) -> bool {
        let root = self.root_name().to_lowercase();
        self.excludes.iter().any(|ex| {
            // Only the distinct names, and for an ASCII name only those of
            // its length. A name no entry uses any more costs one unpacking.
            let packed = self.base.as_ref().is_some_and(|b| {
                b.groups()
                    .iter()
                    .filter(|g| !ex.name.is_ascii() || g.len == ex.name.len())
                    .any(|g| {
                        b.group_names(g)
                            .chunks_exact(g.len)
                            .any(|n| lowers_to(n, &ex.name))
                    })
            });
            ex.prefix == root
                || packed
                || self
                    .entries
                    .chunks
                    .iter()
                    .flatten()
                    .any(|&e| !e.is_deleted() && lowers_to(self.slot_name(e), &ex.name))
        })
    }

    /// [`VolumeIndex::exclude`] on the mutable form.
    fn exclude_loose(&mut self) -> usize {
        let n = self.entries.len;
        let mut known = Bits::new(n);
        let mut bad = Bits::new(n);

        // Entries whose full path is one of the prefixes. One pass over the
        // names; paths are only built for the few that match by name.
        let root_lower = self.root_name().to_lowercase();
        let mut path = String::new();
        let mut found = false;
        if self.excludes.iter().any(|ex| ex.prefix == root_lower) {
            known.set(0);
            bad.set(0); // the whole volume
            found = true;
        }
        for i in 1..n {
            let e = self.entries.get(i);
            if e.is_deleted() {
                continue;
            }
            let name = self.slot_name(e);
            for ex in &self.excludes {
                if lowers_to(name, &ex.name)
                    && self.full_path(i, &mut path)
                    && path.to_lowercase() == ex.prefix
                {
                    known.set(i);
                    bad.set(i);
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return 0;
        }

        // Excluded = has an excluded ancestor. `known` memoizes the answer for
        // every entry on the walked chain, so each entry is visited about once.
        let mut chain: Vec<usize> = Vec::new();
        for r in 0..self.map.len() {
            let Some(i) = self.map.get(r) else { continue };
            if i == 0 {
                continue;
            }
            chain.clear();
            let mut cur = i;
            let verdict = loop {
                if known.get(cur) {
                    break bad.get(cur);
                }
                let e = self.entries.get(cur);
                // The root is its own parent; deleted slots and very long or
                // cyclic chains are broken data: not ours to judge.
                if cur == 0 || e.is_deleted() || chain.len() >= MAX_DEPTH {
                    break false;
                }
                chain.push(cur);
                match self.lookup(e.parent() as u64) {
                    Some(p) => cur = p,
                    None => break false,
                }
            };
            for &c in &chain {
                known.set(c);
                if verdict {
                    bad.set(c);
                }
            }
        }

        // Only now remove: parents must stay reachable while judging children.
        let mut removed = 0usize;
        for r in 0..self.map.len() {
            let Some(i) = self.map.get(r) else { continue };
            if i != 0 && bad.get(i) {
                self.tombstone(i);
                self.map.set(r, NO_ENTRY);
                self.live -= 1;
                removed += 1;
            }
        }
        if removed > 0 {
            self.compact_loose();
        }
        removed
    }

    /// Remember `prefixes` (see [`VolumeIndex::exclude`]) so that journal
    /// records inside them are ignored, without touching the entries: for an
    /// index loaded from a snapshot that was saved with these same excludes.
    pub fn set_excludes(&mut self, prefixes: &[String]) {
        self.excludes = prefixes
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| Exclusion {
                prefix: p.clone(),
                name: p.rsplit(['\\', '/']).next().unwrap_or(p).to_string(),
            })
            .collect();
    }

    /// Is a record with this parent and name inside an excluded path? Only
    /// meaningful after [`VolumeIndex::exclude`].
    fn is_excluded_record(&self, parent: u64, name: &str) -> bool {
        if self.excludes.is_empty() {
            return false;
        }
        // The parent is gone from the index: it was excluded (or lost), and so
        // is everything created below it.
        let Some(p) = self.lookup(parent) else {
            return true;
        };
        let mut path = String::new();
        self.excludes.iter().any(|ex| {
            lowers_to(name.as_bytes(), &ex.name)
                && self.full_path(p, &mut path)
                && format!("{}{}{name}", path.trim_end_matches(self.sep()), self.sep())
                    .to_lowercase()
                    == ex.prefix
        })
    }

    /// Apply one journal record. Returns `true` if the index changed.
    pub fn apply(&mut self, rec: &UsnRecord<'_>, name_buf: &mut String) -> bool {
        if rec.reason & REASON_FILE_DELETE != 0 {
            return self.remove(rec.record);
        }
        if rec.reason & REASON_RENAME_OLD_NAME != 0 && rec.reason & REASON_RENAME_NEW_NAME == 0 {
            // The matching RENAME_NEW_NAME record carries the final state.
            return false;
        }
        rec.name_into(name_buf);
        if self.is_excluded_record(rec.parent, name_buf) {
            // New inside an excluded folder, or moved into one.
            return self.remove(rec.record);
        }
        self.upsert(rec.record, rec.parent, name_buf, rec.is_dir())
    }

    /// Compact once a quarter of the arena or of the entries is garbage, and
    /// merge the overlay into the blob once it is big.
    fn maybe_compact(&mut self) {
        let base = self.base_len();
        if self.base.is_some() {
            let dead = self.dead_entries as usize;
            if self.overlay_exceeds(REBASE_SLOTS.max(base / 64), REBASE_SLOTS.max(base / 4)) {
                self.rebase();
                return;
            }
            // Temporary files come and go: their slots must not pile up (nor
            // force a merge).
            if dead > REBASE_SLOTS / 4 && dead > self.entries.len / 2 {
                self.compact_loose();
                return;
            }
        }
        let bytes = self.dead_bytes > (1 << 20) && self.dead_bytes > self.arena.len_bytes() / 4;
        let slots =
            self.dead_entries > (1 << 16) && self.dead_entries as usize > self.entries.len / 4;
        if bytes || slots {
            self.compact_loose();
        }
    }

    /// More than `slots` live overlay entries, or `gone` superseded ones?
    fn overlay_exceeds(&self, slots: usize, gone: usize) -> bool {
        self.entries.len - self.dead_entries as usize > slots || self.gone_count as usize > gone
    }

    /// Time for [`merge_overlay`]: at 3/4 of what makes `maybe_compact` merge
    /// on the spot, so that with small batches it never has to.
    fn merge_due(&self) -> bool {
        let base = self.base_len();
        self.base.is_some()
            && self.overlay_exceeds(
                REBASE_SLOTS.max(base / 64) / 4 * 3,
                REBASE_SLOTS.max(base / 4) / 4 * 3,
            )
    }

    /// Drop all garbage: merge the overlay into a new blob if there is one.
    #[cfg(test)]
    pub fn compact(&mut self) {
        if self.base.is_some() {
            self.rebase();
        } else {
            self.compact_loose();
        }
    }

    /// Drop tombstones and garbage bytes, keeping arena order. Names are
    /// copied into a fresh arena while old chunks are freed as soon as they
    /// have been read, so the extra memory is about one chunk.
    fn compact_loose(&mut self) {
        let old_len = self.entries.len;
        let mut old = std::mem::take(&mut self.arena);
        // Old entry index -> new entry index, to fix the record map.
        let mut remap = vec![NO_ENTRY; old_len];
        let mut freed = 0usize;
        let mut w = 0usize;
        for (i, slot) in remap.iter_mut().enumerate() {
            let e = self.entries.get(i);
            if i != 0 && e.is_deleted() {
                continue;
            }
            let chunk = e.off() >> ARENA_SHIFT;
            while freed < chunk {
                old.chunks[freed] = Vec::new();
                freed += 1;
            }
            // Cannot fail: the live names fitted before and take no more room now.
            let off = self.arena.push(old.get(e.off(), e.name_len())).unwrap_or(0);
            self.entries
                .set(w, Entry::new(off, e.parent(), e.name_len(), e.is_dir()));
            *slot = w as u32;
            w += 1;
        }
        drop(old);
        self.entries.truncate(w);
        self.map.remap(&remap);
        drop(remap);
        self.arena.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.dead_bytes = 0;
        self.dead_entries = 0;
    }

    /// Pack the mutable form into a blob and start an empty overlay.
    fn seal(&mut self) {
        let sealer = Sealer::new(self);
        let base = base::build(&sealer);
        drop(sealer);
        self.start_overlay(base);
    }

    /// Merge blob and overlay into a new blob.
    fn rebase(&mut self) {
        let base = self.merged();
        self.start_overlay(base);
    }

    /// Blob and overlay as one new blob. The slow part of a merge.
    fn merged(&self) -> Base {
        base::build(&Merger::new(self))
    }

    /// Replace everything but the root by `base`. Returns what it replaced:
    /// freeing it takes a while, so do it without the index locked.
    fn start_overlay(&mut self, base: Base) -> impl Sized + use<> {
        let root = self.root_name().to_string();
        let old = (
            std::mem::take(&mut self.arena),
            std::mem::take(&mut self.entries),
            std::mem::replace(&mut self.map, RecordMap::Sparse(HashMap::new())),
            std::mem::take(&mut self.gone),
            self.base.replace(Box::new(base)),
        );
        // Exactly sized: the full chunks are reserved on the first change.
        self.arena.chunks.push(root.as_bytes().to_vec());
        self.entries
            .chunks
            .push(vec![Entry::new(0, ROOT_RECORD, root.len(), true)]);
        self.entries.len = 1;
        self.dead_entries = 0;
        self.dead_bytes = 0;
        self.gone_count = 0;
        self.gone_bytes = 0;
        old
    }

    /// `(record, slot)` of every live mutable entry but the root, by record.
    fn loose_by_record(&self) -> Vec<(u32, u32)> {
        let RecordMap::Sparse(map) = &self.map else {
            return Vec::new();
        };
        let mut v: Vec<(u32, u32)> = map.iter().map(|(&r, &s)| (r, s)).collect();
        v.sort_unstable();
        v
    }

    /// Go back to the mutable form.
    fn unseal(&mut self) {
        let mut out = VolumeIndex::with_capacity(self.root_name(), self.max_record as usize + 1);
        let loose = self.loose_by_record();
        self.for_each_merged(&loose, &mut |record, from| {
            let (h, parent) = match from {
                Ok((b, i)) => (i + 1, self.base_parent_record(b, i)),
                Err(slot) => (self.loose_handle(slot), self.entries.get(slot).parent()),
            };
            out.upsert(
                u64::from(record),
                u64::from(parent),
                self.name(h),
                self.is_dir(h),
            );
        });
        out.excludes = std::mem::take(&mut self.excludes);
        out.max_record = out.max_record.max(self.max_record);
        *self = out;
    }

    /// Every live entry but the root in record order: a blob entry
    /// (`Ok((blob, index))`) or a mutable one (`Err(slot)`).
    fn for_each_merged<'a>(
        &'a self,
        loose: &[(u32, u32)],
        f: &mut dyn FnMut(u32, Result<(&'a Base, usize), usize>),
    ) {
        let mut next = loose.iter().copied().peekable();
        if let Some(b) = self.base.as_deref() {
            let mut i = 0usize;
            for w in 0..b.words() {
                let mut word = b.word(w);
                while word != 0 {
                    let record = (w * 64) as u32 + word.trailing_zeros();
                    word &= word - 1;
                    while let Some((r, slot)) = next.next_if(|&(r, _)| r < record) {
                        f(r, Err(slot as usize));
                    }
                    if !self.is_gone(i) {
                        f(record, Ok((b, i)));
                    }
                    i += 1;
                }
            }
        }
        for (r, slot) in next {
            f(r, Err(slot as usize));
        }
    }

    /// `(record, parent record, name, folder)` of every entry, by record.
    #[cfg(test)]
    pub fn logical(&self) -> Vec<(u32, u32, String, bool)> {
        (0..=self.max_record)
            .filter(|&r| r != ROOT_RECORD)
            .filter_map(|r| {
                let h = self.lookup(u64::from(r))?;
                let parent = self.entry(h).parent();
                Some((r, parent, self.name(h).to_string(), self.is_dir(h)))
            })
            .collect()
    }

    /// Check the arena-order invariant (tests).
    #[cfg(test)]
    pub fn assert_ordered(&self) {
        for i in 1..self.entries.len {
            let (a, b) = (self.entries.get(i - 1), self.entries.get(i));
            assert!(
                a.off() <= b.off() && (a.is_deleted() || a.end() <= b.off() || b.is_deleted()),
                "{i}: {a:?} {b:?}"
            );
        }
    }

    /// Does the parent chain of entry `h` reach the root? Same answer as
    /// [`VolumeIndex::full_path`] without building the path.
    pub fn has_path(&self, h: usize) -> bool {
        let mut cur = h;
        let mut depth = 0usize;
        while cur != 0 {
            depth += 1;
            if !self.is_live(cur) || depth > MAX_DEPTH {
                return false;
            }
            match self.parent_handle(cur) {
                Some(p) => cur = p,
                None => return false,
            }
        }
        true
    }

    /// Full path of entry `h` (e.g. `C:\Users\x.txt`) into `out`.
    /// Returns `false` if the parent chain is broken (orphan / system file).
    pub fn full_path(&self, h: usize, out: &mut String) -> bool {
        let mut chain = [0u32; 64];
        let mut overflow: Vec<u32> = Vec::new();
        let mut n = 0usize;
        let mut cur = h;
        while cur != 0 {
            if !self.is_live(cur) {
                return false;
            }
            if n < chain.len() {
                chain[n] = cur as u32;
            } else {
                overflow.push(cur as u32);
            }
            n += 1;
            if n > MAX_DEPTH {
                return false;
            }
            match self.parent_handle(cur) {
                Some(p) => cur = p,
                None => return false,
            }
        }
        out.clear();
        let sep = self.sep();
        out.push_str(self.root_name().trim_end_matches(sep));
        if n == 0 {
            out.push(sep);
            return true;
        }
        for &c in overflow
            .iter()
            .rev()
            .chain(chain[..n.min(chain.len())].iter().rev())
        {
            out.push(sep);
            out.push_str(self.name(c as usize));
        }
        true
    }

    /// What separates the parts of a path: a root like `/home/me` says `/`,
    /// one like `C:` says `\`.
    fn sep(&self) -> char {
        if self.root_name().starts_with('/') {
            '/'
        } else {
            '\\'
        }
    }

    /// Every live entry but the root: its record, its handle and the handle
    /// of its parent (`None` if that is not indexed).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn for_each(&self, f: &mut dyn FnMut(u32, usize, Option<usize>)) {
        if let RecordMap::Dense(_) = self.map {
            for r in 0..self.map.len() {
                if let Some(slot) = self.map.get(r).filter(|&s| s != 0) {
                    f(r as u32, slot, self.parent_handle(slot));
                }
            }
            return;
        }
        self.for_each_merged(&self.loose_by_record(), &mut |record, from| {
            let h = match from {
                Ok((_, i)) => i + 1,
                Err(slot) => self.loose_handle(slot),
            };
            f(record, h, self.parent_handle(h));
        });
    }

    /// Path of the folder containing entry `h` (`C:\` for top-level items).
    pub fn parent_path(&self, h: usize, out: &mut String) -> bool {
        let p = if h == 0 {
            Some(0)
        } else {
            self.parent_handle(h)
        };
        p.is_some_and(|p| self.full_path(p, out))
    }
}

/// The entries of the mutable form (root excluded) sorted by name length and
/// then name bytes: placed by length first, then each length sorted on its
/// own.
fn sorted_by_name(ix: &VolumeIndex) -> Vec<u32> {
    let live = || {
        (0..ix.map.len())
            .filter_map(|r| ix.map.get(r))
            .filter(|&i| i != 0)
    };
    let mut ends = vec![0usize; MAX_NAME + 1];
    for i in live() {
        ends[ix.entries.get(i).name_len()] += 1;
    }
    let mut total = 0;
    let mut next: Vec<usize> = ends
        .iter()
        .map(|&n| {
            total += n;
            total - n
        })
        .collect();
    let mut order = vec![0u32; total];
    for i in live() {
        let slot = &mut next[ix.entries.get(i).name_len()];
        order[*slot] = i as u32;
        *slot += 1;
    }
    // `next[len]` is now the end of each length.
    let mut rest = &mut order[..];
    let (mut done, mut groups) = (0, Vec::new());
    for end in next {
        let (group, tail) = rest.split_at_mut(end - done);
        rest = tail;
        done = end;
        if group.len() > 1 {
            groups.push(group);
        }
    }
    let name = |i: u32| ix.slot_name(ix.entries.get(i as usize));
    for group in &mut groups {
        group.sort_unstable_by(|&a, &b| name(a).cmp(name(b)));
    }
    drop(groups);
    order
}

/// The mutable form as the source of a blob: distinct names sorted, and each
/// entry's name offset replaced by the id of its name.
struct Sealer<'a> {
    ix: &'a VolumeIndex,
    /// Arena offset of one copy of each distinct name, in id order.
    names: Vec<u32>,
    /// Distinct names per length.
    counts: Vec<u32>,
}

impl<'a> Sealer<'a> {
    fn new(ix: &'a mut VolumeIndex) -> Self {
        let mut order = sorted_by_name(ix);
        let (entries, arena) = (&mut ix.entries, &ix.arena);
        let name_of = |e: Entry| arena.get(e.off(), e.name_len());
        // Deduplicate in place: `order[..unique]` becomes the name offsets.
        let mut counts = vec![0u32; MAX_NAME + 1];
        let mut unique = 0usize;
        let mut last_len = 0usize;
        for k in 0..order.len() {
            let i = order[k] as usize;
            let e = entries.get(i);
            if unique == 0
                || e.name_len() != last_len
                || arena.get(order[unique - 1] as usize, last_len) != name_of(e)
            {
                order[unique] = e.off() as u32;
                unique += 1;
                last_len = e.name_len();
                counts[last_len] += 1;
            }
            entries.set(
                i,
                Entry::new(unique - 1, e.parent(), e.name_len(), e.is_dir()),
            );
        }
        order.truncate(unique);
        Sealer {
            ix,
            names: order,
            counts,
        }
    }
}

impl base::Source for Sealer<'_> {
    fn names(&self, f: &mut dyn FnMut(&[u8])) {
        let mut offs = self.names.iter();
        for (len, &count) in self.counts.iter().enumerate() {
            for &off in offs.by_ref().take(count as usize) {
                f(self.ix.arena.get(off as usize, len));
            }
        }
    }

    fn entries(&self, f: &mut base::EntrySink) {
        for r in 0..self.ix.map.len() {
            if let Some(i) = self.ix.map.get(r)
                && i != 0
            {
                let e = self.ix.entries.get(i);
                f(r as u32, &|| e.parent(), e.off() as u32, e.is_dir());
            }
        }
    }
}

/// Gets a merged name, its new id and where it comes from.
type NameSink<'a> = dyn FnMut(&[u8], u32, Result<usize, usize>) + 'a;

/// Blob plus overlay as the source of a new blob. The names of the old blob
/// are already sorted, so only the overlay's need sorting.
struct Merger<'a> {
    ix: &'a VolumeIndex,
    loose: Vec<(u32, u32)>,
    /// Slots of `loose`, sorted like the names of a blob.
    by_name: Vec<u32>,
    /// Old name ids still in use.
    used: Vec<u64>,
    /// Old name id -> new, and overlay slot -> new name id.
    old_ids: Vec<u32>,
    loose_ids: Vec<u32>,
    /// To find the record of any old entry fast.
    samples: Vec<u32>,
}

impl<'a> Merger<'a> {
    fn new(ix: &'a VolumeIndex) -> Self {
        let loose = ix.loose_by_record();
        let key = |slot: u32| {
            let name = ix.slot_name(ix.entries.get(slot as usize));
            (name.len(), name)
        };
        let mut by_name: Vec<u32> = loose.iter().map(|&(_, s)| s).collect();
        by_name.sort_unstable_by(|&a, &b| key(a).cmp(&key(b)));
        let unique = ix.base.as_ref().map_or(0, |b| b.unique());
        let mut used = vec![0u64; unique.div_ceil(64)];
        if let Some(b) = &ix.base {
            for i in (0..b.len()).filter(|&i| !ix.is_gone(i)) {
                let id = b.name_id(i);
                used[id / 64] |= 1 << (id % 64);
            }
        }
        let mut m = Merger {
            ix,
            loose,
            by_name,
            used,
            old_ids: vec![0; unique],
            loose_ids: vec![0; ix.entries.len],
            samples: ix
                .base
                .as_ref()
                .map_or_else(Vec::new, |b| b.select_samples()),
        };
        let mut old_ids = std::mem::take(&mut m.old_ids);
        let mut loose_ids = std::mem::take(&mut m.loose_ids);
        m.walk_names(&mut |_, id, from| match from {
            Ok(old) => old_ids[old] = id,
            Err(slot) => loose_ids[slot] = id,
        });
        (m.old_ids, m.loose_ids) = (old_ids, loose_ids);
        m
    }

    /// Merge both sorted name lists. `f` gets each name with its new id and
    /// where it comes from: an old id (`Ok`) or an overlay slot (`Err`),
    /// more than once if several of them share the name.
    fn walk_names(&self, f: &mut NameSink) {
        let ix = self.ix;
        let mut next = self.by_name.iter().map(|&s| s as usize).peekable();
        let loose = |s: usize| ix.slot_name(ix.entries.get(s));
        let mut id = 0u32;
        let mut last: &[u8] = &[];
        // The overlay names before `(len, name)`, each distinct one once.
        macro_rules! loose_while {
            ($test:expr) => {
                while let Some(s) = next.next_if(|&s| {
                    let n = loose(s);
                    #[allow(clippy::redundant_closure_call)]
                    ($test)(n)
                }) {
                    let n = loose(s);
                    if n != last {
                        id += 1;
                        last = n;
                    }
                    f(n, id - 1, Err(s));
                }
            };
        }
        if let Some(b) = &ix.base {
            for g in b.groups() {
                for (k, name) in b.group_names(g).chunks_exact(g.len).enumerate() {
                    let old = g.first + k;
                    if self.used[old / 64] >> (old % 64) & 1 == 0 {
                        continue;
                    }
                    loose_while!(|n: &[u8]| (n.len(), n) < (name.len(), name));
                    if name != last {
                        id += 1;
                        last = name;
                    }
                    f(name, id - 1, Ok(old));
                }
            }
        }
        loose_while!(|_| true);
    }
}

impl base::Source for Merger<'_> {
    fn names(&self, f: &mut dyn FnMut(&[u8])) {
        let mut done = 0u32;
        self.walk_names(&mut |name, id, _| {
            if id == done {
                f(name);
                done += 1;
            }
        });
    }

    fn entries(&self, f: &mut base::EntrySink) {
        let ix = self.ix;
        ix.for_each_merged(&self.loose, &mut |record, from| match from {
            Ok((b, i)) => f(
                record,
                &|| match b.parent(i) {
                    Parent::Root => ROOT_RECORD,
                    Parent::Entry(p) => b.record_near(&self.samples, p),
                    Parent::Orphan(r) => r,
                },
                self.old_ids[b.name_id(i)],
                b.is_dir(i),
            ),
            Err(slot) => {
                let e = ix.entries.get(slot);
                f(record, &|| e.parent(), self.loose_ids[slot], e.is_dir());
            }
        });
    }
}

/// Merge the overlay of `index` into its blob if it is big enough. Searches
/// go on while the new blob is built (about a second on a big disk); they
/// only wait for the swap. Other writers wait for all of it.
pub fn merge_overlay(index: &RwLock<VolumeIndex>) {
    let ix = index.upgradable_read();
    if !ix.merge_due() {
        return;
    }
    let base = ix.merged();
    let mut ix = RwLockUpgradableReadGuard::upgrade(ix);
    let old = ix.start_overlay(base);
    drop(ix);
    drop(old);
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usn::{self, REASON_CLOSE, REASON_FILE_CREATE};

    fn path(ix: &VolumeIndex, record: u64) -> Option<String> {
        let mut s = String::new();
        ix.full_path(ix.lookup(record)?, &mut s).then_some(s)
    }

    fn sample() -> VolumeIndex {
        let mut ix = VolumeIndex::new("C:");
        // Children may arrive before their parents (MFT order).
        assert!(ix.upsert(30, 20, "notes.txt", false));
        assert!(ix.upsert(20, 5, "Users", true));
        assert!(ix.upsert(31, 20, "Público", true));
        ix
    }

    #[test]
    fn insert_and_paths() {
        let ix = sample();
        assert_eq!(ix.len(), 3);
        assert_eq!(path(&ix, 30).unwrap(), r"C:\Users\notes.txt");
        assert_eq!(path(&ix, 20).unwrap(), r"C:\Users");
        assert_eq!(path(&ix, 5).unwrap(), r"C:\");
        let mut s = String::new();
        assert!(ix.parent_path(ix.lookup(20).unwrap(), &mut s));
        assert_eq!(s, r"C:\");
        assert!(ix.parent_path(ix.lookup(31).unwrap(), &mut s));
        assert_eq!(s, r"C:\Users");
        assert!(ix.entry(ix.lookup(31).unwrap()).is_dir());
    }

    #[test]
    fn orphans_and_cycles_have_no_path() {
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(40, 999, "lost.txt", false);
        assert_eq!(path(&ix, 40), None);
        ix.upsert(50, 51, "a", true);
        ix.upsert(51, 50, "b", true);
        assert_eq!(path(&ix, 50), None);
    }

    #[test]
    fn rename_in_place_and_grow() {
        let mut ix = sample();
        assert!(!ix.upsert(30, 20, "notes.txt", false), "no-op upsert");
        assert!(ix.upsert(30, 20, "n.txt", false));
        assert_eq!(path(&ix, 30).unwrap(), r"C:\Users\n.txt");
        assert!(ix.upsert(30, 31, "a much longer name.txt", false));
        assert_eq!(
            path(&ix, 30).unwrap(),
            r"C:\Users\Público\a much longer name.txt"
        );
        assert_eq!(ix.len(), 3);
    }

    #[test]
    fn delete_reuses_slots() {
        let mut ix = sample();
        assert!(ix.remove(30));
        assert!(!ix.remove(30));
        assert!(!ix.remove(ROOT_RECORD as u64));
        assert_eq!(ix.len(), 2);
        assert_eq!(path(&ix, 30), None);
        ix.upsert(77, 20, "new.txt", false);
        assert_eq!(path(&ix, 77).unwrap(), r"C:\Users\new.txt");
        ix.assert_ordered();
        ix.compact();
        ix.assert_ordered();
        assert_eq!(ix.len(), 3);
        assert_eq!(ix.slots(), 4, "root + 3 live, tombstone dropped");
        assert_eq!(path(&ix, 77).unwrap(), r"C:\Users\new.txt");
        assert_eq!(path(&ix, 31).unwrap(), r"C:\Users\Público");
    }

    #[test]
    fn compaction_keeps_names() {
        let mut ix = VolumeIndex::new("D:");
        ix.upsert(10, 5, "dir", true);
        for r in 100..2000u64 {
            ix.upsert(r, 10, &format!("file-{r}.bin"), false);
        }
        for r in 100..1500u64 {
            ix.remove(r);
        }
        ix.compact();
        assert_eq!(
            ix.memory().arena_len_bytes,
            "D:".len()
                + 3
                + (1500..2000)
                    .map(|r| format!("file-{r}.bin").len())
                    .sum::<usize>()
        );
        assert_eq!(path(&ix, 1999).unwrap(), r"D:\dir\file-1999.bin");
        assert_eq!(ix.root_name(), "D:");
    }

    #[test]
    fn merging_lets_searches_in_and_keeps_everything() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut ix = VolumeIndex::new("C:");
        for r in 0..60_000u64 {
            ix.upsert(100 + r, 5, &format!("old {r}.txt"), false);
        }
        ix.shrink_to_fit();
        ix.set_excludes(&[r"c:\secret".to_string()]);
        let index = RwLock::new(ix);
        merge_overlay(&index);
        assert_eq!(index.read().base_len(), 60_000, "nothing to merge yet");
        {
            let mut ix = index.write();
            for r in 0..30_000u64 {
                ix.upsert(100_000 + r, 5, &format!("new {r}.txt"), false);
            }
            ix.remove(100);
            ix.upsert(101, 5, "renamed.txt", false);
            assert_eq!(ix.base_len(), 60_000, "merged under the write lock");
        }
        let before = index.read().logical();
        let done = AtomicBool::new(false);
        let during = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut during = 0;
                while !done.load(Ordering::Acquire) {
                    let ix = index.read();
                    assert_eq!(ix.len(), 89_999);
                    assert_eq!(ix.name(ix.lookup(101).unwrap()), "renamed.txt");
                    during += u32::from(ix.base_len() == 60_000);
                }
                during
            });
            // Merge only once the reader is running.
            while index.try_write().is_some() {
                std::thread::yield_now();
            }
            merge_overlay(&index);
            done.store(true, Ordering::Release);
            reader.join().unwrap()
        });
        assert!(during > 0, "no search got in before the swap");
        let ix = index.read();
        assert_eq!(ix.base_len(), 89_999);
        assert_eq!(ix.memory().tombstones, 0);
        assert_eq!(ix.logical(), before);
        assert_eq!(ix.excludes.len(), 1);
    }

    #[test]
    fn packing_round_trips_and_limits() {
        let e = Entry::new(MAX_ARENA - 1, MAX_RECORD as u32, MAX_NAME, true);
        assert_eq!(
            (e.off(), e.parent() as u64, e.name_len(), e.is_dir()),
            (MAX_ARENA - 1, MAX_RECORD, MAX_NAME, true)
        );
        let t = e.tombstoned();
        assert!(t.is_deleted() && t.is_dir() && t.off() == e.off());
        let mut ix = VolumeIndex::new("C:");
        assert!(!ix.upsert(MAX_RECORD + 1, 5, "x", false));
        assert!(ix.upsert(MAX_RECORD, 5, "x", false));
        assert_eq!(path(&ix, MAX_RECORD).unwrap(), r"C:\x");
        let long = "é".repeat(600);
        assert!(ix.upsert(70, 5, &long, false));
        assert_eq!(
            ix.name(ix.lookup(70).unwrap()).len(),
            MAX_NAME - 1,
            "cut on a char boundary"
        );
    }

    #[test]
    fn chunks_grow_without_doubling() {
        let mut ix = VolumeIndex::with_capacity("C:", 100_000);
        for r in 0..100_000u64 {
            ix.upsert(100 + r, 5, &format!("file number {r:06}.txt"), false);
        }
        ix.shrink_to_fit();
        let before = ix.approx_bytes();
        // Live updates after the scan must not double any buffer.
        for r in 0..500u64 {
            ix.upsert(200_000 + r, 5, "fresh.txt", false);
            ix.upsert(
                100 + r,
                5,
                &format!("renamed to something longer {r}.txt"),
                false,
            );
        }
        let grow = ix.approx_bytes() - before;
        assert!(
            grow < 2 * ARENA_CHUNK + ENTRY_CHUNK * 8 + 300_000,
            "grew {grow} bytes"
        );
        ix.assert_ordered();
        // Names spanning arena chunks are never split.
        assert_eq!(
            path(&ix, 100 + 99_999).unwrap(),
            r"C:\file number 099999.txt"
        );
        ix.compact();
        ix.assert_ordered();
        assert_eq!(ix.len(), 100_500);
        assert_eq!(
            path(&ix, 100).unwrap(),
            r"C:\renamed to something longer 0.txt"
        );
        assert_eq!(path(&ix, 200_499).unwrap(), r"C:\fresh.txt");
    }

    #[test]
    fn has_path_agrees_with_full_path() {
        let mut ix = sample();
        ix.upsert(40, 999, "lost.txt", false);
        ix.upsert(50, 51, "a", true);
        ix.upsert(51, 50, "b", true);
        ix.upsert(60, 20, "gone.txt", false);
        let gone = ix.lookup(60).unwrap();
        ix.remove(60);
        let mut s = String::new();
        for i in 0..ix.slots() {
            assert_eq!(ix.has_path(i), ix.full_path(i, &mut s), "entry {i}");
        }
        assert!(!ix.has_path(gone));
        assert!(!ix.has_path(ix.lookup(40).unwrap()));
        assert!(ix.has_path(ix.lookup(30).unwrap()));
    }

    #[test]
    fn max_record_is_a_cheap_high_water_mark() {
        let mut ix = sample();
        assert_eq!(ix.memory().max_record, 31);
        ix.upsert(900, 20, "late.txt", false);
        assert_eq!(ix.memory().max_record, 900);
        ix.remove(900);
        assert_eq!(ix.memory().max_record, 900, "not lowered by deletes");
        assert!(ix.approx_bytes() > 0);
    }

    fn excl(ix: &mut VolumeIndex, prefixes: &[&str]) -> usize {
        let p: Vec<String> = prefixes.iter().map(|s| s.to_string()).collect();
        ix.exclude(&p)
    }

    /// `C:\Windows\WinSxS\{x64\dll.dll, deep\er\f.txt}`, `C:\$Recycle.Bin\S-1\a.txt`,
    /// `C:\Users\me.txt` and `D`-less lookalikes.
    fn excl_sample() -> VolumeIndex {
        let mut ix = VolumeIndex::new("C:");
        // Children first: MFT order is arbitrary.
        ix.upsert(70, 71, "dll.dll", false);
        ix.upsert(71, 11, "x64", true);
        ix.upsert(72, 73, "f.txt", false);
        ix.upsert(73, 74, "er", true);
        ix.upsert(74, 11, "deep", true);
        ix.upsert(11, 10, "WinSxS", true);
        ix.upsert(10, 5, "Windows", true);
        ix.upsert(12, 10, "notepad.exe", false);
        ix.upsert(80, 81, "a.txt", false);
        ix.upsert(81, 82, "S-1", true);
        ix.upsert(82, 5, "$Recycle.Bin", true);
        ix.upsert(20, 5, "Users", true);
        ix.upsert(21, 20, "me.txt", false);
        ix.upsert(22, 20, "WinSxS", true); // same name, other place
        ix.upsert(23, 22, "keep.txt", false);
        ix
    }

    #[test]
    fn exclude_drops_whole_subtrees_and_only_them() {
        let mut ix = excl_sample();
        let before = ix.len();
        let removed = excl(&mut ix, &[r"c:\windows\winsxs", r"c:\$recycle.bin"]);
        assert_eq!(
            removed, 9,
            "WinSxS and its 5 descendants, the bin and its 2"
        );
        assert_eq!(ix.len(), before - removed);
        for gone in [11, 70, 71, 72, 73, 74, 80, 81, 82] {
            assert_eq!(path(&ix, gone), None, "record {gone}");
            assert!(ix.lookup(gone).is_none());
        }
        for kept in [10, 12, 20, 21, 22, 23] {
            assert!(path(&ix, kept).is_some(), "record {kept}");
        }
        assert_eq!(path(&ix, 23).unwrap(), r"C:\Users\WinSxS\keep.txt");
        assert_eq!(ix.memory().tombstones, 0, "compacted");
        ix.assert_ordered();
    }

    #[test]
    fn exclude_nothing_to_do_and_whole_volume() {
        let mut ix = excl_sample();
        let n = ix.len();
        assert_eq!(excl(&mut ix, &[]), 0);
        assert_eq!(excl(&mut ix, &[r"c:\no\such\folder"]), 0);
        assert_eq!(ix.len(), n);
        assert_eq!(excl(&mut ix, &["c:"]), n);
        assert_eq!(ix.len(), 0);
    }

    #[test]
    fn exclude_matches_non_ascii_names_case_insensitively() {
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "Música", true);
        ix.upsert(11, 10, "a.mp3", false);
        ix.upsert(12, 5, "Musica", true);
        assert_eq!(excl(&mut ix, &[r"c:\música"]), 2);
        assert!(path(&ix, 12).is_some());
    }

    #[test]
    fn journal_records_inside_excluded_paths_are_ignored() {
        let mut ix = excl_sample();
        excl(&mut ix, &[r"c:\windows\winsxs", r"c:\$recycle.bin"]);
        let mut name = String::new();
        let mut apply = |ix: &mut VolumeIndex, rec: Vec<u8>| {
            usn::records(&rec).any(|r| ix.apply(&r, &mut name))
        };
        // New file in a folder that was dropped.
        assert!(!apply(
            &mut ix,
            usn::tests::v2(90, 11, 1, REASON_FILE_CREATE, 0, "new.dll")
        ));
        // New file in a subfolder that was dropped.
        assert!(!apply(
            &mut ix,
            usn::tests::v2(91, 71, 2, REASON_FILE_CREATE, 0, "n2.dll")
        ));
        // The Recycle Bin is created after the scan.
        let mut ix2 = VolumeIndex::new("C:");
        ix2.upsert(20, 5, "Users", true);
        excl(&mut ix2, &[r"c:\$recycle.bin"]);
        assert!(!apply(
            &mut ix2,
            usn::tests::v2(300, 5, 3, REASON_FILE_CREATE, 0x10, "$RECYCLE.BIN")
        ));
        assert!(ix2.lookup(300).is_none());
        assert!(!apply(
            &mut ix2,
            usn::tests::v2(301, 300, 4, REASON_FILE_CREATE, 0x10, "S-1-5")
        ));
        // Anything else still gets in.
        assert!(apply(
            &mut ix2,
            usn::tests::v2(302, 20, 5, REASON_FILE_CREATE, 0, "ok.txt")
        ));
        assert_eq!(path(&ix2, 302).unwrap(), r"C:\Users\ok.txt");
        // Moved into an excluded folder: dropped from the index.
        assert!(ix.lookup(12).is_some());
        assert!(apply(
            &mut ix,
            usn::tests::v2(12, 11, 6, REASON_RENAME_NEW_NAME, 0, "notepad.exe")
        ));
        assert!(ix.lookup(12).is_none());
        assert_eq!(ix.lookup(90), None);
        assert_eq!(ix.lookup(91), None);
    }

    #[test]
    fn apply_journal_records() {
        let mut ix = sample();
        let mut name = String::new();
        let mut buf = usn::tests::v2(60, 20, 1, REASON_FILE_CREATE, 0, "draft.docx");
        buf.extend(usn::tests::v2(
            60,
            20,
            2,
            REASON_RENAME_OLD_NAME,
            0,
            "draft.docx",
        ));
        buf.extend(usn::tests::v2(
            60,
            31,
            3,
            REASON_RENAME_NEW_NAME,
            0,
            "final.docx",
        ));
        buf.extend(usn::tests::v2(
            30,
            20,
            4,
            REASON_FILE_DELETE | REASON_CLOSE,
            0,
            "notes.txt",
        ));
        let changed = usn::records(&buf)
            .filter(|r| ix.apply(r, &mut name))
            .count();
        assert_eq!(changed, 3);
        assert_eq!(path(&ix, 60).unwrap(), r"C:\Users\Público\final.docx");
        assert_eq!(path(&ix, 30), None);
    }
}
