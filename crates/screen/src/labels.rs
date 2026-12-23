//! Label generation and the typing state machine. Pure logic, no Win32.

/// Used when the configured alphabet has fewer than two usable letters.
pub const DEFAULT_ALPHABET: &str = "asdfghjklqwertyuiopzxcvbnm";

/// A 1–2 letter label, lowercase ASCII. Compact on purpose: up to 400 of
/// these live while the overlay is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    bytes: [u8; 2],
    len: u8,
}

impl Label {
    fn one(a: u8) -> Self {
        Label {
            bytes: [a, 0],
            len: 1,
        }
    }

    fn two(a: u8, b: u8) -> Self {
        Label {
            bytes: [a, b],
            len: 2,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        // Only ASCII letters are ever stored.
        std::str::from_utf8(self.as_bytes()).unwrap_or("")
    }

    pub fn starts_with(&self, prefix: &[u8]) -> bool {
        self.as_bytes().starts_with(prefix)
    }
}

/// Lowercase ASCII letters of `alphabet`, first occurrence wins. Falls back
/// to [`DEFAULT_ALPHABET`] when fewer than two letters remain (labels are
/// typed as virtual-key codes, so only `a`–`z` can be matched reliably
/// across keyboard layouts).
pub fn normalize_alphabet(alphabet: &str) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(26);
    for c in alphabet.bytes() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() && !out.contains(&c) {
            out.push(c);
        }
    }
    if out.len() < 2 {
        out.clear();
        out.extend_from_slice(DEFAULT_ALPHABET.as_bytes());
    }
    out
}

/// `n` prefix-free labels from `alphabet` (already normalized), easiest
/// first. Single letters if they suffice, otherwise all labels have two
/// letters, first letter varying slowest. Returns fewer than `n` only when
/// `n` exceeds `alphabet.len()²`.
pub fn generate(alphabet: &[u8], n: usize) -> Vec<Label> {
    let k = alphabet.len();
    if n == 0 || k == 0 {
        return Vec::new();
    }
    if n <= k {
        return alphabet[..n].iter().map(|&a| Label::one(a)).collect();
    }
    let n = n.min(k * k);
    let mut out = Vec::with_capacity(n);
    'outer: for &a in alphabet {
        for &b in alphabet {
            if out.len() == n {
                break 'outer;
            }
            out.push(Label::two(a, b));
        }
    }
    out
}

/// A key as the matcher sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A lowercase ASCII letter.
    Letter(u8),
    Backspace,
    /// Esc or anything else: cancels.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The typed prefix changed; redraw.
    Narrowed,
    /// Nothing changed (letter matching no label, Backspace with nothing typed).
    Unchanged,
    /// A full label was typed; the value is its index.
    Matched(usize),
    Cancel,
}

/// Typed-prefix state over a fixed label set.
#[derive(Debug, Default)]
pub struct Matcher {
    typed: [u8; 2],
    len: u8,
}

impl Matcher {
    pub fn typed(&self) -> &[u8] {
        &self.typed[..self.len as usize]
    }

    pub fn feed(&mut self, labels: &[Label], key: Key) -> Step {
        match key {
            Key::Other => Step::Cancel,
            Key::Backspace => {
                if self.len == 0 {
                    Step::Unchanged
                } else {
                    self.len -= 1;
                    Step::Narrowed
                }
            }
            Key::Letter(c) => {
                if self.len as usize >= self.typed.len() {
                    return Step::Unchanged;
                }
                let mut next = self.typed;
                next[self.len as usize] = c.to_ascii_lowercase();
                let prefix = &next[..self.len as usize + 1];
                let mut candidates = labels
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.starts_with(prefix));
                let Some((first, label)) = candidates.next() else {
                    return Step::Unchanged;
                };
                if label.as_bytes() == prefix {
                    // Labels are prefix-free, so an exact match is unique.
                    return Step::Matched(first);
                }
                self.typed = next;
                self.len += 1;
                Step::Narrowed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix_free(labels: &[Label]) -> bool {
        labels.iter().enumerate().all(|(i, a)| {
            labels
                .iter()
                .enumerate()
                .all(|(j, b)| i == j || !b.starts_with(a.as_bytes()))
        })
    }

    #[test]
    fn normalize_dedupes_and_lowercases() {
        assert_eq!(normalize_alphabet("AsdA;f"), b"asdf");
        assert_eq!(normalize_alphabet(""), DEFAULT_ALPHABET.as_bytes());
        assert_eq!(normalize_alphabet("x;;"), DEFAULT_ALPHABET.as_bytes());
    }

    #[test]
    fn single_letters_when_they_fit() {
        let a = normalize_alphabet("asdf");
        let l = generate(&a, 3);
        let s: Vec<&str> = l.iter().map(Label::as_str).collect();
        assert_eq!(s, ["a", "s", "d"]);
        assert_eq!(generate(&a, 4).len(), 4);
        assert!(generate(&a, 0).is_empty());
    }

    #[test]
    fn two_letters_when_needed() {
        let a = normalize_alphabet("asdf");
        let l = generate(&a, 6);
        let s: Vec<&str> = l.iter().map(Label::as_str).collect();
        assert_eq!(s, ["aa", "as", "ad", "af", "sa", "ss"]);
        assert!(l.iter().all(|x| x.as_bytes().len() == 2));
        assert!(prefix_free(&l));
    }

    #[test]
    fn count_is_capped_by_alphabet() {
        let a = normalize_alphabet("asd");
        assert_eq!(generate(&a, 50).len(), 9);
        let full = normalize_alphabet(DEFAULT_ALPHABET);
        for n in [1, 25, 26, 27, 100, 400] {
            let l = generate(&full, n);
            assert_eq!(l.len(), n);
            assert!(prefix_free(&l), "n={n}");
        }
    }

    #[test]
    fn matcher_single_letter() {
        let labels = generate(b"asdf", 3);
        let mut m = Matcher::default();
        assert_eq!(m.feed(&labels, Key::Letter(b's')), Step::Matched(1));
        assert_eq!(m.feed(&labels, Key::Letter(b'f')), Step::Unchanged);
        assert_eq!(m.feed(&labels, Key::Other), Step::Cancel);
    }

    #[test]
    fn matcher_narrows_and_backspaces() {
        let labels = generate(b"asdf", 6); // aa as ad af sa ss
        let mut m = Matcher::default();
        assert_eq!(m.feed(&labels, Key::Backspace), Step::Unchanged);
        assert_eq!(m.feed(&labels, Key::Letter(b'd')), Step::Unchanged);
        assert_eq!(m.feed(&labels, Key::Letter(b's')), Step::Narrowed);
        assert_eq!(m.typed(), b"s");
        assert!(labels[4].starts_with(m.typed()));
        assert!(!labels[0].starts_with(m.typed()));
        // "sd" does not exist.
        assert_eq!(m.feed(&labels, Key::Letter(b'd')), Step::Unchanged);
        assert_eq!(m.feed(&labels, Key::Backspace), Step::Narrowed);
        assert_eq!(m.typed(), b"");
        assert_eq!(m.feed(&labels, Key::Letter(b'a')), Step::Narrowed);
        assert_eq!(m.feed(&labels, Key::Letter(b'F')), Step::Matched(3));
    }
}
