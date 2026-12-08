// runtime/nilui-gpu/src/wayland/region.rs — rectangles and rectangle sets
//
// `wl_region` is the protocol's set-of-rectangles object: a union built with
// `add` and shrunk with `subtract`. The same arithmetic decides which output
// pixels a damage-limited redraw has to touch, so it lives here rather than
// inside either the protocol dispatch or the compositor.
//
// A `Region` is kept as a list of **disjoint** rectangles. That invariant is
// the whole point: damage rectangles must never overlap, because blending a
// semi-transparent surface over the same pixel twice would produce a different
// colour than a full redraw. `add` subtracts what is already present from the
// incoming rectangle, and `subtract` splits each existing rectangle into up to
// four pieces.
//
// Edges are computed in `i64`. A client may send `x = i32::MAX` with a positive
// width, and `x + width` in `i32` would overflow (a debug panic, or a wrap that
// turns a rectangle inside out). Widths are stored as `u32` because a validated
// rectangle is never negative.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The output-sized rectangle `(0, 0, width, height)`.
    pub fn output(width: u32, height: u32) -> Self {
        Self::new(0, 0, width, height)
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    pub fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// The overlap of two rectangles, or `None` when they only touch.
    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let x0 = (self.x as i64).max(other.x as i64);
        let y0 = (self.y as i64).max(other.y as i64);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        Rect::from_edges(x0, y0, x1, y1)
    }

    /// Build a rectangle from half-open edges, returning `None` when the area
    /// is empty. Edges that fall outside `i32` are clamped there: a rectangle
    /// that wide is already larger than any output this compositor presents.
    pub fn from_edges(x0: i64, y0: i64, x1: i64, y1: i64) -> Option<Rect> {
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let x0 = x0.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let y0 = y0.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let x1 = x1.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let y1 = y1.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        // Clamping could collapse an extreme rectangle; report that as empty.
        let width = (x1 as i64 - x0 as i64).max(0) as u32;
        let height = (y1 as i64 - y0 as i64).max(0) as u32;
        if width == 0 || height == 0 {
            None
        } else {
            Some(Rect::new(x0, y0, width, height))
        }
    }

    /// Clip to `bounds`, returning `None` when nothing is left.
    pub fn clip_to(&self, bounds: Rect) -> Option<Rect> {
        self.intersection(&bounds)
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        let x = x as i64;
        let y = y as i64;
        x >= self.x as i64 && x < self.right() && y >= self.y as i64 && y < self.bottom()
    }

    /// Whether two rectangles overlap or share an edge. Coalescing merges both
    /// cases: a shared edge means no pixel is covered twice either way, but
    /// merging keeps the rectangle count (and the number of redraw passes)
    /// down for the common "two adjacent damage rects" case.
    pub fn touches(&self, other: &Rect) -> bool {
        self.x as i64 <= other.right()
            && other.x as i64 <= self.right()
            && self.y as i64 <= other.bottom()
            && other.y as i64 <= self.bottom()
    }
}

/// The part of `a` that is not covered by `b`.
///
/// Returns zero to four disjoint rectangles: the strip above `b`, the strip
/// below it, and the left/right parts of the horizontal band `b` occupies.
fn difference(a: Rect, b: Rect) -> Vec<Rect> {
    let Some(inter) = a.intersection(&b) else {
        return vec![a];
    };
    let mut out = Vec::with_capacity(4);
    // Above.
    if let Some(r) = Rect::from_edges(a.x as i64, a.y as i64, a.right(), inter.y as i64) {
        out.push(r);
    }
    // Below.
    if let Some(r) = Rect::from_edges(a.x as i64, inter.bottom(), a.right(), a.bottom()) {
        out.push(r);
    }
    // Left of the intersection, limited to its vertical band.
    if let Some(r) = Rect::from_edges(a.x as i64, inter.y as i64, inter.x as i64, inter.bottom()) {
        out.push(r);
    }
    // Right of it.
    if let Some(r) = Rect::from_edges(inter.right(), inter.y as i64, a.right(), inter.bottom()) {
        out.push(r);
    }
    out
}

/// A set of disjoint rectangles, the display-side representation of `wl_region`
/// and of accumulated surface damage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Region {
    rects: Vec<Rect>,
}

impl Region {
    pub fn new() -> Self {
        Self::default()
    }

    /// The disjoint rectangles making up this region.
    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    pub fn area(&self) -> u64 {
        self.rects.iter().map(Rect::area).sum()
    }

    /// Union with `rect`. An empty rectangle (zero width or height) is ignored,
    /// which is exactly what the protocol requires for `add`/`subtract` with a
    /// non-positive size.
    pub fn add(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        let mut pieces = vec![rect];
        for existing in &self.rects {
            let mut next = Vec::new();
            for piece in pieces {
                next.extend(difference(piece, *existing));
            }
            pieces = next;
            if pieces.is_empty() {
                return;
            }
        }
        self.rects.extend(pieces);
    }

    /// Difference with `rect`. An empty rectangle removes nothing.
    pub fn subtract(&mut self, rect: Rect) {
        if rect.is_empty() || self.rects.is_empty() {
            return;
        }
        let mut out = Vec::with_capacity(self.rects.len());
        for existing in self.rects.drain(..) {
            out.extend(difference(existing, rect));
        }
        self.rects = out;
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        self.rects.iter().any(|r| r.contains_point(x, y))
    }

    /// The bounding box of the region, or `None` when it is empty.
    pub fn bounds(&self) -> Option<Rect> {
        let mut it = self.rects.iter();
        let first = *it.next()?;
        let (mut x0, mut y0, mut x1, mut y1) = (
            first.x as i64,
            first.y as i64,
            first.right(),
            first.bottom(),
        );
        for r in it {
            x0 = x0.min(r.x as i64);
            y0 = y0.min(r.y as i64);
            x1 = x1.max(r.right());
            y1 = y1.max(r.bottom());
        }
        Rect::from_edges(x0, y0, x1, y1)
    }
}

/// Clamp `rects` to `bounds`, drop empty ones, and merge any pair that overlaps
/// or touches until no pair does.
///
/// The bounding-box merge may redraw slightly more than the client damaged
/// (an L-shaped damage becomes its bounding box), which is always safe: the
/// compositor redraws those pixels from the background exactly as a full frame
/// would. It never redraws the same pixel twice, because the loop only finishes
/// when no two rectangles touch.
pub fn coalesce(rects: impl IntoIterator<Item = Rect>, bounds: Rect) -> Vec<Rect> {
    let mut out: Vec<Rect> = rects
        .into_iter()
        .filter_map(|r| r.clip_to(bounds))
        .collect();
    loop {
        let mut merged = false;
        'outer: for i in 0..out.len() {
            for j in (i + 1)..out.len() {
                if out[i].touches(&out[j]) {
                    let a = out[i];
                    let b = out[j];
                    let union = Rect::from_edges(
                        (a.x as i64).min(b.x as i64),
                        (a.y as i64).min(b.y as i64),
                        a.right().max(b.right()),
                        a.bottom().max(b.bottom()),
                    );
                    if let Some(union) = union {
                        out[i] = union;
                        out.swap_remove(j);
                        merged = true;
                        break 'outer;
                    }
                }
            }
        }
        if !merged {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_ignores_empty_rectangles() {
        let mut r = Region::new();
        r.add(Rect::new(0, 0, 0, 10));
        r.add(Rect::new(0, 0, 10, 0));
        assert!(r.is_empty());
        r.add(Rect::new(1, 2, 3, 4));
        assert_eq!(r.rects(), &[Rect::new(1, 2, 3, 4)]);
        assert_eq!(r.area(), 12);
    }

    #[test]
    fn add_of_overlapping_rectangles_keeps_disjoint_rects_and_exact_area() {
        let mut r = Region::new();
        r.add(Rect::new(0, 0, 10, 10));
        r.add(Rect::new(5, 5, 10, 10));
        // Union is 100 + 100 - 25 = 175, and no pixel is in two rectangles.
        assert_eq!(r.area(), 175);
        for (i, a) in r.rects().iter().enumerate() {
            for b in &r.rects()[i + 1..] {
                assert!(a.intersection(b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
        assert!(r.contains_point(14, 14));
        assert!(!r.contains_point(15, 15));
        // The hole left inside the first rectangle's old top-left is covered.
        assert!(r.contains_point(0, 0));
    }

    #[test]
    fn add_of_identical_rectangles_does_not_grow_the_region() {
        let mut r = Region::new();
        r.add(Rect::new(3, 4, 5, 6));
        r.add(Rect::new(3, 4, 5, 6));
        assert_eq!(r.rects(), &[Rect::new(3, 4, 5, 6)]);
        assert_eq!(r.area(), 30);
    }

    #[test]
    fn subtract_disjoint_rectangle_does_nothing() {
        let mut r = Region::new();
        r.add(Rect::new(0, 0, 10, 10));
        r.subtract(Rect::new(20, 20, 5, 5));
        assert_eq!(r.rects(), &[Rect::new(0, 0, 10, 10)]);
    }

    #[test]
    fn subtract_inside_makes_four_pieces() {
        let mut r = Region::new();
        r.add(Rect::new(0, 0, 10, 10));
        r.subtract(Rect::new(3, 4, 2, 2));
        assert_eq!(r.area(), 96);
        assert!(!r.contains_point(3, 4));
        assert!(!r.contains_point(4, 5));
        assert!(r.contains_point(2, 4));
        assert!(r.contains_point(5, 4));
        assert!(r.contains_point(3, 3));
        assert!(r.contains_point(3, 6));
        // Pieces must stay disjoint so a damage pass cannot cover a pixel twice.
        for (i, a) in r.rects().iter().enumerate() {
            for b in &r.rects()[i + 1..] {
                assert!(a.intersection(b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn subtract_all_leaves_an_empty_region() {
        let mut r = Region::new();
        r.add(Rect::new(0, 0, 10, 10));
        r.subtract(Rect::new(-5, -5, 40, 40));
        assert!(r.is_empty());
        assert_eq!(r.area(), 0);
        assert_eq!(r.bounds(), None);
    }

    #[test]
    fn subtract_negative_coordinates_clips_correctly() {
        let mut r = Region::new();
        r.add(Rect::new(-10, -10, 20, 20));
        // Removes the top-left quadrant, which lives in negative coordinates.
        r.subtract(Rect::new(-10, -10, 10, 10));
        assert_eq!(r.area(), 300);
        assert!(!r.contains_point(-1, -1));
        assert!(r.contains_point(0, 0));
        assert!(r.contains_point(-10, 0));
    }

    #[test]
    fn bounds_is_the_bounding_box_not_the_area() {
        let mut r = Region::new();
        r.add(Rect::new(2, 3, 4, 5));
        r.add(Rect::new(20, 30, 1, 1));
        assert_eq!(r.bounds(), Some(Rect::new(2, 3, 19, 28)));
    }

    #[test]
    fn coalesce_clips_and_merges_touching_rectangles() {
        let bounds = Rect::output(100, 100);
        let merged = coalesce(
            [
                Rect::new(0, 0, 10, 10),
                Rect::new(10, 0, 10, 10),  // shares the right edge
                Rect::new(200, 200, 5, 5), // fully outside
                Rect::new(-5, -5, 5, 5),   // fully outside
            ],
            bounds,
        );
        assert_eq!(merged, vec![Rect::new(0, 0, 20, 10)]);
        assert_eq!(merged.iter().map(Rect::area).sum::<u64>(), 200);
    }

    #[test]
    fn coalesce_never_returns_overlapping_rectangles() {
        let bounds = Rect::output(50, 50);
        let rects = vec![
            Rect::new(0, 0, 20, 20),
            Rect::new(10, 10, 20, 20),
            Rect::new(30, 5, 10, 40),
            Rect::new(5, 40, 40, 5),
        ];
        let merged = coalesce(rects, bounds);
        for (i, a) in merged.iter().enumerate() {
            for b in &merged[i + 1..] {
                assert!(a.intersection(b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
    }
}
