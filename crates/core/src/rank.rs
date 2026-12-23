//! Shared scoring. Every source uses these functions so scores are comparable.
//!
//! Score bands (before [`crate::Kind::weight`] and usage bonus):
//!
//! | match                                   | score      |
//! |-----------------------------------------|------------|
//! | text equals the query                   | 1000       |
//! | text starts with the whole query        | 800..=900  |
//! | every term is a substring               | 375..=700  |
//! | fuzzy only ([`FuzzyScorer`])            | 1..=350    |

use std::ops::Range;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::Query;

pub const EXACT: u32 = 1000;
pub const PREFIX: u32 = 900;
pub const SUBSTRING_BASE: u32 = 400;
pub const FUZZY_MAX: u32 = 350;
/// Lowest score of the "starts with the whole query" band.
pub const PREFIX_MIN: u32 = 800;
/// Lowest score of the "every term is a substring" band.
pub const SUBSTRING_MIN: u32 = 375;

/// How many points `text_score` can gain (e.g. from usage) without leaving
/// its band: the distance to the floor of the next better band, minus one.
///
/// `text_score` is a score from this module, without [`crate::Kind::weight`].
/// An exact match has no better band, so it can gain anything.
pub fn band_room(text_score: u32) -> u32 {
    let next_floor = match text_score {
        EXACT.. => return u32::MAX,
        PREFIX_MIN.. => EXACT,
        SUBSTRING_MIN.. => PREFIX_MIN,
        _ => SUBSTRING_MIN,
    };
    (next_floor - 1).saturating_sub(text_score)
}

/// Fast score without fuzzy matching. `text` can be in any case.
///
/// Returns `None` unless every query term appears in `text`.
pub fn score_text(query: &Query, text: &str) -> Option<u32> {
    score_lowered(query, &text.to_lowercase())
}

/// Like [`score_text`], for callers that already have `text` lowercased
/// (avoids an allocation in hot loops).
pub fn score_lowered(query: &Query, lower: &str) -> Option<u32> {
    if query.is_empty() {
        return None;
    }
    if lower == query.lower {
        return Some(EXACT);
    }
    // Lengths are counted only once something matched.
    if let Some(rest) = lower.strip_prefix(query.lower.as_str()) {
        let extra = rest.chars().count() as u32;
        return Some(PREFIX - extra.min(100));
    }
    let mut total = 0u32;
    for term in &query.terms {
        total += term_score(lower, term)?;
    }
    let avg = total / query.terms.len() as u32;
    let len = lower.chars().count() as u32;
    Some(SUBSTRING_BASE + avg - len.min(100) / 4)
}

/// 300 = text starts with term, 250 = term starts a word, 150 = anywhere.
///
/// A plain byte scan: names are short, and this runs for every candidate of
/// every keystroke, where building a `str` searcher each time cost more than
/// the search itself. A match of valid UTF-8 in valid UTF-8 always starts on
/// a char boundary. Occurrences do not overlap, as with `str::match_indices`.
fn term_score(lower: &str, term: &str) -> Option<u32> {
    let (hay, needle) = (lower.as_bytes(), term.as_bytes());
    let Some(&first) = needle.first() else {
        return Some(300);
    };
    let mut best = None;
    let mut at = 0;
    while at + needle.len() <= hay.len() {
        // Compared inline: a `memcmp` call per hit of a common letter shows.
        if hay[at] != first || !hay[at + 1..at + needle.len()].iter().eq(&needle[1..]) {
            at += 1;
            continue;
        }
        if at == 0 {
            return Some(300);
        }
        let prev = lower[..at].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return Some(250);
        }
        best = Some(150);
        at += needle.len();
    }
    best
}

/// Substring scoring with a fuzzy fallback ("vsc" finds "Visual Studio Code").
///
/// Holds a reusable matcher; create one per query per thread. Fuzzy matching
/// is meant for small candidate sets (apps), not for millions of files.
pub struct FuzzyScorer {
    matcher: Matcher,
    pattern: Pattern,
    buf: Vec<char>,
    query: Query,
    /// Reused lowercase copy of the candidate, so scoring does not allocate.
    lower: String,
}

impl FuzzyScorer {
    pub fn new(query: &Query) -> Self {
        FuzzyScorer {
            matcher: Matcher::new(Config::DEFAULT),
            pattern: Pattern::parse(&query.raw, CaseMatching::Ignore, Normalization::Smart),
            buf: Vec::new(),
            query: query.clone(),
            lower: String::new(),
        }
    }

    pub fn score(&mut self, text: &str) -> Option<u32> {
        // Same result as `score_text`; ASCII (nearly every app name) lowercases
        // in place in the reused buffer instead of allocating a new String.
        if text.is_ascii() {
            self.lower.clear();
            self.lower.push_str(text);
            self.lower.make_ascii_lowercase();
        } else {
            self.lower = text.to_lowercase();
        }
        if let Some(s) = score_lowered(&self.query, &self.lower) {
            return Some(s);
        }
        let s = self
            .pattern
            .score(Utf32Str::new(text, &mut self.buf), &mut self.matcher)?;
        Some(scale_fuzzy(s))
    }

    /// Like [`match_ranges`], with a fuzzy fallback: when the query is not a
    /// plain match of `text`, the characters nucleo matched are returned.
    ///
    /// Costs more than [`FuzzyScorer::score`]; call it only for the hits that
    /// survive truncation, not for every candidate.
    pub fn matched(&mut self, text: &str) -> Vec<Range<usize>> {
        let plain = match_ranges(&self.query, text);
        if !plain.is_empty() {
            return plain;
        }
        let mut idx: Vec<u32> = Vec::new();
        let hay = Utf32Str::new(text, &mut self.buf);
        if self
            .pattern
            .indices(hay, &mut self.matcher, &mut idx)
            .is_none()
        {
            return Vec::new();
        }
        idx.sort_unstable();
        idx.dedup();
        merge_positions(idx.into_iter().map(|i| i as usize))
    }
}

/// Raw nucleo scores up to this value map to themselves (see [`scale_fuzzy`]).
const FUZZY_KNEE: u32 = 250;

/// Map a raw nucleo score into `1..=FUZZY_MAX`, keeping the order.
///
/// Nucleo scores grow with the query length (about 16-24 per matched char),
/// so long queries went past [`FUZZY_MAX`] and a plain clamp tied every good
/// match at the same score. Up to [`FUZZY_KNEE`] the score is kept as is
/// (short queries rank exactly as before); above it the score is squeezed
/// into the remaining headroom with a curve that keeps rising, so a better
/// match never scores below a worse one.
fn scale_fuzzy(raw: u32) -> u32 {
    if raw <= FUZZY_KNEE {
        return raw.max(1);
    }
    let room = u64::from(FUZZY_MAX - FUZZY_KNEE);
    let extra = u64::from(raw - FUZZY_KNEE);
    let knee = u64::from(FUZZY_KNEE);
    FUZZY_KNEE + (room * extra / (extra + knee)) as u32
}

/// Which characters of `text` a plain (non-fuzzy) match of `query` covers.
///
/// Positions are **char indices** into `text` (not bytes, not UTF-16 units),
/// as sorted, non-overlapping, non-adjacent ranges. Mirrors [`score_text`]:
/// - text equals / starts with the whole query: the leading chars;
/// - otherwise each term marks its best occurrence (text start, else the
///   first word start, else the first occurrence).
///
/// Returns an empty list when the query does not match as a substring.
pub fn match_ranges(query: &Query, text: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    // Lowercasing can change the char count ("İ" -> 2 chars), so keep the
    // original char index of every lowered char.
    let mut lower: Vec<char> = Vec::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len());
    for (i, c) in text.chars().enumerate() {
        for l in c.to_lowercase() {
            lower.push(l);
            origin.push(i);
        }
    }
    let mut marks: Vec<usize> = Vec::new();
    let whole: Vec<char> = query.lower.chars().collect();
    if lower.starts_with(&whole) {
        marks.extend(origin[..whole.len()].iter().copied());
    } else {
        for term in &query.terms {
            let t: Vec<char> = term.chars().collect();
            let Some(at) = best_occurrence(&lower, &t) else {
                return Vec::new();
            };
            marks.extend(origin[at..at + t.len()].iter().copied());
        }
    }
    marks.sort_unstable();
    marks.dedup();
    merge_positions(marks.into_iter())
}

/// Start of the occurrence `term_score` would reward: 0, else the first one
/// at a word start, else the first one anywhere.
fn best_occurrence(lower: &[char], term: &[char]) -> Option<usize> {
    if term.is_empty() || lower.len() < term.len() {
        return None;
    }
    let mut first = None;
    for at in 0..=lower.len() - term.len() {
        if lower[at..at + term.len()] != *term {
            continue;
        }
        if at == 0 || !lower[at - 1].is_alphanumeric() {
            return Some(at);
        }
        first.get_or_insert(at);
    }
    first
}

/// Sorted, unique positions -> ranges, joining consecutive positions.
fn merge_positions(sorted: impl Iterator<Item = usize>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for p in sorted {
        match out.last_mut() {
            Some(r) if r.end == p => r.end = p + 1,
            _ => out.push(p..p + 1),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, t: &str) -> Option<u32> {
        score_text(&Query::new(q), t)
    }

    /// The scoring as it was written with `str::match_indices`: the order of
    /// results must not change.
    fn reference(query: &Query, lower: &str) -> Option<u32> {
        if query.is_empty() {
            return None;
        }
        let len = lower.chars().count() as u32;
        if lower == query.lower {
            return Some(EXACT);
        }
        if lower.starts_with(&query.lower) {
            let extra = len.saturating_sub(query.lower.chars().count() as u32);
            return Some(PREFIX - extra.min(100));
        }
        let mut total = 0u32;
        for term in &query.terms {
            let mut best = None;
            for (idx, _) in lower.match_indices(term.as_str()) {
                if idx == 0 {
                    best = Some(300);
                    break;
                }
                let prev = lower[..idx].chars().next_back();
                let start = prev.is_some_and(|c| !c.is_alphanumeric());
                let s = if start { 250 } else { 150 };
                best = Some(best.map_or(s, |b: u32| b.max(s)));
                if start {
                    break;
                }
            }
            total += best?;
        }
        let avg = total / query.terms.len() as u32;
        Some(SUBSTRING_BASE + avg - len.min(100) / 4)
    }

    #[test]
    fn scoring_matches_the_reference() {
        // Small alphabet, so that repeats, overlaps and word starts happen
        // all the time; with 2- and 3-byte chars, separators and digits.
        const CHARS: [char; 9] = ['a', 'a', 'b', '-', ' ', '.', '1', 'ñ', '€'];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let word = |max: usize, next: &mut dyn FnMut(usize) -> usize| -> String {
            let len = next(max + 1);
            (0..len).map(|_| CHARS[next(CHARS.len())]).collect()
        };
        let mut matched = 0;
        for i in 0..200_000 {
            let query = Query::new(&word(1 + i % 6, &mut next));
            // Now and then a text longer than the 100-char penalty cap.
            let max = if i % 97 == 0 { 300 } else { 24 };
            let mut text = word(max, &mut next);
            // Make whole-query, prefix and exact matches common too.
            match i % 11 {
                0 => text.clone_from(&query.lower),
                1 => text.insert_str(0, &query.lower),
                _ => {}
            }
            let want = reference(&query, &text);
            matched += u32::from(want.is_some());
            assert_eq!(
                score_lowered(&query, &text),
                want,
                "{:?} in {text:?}",
                query.lower
            );
        }
        assert!(
            matched > 40_000,
            "the corpus must exercise matches: {matched}"
        );
    }

    #[test]
    fn overlapping_occurrences_score_as_before() {
        // The word start at byte 3 overlaps the occurrence at byte 1, which
        // `match_indices` consumed: it stays an inner match.
        assert_eq!(term_score("xa-a-a", "a-a"), Some(150));
        assert_eq!(term_score("x-a-a", "a-a"), Some(250));
    }

    #[test]
    fn bands_are_ordered() {
        let exact = s("notepad", "Notepad").unwrap();
        let prefix = s("note", "Notepad").unwrap();
        let word = s("pad", "my pad").unwrap();
        let inner = s("pad", "notepad").unwrap();
        assert_eq!(exact, EXACT);
        assert!(
            exact > prefix && prefix > word && word > inner,
            "{exact} {prefix} {word} {inner}"
        );
    }

    #[test]
    fn all_terms_must_match() {
        assert!(s("rep pdf", "report 2026.pdf").is_some());
        assert!(s("rep docx", "report 2026.pdf").is_none());
    }

    #[test]
    fn shorter_text_wins_same_match() {
        assert!(s("note", "Notepad").unwrap() > s("note", "Notepad++ portable").unwrap());
    }

    #[test]
    fn fuzzy_fallback_is_below_substring() {
        let q = Query::new("vsc");
        let mut f = FuzzyScorer::new(&q);
        let fuzzy = f.score("Visual Studio Code").unwrap();
        assert!(fuzzy <= FUZZY_MAX);
        assert!(f.score("zzz").is_none());
        assert!(f.score("vscode").unwrap() > fuzzy);
    }

    #[test]
    fn band_room_stops_at_the_next_band() {
        assert_eq!(band_room(EXACT), u32::MAX);
        assert_eq!(band_room(PREFIX_MIN), 199);
        assert_eq!(band_room(PREFIX), 99);
        assert_eq!(band_room(700), 99);
        assert_eq!(band_room(SUBSTRING_MIN), 424);
        assert_eq!(band_room(FUZZY_MAX), 24);
        assert_eq!(band_room(1), 373);
        // Whatever a hit scores, plus its room, stays below the next floor.
        for t in 1..EXACT {
            let top = t + band_room(t);
            let floor = [SUBSTRING_MIN, PREFIX_MIN, EXACT]
                .into_iter()
                .find(|&f| f > t)
                .unwrap();
            assert_eq!(top, floor - 1, "{t}");
        }
    }

    #[test]
    fn scale_fuzzy_is_monotone_and_in_band() {
        let mut prev = 0;
        for raw in 1..5_000 {
            let v = scale_fuzzy(raw);
            assert!((1..=FUZZY_MAX).contains(&v), "{raw} -> {v}");
            assert!(v >= prev, "{raw}: {v} < {prev}");
            prev = v;
        }
        // Short queries keep their raw score; long ones keep rising.
        assert_eq!(scale_fuzzy(72), 72);
        assert!(scale_fuzzy(400) < scale_fuzzy(800));
        assert!(scale_fuzzy(100_000) <= FUZZY_MAX);
    }

    #[test]
    fn better_fuzzy_match_scores_more() {
        // A long query: nucleo scores are far above FUZZY_MAX, where the old
        // clamp tied every candidate at 350.
        let q = Query::new("visalstudiocodeinsiders");
        let mut f = FuzzyScorer::new(&q);
        let tight = "Visual Studio Code Insiders";
        let spaced = "V i s a l s t u d i o c o d e i n s i d e r s";
        let raw = |f: &mut FuzzyScorer, t: &str| {
            f.pattern
                .score(Utf32Str::new(t, &mut f.buf), &mut f.matcher)
                .unwrap()
        };
        assert!(
            raw(&mut f, spaced) > FUZZY_MAX,
            "test must exceed the old clamp"
        );
        assert!(raw(&mut f, tight) > raw(&mut f, spaced));
        let (a, b) = (f.score(tight).unwrap(), f.score(spaced).unwrap());
        assert!(a > b, "{a} should beat {b}");
        assert!(a <= FUZZY_MAX && b >= 1);
        // Short query: still ordered, and still below any substring match.
        let mut f = FuzzyScorer::new(&Query::new("vsc"));
        let good = f.score("Visual Studio Code").unwrap();
        let weak = f
            .score("Very serious tutorial: unusual docs, code extras")
            .unwrap();
        assert!(good > weak, "{good} {weak}");
    }

    fn m(q: &str, t: &str) -> Vec<Range<usize>> {
        match_ranges(&Query::new(q), t)
    }

    #[test]
    fn ranges_exact_and_prefix() {
        assert_eq!(m("notepad", "Notepad"), vec![0..7]);
        assert_eq!(m("note", "Notepad++"), vec![0..4]);
        assert_eq!(m("note pad", "Note pad++"), vec![0..8]);
    }

    #[test]
    fn ranges_substring_terms() {
        // Word start wins over an earlier inner occurrence.
        assert_eq!(m("pad", "notepad my pad"), vec![11..14]);
        assert_eq!(m("pad", "notepad"), vec![4..7]);
        // Each term marks its own occurrence.
        assert_eq!(m("rep pdf", "report 2026.pdf"), vec![0..3, 12..15]);
        // Overlapping / adjacent terms merge.
        assert_eq!(m("not ote", "notepad"), vec![0..4]);
        assert!(m("rep docx", "report 2026.pdf").is_empty());
    }

    #[test]
    fn ranges_are_char_indices() {
        assert_eq!(m("ñandú", "Canción ÑANDÚ.mp3"), vec![8..13]);
        // "İ" lowercases to two chars; positions still refer to the original.
        assert_eq!(m("x", "İx"), vec![1..2]);
    }

    #[test]
    fn ranges_agree_with_score_text() {
        for (q, t) in [("pad", "a pad"), ("rep pdf", "report.pdf"), ("zzz", "abc")] {
            assert_eq!(!m(q, t).is_empty(), s(q, t).is_some(), "{q} / {t}");
        }
    }

    #[test]
    fn fuzzy_score_agrees_with_score_text_on_plain_matches() {
        for q in ["note", "PAD", "rep pdf", "ñandú", "i̇x"] {
            let query = Query::new(q);
            let mut f = FuzzyScorer::new(&query);
            // The same scorer, reused across ASCII and non-ASCII candidates.
            for t in [
                "Notepad",
                "my PAD",
                "report 2026.pdf",
                "Canción ÑANDÚ.mp3",
                "İx",
                "zzz",
            ] {
                if let Some(plain) = score_text(&query, t) {
                    assert_eq!(f.score(t), Some(plain), "{q} / {t}");
                }
            }
        }
    }

    #[test]
    fn fuzzy_matched_uses_indices() {
        let mut f = FuzzyScorer::new(&Query::new("vsc"));
        let r = f.matched("Visual Studio Code");
        assert_eq!(r, vec![0..1, 7..8, 14..15]);
        // Plain matches take the plain path.
        let mut f = FuzzyScorer::new(&Query::new("studio"));
        assert_eq!(f.matched("Visual Studio Code"), vec![7..13]);
        // No match, no ranges.
        assert!(
            FuzzyScorer::new(&Query::new("zzz"))
                .matched("Visual")
                .is_empty()
        );
    }
}
