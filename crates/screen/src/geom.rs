//! Rect filtering and coordinate math. Pure logic, no Win32 calls.

use std::collections::HashSet;

/// Screen rectangle in physical pixels, `right`/`bottom` exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }

    /// Center point, rounded towards the top-left.
    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }
}

/// Keep elements that are visible inside `clip` (window ∩ screen), drop
/// exact-duplicate rects keeping the innermost, sort top-to-bottom then
/// left-to-right and cap at `cap`. Also returns how many elements there were
/// before the cap, so the caller can tell the user some were left out.
///
/// `items` must be in tree pre-order (what `FindAll` returns), so for equal
/// rects the later item is the deeper one. Returned rects are clipped to
/// `clip`, so labels and clicks land on the visible part.
pub fn filter_rects<T>(items: Vec<(Rect, T)>, clip: Rect, cap: usize) -> (Vec<(Rect, T)>, usize) {
    let mut seen: HashSet<Rect> = HashSet::with_capacity(items.len());
    let mut out: Vec<(Rect, T)> = Vec::with_capacity(items.len().min(cap * 2));
    for (r, t) in items.into_iter().rev() {
        if r.is_empty() {
            continue;
        }
        let v = r.intersect(&clip);
        if v.width() < 2 || v.height() < 2 {
            continue;
        }
        if seen.insert(r) {
            out.push((v, t));
        }
    }
    drop(seen);
    out.sort_by_key(|(r, _)| (r.top, r.left));
    let total = out.len();
    out.truncate(cap);
    out.shrink_to_fit();
    (out, total)
}

/// Virtual-desktop bounds as returned by `GetSystemMetrics(SM_*VIRTUALSCREEN)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualScreen {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Convert a physical screen point to the 0..=65535 normalized coordinates
/// that `SendInput` expects with `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
/// Points outside the virtual desktop are clamped.
pub fn to_absolute(x: i32, y: i32, vs: VirtualScreen) -> (i32, i32) {
    fn axis(v: i32, origin: i32, size: i32) -> i32 {
        if size <= 1 {
            return 0;
        }
        let max = i64::from(size - 1);
        let off = (i64::from(v) - i64::from(origin)).clamp(0, max);
        // Round to nearest so the pointer lands on the intended pixel.
        ((off * 65535 + max / 2) / max) as i32
    }
    (axis(x, vs.x, vs.width), axis(y, vs.y, vs.height))
}

/// Inverse of [`to_absolute`] (what Windows does with the normalized value),
/// used by the tests to check round-trips.
#[cfg(test)]
fn from_absolute(ax: i32, ay: i32, vs: VirtualScreen) -> (i32, i32) {
    let back = |a: i32, origin: i32, size: i32| {
        origin + ((i64::from(a) * i64::from(size - 1) + 32767) / 65535) as i32
    };
    (back(ax, vs.x, vs.width), back(ay, vs.y, vs.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: Rect = Rect::new(0, 0, 1000, 800);

    #[test]
    fn drops_empty_and_invisible() {
        let items = vec![
            (Rect::new(10, 10, 10, 20), 0),     // zero width
            (Rect::new(-50, -50, -10, -10), 1), // outside
            (Rect::new(990, 10, 1100, 30), 2),  // partly visible
            (Rect::new(999, 10, 1100, 30), 3),  // 1px visible: dropped
            (Rect::new(20, 20, 40, 40), 4),
        ];
        let (out, total) = filter_rects(items, CLIP, 400);
        let ids: Vec<i32> = out.iter().map(|(_, t)| *t).collect();
        assert_eq!(ids, [2, 4]);
        assert_eq!(total, 2);
        assert_eq!(out[0].0, Rect::new(990, 10, 1000, 30), "clipped");
    }

    #[test]
    fn duplicates_keep_innermost() {
        // Pre-order: parent (0) before its child (1) with the same rect.
        let r = Rect::new(100, 100, 200, 130);
        let items = vec![(r, 0), (Rect::new(5, 5, 50, 20), 7), (r, 1)];
        let (out, _) = filter_rects(items, CLIP, 400);
        let ids: Vec<i32> = out.iter().map(|(_, t)| *t).collect();
        assert_eq!(ids, [7, 1]);
    }

    #[test]
    fn sorts_rows_then_columns_and_caps() {
        let items = vec![
            (Rect::new(300, 50, 320, 60), 'c'),
            (Rect::new(10, 50, 30, 60), 'b'),
            (Rect::new(500, 10, 520, 20), 'a'),
            (Rect::new(10, 90, 30, 99), 'd'),
        ];
        let (out, total) = filter_rects(items.clone(), CLIP, 400);
        let ids: String = out.iter().map(|(_, t)| *t).collect();
        assert_eq!((ids.as_str(), total), ("abcd", 4));
        let (out, total) = filter_rects(items, CLIP, 2);
        let ids: String = out.iter().map(|(_, t)| *t).collect();
        assert_eq!(
            (ids.as_str(), total),
            ("ab", 4),
            "total counts the cut ones"
        );
    }

    #[test]
    fn absolute_coords_single_monitor() {
        let vs = VirtualScreen {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(to_absolute(0, 0, vs), (0, 0));
        assert_eq!(to_absolute(1919, 1079, vs), (65535, 65535));
        assert_eq!(to_absolute(5000, -3, vs), (65535, 0), "clamped");
        for (x, y) in [(1, 1), (960, 540), (1234, 777), (1918, 1078)] {
            assert_eq!(from_absolute_pair(to_absolute(x, y, vs), vs), (x, y));
        }
    }

    #[test]
    fn absolute_coords_negative_origin() {
        // Second monitor to the left of the primary.
        let vs = VirtualScreen {
            x: -2560,
            y: -200,
            width: 2560 + 1920,
            height: 1440,
        };
        assert_eq!(to_absolute(-2560, -200, vs), (0, 0));
        for (x, y) in [(-2560, -200), (-1, 0), (0, 0), (100, 900), (1919, 1239)] {
            assert_eq!(from_absolute_pair(to_absolute(x, y, vs), vs), (x, y));
        }
    }

    fn from_absolute_pair((ax, ay): (i32, i32), vs: VirtualScreen) -> (i32, i32) {
        from_absolute(ax, ay, vs)
    }

    #[test]
    fn center_and_intersect() {
        let r = Rect::new(10, 20, 31, 41);
        assert_eq!(r.center(), (20, 30));
        assert!(r.intersect(&Rect::new(40, 0, 50, 10)).is_empty());
    }
}
