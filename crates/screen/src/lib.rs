//! Screen search: label the clickable elements of the active window and click
//! one by typing its label.
//!
//! Shared by every system: [`labels`] (label names and matching), [`geom`]
//! (rect filtering), [`place`] (label placement), the options and the caption.
//! Finding the elements, drawing the labels and reading keys live in
//! `platform` (`windows/`, `linux/`, `macos/`), which provides
//! [`ScreenSearch`] with the same methods everywhere.

// Until the Linux and macOS versions use them.
#![cfg_attr(not(windows), allow(dead_code))]

mod geom;
mod labels;
mod place;

#[cfg(windows)]
#[path = "windows/mod.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod platform;

pub use crate::labels::DEFAULT_ALPHABET;
pub use platform::ScreenSearch;
#[cfg(target_os = "linux")]
pub use platform::{ElementKind, Item};

/// Options; strings come from `lince_core::I18n`.
#[derive(Debug, Clone)]
pub struct ScreenOptions {
    /// Label letters, easiest first (e.g. `"asdfghjkl..."`).
    pub alphabet: String,
    /// Shown briefly when the window has nothing clickable.
    pub no_elements: String,
    /// Shown when a scan takes longer than [`SCANNING_TOAST_MS`].
    pub scanning: String,
    /// Key hint in the caption under the labels (Shift = right click, Esc).
    pub hint: String,
    /// Caption part shown when some elements got no label; `{shown}` and
    /// `{total}` are replaced by the counts.
    pub showing: String,
}

/// Something that happened, for diagnostics (see
/// [`ScreenSearch::set_listener`]). Delivered on the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenEvent {
    /// A scan finished; `elements` labels are shown (0 = toast shown).
    Scanned { elements: usize, scan_ms: u32 },
    /// The labels were closed (picked, cancelled or timed out).
    Closed,
}

/// Cancel if no key arrives for this long while labels are shown.
pub(crate) const TIMEOUT_MS: u32 = 15_000;
/// A scan slower than this shows the "scanning" toast until it ends.
pub(crate) const SCANNING_TOAST_MS: u32 = 150;
/// How long the "nothing clickable" toast stays up.
pub(crate) const TOAST_MS: u32 = 1_200;

/// Text of the caption pill: "Showing N of M" when some elements got no
/// label (more than the alphabet can name, or more than the scan cap), then
/// the key hint.
pub(crate) fn caption(showing: &str, hint: &str, shown: usize, total: usize) -> String {
    let hint = hint.trim();
    if total <= shown {
        return hint.to_owned();
    }
    let count = showing
        .replace("{shown}", &shown.to_string())
        .replace("{total}", &total.to_string());
    if hint.is_empty() {
        count
    } else {
        format!("{count} · {hint}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_counts_only_when_something_was_left_out() {
        let (showing, hint) = ("Showing {shown} of {total}", "Esc: cancel");
        assert_eq!(caption(showing, hint, 16, 16), "Esc: cancel");
        assert_eq!(
            caption(showing, hint, 16, 120),
            "Showing 16 of 120 · Esc: cancel"
        );
        assert_eq!(caption(showing, "", 16, 120), "Showing 16 of 120");
        assert_eq!(caption(showing, " ", 3, 3), "");
    }
}
