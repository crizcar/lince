//! Single-line text editing for the search box. No Win32 here.
//!
//! Positions are byte offsets into a `String` and always sit on `char`
//! boundaries. DirectWrite talks in UTF-16 code units, so conversions are
//! provided for the renderer.

/// Undo steps kept (older ones are dropped).
pub const MAX_UNDO: usize = 64;

/// A state to go back to: the text with its caret and selection anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: String,
    caret: usize,
    anchor: usize,
}

/// Kinds of edit that merge into one undo step while they follow each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// Typing a word.
    Typing,
    /// Backspace / Delete one character at a time.
    Erasing,
}

/// The search box contents plus caret and selection.
///
/// The selection is the range between `anchor` and `caret`; when they are
/// equal there is no selection. Edits are undoable (`undo` / `redo`, at most
/// [`MAX_UNDO`] steps): typing a word or erasing character by character is one
/// step, anything else (paste, word delete, clear) is its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextBuffer {
    text: String,
    caret: usize,
    anchor: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The kind of edit that just happened, while caret moves have not broken
    /// the run.
    run: Option<Run>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Space
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

impl TextBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Byte range of the selection (start <= end). Empty if nothing selected.
    pub fn selection(&self) -> (usize, usize) {
        if self.anchor <= self.caret {
            (self.anchor, self.caret)
        } else {
            (self.caret, self.anchor)
        }
    }

    pub fn has_selection(&self) -> bool {
        self.anchor != self.caret
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.text = s.text;
        self.caret = s.caret;
        self.anchor = s.anchor;
        self.run = None;
    }

    /// Call right before a change to the text. Saves the current state as an
    /// undo step unless this edit continues the `run` that just happened, and
    /// forgets the redo history.
    fn begin_edit(&mut self, run: Option<Run>) {
        if run.is_none() || self.run != run {
            if self.undo.len() >= MAX_UNDO {
                self.undo.remove(0);
            }
            let s = self.snapshot();
            self.undo.push(s);
        }
        self.redo.clear();
        self.run = run;
    }

    /// Step back one edit. Returns true if the text changed.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        let cur = self.snapshot();
        self.redo.push(cur);
        self.restore(prev);
        true
    }

    /// Step forward again after `undo`. Returns true if the text changed.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        let cur = self.snapshot();
        self.undo.push(cur);
        self.restore(next);
        true
    }

    /// Replace everything; caret goes to the end.
    pub fn set_text(&mut self, s: &str) {
        let clean = sanitize(s);
        if clean != self.text {
            self.begin_edit(None);
            self.text = clean;
        }
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    pub fn select_all(&mut self) {
        self.run = None;
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Delete the selection, if any. Returns true if something was deleted.
    fn delete_selection(&mut self) -> bool {
        let (a, b) = self.selection();
        if a == b {
            return false;
        }
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = a;
        true
    }

    /// Insert text at the caret, replacing the selection. Control characters
    /// are dropped and line breaks / tabs become spaces (for pasting).
    /// Returns true if the text changed.
    pub fn insert(&mut self, s: &str) -> bool {
        self.insert_run(s, None)
    }

    fn insert_run(&mut self, s: &str, run: Option<Run>) -> bool {
        let clean = sanitize(s);
        if clean.is_empty() && !self.has_selection() {
            return false;
        }
        // Typing over a selection replaces it: that is its own step.
        self.begin_edit(if self.has_selection() { None } else { run });
        let deleted = self.delete_selection();
        if clean.is_empty() {
            return deleted;
        }
        self.text.insert_str(self.caret, &clean);
        self.caret += clean.len();
        self.anchor = self.caret;
        true
    }

    /// Typed character (from `WM_CHAR`). Control characters are ignored.
    pub fn insert_char(&mut self, c: char) -> bool {
        if c.is_control() {
            return false;
        }
        let mut buf = [0u8; 4];
        // A space ends the word: it starts a step of its own.
        let run = (!c.is_whitespace()).then_some(Run::Typing);
        self.insert_run(c.encode_utf8(&mut buf), run)
    }

    fn prev_boundary(&self, pos: usize) -> usize {
        self.text[..pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, pos: usize) -> usize {
        self.text[pos..]
            .chars()
            .next()
            .map_or(pos, |c| pos + c.len_utf8())
    }

    /// Start of the word at or before `pos` (Ctrl+Left semantics).
    fn word_left(&self, pos: usize) -> usize {
        let mut it = self.text[..pos].char_indices().rev().peekable();
        // Skip whitespace.
        while let Some(&(_, c)) = it.peek() {
            if class(c) != CharClass::Space {
                break;
            }
            it.next();
        }
        let Some(&(mut start, first)) = it.peek() else {
            return 0;
        };
        let cls = class(first);
        for (i, c) in it {
            if class(c) != cls {
                break;
            }
            start = i;
        }
        start
    }

    /// End of the word after `pos` plus trailing spaces (Ctrl+Right semantics).
    fn word_right(&self, pos: usize) -> usize {
        let mut it = self.text[pos..].char_indices().peekable();
        let mut end = pos;
        if let Some(&(_, first)) = it.peek() {
            let cls = class(first);
            if cls != CharClass::Space {
                while let Some(&(i, c)) = it.peek() {
                    if class(c) != cls {
                        break;
                    }
                    end = pos + i + c.len_utf8();
                    it.next();
                }
            }
        }
        while let Some(&(i, c)) = it.peek() {
            if class(c) != CharClass::Space {
                break;
            }
            end = pos + i + c.len_utf8();
            it.next();
        }
        end
    }

    /// Delete the selection as one undo step. False if nothing is selected.
    fn cut_selection(&mut self) -> bool {
        if !self.has_selection() {
            return false;
        }
        self.begin_edit(None);
        self.delete_selection()
    }

    pub fn backspace(&mut self) -> bool {
        if self.cut_selection() {
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        self.begin_edit(Some(Run::Erasing));
        let p = self.prev_boundary(self.caret);
        self.text.replace_range(p..self.caret, "");
        self.caret = p;
        self.anchor = p;
        true
    }

    /// Ctrl+Backspace: delete back to the start of the previous word.
    pub fn delete_word_left(&mut self) -> bool {
        if self.cut_selection() {
            return true;
        }
        let p = self.word_left(self.caret);
        if p == self.caret {
            return false;
        }
        self.begin_edit(None);
        self.text.replace_range(p..self.caret, "");
        self.caret = p;
        self.anchor = p;
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.cut_selection() {
            return true;
        }
        let n = self.next_boundary(self.caret);
        if n == self.caret {
            return false;
        }
        self.begin_edit(Some(Run::Erasing));
        self.text.replace_range(self.caret..n, "");
        true
    }

    /// Ctrl+Delete: delete forward to the start of the next word.
    pub fn delete_word_right(&mut self) -> bool {
        if self.cut_selection() {
            return true;
        }
        let n = self.word_right(self.caret);
        if n == self.caret {
            return false;
        }
        self.begin_edit(None);
        self.text.replace_range(self.caret..n, "");
        true
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        self.run = None;
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
    }

    pub fn left(&mut self, word: bool, extend: bool) {
        if !extend && !word && self.has_selection() {
            let (a, _) = self.selection();
            self.move_to(a, false);
            return;
        }
        let p = if word {
            self.word_left(self.caret)
        } else {
            self.prev_boundary(self.caret)
        };
        self.move_to(p, extend);
    }

    pub fn right(&mut self, word: bool, extend: bool) {
        if !extend && !word && self.has_selection() {
            let (_, b) = self.selection();
            self.move_to(b, false);
            return;
        }
        let p = if word {
            self.word_right(self.caret)
        } else {
            self.next_boundary(self.caret)
        };
        self.move_to(p, extend);
    }

    pub fn home(&mut self, extend: bool) {
        self.move_to(0, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.move_to(self.text.len(), extend);
    }

    /// Byte offset -> UTF-16 offset.
    pub fn to_utf16(&self, byte: usize) -> usize {
        self.text[..byte].chars().map(char::len_utf16).sum()
    }

    /// UTF-16 offset -> byte offset (clamped, snapped to a char boundary).
    pub fn from_utf16(&self, units: usize) -> usize {
        let mut n = 0;
        for (i, c) in self.text.char_indices() {
            if n >= units {
                return i;
            }
            n += c.len_utf16();
        }
        self.text.len()
    }

    /// Place the caret at a UTF-16 position (mouse click / drag).
    pub fn set_caret_utf16(&mut self, units: usize, extend: bool) {
        let p = self.from_utf16(units);
        self.move_to(p, extend);
    }
}

/// Most characters a paste may add to the search box.
pub const MAX_PASTE_CHARS: usize = 512;

/// What a paste puts in the single-line search box: the first non-blank line
/// of the clipboard, trimmed and cut to [`MAX_PASTE_CHARS`] characters.
pub fn paste_text(s: &str) -> String {
    let line = s
        .split(['\r', '\n'])
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.chars().take(MAX_PASTE_CHARS).collect()
}

/// Drop control characters; turn line breaks and tabs into single spaces.
fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if matches!(c, '\r' | '\n' | '\t') {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else if !c.is_control() {
            out.push(c);
            last_space = false;
        }
    }
    out
}

/// Turns `WM_CHAR` UTF-16 units into chars, pairing surrogates.
#[derive(Debug, Default)]
pub struct Utf16Decoder {
    high: Option<u16>,
}

impl Utf16Decoder {
    pub fn push(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.high = Some(unit);
                None
            }
            0xDC00..=0xDFFF => {
                let high = self.high.take()?;
                char::decode_utf16([high, unit]).next()?.ok()
            }
            _ => {
                self.high = None;
                char::from_u32(unit as u32)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(s: &str) -> TextBuffer {
        let mut b = TextBuffer::new();
        b.set_text(s);
        b
    }

    #[test]
    fn typing_and_backspace() {
        let mut b = TextBuffer::new();
        for c in "canción".chars() {
            b.insert_char(c);
        }
        assert_eq!(b.text(), "canción");
        b.backspace();
        b.backspace();
        assert_eq!(b.text(), "canci");
        assert_eq!(b.caret(), b.text().len());
    }

    #[test]
    fn control_chars_ignored() {
        let mut b = TextBuffer::new();
        assert!(!b.insert_char('\u{8}'));
        assert!(!b.insert_char('\u{7f}'));
        assert!(!b.insert_char('\r'));
        assert!(b.is_empty());
    }

    #[test]
    fn select_all_then_type_replaces() {
        let mut b = buf("notepad");
        b.select_all();
        assert!(b.has_selection());
        b.insert_char('ñ');
        assert_eq!(b.text(), "ñ");
    }

    #[test]
    fn ctrl_backspace_deletes_word() {
        let mut b = buf("hola mundo  ");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "hola ");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "");
        assert!(!b.delete_word_left());

        let mut b = buf("C:\\Windows\\sys");
        b.delete_word_left();
        assert_eq!(b.text(), "C:\\Windows\\");
        b.delete_word_left();
        assert_eq!(b.text(), "C:\\Windows");
    }

    #[test]
    fn delete_and_ctrl_delete() {
        let mut b = buf("año nuevo");
        b.home(false);
        assert!(b.delete());
        assert_eq!(b.text(), "ño nuevo");
        assert!(b.delete_word_right());
        assert_eq!(b.text(), "nuevo");
        b.end(false);
        assert!(!b.delete());
    }

    #[test]
    fn arrows_home_end() {
        let mut b = buf("áé");
        b.left(false, false);
        assert_eq!(b.caret(), 2);
        b.left(false, false);
        b.left(false, false);
        assert_eq!(b.caret(), 0);
        b.right(false, false);
        assert_eq!(b.caret(), 2);
        b.end(false);
        assert_eq!(b.caret(), 4);
        b.home(true);
        assert_eq!(b.selection(), (0, 4));
        // Left with a selection collapses to its start.
        b.left(false, false);
        assert_eq!(b.caret(), 0);
        assert!(!b.has_selection());
    }

    #[test]
    fn word_moves() {
        let mut b = buf("foo bar.baz");
        b.left(true, false);
        assert_eq!(&b.text()[b.caret()..], "baz");
        b.left(true, false);
        assert_eq!(&b.text()[b.caret()..], ".baz");
        b.home(false);
        b.right(true, false);
        assert_eq!(&b.text()[b.caret()..], "bar.baz");
    }

    #[test]
    fn shift_extends_selection() {
        let mut b = buf("abc");
        b.left(false, true);
        b.left(false, true);
        assert_eq!(b.selection(), (1, 3));
        b.backspace();
        assert_eq!(b.text(), "a");
    }

    #[test]
    fn paste_sanitizes() {
        let mut b = TextBuffer::new();
        b.insert("line1\r\nline2\tx\u{0}");
        assert_eq!(b.text(), "line1 line2 x");
    }

    #[test]
    fn paste_keeps_first_line() {
        assert_eq!(paste_text("one\r\ntwo\r\nthree"), "one");
        assert_eq!(paste_text("one\ntwo"), "one");
        assert_eq!(paste_text("one\rtwo"), "one");
        // Leading blank lines and surrounding spaces are skipped.
        assert_eq!(paste_text("\r\n\r\n  report.pdf  \r\nmore"), "report.pdf");
        assert_eq!(paste_text("plain"), "plain");
        assert_eq!(paste_text(""), "");
        assert_eq!(paste_text(" \r\n\t\r\n"), "");
    }

    #[test]
    fn paste_is_capped_on_char_boundaries() {
        let long = "ñ".repeat(MAX_PASTE_CHARS + 100);
        let out = paste_text(&long);
        assert_eq!(out.chars().count(), MAX_PASTE_CHARS);
        assert!(out.chars().all(|c| c == 'ñ'));
        // The cap counts characters, not UTF-16 units or bytes.
        let emoji = "😀".repeat(MAX_PASTE_CHARS + 1);
        assert_eq!(paste_text(&emoji).chars().count(), MAX_PASTE_CHARS);
        // Exactly at the limit: untouched.
        let exact = "a".repeat(MAX_PASTE_CHARS);
        assert_eq!(paste_text(&exact), exact);
    }

    #[test]
    fn typing_a_word_is_one_undo_step() {
        let mut b = TextBuffer::new();
        for c in "hola mundo".chars() {
            b.insert_char(c);
        }
        // "hola", " " and "mundo" are separate steps.
        assert!(b.undo());
        assert_eq!(b.text(), "hola ");
        assert!(b.undo());
        assert_eq!(b.text(), "hola");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        // Redo walks forward again, caret at the end of the restored text.
        assert!(b.redo());
        assert_eq!(b.text(), "hola");
        assert_eq!(b.caret(), 4);
        assert!(b.redo());
        assert!(b.redo());
        assert_eq!(b.text(), "hola mundo");
        assert!(!b.redo());
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut b = buf("abc");
        b.backspace();
        assert!(b.undo());
        assert_eq!(b.text(), "abc");
        b.insert_char('x');
        assert!(!b.redo());
        assert_eq!(b.text(), "abcx");
    }

    #[test]
    fn caret_moves_split_runs() {
        let mut b = TextBuffer::new();
        b.insert_char('a');
        b.insert_char('b');
        b.left(false, false);
        b.insert_char('c');
        assert_eq!(b.text(), "acb");
        assert!(b.undo());
        assert_eq!(b.text(), "ab");
        assert_eq!(b.caret(), 1);
        assert!(b.undo());
        assert_eq!(b.text(), "");
    }

    #[test]
    fn undo_restores_word_delete_paste_and_clear() {
        let mut b = buf("hola mundo");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "hola ");
        assert!(b.undo());
        assert_eq!(b.text(), "hola mundo");
        assert_eq!(b.caret(), 10);

        b.select_all();
        b.insert("pegado");
        assert_eq!(b.text(), "pegado");
        assert!(b.undo());
        assert_eq!(b.text(), "hola mundo");
        // The selection that the paste replaced comes back too.
        assert_eq!(b.selection(), (0, 10));

        b.set_text("");
        assert!(b.undo());
        assert_eq!(b.text(), "hola mundo");
    }

    #[test]
    fn backspaces_merge_and_noops_do_not_record() {
        let mut b = buf("abc");
        b.backspace();
        b.backspace();
        assert_eq!(b.text(), "a");
        assert!(b.undo());
        assert_eq!(b.text(), "abc");

        // Edits that change nothing leave no step behind.
        let mut b = TextBuffer::new();
        assert!(!b.backspace());
        assert!(!b.delete());
        assert!(!b.delete_word_left());
        assert!(!b.insert(""));
        assert!(!b.insert("\u{0}"));
        b.set_text("");
        assert!(!b.undo());
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut b = TextBuffer::new();
        for _ in 0..(MAX_UNDO + 40) {
            b.insert("x ");
        }
        let mut steps = 0;
        while b.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO);
        // The oldest steps were dropped: not back to empty.
        assert!(!b.text().is_empty());
    }

    #[test]
    fn utf16_conversions() {
        let b = buf("a😀é");
        assert_eq!(b.to_utf16(0), 0);
        assert_eq!(b.to_utf16(1), 1);
        assert_eq!(b.to_utf16(5), 3);
        assert_eq!(b.to_utf16(7), 4);
        assert_eq!(b.from_utf16(3), 5);
        assert_eq!(b.from_utf16(2), 5); // inside the surrogate pair: snaps forward
        assert_eq!(b.from_utf16(99), 7);
        let mut b = b;
        b.set_caret_utf16(1, false);
        assert_eq!(b.caret(), 1);
    }

    #[test]
    fn surrogate_decoder() {
        let mut d = Utf16Decoder::default();
        let units: Vec<u16> = "é😀".encode_utf16().collect();
        let out: String = units.iter().filter_map(|&u| d.push(u)).collect();
        assert_eq!(out, "é😀");
        // Lone low surrogate is dropped.
        assert_eq!(d.push(0xDC00), None);
    }
}
