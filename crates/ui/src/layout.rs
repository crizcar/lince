//! Layout math in device-independent pixels (DIPs) and selection movement.
//! No Win32 here.

/// Fixed metrics of the launcher, in DIPs.
///
/// One grid: the magnifier is centered over the row icons, and the query
/// starts where the row titles start (see `query_lines_up_with_titles`).
pub mod m {
    /// Height of the search box strip.
    pub const SEARCH_H: f32 = 60.0;
    /// Horizontal padding of the search strip.
    pub const SEARCH_PAD_X: f32 = 20.0;
    /// Width reserved for the magnifier glyph left of the text.
    pub const GLYPH_W: f32 = 44.0;
    pub const SEARCH_FONT: f32 = 22.0;
    /// Padding around the result list.
    pub const LIST_PAD: f32 = 8.0;
    pub const ROW_H: f32 = 52.0;
    /// Space left above and below a row's background, so two of them never
    /// touch. Hit testing still uses the whole row.
    pub const ROW_INSET: f32 = 1.0;
    pub const ROW_PAD_X: f32 = 12.0;
    pub const ROW_RADIUS: f32 = 6.0;
    pub const ICON: f32 = 32.0;
    pub const ICON_GAP: f32 = 12.0;
    pub const TITLE_FONT: f32 = 14.0;
    pub const SUB_FONT: f32 = 12.0;
    /// The kind column ("App", "File"...) is as wide as its widest label,
    /// within these bounds (see `kind_column_width`).
    pub const KIND_W_MIN: f32 = 40.0;
    pub const KIND_W_MAX: f32 = 120.0;
    /// The "Enter" keycap next to the selected row's kind.
    pub const KEY_W: f32 = 24.0;
    pub const KEY_H: f32 = 20.0;
    pub const KEY_GAP: f32 = 10.0;
    /// "No results" line.
    pub const EMPTY_H: f32 = 52.0;
    /// One line of the welcome: a keycap and what it does.
    pub const TIP_H: f32 = 34.0;
    /// Width of the keycaps of the welcome, all alike.
    pub const TIP_KEY_W: f32 = 104.0;
    /// Status line at the bottom.
    pub const STATUS_H: f32 = 32.0;
    pub const STATUS_FONT: f32 = 12.0;
}

/// What the window shows, which determines its height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Content {
    pub rows: usize,
    pub no_results: bool,
    pub status: bool,
    /// Lines of the welcome (only while there are no rows).
    pub tips: usize,
}

/// Vertical layout of the window, all in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub content: Content,
}

impl Layout {
    pub fn new(width: f32, content: Content) -> Self {
        Layout { width, content }
    }

    /// Top of the result list (just under the separator).
    pub fn list_top(&self) -> f32 {
        m::SEARCH_H
    }

    pub fn row_top(&self, i: usize) -> f32 {
        self.list_top() + m::LIST_PAD + i as f32 * m::ROW_H
    }

    /// Rectangle (left, top, right, bottom) of row `i`.
    pub fn row_rect(&self, i: usize) -> (f32, f32, f32, f32) {
        let top = self.row_top(i);
        (m::LIST_PAD, top, self.width - m::LIST_PAD, top + m::ROW_H)
    }

    /// Top of line `i` of the welcome.
    pub fn tip_top(&self, i: usize) -> f32 {
        self.list_top() + m::LIST_PAD + i as f32 * m::TIP_H
    }

    fn list_h(&self) -> f32 {
        if self.content.rows == 0 && self.content.tips > 0 {
            2.0 * m::LIST_PAD + self.content.tips as f32 * m::TIP_H
        } else if self.content.rows > 0 {
            2.0 * m::LIST_PAD + self.content.rows as f32 * m::ROW_H
        } else if self.content.no_results {
            m::EMPTY_H
        } else {
            0.0
        }
    }

    /// Top of the status line.
    pub fn status_top(&self) -> f32 {
        m::SEARCH_H + self.list_h()
    }

    /// Total window height.
    pub fn height(&self) -> f32 {
        self.status_top()
            + if self.content.status {
                m::STATUS_H
            } else {
                0.0
            }
    }

    /// Which row is under `(x, y)`?
    pub fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.content.rows == 0 || x < m::LIST_PAD || x > self.width - m::LIST_PAD {
            return None;
        }
        let rel = y - self.row_top(0);
        if rel < 0.0 {
            return None;
        }
        let i = (rel / m::ROW_H) as usize;
        (i < self.content.rows).then_some(i)
    }

    /// Is `y` inside the search box strip?
    pub fn in_search(&self, y: f32) -> bool {
        (0.0..m::SEARCH_H).contains(&y)
    }

    /// Left edge of the search text.
    pub fn text_left(&self) -> f32 {
        m::SEARCH_PAD_X + m::GLYPH_W
    }

    /// Width available for the search text.
    pub fn text_width(&self) -> f32 {
        (self.width - self.text_left() - m::SEARCH_PAD_X).max(1.0)
    }
}

/// Width in DIPs of the kind column given the measured width of each kind
/// label (in the current language): the widest one plus a little slack,
/// within `KIND_W_MIN..=KIND_W_MAX`.
pub fn kind_column_width(label_widths: &[f32]) -> f32 {
    let widest = label_widths
        .iter()
        .copied()
        .filter(|w| w.is_finite())
        .fold(0.0f32, f32::max);
    (widest.ceil() + 2.0).clamp(m::KIND_W_MIN, m::KIND_W_MAX)
}

/// Move a selection by `delta`, wrapping around. `len == 0` gives 0.
pub fn move_selection(cur: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let len = len as i64;
    (cur as i64 + delta as i64).rem_euclid(len) as usize
}

/// Move the selection by a page of `rows` rows (`dir` is -1 or 1), stopping
/// at the first / last row instead of wrapping. `len == 0` gives 0.
pub fn page_selection(cur: usize, dir: i32, rows: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let step = rows.max(1) as i64 * dir.signum() as i64;
    (cur as i64 + step).clamp(0, len as i64 - 1) as usize
}

/// Does a dirty region ending at `bottom_px` (client pixels) lie inside the
/// search strip? Then only that strip needs repainting (caret blink).
pub fn within_search_strip(bottom_px: i32, dpi: u32) -> bool {
    bottom_px <= to_px(m::SEARCH_H, dpi)
}

/// Width of the text caret in DIPs: a whole number of physical pixels
/// (about 1.5 DIPs, at least one pixel) so its edges never blur.
pub fn caret_width(dpi: u32) -> f32 {
    let px = to_px(1.5, dpi).max(1);
    to_dip(px, dpi)
}

/// DIPs -> physical pixels for a monitor DPI.
pub fn to_px(dip: f32, dpi: u32) -> i32 {
    (dip * dpi as f32 / 96.0).round() as i32
}

/// Physical pixels -> DIPs.
pub fn to_dip(px: i32, dpi: u32) -> f32 {
    px as f32 * 96.0 / dpi.max(1) as f32
}

/// Where to put a `w` x `h` window on a work area: centered horizontally,
/// about 25% from the top, kept fully inside. Returns (x, y).
pub fn place(work: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32) {
    let (l, t, r, b) = work;
    let x = l + ((r - l) - w) / 2;
    let mut y = t + (b - t) / 4;
    if y + h > b {
        y = (b - h).max(t);
    }
    (x.max(l), y)
}

/// Horizontal scroll that keeps the caret (at `caret_x` from the text start)
/// visible in a box `width` wide, given the previous scroll.
pub fn scroll_for_caret(prev: f32, caret_x: f32, text_w: f32, width: f32) -> f32 {
    let margin = 2.0;
    let mut s = prev;
    if caret_x - s > width - margin {
        s = caret_x - width + margin;
    }
    if caret_x - s < 0.0 {
        s = caret_x;
    }
    // Don't leave empty space on the right once text shrinks.
    let max = (text_w - width + margin).max(0.0);
    s.clamp(0.0, max.max(0.0)).min(caret_x.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lay(rows: usize, no_results: bool, status: bool) -> Layout {
        Layout::new(
            680.0,
            Content {
                rows,
                no_results,
                status,
                tips: 0,
            },
        )
    }

    #[test]
    fn query_lines_up_with_titles() {
        let l = lay(1, false, false);
        let (left, ..) = l.row_rect(0);
        assert_eq!(l.text_left(), left + m::ROW_PAD_X + m::ICON + m::ICON_GAP);
        assert_eq!(left + m::ROW_PAD_X, m::SEARCH_PAD_X);
    }

    #[test]
    fn height_grows_with_rows() {
        let empty = lay(0, false, false).height();
        assert_eq!(empty, m::SEARCH_H);
        let one = lay(1, false, false).height();
        let five = lay(5, false, false).height();
        assert!(one > empty);
        assert_eq!(five - one, 4.0 * m::ROW_H);
        assert_eq!(lay(0, true, false).height(), m::SEARCH_H + m::EMPTY_H);
        assert_eq!(
            lay(2, false, true).height(),
            lay(2, false, false).height() + m::STATUS_H
        );
    }

    #[test]
    fn tips_take_the_place_of_rows() {
        let mut l = lay(0, false, true);
        l.content.tips = 3;
        assert_eq!(l.status_top(), l.tip_top(3) + m::LIST_PAD);
        assert_eq!(l.row_at(100.0, l.tip_top(1)), None);
        l.content.rows = 2;
        assert_eq!(l.height(), lay(2, false, true).height());
    }

    #[test]
    fn row_hit_testing() {
        let l = lay(3, false, false);
        let (_, top, _, bottom) = l.row_rect(1);
        assert_eq!(l.row_at(100.0, (top + bottom) / 2.0), Some(1));
        assert_eq!(l.row_at(100.0, 10.0), None);
        assert_eq!(l.row_at(100.0, l.row_top(3) + 1.0), None);
        assert_eq!(l.row_at(1.0, top + 1.0), None);
        assert!(l.in_search(10.0));
        assert!(!l.in_search(m::SEARCH_H + 1.0));
    }

    #[test]
    fn selection_wraps() {
        assert_eq!(move_selection(0, -1, 5), 4);
        assert_eq!(move_selection(4, 1, 5), 0);
        assert_eq!(move_selection(2, 1, 5), 3);
        assert_eq!(move_selection(0, 1, 0), 0);
        assert_eq!(move_selection(0, -7, 5), 3);
    }

    #[test]
    fn pages_clamp_without_wrapping() {
        // Page of 5 rows in a list of 12.
        assert_eq!(page_selection(0, 1, 5, 12), 5);
        assert_eq!(page_selection(8, 1, 5, 12), 11);
        assert_eq!(page_selection(11, 1, 5, 12), 11);
        assert_eq!(page_selection(7, -1, 5, 12), 2);
        assert_eq!(page_selection(2, -1, 5, 12), 0);
        assert_eq!(page_selection(0, -1, 5, 12), 0);
        // A page as tall as the list goes to the edge.
        assert_eq!(page_selection(3, 1, 8, 8), 7);
        assert_eq!(page_selection(3, -1, 8, 8), 0);
        // Degenerate inputs.
        assert_eq!(page_selection(0, 1, 0, 4), 1);
        assert_eq!(page_selection(0, 1, 5, 0), 0);
    }

    #[test]
    fn dpi_conversions() {
        assert_eq!(to_px(680.0, 96), 680);
        assert_eq!(to_px(680.0, 144), 1020);
        assert_eq!(to_dip(1020, 144), 680.0);
    }

    #[test]
    fn kind_column_fits_the_widest_label() {
        // Short labels use the minimum, long ones widen the column...
        assert_eq!(kind_column_width(&[20.0, 24.5, 31.0]), m::KIND_W_MIN);
        assert_eq!(kind_column_width(&[20.0, 63.2, 31.0]), 66.0);
        // ...up to a cap, so the title keeps its room.
        assert_eq!(kind_column_width(&[400.0]), m::KIND_W_MAX);
        // Nothing measured (or garbage): the minimum.
        assert_eq!(kind_column_width(&[]), m::KIND_W_MIN);
        assert_eq!(kind_column_width(&[f32::NAN]), m::KIND_W_MIN);
    }

    #[test]
    fn strip_detection() {
        assert!(within_search_strip(60, 96));
        assert!(!within_search_strip(61, 96));
        assert!(within_search_strip(90, 144));
        assert!(!within_search_strip(91, 144));
    }

    #[test]
    fn caret_is_whole_pixels() {
        for dpi in [96u32, 120, 144, 168, 192, 288] {
            let px = caret_width(dpi) * dpi as f32 / 96.0;
            assert!((px - px.round()).abs() < 1e-3, "{dpi} dpi: {px} px");
            assert!(px >= 1.0);
        }
        assert_eq!(caret_width(96), 2.0);
        assert_eq!(caret_width(192), 1.5);
        // Never thinner than one pixel, even at very low DPI.
        assert!(caret_width(48) * 48.0 / 96.0 >= 1.0);
    }

    #[test]
    fn placement() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(place(work, 680, 300), (620, 260));
        // Too tall: pushed up to fit.
        assert_eq!(place(work, 680, 1000), (620, 40));
        // Second monitor with offset origin.
        assert_eq!(place((1920, 0, 3840, 1080), 680, 60), (2540, 270));
    }

    #[test]
    fn caret_scrolling() {
        // Fits: no scroll.
        assert_eq!(scroll_for_caret(0.0, 50.0, 50.0, 200.0), 0.0);
        // Caret past the right edge scrolls.
        let s = scroll_for_caret(0.0, 300.0, 300.0, 200.0);
        assert!(s > 0.0 && 300.0 - s <= 200.0);
        // Caret moved left of the view scrolls back.
        assert_eq!(scroll_for_caret(150.0, 20.0, 300.0, 200.0), 20.0);
    }
}
