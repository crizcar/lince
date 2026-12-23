//! Searching one or more [`VolumeIndex`]es. Pure, no Win32.
//!
//! Two passes over a packed index. First the distinct names: a
//! case-insensitive byte prefilter of the query terms, then lowercase and
//! score the ones that pass with [`lince_core::rank::score_lowered`], once per
//! name however many entries share it. Then the entries: those whose name
//! scored compete for the top-k. Entries changed since the index was packed
//! (or all of them, before) are matched one by one. Large indexes are split
//! into units handled by the thread pool, each worker keeping its own top-k.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering as AtOrd};

use lince_core::{Action, Cancel, Hit, Kind, Query, rank};

use crate::index::base::{Base, Group};
use crate::index::{ENTRY_SHIFT, VolumeIndex};

/// Below this many entries a search runs on the calling thread only.
pub const PARALLEL_THRESHOLD: usize = 200_000;
/// Items per unit of work; cancellation is checked between them.
const CANCEL_EVERY: usize = 4096;
/// Top of the "every term is a substring" band of `lince_core::rank`.
const SUBSTRING_MAX: u32 = 700;

/// Highest score a name that does not start with the query can get.
fn non_prefix_max() -> u32 {
    SUBSTRING_MAX + Kind::Folder.weight().max(Kind::File.weight())
}

/// Normalize exclude prefixes: lowercase, no trailing separator, and `\` as the
/// separator except in absolute Unix paths (`/home/me`).
pub fn normalize_excludes(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|p| p.trim().to_lowercase())
        .map(|p| {
            if p.starts_with('/') {
                p.trim_end_matches('/').to_string()
            } else {
                p.replace('/', "\\").trim_end_matches('\\').to_string()
            }
        })
        .filter(|p| !p.is_empty())
        .collect()
}

/// Folders at the top of every volume that never hold anything worth
/// finding, always left out of the index (lowercase).
const ALWAYS_EXCLUDED: [&str; 2] = ["$recycle.bin", "system volume information"];

/// The exclude prefixes that apply to the volume called `root` (e.g. `C:`):
/// those of `user` (from [`normalize_excludes`]) lying on it, plus
/// [`ALWAYS_EXCLUDED`], which need no configuration.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn volume_excludes(root: &str, user: &[String]) -> Vec<String> {
    let root = root.to_lowercase();
    let mut out: Vec<String> = user
        .iter()
        .filter(|p| is_excluded(p, std::slice::from_ref(&root)))
        .cloned()
        .collect();
    for name in ALWAYS_EXCLUDED {
        let p = format!("{root}\\{name}");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `true` if `lower_path` is one of `prefixes` or lies inside one.
pub(crate) fn is_excluded(lower_path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|p| {
        let sep = if p.starts_with('/') { b'/' } else { b'\\' };
        lower_path.starts_with(p.as_str())
            && lower_path.as_bytes().get(p.len()).is_none_or(|&b| b == sep)
    })
}

/// One query term, ready for byte matching.
struct Term {
    bytes: Vec<u8>,
    ascii: bool,
}

/// The rarest byte of the longest ASCII term. The search finds it with
/// SIMD (`memchr2`, both cases) across the distinct names, then checks
/// the term around it, instead of visiting every name.
struct Anchor {
    needle: Vec<u8>,
    at: usize,
    lo: u8,
    up: u8,
}

/// Rough frequency of a lowercase byte in file names (higher = commoner).
fn commonness(b: u8) -> u8 {
    match b {
        b'e' | b'a' | b'i' | b'o' | b's' | b't' | b'n' | b'r' => 9,
        b'l' | b'c' | b'.' | b'd' | b'm' | b'p' | b'u' => 8,
        b'g' | b'f' | b'b' | b'h' | b'_' | b'-' | b'0'..=b'9' | b'y' | b'w' | b'x' | b' ' => 6,
        b'v' | b'k' => 4,
        b'j' | b'q' | b'z' => 2,
        _ => 1,
    }
}

/// Case-insensitive prefilter for all query terms.
pub struct Prefilter {
    terms: Vec<Term>,
    min_len: usize,
    anchor: Option<Anchor>,
}

impl Prefilter {
    pub fn new(query: &Query) -> Self {
        let mut terms: Vec<Term> = query
            .terms
            .iter()
            .map(|t| Term {
                bytes: t.as_bytes().to_vec(),
                ascii: t.is_ascii(),
            })
            .collect();
        // Longest term first: it rejects the most names.
        terms.sort_by_key(|t| Reverse(t.bytes.len()));
        let min_len = terms.first().map_or(0, |t| t.bytes.len());
        // The anchor comes from the longest ASCII term, so a non-ASCII term
        // ("ñandú mp3") no longer turns the anchored search off.
        let anchor = terms
            .iter()
            .find(|t| t.ascii && !t.bytes.is_empty())
            .map(|t| {
                let at = (0..t.bytes.len())
                    .min_by_key(|&i| commonness(t.bytes[i]))
                    .unwrap_or(0);
                let lo = t.bytes[at];
                Anchor {
                    needle: t.bytes.clone(),
                    at,
                    lo,
                    up: lo.to_ascii_uppercase(),
                }
            });
        Prefilter {
            terms,
            min_len,
            anchor,
        }
    }

    /// May every term appear in `name` (case-insensitively)?
    /// Exact for ASCII; non-ASCII falls back to Unicode lowercasing.
    #[inline]
    pub fn matches(&self, name: &[u8], scratch: &mut String) -> bool {
        if name.len() < self.min_len {
            return false;
        }
        let mut lowered = false;
        for t in &self.terms {
            let found = if t.ascii {
                contains_ascii_ci(name, &t.bytes)
            } else {
                if name.is_ascii() {
                    return false;
                }
                if !lowered {
                    lower_into(name, scratch);
                    lowered = true;
                }
                memchr::memmem::find(scratch.as_bytes(), &t.bytes).is_some()
            };
            if !found {
                return false;
            }
        }
        true
    }
}

/// ASCII case-insensitive substring test; `needle` is already lowercase.
#[inline]
fn contains_ascii_ci(hay: &[u8], needle: &[u8]) -> bool {
    let n = needle.len();
    if n == 0 {
        return true;
    }
    if n > hay.len() {
        return false;
    }
    // For a lowercase letter, `b | 0x20` folds its uppercase form onto it;
    // anything else must match exactly.
    let first = needle[0];
    let fold = if first.is_ascii_lowercase() { 0x20 } else { 0 };
    let rest = &needle[1..];
    let last = hay.len() - n;
    hay[..=last]
        .iter()
        .enumerate()
        .any(|(i, &b)| b | fold == first && hay[i + 1..i + n].eq_ignore_ascii_case(rest))
}

/// Lowercase a UTF-8 name into `out` without allocating for ASCII names.
fn lower_into(name: &[u8], out: &mut String) {
    out.clear();
    if let Some(s) = name
        .is_ascii()
        .then(|| std::str::from_utf8(name).ok())
        .flatten()
    {
        out.push_str(s);
        out.make_ascii_lowercase();
    } else {
        let s = String::from_utf8_lossy(name);
        out.extend(s.chars().flat_map(char::to_lowercase));
    }
}

/// A scored entry. Order: higher score, then shorter name, then lower MFT
/// record (the order of a fresh scan).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cand {
    score: u32,
    name_len: u16,
    vol: u16,
    record: u32,
    handle: u32,
}

impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.score
            .cmp(&o.score)
            .then(o.name_len.cmp(&self.name_len))
            .then(o.vol.cmp(&self.vol))
            .then(o.record.cmp(&self.record))
    }
}
impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

fn kind(dir: bool) -> Kind {
    if dir { Kind::Folder } else { Kind::File }
}

/// A piece of work.
#[derive(Debug, Clone, Copy)]
enum Unit {
    /// Score names `from..to` of a name group of a packed index.
    Names {
        vol: usize,
        group: Group,
        from: usize,
        to: usize,
    },
    /// Rank the packed entries of bitmap words `from..to`.
    Packed { vol: usize, from: usize, to: usize },
    /// Match the entries changed since the index was packed.
    Overlay { vol: usize },
    /// Match one chunk of an index that was never packed.
    Chunk { vol: usize, chunk: usize },
}

/// A name that passed the prefilter but is not scored yet: scoring waits
/// until an entry with it can still reach the top-k. `STARTS` if the name
/// starts with the query.
const PENDING: u16 = u16::MAX - 1;
const STARTS: u16 = u16::MAX;

/// Per distinct name of a packed index: 0 (no match), [`PENDING`],
/// [`STARTS`] or its score (at most `rank::EXACT`).
#[derive(Default)]
struct Scores {
    of: Vec<AtomicU16>,
    any: AtomicBool,
}

/// Per-worker state: bounded min-heap and reusable buffers.
struct Worker<'a> {
    vols: &'a [&'a VolumeIndex],
    scores: &'a [Scores],
    query: &'a Query,
    filter: &'a Prefilter,
    excludes: &'a [String],
    k: usize,
    heap: BinaryHeap<Reverse<Cand>>,
    lower: String,
    scratch: String,
    path: String,
}

impl Worker<'_> {
    /// Do one unit. `false` if cancelled.
    fn run(&mut self, unit: Unit, cancel: &Cancel) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        match unit {
            Unit::Names {
                vol,
                group,
                from,
                to,
            } => {
                if let Some(base) = self.vols[vol].base() {
                    self.score_names(vol, base, group, from, to);
                }
            }
            Unit::Packed { vol, from, to } => {
                if let Some(base) = self.vols[vol].base() {
                    self.rank_packed(vol, base, from, to);
                }
            }
            Unit::Overlay { vol } => {
                let ix = self.vols[vol];
                let Some(map) = ix.overlay() else { return true };
                for (n, (&record, &slot)) in map.iter().enumerate() {
                    if n % CANCEL_EVERY == 0 && cancel.is_cancelled() {
                        return false;
                    }
                    let slot = slot as usize;
                    let e = ix.loose_chunks()[slot >> ENTRY_SHIFT][slot % (1 << ENTRY_SHIFT)];
                    let name = ix.slot_name(e);
                    if self.filter.matches(name, &mut self.scratch) {
                        self.consider(vol, ix.loose_handle(slot), record, name, e.is_dir());
                    }
                }
            }
            Unit::Chunk { vol, chunk } => {
                let ix = self.vols[vol];
                let first = chunk << ENTRY_SHIFT;
                for (j, &e) in ix.loose_chunks()[chunk].iter().enumerate() {
                    if j % CANCEL_EVERY == 0 && cancel.is_cancelled() {
                        return false;
                    }
                    let slot = first + j;
                    let name = ix.slot_name(e);
                    if slot != 0 && !e.is_deleted() && self.filter.matches(name, &mut self.scratch)
                    {
                        self.consider(vol, slot, slot as u32, name, e.is_dir());
                    }
                }
            }
        }
        true
    }

    /// Score names `from..to` of `group`: they are `group.len` bytes each,
    /// back to back, so a byte position gives its name by division.
    fn score_names(&mut self, vol: usize, base: &Base, group: Group, from: usize, to: usize) {
        let len = group.len;
        let hay = &base.group_names(&group)[from * len..to * len];
        let scores = &self.scores[vol];
        let first = group.first + from;
        let q = self.query.lower.as_bytes();
        let mut any = false;
        let mut mark = |k: usize, name: &[u8]| {
            let starts = q.is_ascii() && len >= q.len() && name[..q.len()].eq_ignore_ascii_case(q);
            let state = if starts { STARTS } else { PENDING };
            scores.of[first + k].store(state, AtOrd::Relaxed);
            any = true;
        };
        let Some(a) = &self.filter.anchor else {
            for (k, name) in hay.chunks_exact(len).enumerate() {
                if self.filter.matches(name, &mut self.scratch) {
                    mark(k, name);
                }
            }
            if any {
                scores.any.store(true, AtOrd::Relaxed);
            }
            return;
        };
        let (n, at) = (a.needle.len(), a.at);
        let mut pos = 0usize;
        while let Some(p) = memchr::memchr2(a.lo, a.up, &hay[pos..]) {
            let hit = pos + p;
            pos = hit + 1;
            let (k, within) = (hit / len, hit % len);
            if within < at
                || within - at + n > len
                || !hay[hit - at..hit - at + n].eq_ignore_ascii_case(&a.needle)
            {
                continue;
            }
            let name = &hay[k * len..(k + 1) * len];
            // Other terms (if any) still have to match this name.
            if self.filter.terms.len() == 1 || self.filter.matches(name, &mut self.scratch) {
                mark(k, name);
            }
            // One result per name: skip the rest of it.
            pos = (k + 1) * len;
        }
        // Once per unit: a flag written per match would bounce between cores.
        if any {
            scores.any.store(true, AtOrd::Relaxed);
        }
    }

    /// Offer every packed entry of bitmap words `from..to` whose name scored.
    fn rank_packed(&mut self, vol: usize, base: &Base, from: usize, to: usize) {
        let ix = self.vols[vol];
        let scores = &self.scores[vol].of;
        let mut i = base.rank_of_word(from);
        for w in from..to {
            let mut word = base.word(w);
            while word != 0 {
                let record = (w * 64) as u32 + word.trailing_zeros();
                word &= word - 1;
                let entry = i;
                i += 1;
                let id = base.name_id(entry);
                let mut state = scores[id].load(AtOrd::Relaxed);
                if state == 0 {
                    continue;
                }
                if state >= PENDING {
                    if state == PENDING && self.only_prefixes_left() {
                        continue;
                    }
                    lower_into(base.name(id), &mut self.lower);
                    // Another worker may do the same: the result is the same.
                    state = rank::score_lowered(self.query, &self.lower).map_or(0, |s| s as u16);
                    scores[id].store(state, AtOrd::Relaxed);
                    if state == 0 {
                        continue;
                    }
                }
                let score = u32::from(state) + kind(base.is_dir(entry)).weight();
                if self.beats(score) && !ix.is_gone(entry) {
                    let len = base.name(id).len();
                    self.offer(Cand {
                        score,
                        name_len: len as u16,
                        vol: vol as u16,
                        record,
                        handle: (entry + 1) as u32,
                    });
                }
            }
        }
    }

    /// Could a candidate with this score enter the top-k?
    #[inline]
    fn beats(&self, score: u32) -> bool {
        self.heap.len() < self.k || self.heap.peek().is_none_or(|m| score >= m.0.score)
    }

    /// A name that does not start with the query scores at most
    /// `non_prefix_max`: is the top-k already above that?
    #[inline]
    fn only_prefixes_left(&self) -> bool {
        self.heap.len() >= self.k
            && self
                .heap
                .peek()
                .is_some_and(|m| m.0.score > non_prefix_max())
            && self.query.lower.is_ascii()
    }

    /// Score an entry (already prefiltered) and offer it to the top-k.
    #[inline]
    fn consider(&mut self, vol: usize, handle: usize, record: u32, name: &[u8], dir: bool) {
        // Cheap bound, before lowercasing and scoring.
        if self.only_prefixes_left() {
            let q = self.query.lower.as_bytes();
            if name.len() < q.len() || !name[..q.len()].eq_ignore_ascii_case(q) {
                return;
            }
        }
        lower_into(name, &mut self.lower);
        let Some(s) = rank::score_lowered(self.query, &self.lower) else {
            return;
        };
        self.offer(Cand {
            score: s + kind(dir).weight(),
            name_len: name.len() as u16,
            vol: vol as u16,
            record,
            handle: handle as u32,
        });
    }

    #[inline]
    fn offer(&mut self, cand: Cand) {
        if self.heap.len() >= self.k && self.heap.peek().is_some_and(|m| cand <= m.0) {
            return;
        }
        // Only entries that can be shown may take a place in the top-k: an
        // orphan (parent not indexed) that got in would push out a valid hit.
        let ix = self.vols[cand.vol as usize];
        if self.excludes.is_empty() {
            if !ix.has_path(cand.handle as usize) {
                return;
            }
        } else {
            if !ix.full_path(cand.handle as usize, &mut self.path) {
                return;
            }
            lower_into(self.path.as_bytes(), &mut self.scratch);
            if is_excluded(&self.scratch, self.excludes) {
                return;
            }
        }
        if self.heap.len() >= self.k {
            self.heap.pop();
        }
        self.heap.push(Reverse(cand));
    }
}

/// Search `vols` for `query`, pushing at most `limit` hits into `out`.
/// `excludes` must come from [`normalize_excludes`]. Pushes nothing if
/// cancelled.
pub fn search(
    vols: &[&VolumeIndex],
    query: &Query,
    limit: usize,
    excludes: &[String],
    cancel: &Cancel,
    out: &mut Vec<Hit>,
) {
    if query.is_empty() || limit == 0 || vols.is_empty() {
        return;
    }
    let filter = Prefilter::new(query);
    let scores: Vec<Scores> = vols
        .iter()
        .map(|v| {
            let names = v.base().map_or(0, |b| b.unique());
            Scores {
                of: std::iter::repeat_with(AtomicU16::default)
                    .take(names)
                    .collect(),
                any: AtomicBool::new(false),
            }
        })
        .collect();
    // `offer` only admits entries with a valid path, so `limit` is enough.
    let k = limit;
    let new_worker = || Worker {
        vols,
        scores: &scores,
        query,
        filter: &filter,
        excludes,
        k,
        heap: BinaryHeap::with_capacity(k + 1),
        lower: String::new(),
        scratch: String::new(),
        path: String::new(),
    };
    let total: usize = vols.iter().map(|v| v.slots()).sum();
    let helpers = if total > PARALLEL_THRESHOLD {
        crate::pool::helpers()
    } else {
        0
    };
    // Run `units` on the caller and the helpers; every participant returns
    // its heap. `None` if cancelled, or if one of them panicked.
    let pass = |units: &[Unit]| -> Option<Vec<BinaryHeap<Reverse<Cand>>>> {
        let next = AtomicUsize::new(0);
        let aborted = AtomicBool::new(false);
        let heaps: parking_lot::Mutex<Vec<BinaryHeap<Reverse<Cand>>>> =
            parking_lot::Mutex::new(Vec::with_capacity(helpers + 1));
        let started = AtomicUsize::new(0);
        crate::pool::broadcast(helpers, &|| {
            started.fetch_add(1, AtOrd::Relaxed);
            let mut w = new_worker();
            while let Some(&unit) = units.get(next.fetch_add(1, AtOrd::Relaxed)) {
                if aborted.load(AtOrd::Relaxed) || !w.run(unit, cancel) {
                    aborted.store(true, AtOrd::Relaxed);
                    break;
                }
            }
            heaps.lock().push(w.heap);
        });
        let heaps = heaps.into_inner();
        (heaps.len() == started.load(AtOrd::Relaxed)
            && !aborted.load(AtOrd::Relaxed)
            && !cancel.is_cancelled())
        .then_some(heaps)
    };

    // First pass: score the distinct names of the packed indexes.
    let mut units = Vec::new();
    for (vol, v) in vols.iter().enumerate() {
        let Some(base) = v.base() else { continue };
        for &group in base.groups().iter().filter(|g| g.len >= filter.min_len) {
            for from in (0..group.count).step_by(CANCEL_EVERY) {
                let to = (from + CANCEL_EVERY).min(group.count);
                units.push(Unit::Names {
                    vol,
                    group,
                    from,
                    to,
                });
            }
        }
    }
    if !units.is_empty() && pass(&units).is_none() {
        return;
    }
    // Second pass: rank the entries.
    units.clear();
    for (vol, v) in vols.iter().enumerate() {
        if let Some(base) = v.base() {
            if scores[vol].any.load(AtOrd::Relaxed) {
                let step = CANCEL_EVERY / 64;
                for from in (0..base.words()).step_by(step) {
                    let to = (from + step).min(base.words());
                    units.push(Unit::Packed { vol, from, to });
                }
            }
            units.push(Unit::Overlay { vol });
        } else {
            units.extend((0..v.loose_chunks().len()).map(|chunk| Unit::Chunk { vol, chunk }));
        }
    }
    let Some(heaps) = pass(&units) else { return };

    let mut best: Vec<Cand> = heaps
        .into_iter()
        .flat_map(|h| h.into_iter().map(|r| r.0))
        .collect();
    best.sort_unstable_by(|a, b| b.cmp(a));
    let mut path = String::new();
    let mut parent = String::new();
    let mut pushed = 0;
    for c in best {
        if pushed == limit {
            break;
        }
        let ix = vols[c.vol as usize];
        let i = c.handle as usize;
        // Cannot fail (`offer` checked it, and the index is read-locked).
        if !ix.full_path(i, &mut path) || !ix.parent_path(i, &mut parent) {
            continue;
        }
        out.push(Hit {
            kind: kind(ix.is_dir(i)),
            title: ix.name(i).to_string(),
            subtitle: parent.clone(),
            score: c.score,
            matched: rank::match_ranges(query, ix.name(i)),
            action: Action::OpenPath(PathBuf::from(path.as_str())),
        });
        pushed += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::ROOT_RECORD;
    use lince_core::CancelSource;
    use std::collections::BTreeMap;

    fn ix() -> VolumeIndex {
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "Windows", true);
        ix.upsert(11, 10, "WinSxS", true);
        ix.upsert(12, 11, "notepad.exe", false);
        ix.upsert(13, 10, "notepad.exe", false);
        ix.upsert(14, 5, "Notes", true);
        ix.upsert(15, 14, "my notepad notes.txt", false);
        ix.upsert(16, 14, "Notepad", true);
        ix.upsert(17, 14, "README.md", false);
        ix.upsert(18, 14, "Canción ÑANDÚ.mp3", false);
        ix.upsert(19, 999, "notepad orphan", false);
        ix
    }

    fn packed(mut ix: VolumeIndex) -> VolumeIndex {
        ix.shrink_to_fit();
        ix
    }

    fn run(vols: &[&VolumeIndex], q: &str, limit: usize, ex: &[&str]) -> Vec<Hit> {
        let ex: Vec<String> = ex.iter().map(|s| s.to_string()).collect();
        let mut out = Vec::new();
        search(
            vols,
            &Query::new(q),
            limit,
            &normalize_excludes(&ex),
            &Cancel::never(),
            &mut out,
        );
        out
    }

    fn paths(hits: &[Hit]) -> Vec<String> {
        hits.iter()
            .map(|h| h.action.path().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn prefilter_case_folding() {
        let mut s = String::new();
        let f = Prefilter::new(&Query::new("PAD exe"));
        assert!(f.matches(b"NotePad.EXE", &mut s));
        assert!(!f.matches(b"notepad.txt", &mut s));
        let f = Prefilter::new(&Query::new("ñandú"));
        assert!(f.matches("Canción ÑANDÚ.mp3".as_bytes(), &mut s));
        assert!(!f.matches(b"nandu.mp3", &mut s));
        assert!(contains_ascii_ci(b"abcABC", b"cab"));
        assert!(!contains_ascii_ci(b"ab", b"abc"));
    }

    fn anchor_of(q: &str) -> Option<String> {
        Prefilter::new(&Query::new(q))
            .anchor
            .map(|a| String::from_utf8(a.needle).unwrap())
    }

    #[test]
    fn anchor_is_longest_ascii_term() {
        assert_eq!(anchor_of("notepad"), Some("notepad".into()));
        assert_eq!(anchor_of("ab defgh c"), Some("defgh".into()));
        // A longer non-ASCII term does not take the anchor away.
        assert_eq!(anchor_of("ñandú mp3"), Some("mp3".into()));
        assert_eq!(anchor_of("mp3 ñandú"), Some("mp3".into()));
        assert_eq!(anchor_of("canción ñandú x"), Some("x".into()));
        // Only non-ASCII terms: nothing to anchor on.
        assert_eq!(anchor_of("ñandú"), None);
        assert_eq!(anchor_of("ñandú canción"), None);
    }

    #[test]
    fn anchored_search_with_non_ascii_term_matches_brute_force() {
        let mut ix = VolumeIndex::new("C:");
        let names = [
            "Canción ÑANDÚ.mp3",
            "ñandú.mp3",
            "ñandú.txt",
            "nandu.mp3",
            "MP3 ñandú notes",
            "mp3",
            "cancion mp3",
            "ÑANDÚ",
            "x.MP3",
        ];
        for (r, n) in names.iter().enumerate() {
            ix.upsert(100 + r as u64, 5, n, r % 4 == 3);
        }
        for q in [
            "ñandú mp3",
            "mp3 ñandú",
            "ÑANDÚ MP3",
            "ñ mp3",
            "canción mp3",
        ] {
            let query = Query::new(q);
            let mut want: Vec<String> = (1..ix.slots())
                .filter(|&i| rank::score_text(&query, ix.name(i)).is_some())
                .map(|i| ix.name(i).to_string())
                .collect();
            let mut got: Vec<String> = run(&[&ix], q, 20, &[])
                .into_iter()
                .map(|h| h.title)
                .collect();
            want.sort();
            got.sort();
            assert_eq!(got, want, "query {q}");
            assert!(!want.is_empty(), "query {q} should match something");
        }
    }

    #[test]
    fn hits_carry_matched_char_ranges() {
        for ix in [ix(), packed(ix())] {
            let hits = run(&[&ix], "notepad", 10, &[]);
            let by = |t: &str| hits.iter().find(|h| h.title == t).unwrap().matched.clone();
            assert_eq!(by("Notepad"), vec![0..7]);
            assert_eq!(by("my notepad notes.txt"), vec![3..10]);
            let hits = run(&[&ix], "ñandú", 10, &[]);
            assert_eq!(hits[0].matched, vec![8..13]);
        }
    }

    #[test]
    fn ranking_order() {
        for ix in [ix(), packed(ix())] {
            let hits = run(&[&ix], "notepad", 10, &[]);
            let p = paths(&hits);
            // Exact folder beats exact-prefix files, which beat word matches.
            assert_eq!(p[0], r"C:\Notes\Notepad");
            assert_eq!(hits[0].kind, Kind::Folder);
            assert_eq!(hits[0].subtitle, r"C:\Notes");
            assert!(p[1..3].contains(&r"C:\Windows\notepad.exe".to_string()));
            assert!(p[1..3].contains(&r"C:\Windows\WinSxS\notepad.exe".to_string()));
            assert_eq!(p[3], r"C:\Notes\my notepad notes.txt");
            assert_eq!(p.len(), 4, "orphan dropped: {p:?}");
            assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
            assert_eq!(hits[1].title, "notepad.exe");
        }
    }

    #[test]
    fn all_terms_against_name_only() {
        for ix in [ix(), packed(ix())] {
            assert_eq!(
                paths(&run(&[&ix], "readme md", 5, &[])),
                vec![r"C:\Notes\README.md"]
            );
            // "notes" is in the path of README.md, not its name.
            assert!(run(&[&ix], "notes readme", 5, &[]).is_empty());
            assert_eq!(run(&[&ix], "ÑANDÚ", 5, &[]).len(), 1);
            assert!(run(&[&ix], "C:", 5, &[]).is_empty(), "root not searchable");
        }
    }

    #[test]
    fn excludes_prefixes() {
        for ix in [ix(), packed(ix())] {
            let p = paths(&run(&[&ix], "notepad.exe", 10, &["c:/windows/winsxs/"]));
            assert_eq!(p, vec![r"C:\Windows\notepad.exe"]);
            // Boundary: "C:\Win" must not exclude "C:\Windows".
            assert_eq!(run(&[&ix], "notepad.exe", 10, &[r"C:\Win"]).len(), 2);
            // Excluding the folder itself.
            assert!(run(&[&ix], "winsxs", 10, &[r"C:\Windows\WinSxS"]).is_empty());
        }
    }

    #[test]
    fn orphans_never_cost_results() {
        // 30 orphans that outrank every valid match: the old `limit + 8` spare
        // slots ran out and the search came back short.
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "Docs", true);
        for r in 0..30u64 {
            ix.upsert(100 + r, 9999, &format!("report{r}"), false);
        }
        for r in 0..6u64 {
            ix.upsert(
                200 + r,
                10,
                &format!("a report number {r} final.txt"),
                false,
            );
        }
        let hits = run(&[&ix], "report", 5, &[]);
        assert_eq!(hits.len(), 5, "{:?}", paths(&hits));
        assert!(paths(&hits).iter().all(|p| p.starts_with(r"C:\Docs\")));
        // Same with an exclude active (the other branch of `offer`).
        let hits = run(&[&ix], "report", 5, &[r"C:\Nowhere"]);
        assert_eq!(hits.len(), 5);
    }

    #[test]
    fn volume_excludes_are_per_volume_and_include_defaults() {
        let user = normalize_excludes(&[
            r"C:\Windows\WinSxS".into(),
            r"D:\Backups".into(),
            r"C:\$Recycle.Bin".into(),
            r"C:\Win".into(),
        ]);
        let c = volume_excludes("C:", &user);
        assert!(c.contains(&r"c:\windows\winsxs".to_string()));
        assert!(c.contains(&r"c:\win".to_string()));
        assert!(!c.contains(&r"d:\backups".to_string()));
        assert!(c.contains(&r"c:\system volume information".to_string()));
        assert_eq!(
            c.iter().filter(|p| *p == r"c:\$recycle.bin").count(),
            1,
            "no duplicate of a configured default"
        );
        let e = volume_excludes("E:", &user);
        assert_eq!(
            e,
            vec![
                r"e:\$recycle.bin".to_string(),
                r"e:\system volume information".to_string()
            ]
        );
    }

    #[test]
    fn limit_and_multiple_volumes() {
        let a = packed(ix());
        let mut b = VolumeIndex::new("D:");
        b.upsert(40, 5, "notepad", false);
        let hits = run(&[&a, &b], "notepad", 2, &[]);
        assert_eq!(hits.len(), 2);
        assert_eq!(paths(&hits), vec![r"C:\Notes\Notepad", r"D:\notepad"]);
        assert!(run(&[&a], "notepad", 0, &[]).is_empty());
        assert!(run(&[&a], "   ", 5, &[]).is_empty());
    }

    #[test]
    fn bound_matches_brute_force() {
        assert!(rank::score_text(&Query::new("pad"), "a pad").unwrap() <= SUBSTRING_MAX);
        let mut ix = VolumeIndex::new("C:");
        let words = [
            "alpha", "Beta", "a", "gamma", "AB", "data", "ca", "a b", "zeta",
        ];
        for r in 0..3000u64 {
            let w = words[(r * 7 % 9) as usize];
            ix.upsert(100 + r, 5, &format!("{w}{}", r % 97), r % 5 == 0);
        }
        for q in ["a", "a b", "ta", "AB"] {
            let query = Query::new(q);
            let mut want: Vec<(u32, usize, String)> = (1..ix.slots())
                .filter_map(|i| {
                    let e = ix.entry(i);
                    let s = rank::score_text(&query, ix.name(i))?;
                    let w = if e.is_dir() { Kind::Folder } else { Kind::File }.weight();
                    Some((s + w, e.name_len(), ix.name(i).to_string()))
                })
                .collect();
            want.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            let got = run(&[&ix], q, 15, &[]);
            let got: Vec<u32> = got.iter().map(|h| h.score).collect();
            let want: Vec<u32> = want.iter().take(15).map(|w| w.0).collect();
            assert_eq!(got, want, "query {q}");
        }
    }

    /// What the files are, kept apart from the index: record -> entry.
    type Model = BTreeMap<u32, (u32, String, bool)>;

    fn model_path(m: &Model, record: u32) -> Option<String> {
        let mut parts = Vec::new();
        let mut cur = record;
        while cur != ROOT_RECORD {
            let (parent, name, _) = m.get(&cur)?;
            parts.push(name.as_str());
            if parts.len() > 100 {
                return None;
            }
            cur = *parent;
        }
        parts.reverse();
        Some(format!(r"C:\{}", parts.join(r"\")))
    }

    /// The documented order, by brute force: score, shorter name, record.
    fn brute(m: &Model, q: &str, limit: usize) -> Vec<(u32, String)> {
        let query = Query::new(q);
        let mut all: Vec<(Reverse<u32>, usize, u32, String)> = m
            .iter()
            .filter_map(|(&r, (_, name, dir))| {
                let score = rank::score_text(&query, name)? + kind(*dir).weight();
                Some((Reverse(score), name.len(), r, model_path(m, r)?))
            })
            .collect();
        all.sort();
        all.into_iter()
            .take(limit)
            .map(|(s, _, _, p)| (s.0, p))
            .collect()
    }

    fn check(ix: &VolumeIndex, m: &Model, step: &str) {
        assert_eq!(ix.len(), m.len(), "{step}");
        for q in [
            "a",
            "ab",
            "rep",
            "report",
            "ñ",
            "ñandú a",
            "a b",
            ".txt",
            "é",
            "notes md",
            "zzzz",
        ] {
            for limit in [1, 7, 40] {
                let got: Vec<(u32, String)> = run(&[ix], q, limit, &[])
                    .iter()
                    .map(|h| {
                        let p = h.action.path().unwrap().to_string_lossy();
                        (h.score, p.into_owned())
                    })
                    .collect();
                assert_eq!(got, brute(m, q, limit), "{step}: {q:?} limit {limit}");
            }
        }
        let mut s = String::new();
        for &r in m.keys() {
            let h = ix.lookup(u64::from(r)).expect("indexed");
            assert_eq!(
                ix.full_path(h, &mut s).then(|| s.clone()),
                model_path(m, r),
                "{step}: record {r}"
            );
        }
    }

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
        /// A name from few syllables, so that many repeat.
        fn name(&mut self) -> String {
            const S: [&str; 14] = [
                "a", "b", "Ab", "rep", "ort", "ñan", "dú", "é", " ", ".txt", "notes", ".md", "x",
                "REP",
            ];
            (0..=self.below(4))
                .map(|_| S[self.below(S.len() as u64) as usize])
                .collect()
        }
    }

    fn put(ix: &mut VolumeIndex, m: &mut Model, record: u32, parent: u32, name: &str, dir: bool) {
        ix.upsert(u64::from(record), u64::from(parent), name, dir);
        m.insert(record, (parent, name.to_string(), dir));
    }

    fn delete(ix: &mut VolumeIndex, m: &mut Model, record: u32) {
        assert_eq!(
            ix.remove(u64::from(record)),
            m.remove(&record).is_some(),
            "remove {record}"
        );
    }

    /// The packed index under journal-like changes against the model.
    #[test]
    fn packed_index_matches_model_through_changes() {
        for seed in [1u64, 0x9E37_79B9, 77_777] {
            let mut rng = Rng(seed);
            let mut ix = VolumeIndex::new("C:");
            let mut m = Model::new();
            // Folders are records 100..140 (some nested), files above; some
            // files hang from a record that is not there (orphans).
            for r in 100..140u32 {
                let parent = if r < 110 {
                    ROOT_RECORD
                } else {
                    100 + rng.below(u64::from(r - 100)) as u32
                };
                put(&mut ix, &mut m, r, parent, &rng.name(), true);
            }
            for r in 200..1500u32 {
                let parent = match rng.below(20) {
                    0 => ROOT_RECORD,
                    1 => 5000,
                    _ => 100 + rng.below(40) as u32,
                };
                put(&mut ix, &mut m, r, parent, &rng.name(), false);
            }
            ix.shrink_to_fit();
            assert_eq!(ix.base().map(|b| b.len()), Some(m.len()));
            check(&ix, &m, "freshly packed");

            for round in 0..6 {
                for _ in 0..150 {
                    let record = 100 + rng.below(1600) as u32;
                    let is_dir = record < 140;
                    let parent = if is_dir {
                        // Lower records only: no cycles.
                        match record {
                            100..110 => ROOT_RECORD,
                            _ => 100 + rng.below(u64::from(record - 100)) as u32,
                        }
                    } else {
                        100 + rng.below(40) as u32
                    };
                    match rng.below(5) {
                        // Folders are never deleted while they have children.
                        0 if !is_dir => delete(&mut ix, &mut m, record),
                        1 => {
                            // Same name, maybe moved; or nothing at all.
                            let name = m.get(&record).map_or_else(|| rng.name(), |e| e.1.clone());
                            put(&mut ix, &mut m, record, parent, &name, is_dir);
                        }
                        _ => put(&mut ix, &mut m, record, parent, &rng.name(), is_dir),
                    }
                }
                // The missing parent of the orphans shows up, then goes away.
                if round == 1 {
                    put(&mut ix, &mut m, 5000, ROOT_RECORD, "found", true);
                }
                if round == 4 {
                    delete(&mut ix, &mut m, 5000);
                }
                check(&ix, &m, &format!("seed {seed} round {round}"));
                if round % 3 == 2 {
                    ix.compact();
                    assert_eq!(ix.base().map(|b| b.len()), Some(m.len()));
                    check(&ix, &m, &format!("seed {seed} merged {round}"));
                }
            }
        }
    }

    #[test]
    fn big_overlay_is_merged_and_churn_is_not() {
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "dir", true);
        ix.shrink_to_fit();
        // Temporary files: created and deleted, never worth a merge.
        for r in 0..100_000u64 {
            ix.upsert(1000 + r, 10, "temp.tmp", false);
            ix.remove(1000 + r);
        }
        assert_eq!(ix.base().map(|b| b.len()), Some(1), "not merged");
        assert!(ix.slots() < 20_000, "{} slots piled up", ix.slots());
        // Files that stay are merged into the packed part.
        for r in 0..40_000u64 {
            ix.upsert(200_000 + r, 10, &format!("kept {r}.txt"), false);
        }
        let base = ix.base().map_or(0, |b| b.len());
        assert!(base > 30_000, "merged: {base}");
        assert_eq!(ix.len(), 40_001);
        let hits = run(&[&ix], "kept 39999", 5, &[]);
        assert_eq!(paths(&hits), vec![r"C:\dir\kept 39999.txt"]);
        let hits = run(&[&ix], "kept 0.txt", 1, &[]);
        assert_eq!(paths(&hits), vec![r"C:\dir\kept 0.txt"]);
    }

    /// The point of packing: a packed index costs next to no private memory.
    #[test]
    #[cfg(windows)]
    fn packed_index_is_not_private_memory() {
        let mut ix = VolumeIndex::new("C:");
        for r in 0..100_000u64 {
            ix.upsert(100 + r, 5, &format!("some file name {r}.txt"), false);
        }
        let before = ix.approx_bytes();
        ix.shrink_to_fit();
        assert!(before > 3 << 20);
        assert!(ix.approx_bytes() < 16 << 10, "{}", ix.approx_bytes());
    }

    #[test]
    fn cancelled_search_returns_nothing() {
        let mut big = VolumeIndex::new("C:");
        for r in 0..300_000u64 {
            big.upsert(r + 100, 5, &format!("file{r}.txt"), false);
        }
        let src = CancelSource::new();
        let cancel = src.next();
        let _ = src.next();
        let mut out = Vec::new();
        search(&[&big], &Query::new("file"), 10, &[], &cancel, &mut out);
        assert!(out.is_empty());
        let big = packed(big);
        search(&[&big], &Query::new("file"), 10, &[], &cancel, &mut out);
        assert!(out.is_empty());
        search(
            &[&big],
            &Query::new("file1"),
            10,
            &[],
            &Cancel::never(),
            &mut out,
        );
        assert_eq!(out.len(), 10);
        assert_eq!(out[0].title, "file1.txt");
    }

    /// (private, working set, peak private) bytes of this process.
    #[cfg(windows)]
    fn process_memory() -> (usize, usize, usize) {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is a properly sized PROCESS_MEMORY_COUNTERS_EX, which
        // starts with the PROCESS_MEMORY_COUNTERS layout the API writes into.
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
                c.cb,
            )
        };
        assert!(ok.is_ok());
        (c.PrivateUsage, c.WorkingSetSize, c.PeakPagefileUsage)
    }

    #[cfg(windows)]
    fn trim_working_set() {
        use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
        use windows::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: the pseudo handle of this process is always valid.
        let _ = unsafe { EmptyWorkingSet(GetCurrentProcess()) };
    }

    #[cfg(windows)]
    const BENCH_QUERIES: [&str; 20] = [
        "a",
        "e",
        "s",
        "dll",
        "png",
        "doc",
        "win",
        "lib",
        "config",
        "notepad",
        "chrome",
        "python",
        "microsoft",
        "readme md",
        "setup exe",
        "index js",
        "foto",
        "informe",
        "ñ",
        "zzzzqq",
    ];

    /// Memory and latency on a real snapshot (private data: only figures are
    /// printed, hits go to `LINCE_BENCH_HITS` if set):
    /// `LINCE_BENCH_IDX=<files-C.idx> cargo test --release -p
    /// lince-source-files bench_real -- --ignored --nocapture`
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn bench_real_snapshot() {
        let path = std::env::var("LINCE_BENCH_IDX").expect("LINCE_BENCH_IDX");
        let mib = |b: usize| b as f64 / 1048576.0;
        let mem = |label: &str| {
            let (private, ws, peak) = process_memory();
            println!(
                "{label:<28} private {:>6.1} MiB  working set {:>6.1} MiB  peak {:>6.1} MiB",
                mib(private),
                mib(ws),
                mib(peak)
            );
        };
        mem("start");
        let t = std::time::Instant::now();
        let (ix, _) =
            crate::index::cache::load(std::path::Path::new(&path), "C:", |_| true).unwrap();
        println!("load: {:.1?}, {} entries", t.elapsed(), ix.len());
        mem("loaded");
        trim_working_set();
        mem("loaded, trimmed");

        let mut out = Vec::new();
        let mut run = |q: &str| {
            out.clear();
            let query = Query::new(q);
            let t = std::time::Instant::now();
            search(&[&ix], &query, 20, &[], &Cancel::never(), &mut out);
            (t.elapsed(), out.clone())
        };
        println!("first search after trim: {:.2?}", run("notepad").0);
        mem("after one search");
        trim_working_set();
        println!("search again after trim: {:.2?}", run("notepad").0);

        let mut all = Vec::new();
        let mut dump = String::new();
        for q in BENCH_QUERIES {
            run(q);
            let mut times: Vec<_> = (0..21).map(|_| run(q).0).collect();
            times.sort();
            let hits = run(q).1;
            println!(
                "{q:>10}: median {:>8.2?}  p95 {:>8.2?}  {} hits",
                times[10],
                times[19],
                hits.len()
            );
            all.extend(times);
            for h in &hits {
                dump.push_str(&format!(
                    "{q}|{:?}|{}|{}|{}|{:?}\n",
                    h.kind, h.score, h.title, h.subtitle, h.matched
                ));
            }
        }
        all.sort();
        println!(
            "all queries: median {:.2?}  p95 {:.2?}  max {:.2?}",
            all[all.len() / 2],
            all[all.len() * 95 / 100],
            all[all.len() - 1]
        );
        mem("after all searches");
        trim_working_set();
        std::thread::sleep(std::time::Duration::from_millis(200));
        mem("after all searches, trimmed");
        if let Ok(to) = std::env::var("LINCE_BENCH_HITS") {
            std::fs::write(to, dump).unwrap();
        }
    }
}
