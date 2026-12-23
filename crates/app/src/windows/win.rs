//! Small Win32 helpers shared by the other modules.

use std::borrow::Cow;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted by a second `lince.exe`: `wparam` is a [`crate::Remote`] code.
pub const WM_APP_SHOW: u32 = WM_APP + 1;
/// Tray icon callback message.
pub const WM_APP_TRAY: u32 = WM_APP + 2;
/// File index progress: `wparam` is an [`IndexMsg`] code, `lparam` the entry count.
pub const WM_APP_INDEX: u32 = WM_APP + 3;
/// The app catalog finished loading on its background thread.
pub const WM_APP_APPS_LOADED: u32 = WM_APP + 4;
/// One or more balloon notifications are queued in the [`crate::notify::Notifier`].
pub const WM_APP_NOTIFY: u32 = WM_APP + 5;

/// `wparam` codes for [`WM_APP_INDEX`].
///
/// `PROGRESS` carries the volume letter above the low byte of `wparam`
/// (see [`progress_code`]) and the percent in `lparam`, [`NO_PERCENT`] if unknown.
pub mod index_msg {
    pub const STARTED: usize = 0;
    pub const READY: usize = 1;
    pub const PROGRESS: usize = 2;
    pub const NO_PERCENT: isize = -1;

    /// `wparam` for a progress message of `volume`.
    pub fn progress_code(volume: char) -> usize {
        PROGRESS | ((volume as usize) << 8)
    }

    /// Split a `wparam` into its code and the volume letter (if any).
    pub fn split_code(wparam: usize) -> (usize, Option<char>) {
        (
            wparam & 0xFF,
            char::from_u32((wparam >> 8) as u32).filter(|c| *c != '\0'),
        )
    }

    /// Whole percent done (0..=100), or [`NO_PERCENT`] when `total` is 0.
    pub fn percent(done: u64, total: u64) -> isize {
        if total == 0 {
            return NO_PERCENT;
        }
        (u128::from(done.min(total)) * 100 / u128::from(total)) as isize
    }
}

/// Window class of the hidden main window; also how a second instance finds us.
pub const MAIN_CLASS: &str = "lince.main.8d2f6c41";

/// NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy `s` into a fixed-size UTF-16 buffer, truncating and NUL-terminating.
pub fn copy_wide(dst: &mut [u16], s: &str) {
    if dst.is_empty() {
        return;
    }
    let max = dst.len() - 1;
    let mut n = 0;
    for unit in s.encode_utf16().take(max) {
        dst[n] = unit;
        n += 1;
    }
    // Do not leave half a surrogate pair at the end.
    if n > 0 && (0xD800..0xDC00).contains(&dst[n - 1]) {
        n -= 1;
    }
    dst[n] = 0;
}

/// `s` cut to at most `max_units` UTF-16 units, ending in "…" when it was cut.
pub fn ellipsize(s: &str, max_units: usize) -> Cow<'_, str> {
    if s.encode_utf16().count() <= max_units {
        return Cow::Borrowed(s);
    }
    let mut out = String::new();
    let mut units = 1; // the ellipsis
    for c in s.chars() {
        units += c.len_utf16();
        if units > max_units {
            break;
        }
        out.push(c);
    }
    out.push('…');
    Cow::Owned(out)
}

/// A window handle that can cross threads. Only used with `PostMessageW`,
/// which is thread-safe.
#[derive(Debug, Clone, Copy)]
pub struct SendHwnd(isize);

impl SendHwnd {
    pub fn new(hwnd: HWND) -> Self {
        SendHwnd(hwnd.0 as isize)
    }

    pub fn hwnd(self) -> HWND {
        HWND(self.0 as *mut core::ffi::c_void)
    }

    /// Post `msg`; logs and ignores failures (e.g. the window is gone).
    pub fn post(self, msg: u32, wparam: usize, lparam: isize) {
        // SAFETY: PostMessageW only queues the message; an invalid handle just fails.
        if let Err(e) =
            unsafe { PostMessageW(Some(self.hwnd()), msg, WPARAM(wparam), LPARAM(lparam)) }
        {
            eprintln!("lince: PostMessage({msg:#x}) failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_is_nul_terminated() {
        assert_eq!(wide("ab"), vec![b'a' as u16, b'b' as u16, 0]);
    }

    #[test]
    fn copy_wide_truncates() {
        let mut buf = [0xFFFFu16; 4];
        copy_wide(&mut buf, "abcdef");
        assert_eq!(buf, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);
        let mut buf = [0xFFFFu16; 4];
        copy_wide(&mut buf, "x");
        assert_eq!(&buf[..2], &[b'x' as u16, 0]);
    }

    #[test]
    fn index_progress_roundtrip() {
        use index_msg::*;
        assert_eq!(split_code(progress_code('C')), (PROGRESS, Some('C')));
        assert_eq!(split_code(STARTED), (STARTED, None));
        assert_eq!(split_code(READY), (READY, None));
    }

    #[test]
    fn index_percent() {
        use index_msg::percent;
        assert_eq!(percent(0, 200), 0);
        assert_eq!(percent(90, 200), 45);
        assert_eq!(percent(199, 200), 99);
        assert_eq!(percent(500, 200), 100);
        assert_eq!(percent(5, 0), index_msg::NO_PERCENT);
        assert_eq!(percent(u64::MAX, u64::MAX), 100);
    }

    #[test]
    fn ellipsize_only_when_too_long() {
        assert_eq!(ellipsize("abc", 3), "abc");
        assert_eq!(ellipsize("abcd", 3), "ab…");
        assert_eq!(ellipsize("ab😀", 3), "ab…");
        assert_eq!(ellipsize("😀😀", 3), "😀…");
        assert_eq!(ellipsize("", 3), "");
    }

    #[test]
    fn copy_wide_never_splits_surrogates() {
        let mut buf = [0u16; 3];
        copy_wide(&mut buf, "a😀"); // 'a' + 2 surrogate units
        assert_eq!(buf, [b'a' as u16, 0, 0]);
    }
}
