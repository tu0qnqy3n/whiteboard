//! Placement and viewport maths, in board coordinates (y grows downwards).

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

/// Free space kept between two objects.
pub const GAP: f32 = 16.0;
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 4.0;
/// How far a double tap enlarges a small object.
const FOCUS_ZOOM: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn centered(center: (f32, f32), size: (f32, f32)) -> Self {
        Self::new(
            center.0 - size.0 / 2.0,
            center.1 - size.1 / 2.0,
            size.0,
            size.1,
        )
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn at(self, x: f32, y: f32) -> Self {
        Self { x, y, ..self }
    }

    pub fn contains(&self, other: &Rect) -> bool {
        // Tolerates float rounding, so a rect placed exactly on an edge is inside.
        let slack = 0.01;
        other.x >= self.x - slack
            && other.y >= self.y - slack
            && other.right() <= self.right() + slack
            && other.bottom() <= self.bottom() + slack
    }

    pub fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// The rect a part `t` (0 to 1) of the way to `end`.
    pub fn towards(self, end: Self, t: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * t;
        Self::new(
            mix(self.x, end.x),
            mix(self.y, end.y),
            mix(self.w, end.w),
            mix(self.h, end.h),
        )
    }

    /// True when the rects overlap or are closer than `GAP`.
    pub fn collides(&self, other: &Rect) -> bool {
        // Tolerates float rounding, so objects placed exactly one gap apart are free.
        let gap = GAP - 0.01;
        self.x < other.right() + gap
            && other.x < self.right() + gap
            && self.y < other.bottom() + gap
            && other.y < self.bottom() + gap
    }
}

/// The sides of a rect that a resize moves. The other ones stay where they are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl Edges {
    /// Moves these sides by `shift`, down to the `min` size.
    pub fn resize(self, rect: Rect, shift: (f32, f32), min: (f32, f32)) -> Rect {
        let length = |length: f32, start: bool, end: bool, shift: f32, min: f32| match (start, end)
        {
            (true, _) => (length - shift).max(min),
            (_, true) => (length + shift).max(min),
            _ => length,
        };
        let w = length(rect.w, self.left, self.right, shift.0, min.0);
        let h = length(rect.h, self.top, self.bottom, shift.1, min.1);
        self.sized(rect, (w, h))
    }

    /// Like `resize`, but scales the rect. `caption` is the part of its height that stays.
    pub fn scale(self, rect: Rect, shift: (f32, f32), min_width: f32, caption: f32) -> Rect {
        let free = self.resize(rect, shift, (1.0, caption + 1.0));
        let body = (rect.h - caption).max(1.0);
        let (x, y) = (free.w / rect.w, (free.h - caption) / body);
        // The side pulled farther wins. One that is not pulled has not changed.
        let scale = if (x - 1.0).abs() >= (y - 1.0).abs() {
            x
        } else {
            y
        };
        let scale = scale.max(min_width / rect.w);
        self.sized(rect, (rect.w * scale, body * scale + caption))
    }

    /// Gives `rect` a new size, keeping the sides that are not moved.
    pub fn sized(self, rect: Rect, (w, h): (f32, f32)) -> Rect {
        let x = if self.left { rect.right() - w } else { rect.x };
        let y = if self.top { rect.bottom() - h } else { rect.y };
        Rect::new(x, y, w, h)
    }
}

fn is_free(rect: &Rect, others: &[Rect]) -> bool {
    !others.iter().any(|other| rect.collides(other))
}

/// Centres an object on `center`, or below whatever is in the way.
pub fn place_at_center(center: (f32, f32), size: (f32, f32), others: &[Rect]) -> Rect {
    move_below(Rect::centered(center, size), others)
}

/// Puts an object right below `last` if that spot is free and inside `view`, else in the
/// closest free spot inside `view`. When the view is full, it goes below `last` and whatever
/// is in the way there, outside the view.
pub fn place_below(last: &Rect, size: (f32, f32), others: &[Rect], view: &Rect) -> Rect {
    let below = Rect::new(last.x, last.bottom() + GAP, size.0, size.1);
    closest_free(below, others, Some(view)).unwrap_or_else(|| move_below(below, others))
}

/// While the spot is taken, moves `rect` below the lowest object in the way, so a gap that
/// is too small is skipped rather than squeezed into.
fn move_below(mut rect: Rect, others: &[Rect]) -> Rect {
    while let Some(bottom) = others
        .iter()
        .filter(|other| rect.collides(other))
        .map(Rect::bottom)
        .reduce(f32::max)
    {
        rect.y = bottom + GAP;
    }
    rect
}

/// The free spot closest to `target`.
pub fn nearest_free(target: Rect, others: &[Rect]) -> Rect {
    closest_free(target, others, None).unwrap_or(target)
}

/// The shortest move that frees a whole block of objects, without changing its layout.
pub fn nearest_free_shift(block: &[Rect], others: &[Rect]) -> (f32, f32) {
    const ROUNDING: f32 = 0.005;
    // The shifts at which an object of the block would be too close to another one, as
    // (left, right, top, bottom), sorted from the top.
    let mut blocked: Vec<(f32, f32, f32, f32)> = block
        .iter()
        .flat_map(|rect| {
            others.iter().map(|other| {
                (
                    other.x - GAP - rect.right() + ROUNDING,
                    other.right() + GAP - rect.x - ROUNDING,
                    other.y - GAP - rect.bottom() + ROUNDING,
                    other.bottom() + GAP - rect.y - ROUNDING,
                )
            })
        })
        .collect();
    blocked.sort_by(|a, b| a.2.total_cmp(&b.2));
    let mut xs = vec![0.0];
    xs.extend(blocked.iter().flat_map(|b| [b.0, b.1]));
    // Equal values have to be next to each other to be removed.
    xs.sort_by(|a: &f32, b| a.abs().total_cmp(&b.abs()).then(a.total_cmp(b)));
    xs.dedup();

    let mut best = (f32::INFINITY, (0.0, 0.0));
    for x in xs {
        if x.abs() >= best.0 {
            break;
        }
        // The free shifts closest to 0 above and below, once overlapping ranges are merged.
        let mut range: Option<(f32, f32)> = None;
        for &(left, right, top, bottom) in &blocked {
            if x <= left || x >= right {
                continue;
            }
            range = match range {
                Some((start, end)) if top < end => Some((start, end.max(bottom))),
                Some((_, end)) if end > 0.0 => break,
                _ => Some((top, bottom)),
            };
        }
        let ys = match range {
            Some((top, bottom)) if top < 0.0 && bottom > 0.0 => [top, bottom],
            _ => [0.0, 0.0],
        };
        for y in ys {
            let distance = x.hypot(y);
            if distance < best.0 {
                best = (distance, (x, y));
            }
        }
    }
    best.1
}

/// The free spot closest to `target`, inside `view` if there is one. The closest spot always
/// touches the wanted position, an edge of another object or an edge of the view on each axis,
/// so only those positions are tried.
fn closest_free(target: Rect, others: &[Rect], view: Option<&Rect>) -> Option<Rect> {
    let fits = |rect: &Rect| view.is_none_or(|view| view.contains(rect)) && is_free(rect, others);
    if fits(&target) {
        return Some(target);
    }
    let mut xs = vec![target.x];
    let mut ys = vec![target.y];
    if let Some(view) = view {
        xs.extend([view.x, view.right() - target.w]);
        ys.extend([view.y, view.bottom() - target.h]);
    }
    for other in others {
        xs.extend([other.x - GAP - target.w, other.right() + GAP]);
        ys.extend([other.y - GAP - target.h, other.bottom() + GAP]);
    }
    let distance = |x: f32, y: f32| (x - target.x).powi(2) + (y - target.y).powi(2);
    ys.sort_by(|a, b| (a - target.y).abs().total_cmp(&(b - target.y).abs()));

    let mut best: Option<(f32, Rect)> = None;
    for x in xs {
        for &y in &ys {
            let d = distance(x, y);
            if best.is_some_and(|(best, _)| d >= best) {
                break; // `ys` is sorted by distance, so the rest are farther.
            }
            let rect = target.at(x, y);
            if fits(&rect) {
                best = Some((d, rect));
                break;
            }
        }
    }
    best.map(|(_, rect)| rect)
}

/// Packs objects of these sizes into a block shaped like `area`, so that they show as large as
/// possible when the block is fitted into it. Returns their top left corners, from (0, 0) on.
pub fn arrange(sizes: &[(f32, f32)], area: (f32, f32)) -> Vec<(f32, f32)> {
    let widest = sizes.iter().map(|size| size.0).fold(0.0, f32::max);
    let one_row: f32 = sizes.iter().map(|size| size.0 + GAP).sum();
    // Tall objects first: small ones then fill the space that is left.
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by(|&a, &b| sizes[b].1.total_cmp(&sizes[a].1));

    let mut best = (0.0, Vec::new());
    let mut width = widest;
    loop {
        let (corners, (w, h)) = pack(sizes, &order, width);
        let scale = (area.0 / w).min(area.1 / h);
        if best.1.is_empty() || scale > best.0 {
            best = (scale, corners);
        }
        if width >= one_row {
            return best.1;
        }
        width = (width * 1.05).max(width + 1.0);
    }
}

/// Puts each object at the highest free spot, leftmost first, in a column of this width.
/// Returns the corners and the size of the whole block.
fn pack(sizes: &[(f32, f32)], order: &[usize], width: f32) -> (Vec<(f32, f32)>, (f32, f32)) {
    // The lower outline of what is placed: from each x to the next one, y is the first free row.
    let mut outline = vec![(0.0_f32, 0.0_f32)];
    let mut corners = vec![(0.0, 0.0); sizes.len()];
    let mut block = (0.0_f32, 0.0_f32);
    for &index in order {
        let (w, h) = sizes[index];
        let (x, y) = outline
            .iter()
            .enumerate()
            // The first start is x = 0, where every object fits.
            .filter(|(i, (x, _))| *i == 0 || x + w <= width)
            .map(|(i, &(x, y))| {
                let covered = outline[i + 1..]
                    .iter()
                    .take_while(|next| next.0 < x + w + GAP);
                (x, covered.map(|next| next.1).fold(y, f32::max))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or_default();
        corners[index] = (x, y);
        block = (block.0.max(x + w), block.1.max(y + h));

        let end = x + w + GAP;
        let after = outline
            .iter()
            .rev()
            .find(|start| start.0 <= end)
            .map(|start| start.1);
        outline.retain(|start| start.0 < x || start.0 > end);
        outline.push((x, y + h + GAP));
        outline.extend(after.map(|y| (end, y)));
        outline.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    (corners, block)
}

/// Maps the board to the window: `screen = board * zoom + pan`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub pan: (f32, f32),
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan: (0.0, 0.0),
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub fn to_board(self, screen: (f32, f32)) -> (f32, f32) {
        (
            (screen.0 - self.pan.0) / self.zoom,
            (screen.1 - self.pan.1) / self.zoom,
        )
    }

    pub fn to_screen(self, rect: Rect) -> Rect {
        Rect::new(
            rect.x * self.zoom + self.pan.0,
            rect.y * self.zoom + self.pan.1,
            rect.w * self.zoom,
            rect.h * self.zoom,
        )
    }

    /// The part of the board shown in `area`, a rect of the window.
    pub fn view(self, area: Rect) -> Rect {
        let (x, y) = self.to_board((area.x, area.y));
        Rect::new(x, y, area.w / self.zoom, area.h / self.zoom)
    }

    /// The camera a part `t` (0 to 1) of the way to `end`. Every object moves in a straight line.
    pub fn towards(self, end: Self, t: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * t;
        Self {
            pan: (mix(self.pan.0, end.pan.0), mix(self.pan.1, end.pan.1)),
            zoom: mix(self.zoom, end.zoom),
        }
    }

    /// Pans `rect` to the centre of `area`. Its top left corner stays in if it is too big.
    pub fn center_on(&mut self, rect: Rect, area: Rect) {
        let (w, h) = (rect.w * self.zoom, rect.h * self.zoom);
        self.pan = (
            area.x + ((area.w - w) / 2.0).max(0.0) - rect.x * self.zoom,
            area.y + ((area.h - h) / 2.0).max(0.0) - rect.y * self.zoom,
        );
    }

    /// Zooms while keeping the board point under `anchor` still.
    pub fn zoom_at(&mut self, anchor: (f32, f32), factor: f32) {
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let point = self.to_board(anchor);
        self.zoom = zoom;
        self.pan = (anchor.0 - point.0 * zoom, anchor.1 - point.1 * zoom);
    }

    /// Centres all objects at 100%, zooming out only when they do not fit.
    pub fn fit(objects: &[Rect], viewport: (f32, f32), margin: f32) -> Self {
        let bounds = objects.iter().copied().reduce(Rect::union);
        let area = Rect::new(0.0, 0.0, viewport.0, viewport.1);
        bounds.map_or_else(Self::default, |bounds| {
            Self::framing(bounds, area, margin, MIN_ZOOM..=1.0)
        })
    }

    /// Centres `rect` in `area` as large as it fits there, up to `FOCUS_ZOOM`.
    pub fn focus(rect: Rect, area: Rect, margin: f32) -> Self {
        Self::framing(rect, area, margin, MIN_ZOOM..=FOCUS_ZOOM)
    }

    /// Shows all of `content` in a small map of this size, however far it spreads.
    pub fn overview(content: Rect, size: (f32, f32), margin: f32) -> Self {
        let area = Rect::new(0.0, 0.0, size.0, size.1);
        Self::framing(content, area, margin, 0.0..=1.0)
    }

    fn framing(rect: Rect, area: Rect, margin: f32, zooms: RangeInclusive<f32>) -> Self {
        let zoom = ((area.w - 2.0 * margin) / rect.w)
            .min((area.h - 2.0 * margin) / rect.h)
            .clamp(*zooms.start(), *zooms.end());
        Self {
            pan: (
                area.x + area.w / 2.0 - (rect.x + rect.w / 2.0) * zoom,
                area.y + area.h / 2.0 - (rect.y + rect.h / 2.0) * zoom,
            ),
            zoom,
        }
    }

    /// Pans just enough to show `rect`. Its top left corner wins if it is too big.
    pub fn reveal(&mut self, rect: Rect, viewport: (f32, f32), margin: f32) {
        let on_screen = self.to_screen(rect);
        let shift = |start: f32, end: f32, length: f32| {
            (length - margin - end)
                .min(0.0)
                .max(margin - start)
                .min((margin - start).max(0.0))
        };
        self.pan.0 += shift(on_screen.x, on_screen.right(), viewport.0);
        self.pan.1 += shift(on_screen.y, on_screen.bottom(), viewport.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (f32, f32) = (100.0, 50.0);

    #[test]
    fn resizing_keeps_the_other_sides() {
        let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
        let (left, right) = (true, true);
        let edges = |left, right, top, bottom| Edges {
            left,
            right,
            top,
            bottom,
        };
        for (edges, shift, expected) in [
            (
                edges(false, right, false, false),
                (30.0, 9.0),
                Rect::new(10.0, 20.0, 130.0, 50.0),
            ),
            (
                edges(left, false, true, false),
                (30.0, -10.0),
                Rect::new(40.0, 10.0, 70.0, 60.0),
            ),
            (
                edges(left, false, false, false),
                (500.0, 0.0),
                Rect::new(70.0, 20.0, 40.0, 50.0),
            ),
        ] {
            assert_eq!(edges.resize(rect, shift, (40.0, 30.0)), expected);
        }
        // The caption of 10 keeps its height while the picture of 100 x 40 is scaled.
        for (edges, shift, expected) in [
            (
                edges(false, right, false, true),
                (100.0, 0.0),
                Rect::new(10.0, 20.0, 200.0, 90.0),
            ),
            (
                edges(false, false, true, false),
                (0.0, 20.0),
                Rect::new(10.0, 40.0, 50.0, 30.0),
            ),
            (
                edges(false, right, false, false),
                (-500.0, 0.0),
                Rect::new(10.0, 20.0, 40.0, 26.0),
            ),
        ] {
            assert_eq!(edges.scale(rect, shift, 40.0, 10.0), expected);
        }
    }

    #[test]
    fn focus_enlarges_and_centres() {
        let area = Rect::new(0.0, 28.0, 800.0, 572.0);
        let small = Camera::focus(Rect::new(100.0, 100.0, 50.0, 20.0), area, 40.0);
        assert_eq!(small.zoom, FOCUS_ZOOM);
        let shown = small.to_screen(Rect::new(125.0, 110.0, 0.0, 0.0));
        assert_eq!((shown.x, shown.y), (400.0, 314.0));
        let large = Rect::new(0.0, 0.0, 1440.0, 100.0);
        assert_eq!(Camera::focus(large, area, 40.0).zoom, 0.5);
    }

    #[test]
    fn overview_shows_everything() {
        let content = Rect::new(-50_000.0, 0.0, 100_000.0, 300.0);
        let map = Camera::overview(content, (160.0, 110.0), 6.0);
        assert!(Rect::new(0.0, 0.0, 160.0, 110.0).contains(&map.to_screen(content)));
        // Clicking the map leads back to the same point.
        let point = map.to_board((80.0, 55.0));
        assert!(point.0.abs() < 1.0 && (point.1 - 150.0).abs() < 1.0);
    }

    #[test]
    fn center_placement() {
        let cases: &[(&str, &[Rect], (f32, f32))] = &[
            ("empty board", &[], (-50.0, -25.0)),
            (
                "far object",
                &[Rect::new(500.0, 0.0, 10.0, 10.0)],
                (-50.0, -25.0),
            ),
            (
                "object at centre",
                &[Rect::new(-50.0, -25.0, 100.0, 50.0)],
                (-50.0, 41.0),
            ),
            (
                "gap between two objects is too small",
                &[
                    Rect::new(-50.0, -80.0, 100.0, 60.0),
                    Rect::new(-50.0, 20.0, 100.0, 60.0),
                ],
                (-50.0, 96.0),
            ),
            (
                "stack below centre",
                &[
                    Rect::new(-50.0, -25.0, 100.0, 50.0),
                    Rect::new(-50.0, 41.0, 100.0, 50.0),
                ],
                (-50.0, 107.0),
            ),
        ];
        for (name, others, expected) in cases {
            let rect = place_at_center((0.0, 0.0), SIZE, others);
            assert_eq!((rect.x, rect.y), *expected, "{name}");
        }
    }

    #[test]
    fn below_placement() {
        let last = Rect::new(10.0, 0.0, 200.0, 50.0);
        let view = Rect::new(0.0, 0.0, 400.0, 200.0);
        let cases: &[(&str, &[Rect], (f32, f32))] = &[
            ("free", &[last], (10.0, 66.0)),
            (
                "object on the right is ignored",
                &[last, Rect::new(226.0, 0.0, 100.0, 200.0)],
                (10.0, 66.0),
            ),
            (
                "taken below: closest free spot",
                &[last, Rect::new(10.0, 66.0, 100.0, 50.0)],
                (10.0, 132.0),
            ),
            (
                "no room below in the window: free spot beside",
                &[last, Rect::new(10.0, 66.0, 200.0, 134.0)],
                (226.0, 66.0),
            ),
            (
                "window full: below everything in the way",
                &[
                    last,
                    Rect::new(226.0, 0.0, 174.0, 50.0),
                    Rect::new(0.0, 66.0, 400.0, 100.0),
                ],
                (10.0, 182.0),
            ),
        ];
        for (name, others, expected) in cases {
            let rect = place_below(&last, SIZE, others, &view);
            assert_eq!((rect.x, rect.y), *expected, "{name}");
        }
        // The last object was scrolled away: the new one still lands inside the window.
        let away = Rect::new(10.0, 5000.0, 200.0, 50.0);
        let rect = place_below(&away, SIZE, &[away], &view);
        assert_eq!((rect.x, rect.y), (10.0, 150.0));
    }

    #[test]
    fn nearest_free_spot() {
        let block = Rect::new(0.0, 0.0, 100.0, 100.0);
        let free = Rect::new(300.0, 0.0, 50.0, 50.0);
        assert_eq!(nearest_free(free, &[block]), free);
        // Dropped near the right edge: slides right, not to another side.
        let rect = nearest_free(Rect::new(90.0, 20.0, 50.0, 50.0), &[block]);
        assert_eq!((rect.x, rect.y), (116.0, 20.0));
    }

    #[test]
    fn a_block_moves_as_one() {
        let block = [
            Rect::new(0.0, 0.0, 50.0, 50.0),
            Rect::new(70.0, 0.0, 50.0, 50.0),
        ];
        assert_eq!(nearest_free_shift(&block, &[]), (0.0, 0.0));
        assert_eq!(nearest_free_shift(&[], &block), (0.0, 0.0));
        let far = Rect::new(500.0, 0.0, 50.0, 50.0);
        assert_eq!(nearest_free_shift(&block, &[far]), (0.0, 0.0));
        // Only the second object is in the way, and both go up by the same amount.
        let below = Rect::new(80.0, 40.0, 100.0, 100.0);
        let (x, y) = nearest_free_shift(&block, &[below]);
        assert!(x == 0.0 && (y + 26.0).abs() < 0.1, "{x} {y}");

        // Never overlaps, and is no farther than a spot found by trying many.
        let others: Vec<Rect> = (0..60)
            .map(|i| {
                let i = i as f32;
                Rect::new((i * 97.0) % 700.0, (i * 53.0) % 500.0, 30.0 + i, 80.0 - i)
            })
            .collect();
        let free = |x: f32, y: f32| {
            let moved = |rect: &Rect| rect.at(rect.x + x, rect.y + y);
            block.iter().all(|rect| is_free(&moved(rect), &others))
        };
        let (x, y) = nearest_free_shift(&block, &others);
        assert!(free(x, y));
        for dx in -200..200 {
            for dy in -200..200 {
                let (dx, dy) = (dx as f32 * 5.0, dy as f32 * 5.0);
                assert!(dx.hypot(dy) >= x.hypot(y) - 0.1 || !free(dx, dy));
            }
        }
    }

    #[test]
    fn nearest_free_never_overlaps_on_a_crowded_board() {
        let others: Vec<Rect> = (0..400)
            .map(|i| {
                Rect::new(
                    (i % 20) as f32 * 110.0,
                    (i / 20) as f32 * 110.0,
                    100.0,
                    100.0,
                )
            })
            .collect();
        let rect = nearest_free(Rect::new(1000.0, 1000.0, 80.0, 80.0), &others);
        assert!(is_free(&rect, &others));
    }

    #[test]
    fn zoom_keeps_anchor_and_clamps() {
        let mut camera = Camera {
            pan: (30.0, -10.0),
            zoom: 1.0,
        };
        let before = camera.to_board((200.0, 100.0));
        camera.zoom_at((200.0, 100.0), 1.5);
        let after = camera.to_board((200.0, 100.0));
        assert!((before.0 - after.0).abs() < 0.001 && (before.1 - after.1).abs() < 0.001);
        camera.zoom_at((0.0, 0.0), 1000.0);
        assert_eq!(camera.zoom, MAX_ZOOM);
        camera.zoom_at((0.0, 0.0), 0.0);
        assert_eq!(camera.zoom, MIN_ZOOM);
    }

    #[test]
    fn fit_resets_zoom_and_only_shrinks() {
        assert_eq!(Camera::fit(&[], (800.0, 600.0), 40.0), Camera::default());
        let small = Rect::new(1000.0, 1000.0, 100.0, 100.0);
        let camera = Camera::fit(&[small], (800.0, 600.0), 40.0);
        assert_eq!(camera.zoom, 1.0);
        assert_eq!(
            camera.to_screen(small),
            Rect::new(350.0, 250.0, 100.0, 100.0)
        );
        let wide = Rect::new(0.0, 0.0, 1440.0, 100.0);
        assert_eq!(Camera::fit(&[wide], (800.0, 600.0), 40.0).zoom, 0.5);
    }

    #[test]
    fn center_on_keeps_the_top_left_of_big_objects() {
        let area = Rect::new(0.0, 20.0, 400.0, 200.0);
        let mut camera = Camera {
            pan: (7.0, 7.0),
            zoom: 2.0,
        };
        camera.center_on(Rect::new(1000.0, 500.0, 100.0, 50.0), area);
        let shown = camera.to_screen(Rect::new(1000.0, 500.0, 100.0, 50.0));
        assert_eq!(shown, Rect::new(100.0, 70.0, 200.0, 100.0));
        camera.center_on(Rect::new(0.0, 0.0, 1000.0, 1000.0), area);
        assert_eq!(camera.pan, (0.0, 20.0));
    }

    #[test]
    fn view_and_towards() {
        let start = Camera {
            pan: (-100.0, -50.0),
            zoom: 2.0,
        };
        assert_eq!(
            start.view(Rect::new(0.0, 0.0, 400.0, 200.0)),
            Rect::new(50.0, 25.0, 200.0, 100.0)
        );
        let end = Camera::default();
        assert_eq!(start.towards(end, 0.0), start);
        assert_eq!(start.towards(end, 1.0), end);
        assert_eq!(start.towards(end, 0.5).pan, (-50.0, -25.0));
    }

    #[test]
    fn reveal_pans_only_when_needed() {
        let cases = [
            (Rect::new(100.0, 100.0, 50.0, 50.0), (0.0, 0.0)),
            (Rect::new(790.0, 100.0, 50.0, 50.0), (-60.0, 0.0)),
            (Rect::new(-30.0, 590.0, 50.0, 50.0), (50.0, -60.0)),
            (Rect::new(-10.0, 0.0, 2000.0, 50.0), (30.0, 20.0)),
        ];
        for (rect, expected) in cases {
            let mut camera = Camera::default();
            camera.reveal(rect, (800.0, 600.0), 20.0);
            assert_eq!(camera.pan, expected, "{rect:?}");
        }
    }

    #[test]
    fn arrange_fills_the_window_shape_without_overlap() {
        let wide = (720.0, 450.0);
        let mixed: Vec<_> = (0..40)
            .map(|i| match i % 3 {
                0 => (220.0, 168.0),
                1 => (60.0 + 9.0 * i as f32, 32.0),
                _ => (96.0, 86.0),
            })
            .collect();
        // Sizes, window, and the least share of the block that objects must cover.
        let cases = [
            ("nothing", vec![], wide, 0.0),
            ("one", vec![SIZE], wide, 1.0),
            (
                "wider than the window",
                vec![(2000.0, 50.0), SIZE],
                wide,
                0.0,
            ),
            // Two rows of five and four show larger than three rows of three.
            ("equal", vec![(160.0, 182.0); 9], wide, 0.75),
            ("mixed", mixed.clone(), wide, 0.7),
            ("mixed, tall window", mixed, (300.0, 900.0), 0.7),
        ];
        for (name, sizes, area, least) in cases {
            let corners = arrange(&sizes, area);
            assert_eq!(corners.len(), sizes.len(), "{name}");
            let rects: Vec<_> = corners
                .iter()
                .zip(&sizes)
                .map(|(at, size)| Rect::new(at.0, at.1, size.0, size.1))
                .collect();
            for (i, rect) in rects.iter().enumerate() {
                assert!(is_free(rect, &rects[i + 1..]), "{name}: {rect:?}");
            }
            let Some(block) = rects.iter().copied().reduce(Rect::union) else {
                continue;
            };
            assert_eq!((block.x, block.y), (0.0, 0.0), "{name}");
            let covered: f32 = sizes.iter().map(|size| size.0 * size.1).sum();
            assert!(covered / (block.w * block.h) >= least, "{name}: {block:?}");
            if least > 0.0 && sizes.len() > 1 {
                let shape = (block.w / block.h) / (area.0 / area.1);
                assert!((0.6..1.7).contains(&shape), "{name}: {block:?}");
            }
        }
    }
}
