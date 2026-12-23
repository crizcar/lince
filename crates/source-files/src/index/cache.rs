//! On-disk snapshot of one [`VolumeIndex`], for instant startup.
//!
//! One file per volume, little-endian, written and read as a stream: saving
//! copies the packed blob straight from the mapped index, loading copies it
//! straight into a new private mapping. No index-sized heap buffer either way.
//!
//! ```text
//! header (96 bytes)
//!   0  magic "LINCEIDX"          8  format version (u32)
//!  12  reserved (u32, 0)        16  journal id (u64)
//!  24  next USN (i64)           32  volume serial (u64)
//!  40  MFT records (u64)        48  blob bytes (u64)
//!  56  delta bytes (u64)        64  reserved (16 bytes, 0)
//!  80  excludes fingerprint (u64)
//!  88  checksum (u64)           over every other byte of the file
//! body
//!   blob:  the packed entries, see `base.rs` (empty if never packed)
//!   delta: what changed since the blob was built
//!          root name (u8 length, bytes), highest record (u32),
//!          superseded blob entries (u32 count, u32 each, ascending),
//!          entries (u32 count; record u32, parent u32, folder u8,
//!          name length u16, name)
//! ```
//!
//! The file is never mapped or used in place: it lives in the user's profile
//! (see `base.rs`).
//!
//! `next USN` is the journal position the snapshot is consistent with:
//! replaying the journal from there brings it up to date. Replays are
//! idempotent, so a snapshot that already contains some later changes is
//! fine.
//!
//! Change the layout here or in `base.rs` and bump [`FORMAT_VERSION`].

#![cfg_attr(not(windows), allow(dead_code))]

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::base::{Base, Staging};
use super::{MAX_NAME, MAX_RECORD, NO_ENTRY, ROOT_RECORD, RecordMap, VolumeIndex};

/// Bump when the layout (or the packing in `index.rs`) changes.
pub const FORMAT_VERSION: u32 = 2;
const MAGIC: [u8; 8] = *b"LINCEIDX";
const HEADER_LEN: usize = 96;
const CHECKSUM_AT: usize = HEADER_LEN - 8;
/// Buffer for copying and for buffered I/O.
const SCRATCH: usize = 64 * 1024;
/// Journal growth (bytes of USN) after which a snapshot is refreshed at exit
/// even if nothing indexed changed, so the saved position stays inside the
/// journal (which wraps) and the next replay stays short.
const USN_SLACK: i64 = 8 << 20;

/// What the snapshot is consistent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub journal_id: u64,
    pub next_usn: i64,
    /// NTFS volume serial number.
    pub serial: u64,
    /// MFT size in records when the index was built (for statistics).
    pub mft_records: u64,
    /// [`fingerprint`] of the excluded paths the index was built with. The
    /// excluded entries are not in the snapshot, so it only serves the same
    /// excludes.
    pub excludes: u64,
}

#[derive(Debug)]
pub enum LoadError {
    /// No snapshot on disk.
    Missing,
    /// Written by another format version.
    Version(u32),
    /// Truncated, tampered with or inconsistent.
    Corrupt(&'static str),
    /// The caller's check of the header said it does not apply.
    Rejected,
    Io(io::Error),
}

impl From<io::Error> for LoadError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            LoadError::Corrupt("truncated")
        } else {
            LoadError::Io(e)
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Missing => f.write_str("no cache file"),
            LoadError::Version(v) => {
                write!(f, "cache format version {v}, expected {FORMAT_VERSION}")
            }
            LoadError::Corrupt(why) => write!(f, "cache file is corrupt ({why})"),
            LoadError::Rejected => f.write_str("cache does not match the volume"),
            LoadError::Io(e) => write!(f, "cannot read cache file: {e}"),
        }
    }
}

/// File name of a volume's snapshot, e.g. `files-C.idx`.
pub fn file_name(letter: char) -> String {
    format!("files-{}.idx", letter.to_ascii_uppercase())
}

/// Can a snapshot with `meta` be brought up to date from the journal of the
/// volume as it is now?
pub fn usable(meta: &Meta, journal_id: u64, serial: u64, first_usn: i64, next_usn: i64) -> bool {
    meta.journal_id == journal_id
        && meta.serial == serial
        && meta.next_usn >= first_usn
        && meta.next_usn <= next_usn
}

/// Identifies a list of excluded paths (order does not matter).
pub fn fingerprint(prefixes: &[String]) -> u64 {
    let mut each: Vec<u64> = prefixes
        .iter()
        .map(|p| {
            let mut s = Sum::new();
            s.update(p.as_bytes());
            s.finish()
        })
        .collect();
    each.sort_unstable();
    let mut s = Sum::new();
    for h in each {
        s.update(&h.to_le_bytes());
    }
    s.finish()
}

/// Is a new snapshot worth writing? `changes` counts index changes since the
/// last one, `usn_advance` how far the journal position moved.
pub fn worth_saving(changes: u64, usn_advance: i64) -> bool {
    changes > 0 || usn_advance >= USN_SLACK
}

// --- checksum ----------------------------------------------------------

/// Word-at-a-time multiply-rotate hash: not cryptographic, only meant to
/// notice truncation and bit rot, and fast enough for a 100 MB file.
struct Sum {
    h: u64,
    tail: [u8; 8],
    n: usize,
    len: u64,
}

const K: u64 = 0x9E37_79B9_7F4A_7C15;

impl Sum {
    fn new() -> Sum {
        Sum {
            h: 0x243F_6A88_85A3_08D3,
            tail: [0; 8],
            n: 0,
            len: 0,
        }
    }

    #[inline]
    fn word(&mut self, w: u64) {
        self.h = (self.h.rotate_left(23) ^ w).wrapping_mul(K);
    }

    fn update(&mut self, mut d: &[u8]) {
        self.len += d.len() as u64;
        if self.n > 0 {
            let take = (8 - self.n).min(d.len());
            self.tail[self.n..self.n + take].copy_from_slice(&d[..take]);
            self.n += take;
            d = &d[take..];
            if self.n < 8 {
                return;
            }
            self.word(u64::from_le_bytes(self.tail));
            self.n = 0;
        }
        let (words, rest) = d.as_chunks::<8>();
        for w in words {
            self.word(u64::from_le_bytes(*w));
        }
        self.tail[..rest.len()].copy_from_slice(rest);
        self.n = rest.len();
    }

    fn finish(&self) -> u64 {
        let mut last = [0u8; 8];
        last[..self.n].copy_from_slice(&self.tail[..self.n]);
        let mut h = (self.h.rotate_left(23) ^ u64::from_le_bytes(last)).wrapping_mul(K);
        h ^= self.len;
        h = (h ^ (h >> 32)).wrapping_mul(K);
        h ^ (h >> 29)
    }
}

struct SumWriter<W: Write> {
    inner: W,
    sum: Sum,
}

impl<W: Write> Write for SumWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.sum.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// --- header ------------------------------------------------------------

/// Sizes of the two parts of the body.
struct Sizes {
    blob: u64,
    delta: u64,
}

impl Sizes {
    /// Size of the whole file.
    fn file_len(&self) -> Option<u64> {
        (HEADER_LEN as u64)
            .checked_add(self.blob)?
            .checked_add(self.delta)
    }
}

fn put(h: &mut [u8; HEADER_LEN], at: usize, bytes: &[u8]) {
    h[at..at + bytes.len()].copy_from_slice(bytes);
}

fn get<const N: usize>(h: &[u8; HEADER_LEN], at: usize) -> [u8; N] {
    let mut out = [0u8; N];
    out.copy_from_slice(&h[at..at + N]);
    out
}

/// Header with a zeroed checksum field.
fn encode_header(meta: &Meta, c: &Sizes) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    put(&mut h, 0, &MAGIC);
    put(&mut h, 8, &FORMAT_VERSION.to_le_bytes());
    put(&mut h, 16, &meta.journal_id.to_le_bytes());
    put(&mut h, 24, &meta.next_usn.to_le_bytes());
    put(&mut h, 32, &meta.serial.to_le_bytes());
    put(&mut h, 40, &meta.mft_records.to_le_bytes());
    put(&mut h, 48, &c.blob.to_le_bytes());
    put(&mut h, 56, &c.delta.to_le_bytes());
    put(&mut h, 80, &meta.excludes.to_le_bytes());
    h
}

/// Checks everything the header says without trusting it.
fn decode_header(h: &[u8; HEADER_LEN]) -> Result<(Meta, Sizes), LoadError> {
    if h[..8] != MAGIC {
        return Err(LoadError::Corrupt("bad magic"));
    }
    let version = u32::from_le_bytes(get(h, 8));
    if version != FORMAT_VERSION {
        return Err(LoadError::Version(version));
    }
    let meta = Meta {
        journal_id: u64::from_le_bytes(get(h, 16)),
        next_usn: i64::from_le_bytes(get(h, 24)),
        serial: u64::from_le_bytes(get(h, 32)),
        mft_records: u64::from_le_bytes(get(h, 40)),
        excludes: u64::from_le_bytes(get(h, 80)),
    };
    let sizes = Sizes {
        blob: u64::from_le_bytes(get(h, 48)),
        delta: u64::from_le_bytes(get(h, 56)),
    };
    // Far above anything a volume within the limits can produce.
    if sizes.blob > 1 << 30 || sizes.delta > 1 << 30 {
        return Err(LoadError::Corrupt("implausible sizes"));
    }
    Ok((meta, sizes))
}

// --- save --------------------------------------------------------------

/// Write a snapshot of `ix` to `path`, atomically: the data goes to
/// `<path>.tmp` and replaces `path` only once complete, so a crash leaves
/// either the old snapshot or the new one (a torn file would fail the
/// checksum anyway). The caller keeps `ix` locked (read) meanwhile.
pub fn save(path: &Path, ix: &VolumeIndex, meta: &Meta) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let r = write_file(&tmp, ix, meta).and_then(|()| fs::rename(&tmp, path));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// Everything that is not in the blob.
fn encode_delta(ix: &VolumeIndex) -> Vec<u8> {
    let mut d = Vec::new();
    let root = ix.root_name().as_bytes();
    d.push(root.len() as u8);
    d.extend_from_slice(root);
    d.extend_from_slice(&ix.max_record.to_le_bytes());

    d.extend_from_slice(&ix.gone_count.to_le_bytes());
    for (w, &word) in ix.gone.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            let i = (w * 64) as u32 + word.trailing_zeros();
            d.extend_from_slice(&i.to_le_bytes());
            word &= word - 1;
        }
    }

    let loose: Vec<(u32, u32)> = match &ix.map {
        RecordMap::Sparse(_) => ix.loose_by_record(),
        RecordMap::Dense(_) => (0..ix.map.len())
            .filter_map(|r| Some((r as u32, ix.map.get(r)? as u32)))
            .filter(|&(_, slot)| slot != 0)
            .collect(),
    };
    d.extend_from_slice(&(loose.len() as u32).to_le_bytes());
    for (record, slot) in loose {
        let e = ix.entries.get(slot as usize);
        let name = ix.slot_name(e);
        d.extend_from_slice(&record.to_le_bytes());
        d.extend_from_slice(&e.parent().to_le_bytes());
        d.push(u8::from(e.is_dir()));
        d.extend_from_slice(&(name.len() as u16).to_le_bytes());
        d.extend_from_slice(name);
    }
    d
}

fn write_file(tmp: &Path, ix: &VolumeIndex, meta: &Meta) -> io::Result<()> {
    let blob = ix.base.as_deref().map_or(&[][..], Base::blob);
    let delta = encode_delta(ix);
    let sizes = Sizes {
        blob: blob.len() as u64,
        delta: delta.len() as u64,
    };
    let mut head = encode_header(meta, &sizes);
    let mut file = File::create(tmp)?;
    // Placeholder, patched once the checksum is known.
    file.write_all(&head)?;
    let mut w = SumWriter {
        inner: BufWriter::with_capacity(SCRATCH, &mut file),
        sum: Sum::new(),
    };
    w.sum.update(&head[..CHECKSUM_AT]);
    for part in blob.chunks(SCRATCH).chain(delta.chunks(SCRATCH)) {
        w.write_all(part)?;
    }
    w.flush()?;
    let checksum = w.sum.finish();
    drop(w);

    put(&mut head, CHECKSUM_AT, &checksum.to_le_bytes());
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&head)?;
    file.flush()
}

// --- load --------------------------------------------------------------

/// Read the snapshot at `path` into a new index whose root is `root`
/// (e.g. `"C:"`). `accept` sees the header before any data is read: return
/// `false` to skip a snapshot that does not match the volume
/// ([`LoadError::Rejected`]). Nothing is trusted: sizes are checked against
/// the file length, the checksum against the data, and the index structure
/// (see `Base::open`) before the index is returned.
pub fn load(
    path: &Path,
    root: &str,
    accept: impl FnOnce(&Meta) -> bool,
) -> Result<(VolumeIndex, Meta), LoadError> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(LoadError::Missing),
        Err(e) => return Err(LoadError::Io(e)),
    };
    let size = file.metadata()?.len();
    let mut head = [0u8; HEADER_LEN];
    file.read_exact(&mut head)?;
    let (meta, sizes) = decode_header(&head)?;
    if sizes.file_len() != Some(size) {
        return Err(LoadError::Corrupt("size does not match header"));
    }
    if !accept(&meta) {
        return Err(LoadError::Rejected);
    }
    let mut sum = Sum::new();
    sum.update(&head[..CHECKSUM_AT]);

    // The blob goes straight into its private mapping.
    let blob_len = sizes.blob as usize;
    let mut blob = (blob_len > 0).then(|| Staging::new(blob_len));
    if let Some(blob) = &mut blob {
        let mut scratch = vec![0u8; SCRATCH];
        let mut left = blob_len;
        while left > 0 {
            let part = &mut scratch[..left.min(SCRATCH)];
            file.read_exact(part)?;
            sum.update(part);
            blob.write_all(part)?;
            left -= part.len();
        }
    }
    let mut delta = vec![0u8; sizes.delta as usize];
    file.read_exact(&mut delta)?;
    sum.update(&delta);
    if sum.finish() != u64::from_le_bytes(get(&head, CHECKSUM_AT)) {
        return Err(LoadError::Corrupt("checksum"));
    }
    let base = match blob {
        Some(blob) => Some(Base::open(blob.finish()?).map_err(LoadError::Corrupt)?),
        None => None,
    };
    let ix = assemble(base, &delta, root).map_err(LoadError::Corrupt)?;
    Ok((ix, meta))
}

/// Cursor over the delta.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let (head, rest) = self.0.split_at_checked(n).ok_or("delta too short")?;
        self.0 = rest;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, &'static str> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// Build the index from the blob and the delta.
fn assemble(base: Option<Base>, delta: &[u8], root: &str) -> Result<VolumeIndex, &'static str> {
    let mut d = Bytes(delta);
    let len = usize::from(d.u8()?);
    if d.take(len)? != root.as_bytes() {
        return Err("root folder");
    }
    let max_record = d.u32()?;
    if u64::from(max_record) > MAX_RECORD {
        return Err("record out of range");
    }
    let packed = base.is_some();
    let mut ix = VolumeIndex::with_capacity(root, 0);
    if let Some(base) = base {
        ix.live = base.len() as u32;
        ix.start_overlay(base);
    }

    let gone = d.u32()?;
    let mut last = None;
    for _ in 0..gone {
        let i = d.u32()? as usize;
        if i >= ix.base_len() || last.is_some_and(|l| l >= i) {
            return Err("bad superseded entry");
        }
        last = Some(i);
        ix.supersede(i);
        ix.live -= 1;
    }

    for _ in 0..d.u32()? {
        let (record, parent) = (d.u32()?, d.u32()?);
        let dir = d.u8()? != 0;
        let len = usize::from(d.u16()?);
        let name = std::str::from_utf8(d.take(len)?).map_err(|_| "name is not UTF-8")?;
        if record == ROOT_RECORD
            || u64::from(record) > MAX_RECORD
            || u64::from(parent) > MAX_RECORD
            || name.is_empty()
            || name.len() > MAX_NAME
            || ix.lookup(u64::from(record)).is_some()
            || ix.live >= NO_ENTRY - 1
            || !ix.push(record, parent, name, dir)
        {
            return Err("bad entry");
        }
        ix.live += 1;
    }
    if !d.0.is_empty() {
        return Err("delta too long");
    }
    ix.max_record = ix.max_record.max(max_record);
    if !packed {
        ix.shrink_to_fit();
    }
    Ok(ix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("lince-cache-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self) -> PathBuf {
            self.0.join(file_name('c'))
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const META: Meta = Meta {
        journal_id: 0x01DC_5EED_0000_0001,
        next_usn: 123_456_789,
        serial: 0xABCD_EF01,
        mft_records: 4242,
        excludes: 0xE0E0,
    };

    /// Names long enough to span several arena chunks, with deletes, in-place
    /// shrinks and growing renames, so tombstones and dead bytes exist.
    fn busy() -> VolumeIndex {
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(20, 5, "Users", true);
        for r in 100..30_000u64 {
            ix.upsert(
                r,
                20,
                &format!("Documentación de la carpeta número {r}.txt"),
                r % 7 == 0,
            );
        }
        for r in (100..30_000u64).step_by(3) {
            ix.remove(r);
        }
        for r in (101..30_000u64).step_by(5) {
            ix.upsert(r, 20, "short.txt", false);
        }
        for r in (102..30_000u64).step_by(11) {
            ix.upsert(
                r,
                20,
                &format!("renamed to a considerably longer file name {r}.bin"),
                false,
            );
        }
        assert!(ix.memory().tombstones > 0 && ix.memory().arena_dead_bytes > 0);
        assert!(ix.arena.chunks.len() > 3 && ix.entries.chunks.len() > 1);
        ix
    }

    /// Same files, whatever the internal form.
    fn same(a: &VolumeIndex, b: &VolumeIndex) {
        assert_eq!(a.live, b.live);
        assert_eq!(a.root_name(), b.root_name());
        assert_eq!(a.logical(), b.logical());
    }

    #[test]
    fn round_trip_keeps_everything() {
        let dir = Dir::new("rt");
        let ix = busy();
        save(&dir.file(), &ix, &META).unwrap();
        let (back, meta) = load(&dir.file(), "C:", |_| true).unwrap();
        assert_eq!(meta, META);
        same(&ix, &back);
        back.assert_ordered();
        let (mut a, mut b) = (String::new(), String::new());
        for r in [20u64, 101, 103, 29_999, 102 + 11 * 100] {
            let (x, y) = (ix.lookup(r), back.lookup(r));
            assert_eq!(x.is_some(), y.is_some());
            if let (Some(x), Some(y)) = (x, y) {
                assert!(ix.full_path(x, &mut a) && back.full_path(y, &mut b));
                assert_eq!(a, b);
            }
        }
        // The loaded index is packed: far less private memory.
        assert!(back.approx_bytes() < ix.approx_bytes() / 10);
    }

    #[test]
    fn loaded_index_keeps_working() {
        let dir = Dir::new("live");
        save(&dir.file(), &busy(), &META).unwrap();
        let (mut ix, _) = load(&dir.file(), "C:", |_| true).unwrap();
        let before = ix.len();
        assert!(ix.upsert(40_000, 20, "fresh.txt", false));
        assert!(ix.upsert(
            104,
            20,
            "a name that is longer than before, for sure.txt",
            false
        ));
        assert!(ix.remove(105 + 5));
        assert_eq!(ix.len(), before); // +1 new, -1 removed
        ix.assert_ordered();
        ix.compact();
        ix.assert_ordered();
        let mut s = String::new();
        assert!(ix.full_path(ix.lookup(40_000).unwrap(), &mut s));
        assert_eq!(s, r"C:\Users\fresh.txt");
        // And the compacted result can be saved and loaded again.
        save(&dir.file(), &ix, &META).unwrap();
        let (again, _) = load(&dir.file(), "C:", |_| true).unwrap();
        same(&ix, &again);
    }

    #[test]
    fn excluded_folders_stay_excluded_after_loading() {
        use crate::usn::{self, REASON_FILE_CREATE};
        let dir = Dir::new("excl");
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "Windows", true);
        ix.upsert(11, 10, "WinSxS", true);
        ix.upsert(12, 11, "x.dll", false);
        let excludes = vec![r"c:\windows\winsxs".to_string()];
        assert_eq!(ix.exclude(&excludes), 2);
        let mut meta = META;
        meta.excludes = fingerprint(&excludes);
        save(&dir.file(), &ix, &meta).unwrap();
        // The snapshot only serves the excludes it was built with.
        let r = load(&dir.file(), "C:", |m| m.excludes == fingerprint(&[]));
        assert!(matches!(r, Err(LoadError::Rejected)));
        let (mut back, _) =
            load(&dir.file(), "C:", |m| m.excludes == fingerprint(&excludes)).unwrap();
        back.set_excludes(&excludes);
        let rec = usn::tests::v2(90, 11, 1, REASON_FILE_CREATE, 0, "new.dll");
        let mut name = String::new();
        assert!(!usn::records(&rec).any(|r| back.apply(&r, &mut name)));
        assert!(back.lookup(90).is_none());
        let rec = usn::tests::v2(91, 10, 2, REASON_FILE_CREATE, 0, "ok.txt");
        assert!(usn::records(&rec).any(|r| back.apply(&r, &mut name)));
    }

    #[test]
    fn minimal_index_round_trips() {
        let dir = Dir::new("min");
        let ix = VolumeIndex::new("D:");
        save(&dir.file(), &ix, &META).unwrap();
        let (back, _) = load(&dir.file(), "D:", |_| true).unwrap();
        same(&ix, &back);
        assert_eq!(back.len(), 0);
    }

    #[test]
    fn missing_file() {
        let dir = Dir::new("none");
        assert!(matches!(
            load(&dir.file(), "C:", |_| true),
            Err(LoadError::Missing)
        ));
    }

    fn saved_bytes(dir: &Dir) -> Vec<u8> {
        save(&dir.file(), &busy(), &META).unwrap();
        fs::read(dir.file()).unwrap()
    }

    fn load_bytes(dir: &Dir, bytes: &[u8]) -> Result<(VolumeIndex, Meta), LoadError> {
        fs::write(dir.file(), bytes).unwrap();
        load(&dir.file(), "C:", |_| true)
    }

    #[test]
    fn any_flipped_byte_is_caught() {
        let dir = Dir::new("flip");
        let good = saved_bytes(&dir);
        // Header, arena lengths, names, entries and map: one byte of each.
        let n = good.len();
        for at in [
            0,
            9,
            20,
            30,
            50,
            60,
            70,
            90,
            100,
            500,
            n / 3,
            n / 2,
            n - 200,
            n - 1,
        ] {
            let mut bad = good.clone();
            bad[at] ^= 0x01;
            assert!(
                load_bytes(&dir, &bad).is_err(),
                "flip at {at} of {n} went unnoticed"
            );
        }
    }

    #[test]
    fn truncated_or_extended_file_is_corrupt() {
        let dir = Dir::new("trunc");
        let good = saved_bytes(&dir);
        for cut in [
            0,
            10,
            HEADER_LEN,
            HEADER_LEN + 3,
            good.len() / 2,
            good.len() - 1,
        ] {
            assert!(
                matches!(load_bytes(&dir, &good[..cut]), Err(LoadError::Corrupt(_))),
                "cut at {cut}"
            );
        }
        let mut longer = good.clone();
        longer.extend_from_slice(b"junk");
        assert!(matches!(
            load_bytes(&dir, &longer),
            Err(LoadError::Corrupt(_))
        ));
    }

    #[test]
    fn garbage_and_wrong_magic() {
        let dir = Dir::new("junk");
        assert!(matches!(
            load_bytes(&dir, &[0xAB; 4000]),
            Err(LoadError::Corrupt(_))
        ));
        let mut bad = saved_bytes(&dir);
        bad[..8].copy_from_slice(b"NOTLINCE");
        assert!(matches!(
            load_bytes(&dir, &bad),
            Err(LoadError::Corrupt("bad magic"))
        ));
    }

    #[test]
    fn other_format_version_is_reported() {
        let dir = Dir::new("ver");
        let mut other = saved_bytes(&dir);
        other[8..12].copy_from_slice(&(FORMAT_VERSION + 1).to_le_bytes());
        match load_bytes(&dir, &other) {
            Err(LoadError::Version(v)) => assert_eq!(v, FORMAT_VERSION + 1),
            r => panic!("expected a version error, got {:?}", r.map(|_| ())),
        }
        // An older file is just as unusable.
        other[8..12].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            load_bytes(&dir, &other),
            Err(LoadError::Version(0))
        ));
    }

    #[test]
    fn huge_counts_do_not_allocate() {
        let dir = Dir::new("huge");
        let mut bad = saved_bytes(&dir);
        // 4 billion entries claimed by a few-MB file.
        bad[64..72].copy_from_slice(&(u32::MAX as u64).to_le_bytes());
        assert!(matches!(load_bytes(&dir, &bad), Err(LoadError::Corrupt(_))));
        bad[48..52].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(load_bytes(&dir, &bad), Err(LoadError::Corrupt(_))));
    }

    #[test]
    fn rejected_by_the_caller_before_reading_the_body() {
        let dir = Dir::new("rej");
        save(&dir.file(), &busy(), &META).unwrap();
        let mut seen = None;
        let r = load(&dir.file(), "C:", |m| {
            seen = Some(*m);
            false
        });
        assert!(matches!(r, Err(LoadError::Rejected)));
        assert_eq!(seen, Some(META));
    }

    #[test]
    fn wrong_root_is_refused() {
        let dir = Dir::new("root");
        save(&dir.file(), &busy(), &META).unwrap();
        assert!(matches!(
            load(&dir.file(), "D:", |_| true),
            Err(LoadError::Corrupt("root folder"))
        ));
    }

    #[test]
    fn save_is_atomic_and_replaces() {
        let dir = Dir::new("atomic");
        let ix = busy();
        save(&dir.file(), &ix, &META).unwrap();
        let first = fs::read(dir.file()).unwrap();
        let tmp = dir.file().with_extension("tmp");
        assert!(!tmp.exists(), "temporary file left behind");
        let mut next = META;
        next.next_usn += 10;
        save(&dir.file(), &ix, &next).unwrap();
        assert!(!tmp.exists());
        assert_ne!(first, fs::read(dir.file()).unwrap());
        assert_eq!(load(&dir.file(), "C:", |_| true).unwrap().1, next);

        // A save that fails keeps the previous snapshot and leaves no debris.
        fs::create_dir(&tmp).unwrap(); // makes File::create(tmp) fail
        assert!(save(&dir.file(), &ix, &META).is_err());
        fs::remove_dir(&tmp).unwrap();
        assert_eq!(load(&dir.file(), "C:", |_| true).unwrap().1, next);
    }

    #[test]
    fn save_creates_the_folder() {
        let dir = Dir::new("mkdir");
        let path = dir.0.join("a").join("b").join(file_name('c'));
        save(&path, &VolumeIndex::new("C:"), &META).unwrap();
        assert!(load(&path, "C:", |_| true).is_ok());
    }

    #[test]
    fn checksum_streams_like_one_buffer() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut whole = Sum::new();
        whole.update(&data);
        for step in [1, 3, 7, 8, 9, 64, 999] {
            let mut s = Sum::new();
            for c in data.chunks(step) {
                s.update(c);
            }
            assert_eq!(s.finish(), whole.finish(), "step {step}");
        }
        let mut other = data.clone();
        other[500] ^= 1;
        let mut s = Sum::new();
        s.update(&other);
        assert_ne!(s.finish(), whole.finish());
        // Length matters even when the extra bytes are zeros.
        let mut a = Sum::new();
        a.update(&[1, 2, 3]);
        let mut b = Sum::new();
        b.update(&[1, 2, 3, 0]);
        assert_ne!(a.finish(), b.finish());
    }

    #[test]
    fn snapshot_decisions() {
        let m = META;
        let ok = |id, serial, first, next| usable(&m, id, serial, first, next);
        assert!(ok(m.journal_id, m.serial, 0, m.next_usn));
        assert!(ok(m.journal_id, m.serial, m.next_usn, m.next_usn + 1000));
        assert!(
            !ok(m.journal_id + 1, m.serial, 0, m.next_usn),
            "journal recreated"
        );
        assert!(
            !ok(m.journal_id, m.serial + 1, 0, m.next_usn),
            "other volume"
        );
        assert!(
            !ok(m.journal_id, m.serial, m.next_usn + 1, m.next_usn + 9),
            "entries aged out"
        );
        assert!(
            !ok(m.journal_id, m.serial, 0, m.next_usn - 1),
            "journal went backwards"
        );

        let a = vec!["c:\\a".to_string(), "c:\\b".to_string()];
        let b = vec!["c:\\b".to_string(), "c:\\a".to_string()];
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert_ne!(fingerprint(&a), fingerprint(&a[..1]));
        assert_ne!(fingerprint(&a), fingerprint(&[]));

        assert!(!worth_saving(0, 0));
        assert!(!worth_saving(0, USN_SLACK - 1));
        assert!(worth_saving(0, USN_SLACK));
        assert!(worth_saving(1, 0));
    }

    #[test]
    fn packed_index_with_changes_round_trips() {
        let dir = Dir::new("packed");
        let mut ix = busy();
        ix.shrink_to_fit();
        // Every kind of change on top of the blob: a new file, a removed one,
        // a replaced one and the renamed folder everything lives in.
        assert!(ix.upsert(40_000, 20, "fresh.txt", false));
        assert!(ix.remove(105));
        assert!(ix.upsert(104, 20, "other.txt", false));
        assert!(ix.upsert(20, 5, "People", true));
        save(&dir.file(), &ix, &META).unwrap();
        let (back, _) = load(&dir.file(), "C:", |_| true).unwrap();
        same(&ix, &back);
        let mut s = String::new();
        assert!(back.full_path(back.lookup(104).unwrap(), &mut s));
        assert_eq!(s, r"C:\People\other.txt");
        assert!(back.lookup(105).is_none());
        // And again from what was just loaded.
        save(&dir.file(), &back, &META).unwrap();
        same(&ix, &load(&dir.file(), "C:", |_| true).unwrap().0);
    }

    /// A blob that passes the checksum but lies about its structure must be
    /// refused or read safely, never panic.
    #[test]
    fn hostile_blob_is_refused_or_harmless() {
        let dir = Dir::new("hostile");
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(20, 5, "Users", true);
        ix.upsert(30, 20, "a.txt", false);
        ix.upsert(31, 99, "orphan.txt", false);
        ix.shrink_to_fit();
        save(&dir.file(), &ix, &META).unwrap();
        let good = fs::read(dir.file()).unwrap();
        let reseal = |bytes: &mut Vec<u8>| {
            let mut sum = Sum::new();
            sum.update(&bytes[..CHECKSUM_AT]);
            sum.update(&bytes[HEADER_LEN..]);
            bytes[CHECKSUM_AT..HEADER_LEN].copy_from_slice(&sum.finish().to_le_bytes());
        };
        let mut refused = 0;
        for at in HEADER_LEN..good.len() {
            for bits in [0x01, 0x80, 0xFF] {
                let mut bad = good.clone();
                bad[at] ^= bits;
                reseal(&mut bad);
                match load_bytes(&dir, &bad) {
                    Err(_) => refused += 1,
                    Ok((ix, _)) => {
                        let mut s = String::new();
                        for h in 0..ix.slots() {
                            let _ = (ix.full_path(h, &mut s), ix.parent_path(h, &mut s));
                            let _ = ix.name(h);
                        }
                        let _ = ix.lookup(20);
                    }
                }
            }
        }
        assert!(refused > 100, "only {refused} refused");
    }
}
