//! The packed, immutable form of a [`super::VolumeIndex`]: one contiguous
//! blob that is memory-mapped from a private file, so its pages are not
//! private memory and Windows can drop and re-read them at will.
//!
//! Every distinct name is stored once, grouped by byte length (so no offsets
//! are needed: name `k` of a group starts at `start + k * len`). Entries are
//! sorted by MFT record, which turns the record map into a bitmap with a rank
//! directory: the entry of record `r` is the number of bits set below `r`.
//!
//! ```text
//! header (48 bytes)
//!    0  magic                 8  entries (u32)
//!   12  distinct names (u32) 16  records covered by the bitmap (u32)
//!   20  orphans (u32)        24  name bytes (u32)
//!   28  longest name (u16)   30  name id bits (u8)    31  parent bits (u8)
//!   32  name bytes of all entries (u64), for statistics
//! body
//!   counts   u32 per name length 0..=longest
//!   names    the distinct names, shortest group first
//!   ids      name id of each entry, bit packed
//!   parents  per entry, bit packed: folder flag (bit 0) and parent above it:
//!            0 the root, 1..=entries an entry (+1), entries+1 not indexed
//!   bitmap   u64 words, bit `r` set if MFT record `r` is an entry
//!   ranks    u32 per 8 words: bits set before them
//!   orphans  (entry u32, parent record u32) sorted by entry
//! ```
//!
//! The root folder is not part of the blob. [`Base::open`] checks the whole
//! structure, and every access is a checked slice access anyway.

use std::io::{self, Write};

use super::{MAX_NAME, MAX_RECORD, NO_ENTRY, ROOT_RECORD};

const MAGIC: [u8; 8] = *b"LNCBASE\x02";
const HEADER_LEN: usize = 48;
/// Words of the bitmap per rank sample.
const RANK_WORDS: usize = 8;
const SELECT: usize = 8;

/// Where the blob lives.
pub(super) enum Bytes {
    /// A read-only view of a private temporary file.
    #[cfg(any(windows, unix))]
    Mapped(map::View),
    /// Fallback when no private file can be had (and on other systems).
    Heap(Vec<u8>),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            #[cfg(any(windows, unix))]
            Bytes::Mapped(v) => v,
            Bytes::Heap(v) => v,
        }
    }
}

/// A blob being written: fill it through [`Write`], then [`Staging::finish`].
pub(super) enum Staging {
    #[cfg(any(windows, unix))]
    File(io::BufWriter<std::fs::File>),
    Heap(Vec<u8>),
}

impl Staging {
    /// A private file, or memory if none can be created.
    pub(super) fn new(len: usize) -> Staging {
        #[cfg(any(windows, unix))]
        match map::private_file() {
            Ok(f) => return Staging::File(io::BufWriter::with_capacity(64 * 1024, f)),
            Err(e) => eprintln!("lince-source-files: index kept in memory, no private file: {e}"),
        }
        Staging::heap(len)
    }

    pub(super) fn heap(len: usize) -> Staging {
        Staging::Heap(Vec::with_capacity(len))
    }

    pub(super) fn finish(self) -> io::Result<Bytes> {
        match self {
            #[cfg(any(windows, unix))]
            Staging::File(w) => {
                let file = w.into_inner().map_err(|e| e.into_error())?;
                Ok(Bytes::Mapped(map::View::new(file)?))
            }
            Staging::Heap(v) => Ok(Bytes::Heap(v)),
        }
    }
}

impl Write for Staging {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            #[cfg(any(windows, unix))]
            Staging::File(w) => w.write(buf),
            Staging::Heap(v) => v.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            #[cfg(any(windows, unix))]
            Staging::File(w) => w.flush(),
            Staging::Heap(_) => Ok(()),
        }
    }
}

#[cfg(windows)]
mod map {
    //! A file only this process can touch, mapped read-only.
    //!
    //! The cache in the user's profile is never mapped: any program of the
    //! user could change it under an elevated lince. Instead the data is
    //! copied into a new file opened with no sharing at all, which nobody else
    //! can open while we hold it, and which disappears when we close it.

    use std::ffi::{OsString, c_void};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x04;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            attributes: *const c_void,
            protect: u32,
            size_high: u32,
            size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            section: *mut c_void,
            access: u32,
            offset_high: u32,
            offset_low: u32,
            len: usize,
        ) -> *const u8;
        fn UnmapViewOfFile(address: *const u8) -> i32;
        fn GetSystemWindowsDirectoryW(buf: *mut u16, len: u32) -> u32;
    }

    /// `%SystemRoot%\Temp`: unlike the user's own temporary folder, a user
    /// cannot replace it with a link that would redirect an elevated write.
    fn folder() -> io::Result<PathBuf> {
        let mut buf = [0u16; 260];
        // SAFETY: the pointer and length describe `buf`.
        let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize >= buf.len() {
            return Err(io::Error::last_os_error());
        }
        let mut dir = PathBuf::from(OsString::from_wide(&buf[..n as usize]));
        dir.push("Temp");
        Ok(dir)
    }

    /// A new, empty, unshared file that is deleted when closed.
    pub(in super::super) fn private_file() -> io::Result<File> {
        private_file_in(&folder()?)
    }

    pub(super) fn private_file_in(dir: &std::path::Path) -> io::Result<File> {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "lince-index-{}-{}-{nanos:x}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        );
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(dir.join(name))
    }

    /// A read-only mapping of a whole [`private_file`].
    pub(in super::super) struct View {
        ptr: *const u8,
        len: usize,
        /// Kept open: closing it would let others open (and delete) the file.
        _file: File,
    }

    // SAFETY: the view is read-only and nothing can write the file.
    unsafe impl Send for View {}
    // SAFETY: as above, shared reads of immutable memory.
    unsafe impl Sync for View {}

    impl View {
        pub(super) fn new(file: File) -> io::Result<View> {
            let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
            // SAFETY: `file` is an open handle; the other arguments are null
            // or constants (a size of 0 maps the current size of the file).
            let section = unsafe {
                CreateFileMappingW(
                    file.as_raw_handle(),
                    std::ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if section.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `section` is a valid handle we own and close once.
            let section = unsafe { OwnedHandle::from_raw_handle(section) };
            // SAFETY: maps the whole section read-only; the view keeps the
            // section alive after its handle is closed.
            let ptr = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_READ, 0, 0, 0) };
            if ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(View {
                ptr,
                len,
                _file: file,
            })
        }
    }

    impl std::ops::Deref for View {
        type Target = [u8];
        #[inline]
        fn deref(&self) -> &[u8] {
            // SAFETY: `ptr..ptr + len` is mapped for as long as `self` lives
            // and never changes (the file cannot be opened by anyone else).
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: `ptr` came from MapViewOfFile and is unmapped once.
            unsafe { UnmapViewOfFile(self.ptr) };
        }
    }
}

#[cfg(unix)]
pub(crate) mod map {
    //! A nameless private file, mapped read-only.

    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

    static FOLDER: OnceLock<PathBuf> = OnceLock::new();

    /// Where private files go: lince's cache folder. The system's temporary
    /// folder is often in memory, which would defeat the purpose.
    pub(crate) fn set_folder(dir: &Path) {
        let _ = FOLDER.set(dir.to_path_buf());
    }

    /// A new file only this user can open, already deleted: it goes away with
    /// its last handle or mapping, even if lince is killed.
    pub(in super::super) fn private_file() -> io::Result<File> {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let dir = FOLDER.get().cloned().unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!(
            ".index-{}-{}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        // Left over from a lince with the same process id that was killed.
        let _ = fs::remove_file(&path);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(&path)?;
        Ok(file)
    }

    /// A read-only mapping of a whole [`private_file`].
    pub(in super::super) struct View {
        ptr: *const u8,
        len: usize,
    }

    // SAFETY: the view is read-only and nothing else can reach the file.
    unsafe impl Send for View {}
    // SAFETY: as above, shared reads of immutable memory.
    unsafe impl Sync for View {}

    impl View {
        pub(super) fn new(file: File) -> io::Result<View> {
            let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
            // SAFETY: a new mapping at an address of the system's choice; it
            // stays valid after `file` is closed.
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    ProtFlags::READ,
                    MapFlags::PRIVATE,
                    &file,
                    0,
                )
            }?;
            Ok(View {
                ptr: ptr.cast(),
                len,
            })
        }
    }

    impl std::ops::Deref for View {
        type Target = [u8];
        #[inline]
        fn deref(&self) -> &[u8] {
            // SAFETY: `ptr..ptr + len` is mapped for as long as `self` lives
            // and never changes (the file has no name to open it by).
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: mapped in `new` with this length, unmapped once.
            let _ = unsafe { munmap(self.ptr.cast_mut().cast(), self.len) };
        }
    }
}

/// Names of one length: ids `first..first + count`, stored from `start` in
/// the name section.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Group {
    pub len: usize,
    pub first: usize,
    pub count: usize,
    pub start: usize,
}

/// Parent of a base entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Parent {
    Root,
    Entry(usize),
    /// Not indexed when the blob was built: its MFT record.
    Orphan(u32),
}

/// An array of `bits`-wide integers.
#[derive(Clone, Copy)]
struct Packed {
    at: usize,
    bits: usize,
}

impl Packed {
    /// Section size: the values plus room for the last 8-byte read.
    fn size(n: usize, bits: usize) -> usize {
        (n * bits).div_ceil(8) + 8
    }

    #[inline]
    fn get(self, data: &[u8], i: usize) -> u32 {
        let bit = i * self.bits;
        (u64_at(data, self.at + bit / 8) >> (bit % 8)) as u32 & ((1u32 << self.bits) - 1)
    }
}

#[inline]
fn u64_at(data: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&data[at..at + 8]);
    u64::from_le_bytes(b)
}

#[inline]
fn u32_at(data: &[u8], at: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&data[at..at + 4]);
    u32::from_le_bytes(b)
}

/// Bits needed to store any value `0..=max`.
fn width(max: usize) -> usize {
    (usize::BITS - max.leading_zeros()).max(1) as usize
}

/// Byte offsets of the sections, from the header figures.
#[derive(Clone, Copy)]
struct Layout {
    counts: usize,
    names: usize,
    ids: usize,
    parents: usize,
    bitmap: usize,
    ranks: usize,
    orphans: usize,
    end: usize,
}

impl Layout {
    fn new(h: &Header) -> Layout {
        let words = h.records.div_ceil(64);
        let counts = HEADER_LEN;
        let names = counts + (h.max_len + 1) * 4;
        let ids = names + h.name_bytes;
        let parents = ids + Packed::size(h.entries, h.id_bits);
        let bitmap = parents + Packed::size(h.entries, h.parent_bits);
        let ranks = bitmap + words * 8;
        let orphans = ranks + words.div_ceil(RANK_WORDS) * 4;
        Layout {
            counts,
            names,
            ids,
            parents,
            bitmap,
            ranks,
            orphans,
            end: orphans + h.orphans * 8,
        }
    }
}

struct Header {
    entries: usize,
    unique: usize,
    records: usize,
    orphans: usize,
    name_bytes: usize,
    max_len: usize,
    id_bits: usize,
    parent_bits: usize,
    entry_name_bytes: u64,
}

/// A checked blob, ready to read.
pub(crate) struct Base {
    data: Bytes,
    at: Layout,
    ids: Packed,
    parents: Packed,
    entries: usize,
    unique: usize,
    records: usize,
    orphans: usize,
    entry_name_bytes: u64,
    groups: Vec<Group>,
}

impl std::fmt::Debug for Base {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Base {{ entries: {}, names: {} }}",
            self.entries, self.unique
        )
    }
}

impl Base {
    /// Check `data` thoroughly: it may come from a file the user controls.
    pub(super) fn open(data: Bytes) -> Result<Base, &'static str> {
        if data.len() < HEADER_LEN || data[..8] != MAGIC {
            return Err("bad index header");
        }
        let n = |at| u32_at(&data, at) as usize;
        let h = Header {
            entries: n(8),
            unique: n(12),
            records: n(16),
            orphans: n(20),
            name_bytes: n(24),
            max_len: usize::from(u16::from_le_bytes([data[28], data[29]])),
            id_bits: usize::from(data[30]),
            parent_bits: usize::from(data[31]),
            entry_name_bytes: u64_at(&data, 32),
        };
        if h.entries >= NO_ENTRY as usize
            || h.unique > h.entries
            || h.records as u64 > MAX_RECORD + 1
            || h.orphans > h.entries
            || h.name_bytes > h.unique * MAX_NAME
            || h.max_len > MAX_NAME
            || h.id_bits != width(h.unique)
            || h.parent_bits != width(h.entries + 1) + 1
        {
            return Err("implausible index sizes");
        }
        let at = Layout::new(&h);
        if at.end != data.len() {
            return Err("index size does not match its header");
        }
        let mut groups = Vec::new();
        let (mut first, mut start) = (0usize, 0usize);
        for len in 0..=h.max_len {
            let count = u32_at(&data, at.counts + len * 4) as usize;
            if count == 0 {
                continue;
            }
            if len == 0 || count > h.unique - first {
                return Err("bad name table");
            }
            groups.push(Group {
                len,
                first,
                count,
                start,
            });
            first += count;
            start += count * len;
        }
        if first != h.unique || start != h.name_bytes {
            return Err("name table does not add up");
        }
        let base = Base {
            at,
            ids: Packed {
                at: at.ids,
                bits: h.id_bits,
            },
            parents: Packed {
                at: at.parents,
                bits: h.parent_bits,
            },
            entries: h.entries,
            unique: h.unique,
            records: h.records,
            orphans: h.orphans,
            entry_name_bytes: h.entry_name_bytes,
            groups,
            data,
        };
        base.check_body()?;
        Ok(base)
    }

    fn check_body(&self) -> Result<(), &'static str> {
        let mut bits = 0usize;
        for w in 0..self.words() {
            if w % RANK_WORDS == 0 && self.rank_sample(w / RANK_WORDS) != bits {
                return Err("bad rank directory");
            }
            bits += self.word(w).count_ones() as usize;
        }
        let spare = self.words() * 64 - self.records;
        let beyond = spare > 0 && self.word(self.words() - 1) >> (64 - spare) != 0;
        let root = ROOT_RECORD as usize;
        if bits != self.entries || beyond || (self.records > root && self.word(0) >> root & 1 != 0)
        {
            return Err("bad record bitmap");
        }
        for i in 0..self.entries {
            if self.name_id(i) >= self.unique
                || (self.parents.get(&self.data, i) >> 1) as usize > self.entries + 1
            {
                return Err("entry out of bounds");
            }
        }
        let mut last = None;
        for k in 0..self.orphans {
            let (i, record) = self.orphan(k);
            if i >= self.entries || last.is_some_and(|l| l >= i) || u64::from(record) > MAX_RECORD {
                return Err("bad orphan table");
            }
            last = Some(i);
        }
        Ok(())
    }

    /// The whole blob, to be saved verbatim.
    pub(super) fn blob(&self) -> &[u8] {
        &self.data
    }

    /// Private memory held: the blob only if it could not be mapped.
    pub(super) fn heap_bytes(&self) -> usize {
        let blob = match &self.data {
            #[cfg(any(windows, unix))]
            Bytes::Mapped(_) => 0,
            Bytes::Heap(v) => v.capacity(),
        };
        blob + self.groups.capacity() * size_of::<Group>()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries
    }

    /// Number of distinct names.
    #[inline]
    pub(crate) fn unique(&self) -> usize {
        self.unique
    }

    /// Name bytes of all entries (repeats counted).
    pub(super) fn entry_name_bytes(&self) -> u64 {
        self.entry_name_bytes
    }

    /// Name groups, shortest first.
    #[inline]
    pub(crate) fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The names of group `g`, `g.len` bytes each.
    #[inline]
    pub(crate) fn group_names(&self, g: &Group) -> &[u8] {
        &self.data[self.at.names + g.start..][..g.count * g.len]
    }

    /// Name number `id`.
    #[inline]
    pub(crate) fn name(&self, id: usize) -> &[u8] {
        let g = &self.groups[self.groups.partition_point(|g| g.first <= id) - 1];
        &self.data[self.at.names + g.start + (id - g.first) * g.len..][..g.len]
    }

    #[inline]
    pub(crate) fn name_id(&self, i: usize) -> usize {
        self.ids.get(&self.data, i) as usize
    }

    #[inline]
    pub(crate) fn is_dir(&self, i: usize) -> bool {
        self.parents.get(&self.data, i) & 1 != 0
    }

    pub(super) fn parent(&self, i: usize) -> Parent {
        let p = (self.parents.get(&self.data, i) >> 1) as usize;
        if p == 0 {
            Parent::Root
        } else if p <= self.entries {
            Parent::Entry(p - 1)
        } else {
            // Binary search of the orphan table.
            let (mut lo, mut hi) = (0, self.orphans);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if self.orphan(mid).0 < i {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            match (lo < self.orphans).then(|| self.orphan(lo)) {
                Some((entry, record)) if entry == i => Parent::Orphan(record),
                _ => Parent::Orphan(NO_ENTRY),
            }
        }
    }

    fn orphan(&self, k: usize) -> (usize, u32) {
        let at = self.at.orphans + k * 8;
        (u32_at(&self.data, at) as usize, u32_at(&self.data, at + 4))
    }

    /// Number of bitmap words.
    #[inline]
    pub(crate) fn words(&self) -> usize {
        self.records.div_ceil(64)
    }

    /// Bitmap word `w`: records `w * 64 ..`.
    #[inline]
    pub(crate) fn word(&self, w: usize) -> u64 {
        u64_at(&self.data, self.at.bitmap + w * 8)
    }

    fn rank_sample(&self, s: usize) -> usize {
        u32_at(&self.data, self.at.ranks + s * 4) as usize
    }

    /// Index of the first entry at or after record `w * 64`.
    #[inline]
    pub(crate) fn rank_of_word(&self, w: usize) -> usize {
        let s = w / RANK_WORDS;
        let mut n = self.rank_sample(s);
        for k in s * RANK_WORDS..w {
            n += self.word(k).count_ones() as usize;
        }
        n
    }

    /// Entry of an MFT record.
    pub(super) fn rank(&self, record: usize) -> Option<usize> {
        if record >= self.records {
            return None;
        }
        let (w, b) = (record / 64, record % 64);
        let word = self.word(w);
        (word >> b & 1 != 0)
            .then(|| self.rank_of_word(w) + (word & ((1u64 << b) - 1)).count_ones() as usize)
    }

    /// For many [`Base::record_of`] in a row: the record of every
    /// `SELECT`-th entry.
    pub(super) fn select_samples(&self) -> Vec<u32> {
        let mut samples = Vec::with_capacity(self.entries / SELECT + 1);
        let mut i = 0usize;
        for w in 0..self.words() {
            let mut word = self.word(w);
            while word != 0 {
                if i.is_multiple_of(SELECT) {
                    samples.push((w * 64) as u32 + word.trailing_zeros());
                }
                word &= word - 1;
                i += 1;
            }
        }
        samples
    }

    /// [`Base::record_of`] through [`Base::select_samples`]: at most
    /// `SELECT - 1` steps from the nearest sample.
    #[inline]
    pub(super) fn record_near(&self, samples: &[u32], i: usize) -> u32 {
        let from = samples[i / SELECT] as usize;
        let mut w = from / 64;
        let mut word = self.word(w) & (u64::MAX << (from % 64));
        let mut left = i % SELECT;
        loop {
            while word != 0 {
                if left == 0 {
                    return (w * 64) as u32 + word.trailing_zeros();
                }
                word &= word - 1;
                left -= 1;
            }
            w += 1;
            word = self.word(w);
        }
    }

    /// MFT record of entry `i` (`i < len`).
    pub(super) fn record_of(&self, i: usize) -> u32 {
        // Last rank sample at or below `i`, then word by word.
        let (mut lo, mut hi) = (0, self.words().div_ceil(RANK_WORDS));
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.rank_sample(mid) <= i {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let mut left = i - self.rank_sample(lo);
        for w in lo * RANK_WORDS..self.words() {
            let mut word = self.word(w);
            let n = word.count_ones() as usize;
            if left < n {
                for _ in 0..left {
                    word &= word - 1;
                }
                return (w * 64) as u32 + word.trailing_zeros();
            }
            left -= n;
        }
        0
    }
}

/// Gets `(record, parent record, name id, is folder)` of one entry.
pub(super) type EntrySink<'a> = dyn FnMut(u32, &dyn Fn() -> u32, u32, bool) + 'a;

/// What a blob is built from. Both walks must give the same answer each time.
pub(super) trait Source {
    /// The distinct names, sorted by length and then by bytes; their position
    /// is their id.
    fn names(&self, f: &mut dyn FnMut(&[u8]));
    /// Every entry but the root, in ascending record order. The parent is
    /// only looked up when asked for: not every walk needs it.
    fn entries(&self, f: &mut EntrySink);
}

/// Writes to `W`, keeping the first error.
struct Out<W> {
    w: W,
    err: Option<io::Error>,
}

impl<W: Write> Out<W> {
    #[inline]
    fn put(&mut self, b: &[u8]) {
        if self.err.is_none()
            && let Err(e) = self.w.write_all(b)
        {
            self.err = Some(e);
        }
    }
}

/// Bit-packs values into an [`Out`].
struct BitWriter {
    acc: u64,
    n: usize,
    bits: usize,
}

impl BitWriter {
    fn new(bits: usize) -> BitWriter {
        BitWriter { acc: 0, n: 0, bits }
    }
    #[inline]
    fn push(&mut self, v: u32, out: &mut Out<impl Write>) {
        self.acc |= u64::from(v) << self.n;
        self.n += self.bits;
        if self.n >= 32 {
            out.put(&(self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.n -= 32;
        }
    }
    fn finish(self, out: &mut Out<impl Write>) {
        out.put(&self.acc.to_le_bytes()[..self.n.div_ceil(8)]);
        out.put(&[0; 8]);
    }
}

/// Figures gathered before writing: they size every section.
struct Plan {
    header: Header,
    counts: Vec<u32>,
    bitmap: Vec<u64>,
    ranks: Vec<u32>,
}

impl Plan {
    fn new(src: &dyn Source) -> Plan {
        let mut counts = vec![0u32; MAX_NAME + 1];
        let (mut unique, mut name_bytes, mut max_len) = (0usize, 0usize, 0usize);
        src.names(&mut |name| {
            counts[name.len()] += 1;
            unique += 1;
            name_bytes += name.len();
            max_len = max_len.max(name.len());
        });
        counts.truncate(max_len + 1);

        let mut bitmap: Vec<u64> = Vec::new();
        let (mut entries, mut records) = (0usize, 0usize);
        src.entries(&mut |record, _, _, _| {
            let r = record as usize;
            if r / 64 >= bitmap.len() {
                bitmap.resize(r / 64 + 1, 0);
            }
            bitmap[r / 64] |= 1 << (r % 64);
            entries += 1;
            records = r + 1;
        });
        let mut ranks = Vec::with_capacity(bitmap.len().div_ceil(RANK_WORDS));
        let mut before = 0u32;
        for block in bitmap.chunks(RANK_WORDS) {
            ranks.push(before);
            before += block.iter().map(|w| w.count_ones()).sum::<u32>();
        }

        // Id ranges of each length, to add up the name bytes of all entries.
        let mut ends: Vec<(u32, usize)> = Vec::new();
        let mut end = 0u32;
        for (len, &count) in counts.iter().enumerate() {
            if count > 0 {
                end += count;
                ends.push((end, len));
            }
        }
        let (mut orphans, mut entry_name_bytes) = (0usize, 0u64);
        src.entries(&mut |_, parent, id, _| {
            let parent = parent();
            let p = parent as usize;
            if parent != ROOT_RECORD && bitmap.get(p / 64).is_none_or(|w| w >> (p % 64) & 1 == 0) {
                orphans += 1;
            }
            let g = ends.partition_point(|&(end, _)| end <= id);
            entry_name_bytes += ends.get(g).map_or(0, |&(_, len)| len as u64);
        });
        Plan {
            header: Header {
                entries,
                unique,
                records,
                orphans,
                name_bytes,
                max_len,
                id_bits: width(unique),
                parent_bits: width(entries + 1) + 1,
                entry_name_bytes,
            },
            counts,
            bitmap,
            ranks,
        }
    }

    fn write(&self, src: &dyn Source, w: impl Write) -> io::Result<()> {
        let h = &self.header;
        let mut out = Out { w, err: None };
        out.put(&MAGIC);
        for v in [h.entries, h.unique, h.records, h.orphans, h.name_bytes] {
            out.put(&(v as u32).to_le_bytes());
        }
        out.put(&(h.max_len as u16).to_le_bytes());
        out.put(&[h.id_bits as u8, h.parent_bits as u8]);
        out.put(&h.entry_name_bytes.to_le_bytes());
        out.put(&[0; 8]);
        for c in &self.counts {
            out.put(&c.to_le_bytes());
        }
        src.names(&mut |name| out.put(name));

        let mut ids = BitWriter::new(h.id_bits);
        src.entries(&mut |_, _, id, _| ids.push(id, &mut out));
        ids.finish(&mut out);

        let rank = |record: usize| {
            let word = *self.bitmap.get(record / 64)?;
            if word >> (record % 64) & 1 == 0 {
                return None;
            }
            let block = record / 64 / RANK_WORDS;
            let before: u32 = self.bitmap[block * RANK_WORDS..record / 64]
                .iter()
                .map(|w| w.count_ones())
                .sum();
            let within = (word & ((1u64 << (record % 64)) - 1)).count_ones();
            Some(self.ranks[block] + before + within)
        };
        let mut parents = BitWriter::new(h.parent_bits);
        let mut orphans: Vec<(u32, u32)> = Vec::with_capacity(h.orphans);
        let mut i = 0u32;
        src.entries(&mut |_, parent, _, dir| {
            let parent = parent();
            let p = if parent == ROOT_RECORD {
                0
            } else if let Some(r) = rank(parent as usize) {
                r + 1
            } else {
                orphans.push((i, parent));
                h.entries as u32 + 1
            };
            parents.push(p << 1 | u32::from(dir), &mut out);
            i += 1;
        });
        parents.finish(&mut out);

        for word in &self.bitmap {
            out.put(&word.to_le_bytes());
        }
        for r in &self.ranks {
            out.put(&r.to_le_bytes());
        }
        for (entry, record) in orphans {
            out.put(&entry.to_le_bytes());
            out.put(&record.to_le_bytes());
        }
        match out.err {
            Some(e) => Err(e),
            None => out.w.flush(),
        }
    }
}

/// Build the blob of `src`, mapped if possible.
pub(super) fn build(src: &dyn Source) -> Base {
    let plan = Plan::new(src);
    let len = Layout::new(&plan.header).end;
    let write = |mut staging: Staging| {
        plan.write(src, &mut staging)?;
        staging.finish()
    };
    let data = write(Staging::new(len)).unwrap_or_else(|e| {
        eprintln!("lince-source-files: index kept in memory, cannot write it: {e}");
        write(Staging::heap(len)).unwrap_or_else(|_| Bytes::Heap(Vec::new()))
    });
    // Cannot fail: the blob was just written by the code that reads it.
    Base::open(data).expect("freshly built index")
}

#[cfg(all(test, windows))]
mod tests {
    /// Uses the user's temporary folder, which (unlike `%SystemRoot%\Temp`)
    /// can be listed without administrator rights: the flags are the same.
    #[test]
    fn private_file_is_closed_to_others_and_vanishes() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("lince-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = super::map::private_file_in(&dir).unwrap();
        file.write_all(b"index").unwrap();
        let view = super::map::View::new(file).unwrap();
        assert_eq!(&view[..], b"index");

        let path = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(std::fs::File::open(&path).is_err(), "readable");
        assert!(std::fs::write(&path, b"x").is_err(), "writable");
        assert!(std::fs::remove_file(&path).is_err(), "removable");
        assert!(std::fs::rename(&path, path.with_extension("old")).is_err());

        drop(view);
        assert!(!path.exists(), "left behind");
        std::fs::remove_dir(&dir).unwrap();
    }
}
