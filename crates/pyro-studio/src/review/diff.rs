//! A pixel diff in the manner of pixelmatch: colours are compared by their distance in YIQ
//! space (so a barely visible difference does not count), and a pixel that differs only because
//! its neighbourhood is anti-aliased differently is ignored. (Nothing in the repository does this
//! in Rust: the reftest and fidelity harnesses compare in JS.) The result has the share of
//! changed pixels, boxes around the changed regions, a diff image (changed pixels in red over a
//! dimmed "after") and a side-by-side composite.
//!
//! Images of different sizes are compared on the larger canvas: pixels that exist in only one
//! of them count as changed, and `size_changed` says so.

use serde::{Deserialize, Serialize};

use super::capture::Image;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// 0 (exact) to 1 (anything passes) of the largest YIQ distance. pixelmatch's default is 0.1.
    pub threshold: f64,
    /// Count anti-aliased pixels as changes too.
    pub include_aa: bool,
    /// Changed regions closer than this many pixels become one box.
    pub merge_gap: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options { threshold: 0.1, include_aa: false, merge_gap: 8 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn right(&self) -> u32 {
        self.x + self.width
    }
    pub fn bottom(&self) -> u32 {
        self.y + self.height
    }
    pub fn contains_point(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

#[derive(Clone, Debug)]
pub struct Diff {
    /// Pixels that differ (anti-aliasing excluded unless asked for).
    pub changed: u64,
    /// Pixels ignored as anti-aliasing.
    pub antialiased: u64,
    /// Of the larger canvas's pixels, in percent.
    pub percent: f64,
    pub boxes: Vec<Rect>,
    pub size_changed: bool,
    pub before_size: (u32, u32),
    pub after_size: (u32, u32),
    /// Changed pixels in red over a dimmed "after"; the larger canvas's size.
    pub image: Image,
}

impl Diff {
    pub fn is_identical(&self) -> bool {
        self.changed == 0 && !self.size_changed
    }
}

const MAX_DELTA: f64 = 35215.0;

fn blend(c: u8, a: u8) -> f64 {
    // Over white, as pixelmatch does.
    255.0 + (f64::from(c) - 255.0) * f64::from(a) / 255.0
}

fn rgb2y(r: f64, g: f64, b: f64) -> f64 {
    r * 0.298_895_31 + g * 0.586_622_47 + b * 0.114_482_23
}
fn rgb2i(r: f64, g: f64, b: f64) -> f64 {
    r * 0.595_977_99 - g * 0.274_176_10 - b * 0.321_801_89
}
fn rgb2q(r: f64, g: f64, b: f64) -> f64 {
    r * 0.211_470_17 - g * 0.522_617_11 + b * 0.311_146_94
}

/// The squared YIQ distance of two pixels, signed by which is lighter (`y_only`: brightness only).
fn color_delta(a: [u8; 4], b: [u8; 4], y_only: bool) -> f64 {
    if a == b {
        return 0.0;
    }
    let (mut r1, mut g1, mut b1) = (f64::from(a[0]), f64::from(a[1]), f64::from(a[2]));
    let (mut r2, mut g2, mut b2) = (f64::from(b[0]), f64::from(b[1]), f64::from(b[2]));
    if a[3] < 255 {
        (r1, g1, b1) = (blend(a[0], a[3]), blend(a[1], a[3]), blend(a[2], a[3]));
    }
    if b[3] < 255 {
        (r2, g2, b2) = (blend(b[0], b[3]), blend(b[1], b[3]), blend(b[2], b[3]));
    }
    let y = rgb2y(r1, g1, b1) - rgb2y(r2, g2, b2);
    if y_only {
        return y;
    }
    let i = rgb2i(r1, g1, b1) - rgb2i(r2, g2, b2);
    let q = rgb2q(r1, g1, b1) - rgb2q(r2, g2, b2);
    let delta = 0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q;
    if rgb2y(r1, g1, b1) > rgb2y(r2, g2, b2) { -delta } else { delta }
}

fn has_many_siblings(img: &Image, x1: u32, y1: u32) -> bool {
    let (w, h) = (img.width as i64, img.height as i64);
    let (x1, y1) = (x1 as i64, y1 as i64);
    let (x0, y0) = ((x1 - 1).max(0), (y1 - 1).max(0));
    let (x2, y2) = ((x1 + 1).min(w - 1), (y1 + 1).min(h - 1));
    let mut zeroes = if x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2 { 1 } else { 0 };
    let p = img.pixel(x1 as u32, y1 as u32);
    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            if img.pixel(x as u32, y as u32) == p {
                zeroes += 1;
            }
            if zeroes > 2 {
                return true;
            }
        }
    }
    false
}

/// Whether the pixel at `(x1, y1)` of `a` is anti-aliasing (pixelmatch's heuristic): of its
/// neighbours the darkest and the lightest each sit among many equal ones in one of the images.
fn antialiased(a: &Image, x1: u32, y1: u32, b: &Image) -> bool {
    let (w, h) = (a.width as i64, a.height as i64);
    let (x1i, y1i) = (x1 as i64, y1 as i64);
    let (x0, y0) = ((x1i - 1).max(0), (y1i - 1).max(0));
    let (x2, y2) = ((x1i + 1).min(w - 1), (y1i + 1).min(h - 1));
    let mut zeroes = if x1i == x0 || x1i == x2 || y1i == y0 || y1i == y2 { 1 } else { 0 };
    let (mut min, mut max) = (0.0f64, 0.0f64);
    let (mut min_xy, mut max_xy) = ((0i64, 0i64), (0i64, 0i64));
    let center = a.pixel(x1, y1);
    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1i && y == y1i {
                continue;
            }
            let delta = color_delta(center, a.pixel(x as u32, y as u32), true);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                min_xy = (x, y);
            } else if delta > max {
                max = delta;
                max_xy = (x, y);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    (has_many_siblings(a, min_xy.0 as u32, min_xy.1 as u32) && has_many_siblings(b, min_xy.0 as u32, min_xy.1 as u32))
        || (has_many_siblings(a, max_xy.0 as u32, max_xy.1 as u32) && has_many_siblings(b, max_xy.0 as u32, max_xy.1 as u32))
}

/// Boxes around the changed pixels: a grid of cells, changed cells joined with their neighbours
/// (within `gap`), one box per group, tightened to the pixels in it.
fn boxes_of(mask: &[bool], w: u32, h: u32, gap: u32) -> Vec<Rect> {
    const CELL: u32 = 8;
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut cells = vec![false; (cw * ch) as usize];
    for y in 0..h {
        for x in 0..w {
            if mask[(y * w + x) as usize] {
                cells[((y / CELL) * cw + x / CELL) as usize] = true;
            }
        }
    }
    let reach = gap.div_ceil(CELL).max(1) as i64;
    let mut seen = vec![false; cells.len()];
    let mut out = Vec::new();
    for start in 0..cells.len() {
        if !cells[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
        while let Some(c) = stack.pop() {
            let (cx, cy) = ((c as u32 % cw) as i64, (c as u32 / cw) as i64);
            x0 = x0.min(cx as u32 * CELL);
            y0 = y0.min(cy as u32 * CELL);
            x1 = x1.max(((cx as u32 + 1) * CELL).min(w));
            y1 = y1.max(((cy as u32 + 1) * CELL).min(h));
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let (nx, ny) = (cx + dx, cy + dy);
                    if nx < 0 || ny < 0 || nx >= cw as i64 || ny >= ch as i64 {
                        continue;
                    }
                    let n = (ny as u32 * cw + nx as u32) as usize;
                    if cells[n] && !seen[n] {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        // Tighten to the changed pixels.
        let (mut tx0, mut ty0, mut tx1, mut ty1) = (u32::MAX, u32::MAX, 0u32, 0u32);
        for y in y0..y1 {
            for x in x0..x1 {
                if mask[(y * w + x) as usize] {
                    tx0 = tx0.min(x);
                    ty0 = ty0.min(y);
                    tx1 = tx1.max(x + 1);
                    ty1 = ty1.max(y + 1);
                }
            }
        }
        if tx0 != u32::MAX {
            out.push(Rect { x: tx0, y: ty0, width: tx1 - tx0, height: ty1 - ty0 });
        }
    }
    out.sort_by_key(|r| (r.y, r.x));
    out
}

/// `before` against `after`.
pub fn diff(before: &Image, after: &Image, opts: &Options) -> Diff {
    let (w, h) = (before.width.max(after.width), before.height.max(after.height));
    let size_changed = (before.width, before.height) != (after.width, after.height);
    let max_delta = MAX_DELTA * opts.threshold * opts.threshold;
    let mut image = Image::filled(w, h, [255, 255, 255, 255]);
    let mut mask = vec![false; w as usize * h as usize];
    let (mut changed, mut aa) = (0u64, 0u64);
    let inside = |img: &Image, x: u32, y: u32| x < img.width && y < img.height;
    for y in 0..h {
        for x in 0..w {
            let (in_b, in_a) = (inside(before, x, y), inside(after, x, y));
            let px_a = if in_a { after.pixel(x, y) } else { [0, 0, 0, 0] };
            let diff_px = if in_b && in_a {
                let pb = before.pixel(x, y);
                let delta = color_delta(pb, px_a, false);
                if delta.abs() > max_delta {
                    if !opts.include_aa && (antialiased(before, x, y, after) || antialiased(after, x, y, before)) {
                        aa += 1;
                        Some(false)
                    } else {
                        Some(true)
                    }
                } else {
                    None
                }
            } else {
                // Only one image has this pixel.
                Some(true)
            };
            match diff_px {
                Some(true) => {
                    changed += 1;
                    mask[(y * w + x) as usize] = true;
                    image.set(x, y, [255, 0, 0, 255]);
                }
                Some(false) => image.set(x, y, [255, 200, 0, 255]),
                None => {
                    // Dimmed grey of the after pixel.
                    let g = rgb2y(blend(px_a[0], px_a[3]), blend(px_a[1], px_a[3]), blend(px_a[2], px_a[3]));
                    let v = (255.0 + (g - 255.0) * 0.1).clamp(0.0, 255.0) as u8;
                    image.set(x, y, [v, v, v, 255]);
                }
            }
        }
    }
    let total = f64::from(w) * f64::from(h);
    Diff {
        changed,
        antialiased: aa,
        percent: if total == 0.0 { 0.0 } else { changed as f64 * 100.0 / total },
        boxes: boxes_of(&mask, w, h, opts.merge_gap),
        size_changed,
        before_size: (before.width, before.height),
        after_size: (after.width, after.height),
        image,
    }
}

/// Before, after and diff side by side with a gutter, on a light grey ground.
pub fn side_by_side(before: &Image, after: &Image, diff: &Image) -> Image {
    const GUTTER: u32 = 12;
    let h = before.height.max(after.height).max(diff.height);
    let w = before.width + after.width + diff.width + GUTTER * 4;
    let mut out = Image::filled(w, h + GUTTER * 2, [235, 235, 238, 255]);
    let mut x0 = GUTTER;
    for img in [before, after, diff] {
        for y in 0..img.height {
            let dst = ((y + GUTTER) as usize * w as usize + x0 as usize) * 4;
            let src = y as usize * img.width as usize * 4;
            out.rgba[dst..dst + img.width as usize * 4].copy_from_slice(&img.rgba[src..src + img.width as usize * 4]);
        }
        x0 += img.width + GUTTER;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white(w: u32, h: u32) -> Image {
        Image::filled(w, h, [255, 255, 255, 255])
    }

    fn fill(img: &mut Image, r: Rect, px: [u8; 4]) {
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                img.set(x, y, px);
            }
        }
    }

    #[test]
    fn identical_images_have_no_changes() {
        let mut a = white(64, 48);
        fill(&mut a, Rect { x: 10, y: 10, width: 20, height: 10 }, [30, 60, 200, 255]);
        let d = diff(&a, &a.clone(), &Options::default());
        assert!(d.is_identical() && d.boxes.is_empty() && d.percent == 0.0);
    }

    #[test]
    fn a_restyled_block_gets_a_box_and_a_percentage() {
        let mut a = white(100, 80);
        let mut b = a.clone();
        fill(&mut a, Rect { x: 20, y: 20, width: 30, height: 20 }, [200, 200, 200, 255]);
        fill(&mut b, Rect { x: 20, y: 20, width: 30, height: 20 }, [40, 120, 220, 255]);
        let d = diff(&a, &b, &Options::default());
        assert_eq!(d.changed, 600);
        assert_eq!(d.boxes, vec![Rect { x: 20, y: 20, width: 30, height: 20 }]);
        assert!((d.percent - 7.5).abs() < 1e-9);
        assert_eq!(d.image.pixel(25, 25), [255, 0, 0, 255]);
        assert_ne!(d.image.pixel(0, 0), [255, 0, 0, 255]);
        // A difference below the threshold is not a change.
        let mut c = a.clone();
        fill(&mut c, Rect { x: 20, y: 20, width: 30, height: 20 }, [201, 200, 200, 255]);
        assert!(diff(&a, &c, &Options::default()).is_identical());
        assert!(!diff(&a, &c, &Options { threshold: 0.0, ..Options::default() }).is_identical());
    }

    #[test]
    fn shifted_content_is_two_slivers_and_far_changes_are_two_boxes() {
        let mut a = white(120, 60);
        let mut b = white(120, 60);
        fill(&mut a, Rect { x: 20, y: 10, width: 20, height: 20 }, [0, 0, 0, 255]);
        fill(&mut b, Rect { x: 24, y: 10, width: 20, height: 20 }, [0, 0, 0, 255]);
        let d = diff(&a, &b, &Options::default());
        assert_eq!(d.changed, 4 * 20 * 2);
        assert_eq!(d.boxes.len(), 2, "one sliver at each edge: {:?}", d.boxes);
        let mut c = white(120, 60);
        fill(&mut c, Rect { x: 2, y: 2, width: 5, height: 5 }, [0, 0, 0, 255]);
        fill(&mut c, Rect { x: 100, y: 50, width: 5, height: 5 }, [0, 0, 0, 255]);
        let d = diff(&white(120, 60), &c, &Options::default());
        assert_eq!(d.boxes.len(), 2);
        assert!(d.boxes[0].contains_point(3, 3) && d.boxes[1].contains_point(101, 51));
    }

    #[test]
    fn antialiased_edges_are_ignored() {
        // A diagonal black/white edge, rendered with two different anti-aliasing ramps.
        let (w, h) = (40u32, 40u32);
        let mut a = white(w, h);
        let mut b = white(w, h);
        for y in 0..h {
            for x in 0..w {
                let d = x as i32 - y as i32;
                let (pa, pb) = if d < -1 { (0u8, 0u8) } else if d > 1 { (255, 255) } else if d == 0 { (128, 100) } else if d == -1 { (60, 40) } else { (200, 215) };
                a.set(x, y, [pa, pa, pa, 255]);
                b.set(x, y, [pb, pb, pb, 255]);
            }
        }
        let strict = diff(&a, &b, &Options { include_aa: true, ..Options::default() });
        let tolerant = diff(&a, &b, &Options::default());
        assert!(strict.changed > 0, "the ramps differ");
        assert!(tolerant.changed < strict.changed, "anti-aliasing is ignored: {} vs {}", tolerant.changed, strict.changed);
        assert!(tolerant.antialiased > 0);
        // A solid block moved is still a change.
        let mut c = white(w, h);
        fill(&mut c, Rect { x: 5, y: 5, width: 10, height: 10 }, [0, 0, 0, 255]);
        assert!(diff(&white(w, h), &c, &Options::default()).changed > 0);
    }

    #[test]
    fn a_size_change_is_compared_on_the_larger_canvas() {
        let a = white(50, 40);
        let b = white(50, 60);
        let d = diff(&a, &b, &Options::default());
        assert!(d.size_changed && !d.is_identical());
        assert_eq!((d.image.width, d.image.height), (50, 60));
        assert_eq!(d.changed, 50 * 20);
        assert_eq!(d.boxes, vec![Rect { x: 0, y: 40, width: 50, height: 20 }]);
        assert_eq!((d.before_size, d.after_size), ((50, 40), (50, 60)));
        let s = side_by_side(&a, &b, &d.image);
        assert_eq!(s.width, 50 * 3 + 12 * 4);
        assert_eq!(s.height, 60 + 24);
    }
}
