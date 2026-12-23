//! Parsing of `USN_RECORD_V2` / `USN_RECORD_V3` buffers.
//!
//! Pure byte parsing, no Win32: the same code reads the output of
//! `FSCTL_ENUM_USN_DATA` (initial scan) and `FSCTL_READ_USN_JOURNAL` (live
//! updates). Both outputs start with an 8-byte value (next file reference or
//! next USN) followed by packed records; callers strip that prefix.

/// A file or folder was created.
pub const REASON_FILE_CREATE: u32 = 0x0000_0100;
/// A file or folder was deleted.
pub const REASON_FILE_DELETE: u32 = 0x0000_0200;
/// Record carries the name before a rename.
pub const REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
/// Record carries the name after a rename.
pub const REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
/// The file was closed.
#[cfg(test)]
pub const REASON_CLOSE: u32 = 0x8000_0000;

/// `FILE_ATTRIBUTE_DIRECTORY`.
pub const ATTR_DIRECTORY: u32 = 0x10;

/// Low 48 bits of an NTFS file reference number: the MFT record index.
/// The high 16 bits are a sequence number we do not need.
pub const RECORD_MASK: u64 = (1 << 48) - 1;

/// One parsed journal/MFT record. The name stays UTF-16LE bytes borrowed
/// from the buffer until [`UsnRecord::name_into`] decodes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsnRecord<'a> {
    /// MFT record index of the file (low 48 bits of its reference number).
    pub record: u64,
    /// MFT record index of the parent folder.
    pub parent: u64,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    name_utf16: &'a [u8],
}

impl UsnRecord<'_> {
    pub fn is_dir(&self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    /// Decode the UTF-16 name into `out` (cleared first). Unpaired
    /// surrogates become U+FFFD instead of failing.
    pub fn name_into(&self, out: &mut String) {
        out.clear();
        let units = self
            .name_utf16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c));
        out.extend(char::decode_utf16(units).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)));
    }
}

/// Longest record NTFS writes (V3 header plus a 255-unit name, 8-byte
/// aligned): a reply with this much room left was not cut short by the buffer.
pub const MAX_RECORD_LEN: usize = 592;

/// Where each record of one journal batch is last deleted, to skip the work
/// that the delete undoes anyway (temporary files are created, written and
/// deleted within milliseconds). Reusable: it only allocates to grow.
#[derive(Debug, Default)]
pub struct Deletes(
    /// (record, position in the batch), sorted.
    Vec<(u64, u32)>,
);

impl Deletes {
    /// Note the deletes of the records in `buf`.
    pub fn collect(&mut self, buf: &[u8]) {
        self.0.clear();
        self.0.extend(
            records(buf)
                .enumerate()
                .filter(|(_, r)| r.reason & REASON_FILE_DELETE != 0)
                .map(|(at, r)| (r.record, at as u32)),
        );
        self.0.sort_unstable();
    }

    /// Can the record at position `at` of the collected batch be left out,
    /// because the same file is deleted later on? Never for folders: what is
    /// created inside one may be moved out before the folder goes, and needs
    /// it to be there meanwhile.
    pub fn supersedes(&self, rec: &UsnRecord<'_>, at: usize) -> bool {
        if rec.is_dir() {
            return false;
        }
        let end = self.0.partition_point(|&(r, _)| r <= rec.record);
        self.0[..end]
            .last()
            .is_some_and(|&(r, last)| r == rec.record && at < last as usize)
    }
}

/// Iterator over the packed records of a buffer (without the 8-byte prefix).
/// Stops at the first record with an impossible length; skips versions other
/// than 2 and 3. Records that could not be read are counted, see
/// [`Records::dropped`].
pub struct Records<'a> {
    buf: &'a [u8],
    dropped: u32,
}

impl Records<'_> {
    /// Records lost so far because they were malformed: too short, a name
    /// outside the record, or a bad length that ended the buffer early
    /// (counted once; the records after it are unknown). Records of other
    /// versions are skipped on purpose and not counted. Meaningful once the
    /// iterator is exhausted.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }
}

/// Iterate the records in `buf`.
pub fn records(buf: &[u8]) -> Records<'_> {
    Records { buf, dropped: 0 }
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn u64_at(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

/// Read the leading 8-byte value (next USN / next file reference).
pub fn prefix_u64(buf: &[u8]) -> Option<u64> {
    (buf.len() >= 8).then(|| u64_at(buf, 0))
}

/// Field offsets that differ between V2 and V3 (after the 8-byte header).
struct Layout {
    parent: usize,
    usn: usize,
    reason: usize,
    attributes: usize,
    name_len: usize,
    name_off: usize,
    min_len: usize,
}

const V2: Layout = Layout {
    parent: 16,
    usn: 24,
    reason: 40,
    attributes: 52,
    name_len: 56,
    name_off: 58,
    min_len: 60,
};

// V3 uses 128-bit file ids; on NTFS the low 64 bits are the reference number.
const V3: Layout = Layout {
    parent: 24,
    usn: 40,
    reason: 56,
    attributes: 68,
    name_len: 72,
    name_off: 74,
    min_len: 76,
};

impl<'a> Iterator for Records<'a> {
    type Item = UsnRecord<'a>;

    fn next(&mut self) -> Option<UsnRecord<'a>> {
        loop {
            let b = self.buf;
            if b.len() < 8 {
                // Leftover bytes that cannot even hold a record header.
                self.dropped += u32::from(!b.is_empty());
                self.buf = &[];
                return None;
            }
            let len = u32_at(b, 0) as usize;
            if len < 8 || len > b.len() {
                self.dropped += 1;
                self.buf = &[];
                return None;
            }
            let rec = &b[..len];
            self.buf = &b[len..];
            let layout = match u16_at(rec, 4) {
                2 => &V2,
                3 => &V3,
                _ => continue,
            };
            if len < layout.min_len {
                self.dropped += 1;
                continue;
            }
            let name_len = u16_at(rec, layout.name_len) as usize;
            let name_off = u16_at(rec, layout.name_off) as usize;
            let Some(name_utf16) = rec.get(name_off..name_off + name_len) else {
                self.dropped += 1;
                continue;
            };
            return Some(UsnRecord {
                record: u64_at(rec, 8) & RECORD_MASK,
                parent: u64_at(rec, layout.parent) & RECORD_MASK,
                usn: u64_at(rec, layout.usn) as i64,
                reason: u32_at(rec, layout.reason),
                attributes: u32_at(rec, layout.attributes),
                name_utf16,
            });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build a USN_RECORD_V2 the way NTFS lays it out (8-byte aligned).
    pub fn v2(frn: u64, parent: u64, usn: i64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (60 + name.len()).div_ceil(8) * 8;
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&2u16.to_le_bytes());
        r[8..16].copy_from_slice(&frn.to_le_bytes());
        r[16..24].copy_from_slice(&parent.to_le_bytes());
        r[24..32].copy_from_slice(&usn.to_le_bytes());
        r[40..44].copy_from_slice(&reason.to_le_bytes());
        r[52..56].copy_from_slice(&attrs.to_le_bytes());
        r[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[58..60].copy_from_slice(&60u16.to_le_bytes());
        r[60..60 + name.len()].copy_from_slice(&name);
        r
    }

    fn v3(frn: u64, parent: u64, reason: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (76 + name.len()).div_ceil(8) * 8;
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&3u16.to_le_bytes());
        r[8..16].copy_from_slice(&frn.to_le_bytes());
        r[24..32].copy_from_slice(&parent.to_le_bytes());
        r[56..60].copy_from_slice(&reason.to_le_bytes());
        r[72..74].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[74..76].copy_from_slice(&76u16.to_le_bytes());
        r[76..76 + name.len()].copy_from_slice(&name);
        r
    }

    #[test]
    fn parses_v2_records_and_masks_sequence_numbers() {
        let seq = 0x0007_u64 << 48;
        let mut buf = v2(
            seq | 1234,
            seq | 5,
            99,
            REASON_FILE_CREATE,
            ATTR_DIRECTORY,
            "Fotos",
        );
        buf.extend(v2(
            1235,
            1234,
            100,
            REASON_FILE_DELETE | REASON_CLOSE,
            0x20,
            "año ñ.txt",
        ));
        let recs: Vec<_> = records(&buf).collect();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].record, 1234);
        assert_eq!(recs[0].parent, 5);
        assert_eq!(recs[0].usn, 99);
        assert!(recs[0].is_dir());
        assert_eq!(recs[0].reason, REASON_FILE_CREATE);
        let mut name = String::new();
        recs[0].name_into(&mut name);
        assert_eq!(name, "Fotos");
        assert!(!recs[1].is_dir());
        recs[1].name_into(&mut name);
        assert_eq!(name, "año ñ.txt");
        assert_eq!(recs[1].reason & REASON_FILE_DELETE, REASON_FILE_DELETE);
    }

    #[test]
    fn parses_v3_and_skips_unknown_versions() {
        let mut buf = v3(42, 5, REASON_RENAME_NEW_NAME, "new.md");
        // A version-4 (range tracking) record must be skipped, not stop parsing.
        let mut v4 = vec![0u8; 40];
        v4[0..4].copy_from_slice(&40u32.to_le_bytes());
        v4[4..6].copy_from_slice(&4u16.to_le_bytes());
        buf.extend(v4);
        buf.extend(v2(43, 42, 0, REASON_FILE_CREATE, 0, "x"));
        let mut it = records(&buf);
        let recs: Vec<_> = it.by_ref().collect();
        assert_eq!(it.dropped(), 0, "a skipped version is not a loss");
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].record, 42);
        let mut name = String::new();
        recs[0].name_into(&mut name);
        assert_eq!(name, "new.md");
        assert_eq!(recs[1].record, 43);
    }

    #[test]
    fn malformed_input_stops_without_panicking() {
        let mut buf = v2(1, 5, 0, 0, 0, "ok");
        let good = buf.len();
        buf.extend([0xFF; 13]); // garbage length field
        let mut it = records(&buf);
        assert_eq!(it.by_ref().count(), 1);
        assert_eq!(it.dropped(), 1, "the garbage is reported");
        assert_eq!(records(&buf[..good - 1]).count(), 0);
        assert_eq!(records(&[]).count(), 0);
        assert_eq!(records(&[]).dropped(), 0);
        // Trailing bytes too short for a header are a loss too.
        let mut it = records(&buf[..good + 3]);
        assert_eq!(it.by_ref().count(), 1);
        assert_eq!(it.dropped(), 1);
        // Name pointing past the record is skipped, and counted.
        let mut bad = v2(1, 5, 0, 0, 0, "ab");
        bad[58..60].copy_from_slice(&500u16.to_le_bytes());
        let mut it = records(&bad);
        assert_eq!(it.by_ref().count(), 0);
        assert_eq!(it.dropped(), 1);
        // A record shorter than its version's fixed part is counted.
        let mut short = vec![0u8; 24];
        short[0..4].copy_from_slice(&24u32.to_le_bytes());
        short[4..6].copy_from_slice(&2u16.to_le_bytes());
        let mut it = records(&short);
        assert_eq!(it.by_ref().count(), 0);
        assert_eq!(it.dropped(), 1);
        assert_eq!(prefix_u64(&[1, 0, 0, 0, 0, 0, 0, 0, 9]), Some(1));
        assert_eq!(prefix_u64(&[1, 2]), None);
    }

    #[test]
    fn unpaired_surrogate_is_replaced() {
        let mut r = v2(1, 5, 0, 0, 0, "ab");
        r[60..62].copy_from_slice(&0xD800u16.to_le_bytes());
        let rec = records(&r).next().unwrap();
        let mut s = String::new();
        rec.name_into(&mut s);
        assert_eq!(s, "\u{FFFD}b");
    }
}
