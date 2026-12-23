//! Label placement: keeps the label boxes from covering each other. Pure
//! logic, no Win32 calls.

/// A box in overlay pixels (top-left + size).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Box2 {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Box2 {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Box2 { x, y, w, h }
    }

    pub const fn right(&self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }

    /// Overlapping area in pixels (0 when apart or just touching).
    pub fn overlap(&self, o: &Box2) -> i64 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.bottom().min(o.bottom()) - self.y.max(o.y);
        if w <= 0 || h <= 0 {
            0
        } else {
            i64::from(w) * i64::from(h)
        }
    }

    /// Smallest box containing both.
    pub fn union(&self, o: &Box2) -> Box2 {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Box2 {
            x,
            y,
            w: self.right().max(o.right()) - x,
            h: self.bottom().max(o.bottom()) - y,
        }
    }
}

/// Gap kept between neighbouring labels once one had to move.
const GAP: i32 = 1;
/// Search rings: a colliding label tries `k * step` away, `k` in `1..=RINGS`.
const RINGS: i32 = 3;
/// Offsets tried per ring, nearest alternatives first (right and down are
/// preferred: the label then still sits at the element's top-left area).
const DIRS: [(i32, i32); 8] = [
    (1, 0),
    (0, 1),
    (1, 1),
    (-1, 0),
    (0, -1),
    (-1, 1),
    (1, -1),
    (-1, -1),
];

fn clamp_into(b: Box2, bounds: (i32, i32)) -> Box2 {
    Box2 {
        x: b.x.clamp(0, (bounds.0 - b.w).max(0)),
        y: b.y.clamp(0, (bounds.1 - b.h).max(0)),
        ..b
    }
}

fn cost(b: &Box2, placed: &[Box2]) -> i64 {
    placed.iter().map(|p| b.overlap(p)).sum()
}

/// The cheapest free spot that only slides `b` past one edge of a box it
/// collides with: a few pixels when they barely touch, where the ring search
/// would jump a whole label. Vertical moves count double, because in a list
/// they put the label on the neighbouring row.
fn slide(b: Box2, placed: &[Box2], bounds: (i32, i32)) -> Option<Box2> {
    placed
        .iter()
        .filter(|p| b.overlap(p) > 0)
        .flat_map(|p| {
            [
                (p.right() + GAP, b.y),
                (b.x, p.bottom() + GAP),
                (p.x - b.w - GAP, b.y),
                (b.x, p.y - b.h - GAP),
            ]
        })
        .map(|(x, y)| clamp_into(Box2 { x, y, ..b }, bounds))
        .filter(|c| cost(c, placed) == 0)
        .min_by_key(|c| (c.x - b.x).abs() + 2 * (c.y - b.y).abs())
}

/// Greedy pass over `wanted` (in order): every box keeps its wanted spot
/// unless it collides with one already placed, in which case it slides just
/// past it or, failing that, moves to the nearest free spot inside `bounds`
/// (width, height). When no spot is free, the one with the least overlap
/// wins. Returns the final boxes, same order.
pub fn place(wanted: &[Box2], bounds: (i32, i32)) -> Vec<Box2> {
    let mut placed: Vec<Box2> = Vec::with_capacity(wanted.len());
    for w in wanted {
        let first = clamp_into(*w, bounds);
        let mut best = first;
        let mut best_cost = cost(&first, &placed);
        if best_cost > 0 {
            if let Some(free) = slide(first, &placed, bounds) {
                placed.push(free);
                continue;
            }
            'search: for k in 1..=RINGS {
                for (sx, sy) in DIRS {
                    let cand = clamp_into(
                        Box2 {
                            x: first.x + sx * k * (first.w + GAP),
                            y: first.y + sy * k * (first.h + GAP),
                            ..first
                        },
                        bounds,
                    );
                    let c = cost(&cand, &placed);
                    if c < best_cost {
                        best = cand;
                        best_cost = c;
                        if c == 0 {
                            break 'search;
                        }
                    }
                }
            }
        }
        placed.push(best);
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: (i32, i32) = (200, 100);

    #[test]
    fn apart_boxes_stay_put() {
        let w = [Box2::new(0, 0, 20, 10), Box2::new(50, 0, 20, 10)];
        assert_eq!(place(&w, B), w.to_vec());
    }

    #[test]
    fn touching_boxes_do_not_collide() {
        let w = [Box2::new(0, 0, 20, 10), Box2::new(20, 0, 20, 10)];
        assert_eq!(place(&w, B), w.to_vec());
    }

    #[test]
    fn colliding_box_moves_off_the_first() {
        let w = [Box2::new(10, 10, 20, 10), Box2::new(12, 10, 20, 10)];
        let p = place(&w, B);
        assert_eq!(p[0], w[0]);
        assert_eq!(p[1].overlap(&p[0]), 0);
        assert_eq!((p[1].w, p[1].h), (20, 10));
    }

    #[test]
    fn a_slight_collision_moves_only_past_the_edge() {
        // 3 px into the first box: slide 3 px (+ gap), not a whole width.
        let w = [Box2::new(10, 10, 20, 10), Box2::new(27, 10, 20, 10)];
        assert_eq!(place(&w, B)[1], Box2::new(31, 10, 20, 10));
        // Rows 1 px closer than the label height: nudge down, stay in column.
        let w = [Box2::new(10, 10, 20, 10), Box2::new(10, 19, 20, 10)];
        assert_eq!(place(&w, B)[1], Box2::new(10, 21, 20, 10));
    }

    #[test]
    fn many_stacked_boxes_all_end_up_apart() {
        let w = vec![Box2::new(40, 40, 20, 10); 9];
        let p = place(&w, (200, 200));
        for (i, a) in p.iter().enumerate() {
            for b in &p[i + 1..] {
                assert_eq!(a.overlap(b), 0, "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn stays_inside_bounds() {
        let w = [Box2::new(190, 95, 20, 10), Box2::new(-5, -5, 20, 10)];
        for b in place(&w, B) {
            assert!(b.x >= 0 && b.y >= 0 && b.right() <= B.0 && b.bottom() <= B.1);
        }
    }

    #[test]
    fn no_free_spot_picks_least_overlap() {
        // Bounds fit exactly one box: nothing can move, nothing panics.
        let w = [Box2::new(0, 0, 20, 10), Box2::new(0, 0, 20, 10)];
        let p = place(&w, (20, 10));
        assert_eq!(p, w.to_vec());
    }

    #[test]
    fn union_covers_both() {
        let u = Box2::new(0, 0, 10, 10).union(&Box2::new(20, 5, 10, 10));
        assert_eq!(u, Box2::new(0, 0, 30, 15));
    }
}
