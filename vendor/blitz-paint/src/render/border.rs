use anyrender::PaintScene;
use blitz_dom::CopyStyleGetters;
use blitz_dom::node::SpecialElementData;
use kurbo::{Affine, BezPath, Cap, Circle, Insets, Join, Point, Rect, Shape as _, Stroke, Vec2};
use peniko::{Color, Fill};
use smallvec::SmallVec;
use style::{
    computed_values::border_collapse::T as BorderCollapse,
    values::computed::{BorderStyle, ColorOrAuto, OutlineStyle},
};

use crate::{
    color::ToColorColor as _,
    kurbo_css::{CssBox, Edge, NonUniformRoundedRectRadii},
    render::{ElementCx, PhysicalTracks},
};

/// pyro: Blink's `QuantizeTo8Bit`: a channel times the largest float under 256, truncated to an
/// 8-bit value.
fn quantize_to_8bit(v: f32) -> f32 {
    const SCALE: f32 = 255.999_98; // nextafterf(256.0, 0.0)
    ((v * SCALE) as i32) as f32 / 255.0
}

/// A darker version of a colour: Blink's `Color::Dark` (`platform/graphics/color.cc`): opaque
/// white is rgb(171, 171, 171); otherwise the brightest channel loses 0.33 and the others
/// scale with it, quantized to 8 bits, alpha kept.
fn darken(color: Color) -> Color {
    let [r, g, b, a] = color.components;
    if [r, g, b, a] == [1.0, 1.0, 1.0, 1.0] {
        return Color::from_rgb8(171, 171, 171);
    }
    let v = r.max(g).max(b);
    let multiplier = if v == 0.0 { 0.0 } else { ((v - 0.33) / v).max(0.0) };
    Color::new([
        quantize_to_8bit(r * multiplier),
        quantize_to_8bit(g * multiplier),
        quantize_to_8bit(b * multiplier),
        a,
    ])
}

/// A lighter version of a colour: Blink's `Color::Light`: black is rgb(84, 84, 84) (with its
/// alpha); otherwise the brightest channel gains 0.33 (up to 1) and the others scale with it,
/// quantized to 8 bits, alpha kept.
fn lighten(color: Color) -> Color {
    let [r, g, b, a] = color.components;
    let v = r.max(g).max(b);
    if v == 0.0 {
        let grey = 84.0 / 255.0;
        return Color::new([grey, grey, grey, a]);
    }
    let multiplier = (v + 0.33).min(1.0) / v;
    Color::new([
        quantize_to_8bit(r * multiplier),
        quantize_to_8bit(g * multiplier),
        quantize_to_8bit(b * multiplier),
        a,
    ])
}

/// pyro: the WCAG relative luminance of a colour (`color_utils::GetRelativeLuminance4f`).
fn relative_luminance(color: Color) -> f32 {
    let linear = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    let [r, g, b, _] = color.components;
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// The colour of a single edge of an `inset`/`outset` border: Blink's
/// `BoxBorderPainter::CalculateInsetOutsetColor` with `DarkenBoxSide` (an `inset` border darkens
/// its top and left sides, an `outset` one its bottom and right). A colour as dark as
/// rgb(32, 32, 32) or darker is lightened on the darkened sides and lightened twice on the
/// others; otherwise the darkened sides take `Color::Dark` and the others `Color::Light`, but a
/// colour as light as rgb(235, 235, 235) or lighter stays as it is there.
fn beveled_edge_color(color: Color, edge: Edge, inset: bool) -> Color {
    const BASE_DARK_COLOR_LUMINANCE: f32 = 0.014_443_844; // rgb(32, 32, 32)
    const BASE_LIGHT_COLOR_LUMINANCE: f32 = 0.830_77; // rgb(235, 235, 235)
    let is_darken = matches!(edge, Edge::Top | Edge::Left) == inset;
    let luminance = relative_luminance(color);
    if luminance <= BASE_DARK_COLOR_LUMINANCE {
        return if is_darken { lighten(color) } else { lighten(lighten(color)) };
    }
    if is_darken {
        return darken(color);
    }
    if luminance > BASE_LIGHT_COLOR_LUMINANCE { color } else { lighten(color) }
}

/// The (outer half, inner half) colours of a single edge of a `groove`/`ridge`
/// border.
///
/// A `groove` looks carved into the page: its outer half is shaded like `inset`
/// and its inner half like `outset`. `ridge` is the reverse (raised).
pub(super) fn grooved_edge_colors(color: Color, edge: Edge, ridge: bool) -> (Color, Color) {
    let outer = beveled_edge_color(color, edge, !ridge);
    let inner = beveled_edge_color(color, edge, ridge);
    (outer, inner)
}

/// A box side as the dotted and dashed painting sees it: its style and colour,
/// or `None` for a side without a line.
type Side = Option<(BorderStyle, Color)>;

/// The sides in the order [`Side`] arrays hold them, clockwise from the top.
const SIDES: [Edge; 4] = [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left];

/// Whether Blink draws a dotted or dashed line of this width (CSS px) as dashes
/// (`StyledStrokeData::StrokeIsDashed`): a dashed line always, and a dotted one
/// up to 3px wide, whose dots are then squares. A wider dotted line has round
/// dots.
fn stroke_is_dashed(width: f64, style: BorderStyle) -> bool {
    style == BorderStyle::Dashed || width <= 3.0
}

/// Blink's `SelectBestDashGap`: the gap that fits a whole number of dashes of
/// length `dash` in `length`, the one of the two nearest counts whose gap is
/// closer to `gap`. An open line starts and ends with a dash; a closed one has
/// as many gaps as dashes.
fn select_best_dash_gap(length: f64, dash: f64, gap: f64, closed: bool) -> f64 {
    let available = if closed { length } else { length + gap };
    let min_dashes = (available / (dash + gap)).floor();
    let max_dashes = min_dashes + 1.0;
    let (min_gaps, max_gaps) = if closed {
        (min_dashes, max_dashes)
    } else {
        (min_dashes - 1.0, max_dashes - 1.0)
    };
    let min_gap = (length - min_dashes * dash) / min_gaps;
    let max_gap = (length - max_dashes * dash) / max_gaps;
    if max_gap <= 0.0 || (min_gap - gap).abs() < (max_gap - gap).abs() {
        min_gap
    } else {
        max_gap
    }
}

/// The `(dash, gap)` of a line Blink draws as dashes (`stroke_is_dashed`), in
/// CSS px, or `None` for a line too short for dashes, which is solid
/// (`StyledStrokeData::SetupPaintDashPathEffect`).
///
/// A dash is twice the width of a line of 3px or more and three times that of
/// a thinner one, the gap one width and two; the gap is then adjusted to the
/// length. A thin dotted line has dots and gaps of exactly its width.
fn dash_pattern(length: f64, width: f64, style: BorderStyle, closed: bool) -> Option<(f64, f64)> {
    let dashed = style == BorderStyle::Dashed;
    let (dash, gap) = match (dashed, width >= 3.0) {
        (false, _) => (width, width),
        (true, true) => (width * 2.0, width),
        (true, false) => (width * 3.0, width * 2.0),
    };
    if length <= dash * 2.0 {
        return None;
    }
    let two_dashes = 2.0 * dash + gap + if closed { gap } else { 0.0 };
    if length <= two_dashes {
        // Exactly two dashes, sized in proportion.
        let multiplier = length / two_dashes;
        return Some((dash * multiplier, gap * multiplier));
    }
    let gap = if dashed {
        select_best_dash_gap(length, dash, gap, closed)
    } else {
        gap
    };
    Some((dash, gap))
}

/// The distance between the centres of the round dots of a wide dotted line, in
/// CSS px (`StyledStrokeData::SetupPaintDashPathEffect`). Blink shortens it by
/// an epsilon so that rounding does not drop the last dot.
fn dot_period(length: f64, width: f64, closed: bool) -> f64 {
    if length < width * 2.0 {
        // No room for two dots.
        return width * 2.0;
    }
    select_best_dash_gap(length, width, width, closed) + width - 0.01
}

/// The marks of one dotted or dashed straight side, appended to `path`, as
/// Blink's `GraphicsContext::DrawLine` places them.
///
/// The side runs from `origin` (an outer corner of the box) for `length` along
/// `along` and is `thickness` deep along `across` (unit vectors; device px).
/// Blink works in whole CSS px, so the pattern is laid out in them and then
/// stretched over the side.
///
/// `dots` holds the corner dots already in `path`: two sides alike each have a
/// dot in the corner they share, and the same dot twice in one fill would come
/// out bolder than the others (the coverage of its edge adds up). Only a side's
/// end dots can be shared, so only those are kept there (a side's own dots never
/// coincide, and checking each against all others would be quadratic).
///
/// pyro: `visible`: the part of the side (device px from `origin`, along it)
/// that can show; marks wholly outside it are not made, the pattern keeping its
/// place (a column rule a million pixels tall makes only the marks in view).
pub(super) fn straight_side_marks(
    path: &mut BezPath,
    dots: &mut Vec<(Point, f64)>,
    style: BorderStyle,
    origin: Point,
    (along, across): (Vec2, Vec2),
    (length, thickness): (f64, f64),
    scale: f64,
    visible: Option<(f64, f64)>,
) {
    let width = (thickness / scale).round().max(1.0);
    let len = (length / scale).round();
    if len <= 0.0 {
        return;
    }
    let unit = length / len;
    // The visible part in the pattern's units (whole CSS px along the side).
    let (seen_from, seen_to) = visible.map_or((f64::NEG_INFINITY, f64::INFINITY), |(a, b)| (a / unit, b / unit));
    let at = |a: f64, depth: f64| origin + along * (a * unit) + across * depth;
    let mut rect = |from: f64, to: f64| {
        if to > from {
            path.extend(Rect::from_points(at(from, 0.0), at(to, thickness)).path_elements(0.1));
        }
    };

    if !stroke_is_dashed(width, style) {
        // Round dots, the first and the last touching the ends of the side.
        let radius = thickness / 2.0;
        // (The corner dots of the sides before this one.)
        let shared = dots.len();
        let mut dot = |a: f64| {
            let center = at(a, radius);
            let same = |&(c, r): &(Point, f64)| r == radius && (c - center).hypot() < 0.25 * scale;
            if !dots[..shared].iter().any(same) {
                if a <= width || a >= len - width {
                    dots.push((center, radius));
                }
                path.extend(Circle::new(center, radius).path_elements(0.1));
            }
        };
        if len <= width {
            dot(len / 2.0);
            return;
        }
        let period = dot_period(len, width, false);
        // (From the first dot that reaches into view.)
        let first = ((seen_from - width) / period).floor().max(0.0);
        let mut distance = first * period;
        while distance < len - width && width / 2.0 + distance <= seen_to + width {
            dot(width / 2.0 + distance);
            distance += period;
        }
        return;
    }

    let (mut start, mut end) = (0.0, len);
    if style == BorderStyle::Dotted {
        // `EnforceDotsAtEndpoints`: dots and gaps of exactly the width leave a
        // gap or a partial dot at the end unless the length is an odd multiple
        // of the width. Blink then draws the first dot, and sometimes the last
        // one, itself, a pixel longer or with a pixel more or less of gap.
        let (mod_2, mod_4, mod_6) = (len % 2.0, len % 4.0, len % 6.0);
        let (mut start_dot, mut start_growth, mut start_offset) = (false, 0.0, 0.0);
        let (mut end_dot, mut end_growth) = (false, 0.0);
        if (width == 1.0 && mod_2 == 0.0) || (width == 3.0 && mod_6 == 0.0) {
            (start_dot, start_growth, start_offset) = (true, 1.0, 1.0);
        }
        if (width == 2.0 && (mod_4 == 0.0 || mod_4 == 1.0))
            || (width == 3.0 && (mod_6 == 1.0 || mod_6 == 2.0))
        {
            (start_dot, start_offset) = (true, -1.0);
        }
        if (width == 2.0 && mod_4 == 0.0) || (width == 3.0 && mod_6 == 1.0) {
            end_dot = true;
        }
        if (width == 2.0 && mod_4 == 3.0) || (width == 3.0 && (mod_6 == 4.0 || mod_6 == 5.0)) {
            (start_dot, start_offset) = (true, 1.0);
        }
        if width == 3.0 && mod_6 == 5.0 {
            end_dot = true;
        } else if width == 3.0 && mod_6 == 0.0 {
            (end_dot, end_growth) = (true, 1.0);
        }
        if start_dot {
            rect(0.0, width + start_growth);
            start = 2.0 * width + start_offset;
        }
        if end_dot {
            rect(len - width - end_growth, len);
            end = len - (width + end_growth + 1.0);
        }
    }
    match dash_pattern(len, width, style, false) {
        None => rect(start, end),
        Some((dash, gap)) => {
            let pitch = dash + gap;
            let skipped = ((seen_from - dash - start) / pitch).floor().max(0.0);
            let mut from = start + skipped * pitch;
            while from < end && from <= seen_to {
                rect(from, (from + dash).min(end));
                from += pitch;
            }
        }
    }
}

/// A quarter-ellipse corner as Skia has it: a conic from the first point to the
/// last, its control point (the second) in the corner, of weight √½.
fn corner_point(points: &[Point; 3], t: f64) -> Point {
    let (a, b, c) = (
        (1.0 - t) * (1.0 - t),
        2.0 * std::f64::consts::FRAC_1_SQRT_2 * t * (1.0 - t),
        t * t,
    );
    let sum = points[0].to_vec2() * a + points[1].to_vec2() * b + points[2].to_vec2() * c;
    (sum / (a + b + c)).to_point()
}

/// The chords Skia's `SkContourMeasure` measures a corner by: it halves the
/// curve until no chord's middle is further than `tolerance` from the curve, on
/// either axis. Each chord as the parameter and the distance along the chords
/// at its end; the last distance is the length Skia gives the corner.
fn skia_corner_chords(points: &[Point; 3], tolerance: f64) -> Vec<(f64, f64)> {
    fn halve(
        points: &[Point; 3],
        (t0, p0): (f64, Point),
        (t1, p1): (f64, Point),
        tolerance: f64,
        depth: u32,
        chords: &mut Vec<(f64, f64)>,
    ) {
        let half_t = (t0 + t1) / 2.0;
        let half = corner_point(points, half_t);
        let off = half - p0.midpoint(p1);
        if depth < 20 && off.x.abs().max(off.y.abs()) > tolerance {
            halve(points, (t0, p0), (half_t, half), tolerance, depth + 1, chords);
            halve(points, (half_t, half), (t1, p1), tolerance, depth + 1, chords);
        } else {
            let distance = chords.last().map_or(0.0, |&(_, distance)| distance);
            chords.push((t1, distance + (p1 - p0).hypot()));
        }
    }
    let mut chords = Vec::new();
    halve(points, (0.0, points[0]), (1.0, points[2]), tolerance, 0, &mut chords);
    chords
}

/// A part of a [`CenterLine`].
enum LinePart {
    Straight(Point, Point),
    Corner {
        points: [Point; 3],
        center: Point,
        radii: Vec2,
        /// The angle of the first point, on the ellipse around `center`.
        start_angle: f64,
        chords: Vec<(f64, f64)>,
    },
}

/// The line Blink strokes for the dotted and dashed sides of a box with rounded
/// corners, measured as Skia measures it.
///
/// The line is the box's outer edge inset by half of each side's width in whole
/// CSS px (so that of a 1px side is the outer edge itself), each radius less
/// the insets. It starts where the top side leaves the top left corner and runs
/// clockwise, as Skia's rounded rectangle does.
///
/// Skia takes a corner for the chords that are within half a pixel of it, and a
/// distance along the corner for the same share of the curve's parameter as of
/// its chord. The dashes are laid out by these distances in device px, so they
/// are a little longer in the corners; Blink sizes them by the length in CSS
/// px, whose chords are fewer, cut to a whole number.
struct CenterLine {
    /// The parts, each with the distance at which it starts and its length.
    parts: Vec<(f64, f64, LinePart)>,
    /// The length in device px.
    length: f64,
    /// The length Blink sizes the pattern by, in CSS px.
    blink_length: f64,
    /// The whole closed line.
    path: BezPath,
}

impl CenterLine {
    fn new(frame: &CssBox, scale: f64) -> Self {
        let half = |width: f64| ((width / scale).round() / 2.0).floor() * scale;
        let widths = frame.border_width;
        let (left, top, right, bottom) = (half(widths.x0), half(widths.y0), half(widths.x1), half(widths.y1));
        let bb = frame.border_box;
        let rect = Rect::new(bb.x0 + left, bb.y0 + top, bb.x1 - right, bb.y1 - bottom);
        let radius = |r: Vec2, inset_x: f64, inset_y: f64| {
            let r = Vec2::new((r.x - inset_x).max(0.0), (r.y - inset_y).max(0.0));
            if r.x == 0.0 || r.y == 0.0 { Vec2::ZERO } else { r }
        };
        let radii = frame.border_radii;
        let tl = radius(radii.top_left, left, top);
        let tr = radius(radii.top_right, right, top);
        let br = radius(radii.bottom_right, right, bottom);
        let bl = radius(radii.bottom_left, left, bottom);
        // Each corner by the points where it starts and ends, its corner point
        // and its radii, in the order of the line.
        let corners = [
            (Point::new(rect.x1 - tr.x, rect.y0), Point::new(rect.x1, rect.y0 + tr.y), Point::new(rect.x1, rect.y0), tr),
            (Point::new(rect.x1, rect.y1 - br.y), Point::new(rect.x1 - br.x, rect.y1), Point::new(rect.x1, rect.y1), br),
            (Point::new(rect.x0 + bl.x, rect.y1), Point::new(rect.x0, rect.y1 - bl.y), Point::new(rect.x0, rect.y1), bl),
            (Point::new(rect.x0, rect.y0 + tl.y), Point::new(rect.x0 + tl.x, rect.y0), Point::new(rect.x0, rect.y0), tl),
        ];

        let mut line = Self { parts: Vec::new(), length: 0.0, blink_length: 0.0, path: BezPath::new() };
        let mut pen = Point::new(rect.x0 + tl.x, rect.y0);
        line.path.move_to(pen);
        for (i, (from, to, corner, radii)) in corners.into_iter().enumerate() {
            let straight = (from - pen).hypot();
            if straight > 0.0 {
                line.parts.push((line.length, straight, LinePart::Straight(pen, from)));
                line.length += straight;
                line.blink_length += straight;
                line.path.line_to(from);
            }
            if radii != Vec2::ZERO {
                let points = [from, corner, to];
                let center = Point::new(from.x + to.x - corner.x, from.y + to.y - corner.y);
                let start_angle = (i as f64 - 1.0) * std::f64::consts::FRAC_PI_2;
                let arc = kurbo::Arc::new(center, radii, start_angle, std::f64::consts::FRAC_PI_2, 0.0);
                line.path.extend(arc.append_iter(0.1));
                let chords = skia_corner_chords(&points, 0.5);
                let length = chords.last().map_or(0.0, |&(_, distance)| distance);
                line.blink_length += skia_corner_chords(&points, 0.5 * scale).last().map_or(0.0, |&(_, d)| d);
                line.parts.push((line.length, length, LinePart::Corner { points, center, radii, start_angle, chords }));
                line.length += length;
            }
            pen = to;
        }
        line.path.close_path();
        line.blink_length = (line.blink_length / scale).floor();
        line
    }

    /// The parameter of a corner at `distance` from its start.
    fn corner_t(chords: &[(f64, f64)], distance: f64) -> f64 {
        let (mut t0, mut d0) = (0.0, 0.0);
        for &(t1, d1) in chords {
            if distance <= d1 && d1 > d0 {
                return t0 + (t1 - t0) * ((distance - d0) / (d1 - d0)).clamp(0.0, 1.0);
            }
            (t0, d0) = (t1, d1);
        }
        1.0
    }

    /// The point at `distance` along the line.
    fn point_at(&self, distance: f64) -> Point {
        let part = self.parts.iter().rev().find(|(start, ..)| *start <= distance).or(self.parts.first());
        part.map_or(Point::ZERO, |(start, length, part)| Self::point_in(part, distance - start, *length))
    }

    /// The point at `distance` along a part of the given length.
    fn point_in(part: &LinePart, distance: f64, length: f64) -> Point {
        match part {
            LinePart::Straight(from, to) => from.lerp(*to, (distance / length).clamp(0.0, 1.0)),
            LinePart::Corner { points, chords, .. } => corner_point(points, Self::corner_t(chords, distance)),
        }
    }

    /// Append the line between two distances to `path`, as a contour of its own.
    fn append_range(&self, path: &mut BezPath, from: f64, to: f64) {
        let mut started = false;
        for (start, length, part) in &self.parts {
            let (a, b) = (from.max(*start), to.min(start + length));
            if b <= a {
                continue;
            }
            let (p0, p1) = (Self::point_in(part, a - start, *length), Self::point_in(part, b - start, *length));
            if !started {
                path.move_to(p0);
                started = true;
            }
            match part {
                LinePart::Straight(..) => path.line_to(p1),
                LinePart::Corner { center, radii, start_angle, .. } => {
                    // The angle of a point of this quarter, from its start.
                    let angle = |p: Point| {
                        let angle = ((p.y - center.y) / radii.y).atan2((p.x - center.x) / radii.x) - start_angle;
                        let angle = angle.rem_euclid(std::f64::consts::TAU);
                        if angle > std::f64::consts::PI { 0.0 } else { angle.min(std::f64::consts::FRAC_PI_2) }
                    };
                    let (a0, a1) = (angle(p0), angle(p1));
                    let arc = kurbo::Arc::new(*center, *radii, start_angle + a0, a1 - a0, 0.0);
                    path.extend(arc.append_iter(0.1));
                }
            }
        }
    }
}

impl ElementCx<'_, '_> {
    /// Draw all borders for a node
    pub(crate) fn draw_border(&self, scene: &mut impl PaintScene) {
        if self.context.cloned_box_painted.borrow().contains(&self.node.id) {
            return;
        }
        // pyro: a fieldset's border is not drawn behind its rendered legend's border box (HTML
        // § 15.3.13; Chromium).
        if let Some((x0, y0, x1, y1)) = self.context.fieldset_legend_gap(self.node.id) {
            use style::logical_geometry::PhysicalSide;
            let bb = self.frame.border_box;
            let gap = match self.style.writing_mode.block_start_physical_side() {
                PhysicalSide::Top | PhysicalSide::Bottom if x1 > x0 => {
                    let top = bb.y0;
                    let band = self.frame.border_width.y0.max(1.0);
                    let gap_y0 = (top - 1.0).min(y0 as f64 * self.scale);
                    let gap_y1 = (top + band).max(y1 as f64 * self.scale);
                    Some(kurbo::Rect::new(x0 as f64 * self.scale, gap_y0, x1 as f64 * self.scale, gap_y1))
                }
                PhysicalSide::Left if y1 > y0 => {
                    let left = bb.x0;
                    let band = self.frame.border_width.x0.max(1.0);
                    let gap_x0 = (left - 1.0).min(x0 as f64 * self.scale);
                    let gap_x1 = (left + band).max(x1 as f64 * self.scale);
                    Some(kurbo::Rect::new(gap_x0, y0 as f64 * self.scale, gap_x1, y1 as f64 * self.scale))
                }
                PhysicalSide::Right if y1 > y0 => {
                    let right = bb.x1;
                    let band = self.frame.border_width.x1.max(1.0);
                    let gap_x0 = (right - band).min(x0 as f64 * self.scale);
                    let gap_x1 = (right + 1.0).max(x1 as f64 * self.scale);
                    Some(kurbo::Rect::new(gap_x0, y0 as f64 * self.scale, gap_x1, y1 as f64 * self.scale))
                }
                _ => None,
            };
            if let Some(gap) = gap {
                let mut clip = kurbo::BezPath::new();
                let whole = bb.inflate(bb.width().max(bb.height()) + 1.0, bb.width().max(bb.height()) + 1.0);
                clip.extend(kurbo::Shape::path_elements(&whole, 0.1));
                clip.extend(kurbo::Shape::path_elements(&gap, 0.1));
                scene.push_clip_layer(peniko::Fill::EvenOdd, self.transform, &clip);
                self.draw_border_unclipped_column_local(scene);
                scene.pop_layer();
                return;
            }
        }
        self.draw_border_unclipped_column_local(scene);
    }

    /// pyro: when painting a rounded border inside a later multicol fragment, shift `frame` into
    /// column-local `f64` coordinates before building corner Bezier arcs so `-offset.y` isn't folded
    /// only after `with_device_path` / `vello_cpu` `f32` conversion (WPT `css/css-break/borders-005`).
    fn draw_border_unclipped_column_local(&self, scene: &mut impl PaintScene) {
        if self.context.column_pass_container.get().is_some()
            && self.frame.has_border_radius()
            && self.transform.as_coeffs()[..4] == [1.0, 0.0, 0.0, 1.0]
        {
            let col_offset_y = self.context.column_block_offset.get() * self.scale;
            if col_offset_y != 0.0 {
                let delta = Vec2::new(0.0, col_offset_y);
                let cx = Self {
                    context: self.context,
                    frame: self.frame.translated(delta),
                    style: self.style.clone(),
                    scale: self.scale,
                    node: self.node,
                    element: self.element,
                    transform: self.transform.pre_translate(-delta),
                    #[cfg(feature = "svg")]
                    svg: self.svg,
                    text_input: self.text_input,
                    list_item: self.list_item,
                    devtools: self.devtools,
                    custom_widget_scene: self.custom_widget_scene,
                };
                cx.draw_border_unclipped(scene);
                return;
            }
        }
        self.draw_border_unclipped(scene);
    }

    fn draw_border_unclipped(&self, scene: &mut impl PaintScene) {
        // A table without uniform collapsed borders draws them all (`draw_collapsed_edges`).
        // pyro: a collapsed table with cells draws its outer borders as the collapsed ones that
        // won there, never its own (`draw_table_borders`).
        if self.node.layout_data().collapsed_border.is_some()
            || matches!(&self.element.special_data, SpecialElementData::TableRoot(table)
                if table.collapsed_edges.is_some()
                    || (table.border_collapse == BorderCollapse::Collapse && !table.cells.is_empty()))
        {
            return;
        }
        // pyro: a `border-shape` is drawn instead of the border (and of its image).
        if let Some(shape) = self.border_shape() {
            shape.paint(scene, self.transform);
            return;
        }
        // pyro: a border image is drawn instead of the border's styles (Blink's
        // `BoxPainterBase::PaintBorder`); one that cannot be drawn leaves them.
        if self.draw_border_image(scene) {
            return;
        }
        // pyro: a text field of native appearance (`native_textfield`): Chromium's themed field, a
        // 1px border round the box with 2px corners (`NativeThemeBase::PaintTextField`), in place of
        // the UA sheet's 2px inset border, which `appearance: none` shows (WPT css-ui
        // `appearance-invalidate-author-styling-001`).
        if self.native_textfield() {
            let bb = self.frame.border_box;
            let s = self.scale;
            let outer = kurbo::RoundedRect::from_rect(bb, 2.0 * s);
            let inner = kurbo::RoundedRect::from_rect(bb.inset(-s), s);
            let mut ring = outer.to_path(0.1);
            ring.extend(inner.to_path(0.1));
            let color = if self.dark_color_scheme() { Color::from_rgb8(133, 133, 133) } else { Color::from_rgb8(118, 118, 118) };
            scene.fill(Fill::EvenOdd, self.transform, color, None, &ring);
            return;
        }

        let style = &*self.style;
        let border = style.get_border();
        let current_color = style.clone_color();

        // Fast path: a uniform-width, single-color solid border whose corners are
        // all circular arcs (equal x and y radius — sharp rectangles, ordinary
        // rounded rectangles and circles all qualify) can be drawn as a single
        // stroke along its center-line instead of a fill per edge. Besides being
        // faster, this works around Vello seam artifacts at the quarter-arc joins
        // when a thin circular/elliptical border is drawn as the
        // border-box/padding-box annulus.
        //
        // A full ellipse (`border-radius: 50%` on a non-square box) has the same
        // seam problem but no rounded-rect representation, so it is stroked as an
        // ellipse.
        let all_solid = border.border_top_style == BorderStyle::Solid
            && border.border_right_style == BorderStyle::Solid
            && border.border_bottom_style == BorderStyle::Solid
            && border.border_left_style == BorderStyle::Solid;
        if all_solid {
            let color = border
                .border_top_color
                .resolve_to_absolute(&current_color)
                .as_srgb_color();
            let same_color = [
                &border.border_right_color,
                &border.border_bottom_color,
                &border.border_left_color,
            ]
            .iter()
            .all(|c| c.resolve_to_absolute(&current_color).as_srgb_color() == color);
            let bw = self.frame.border_width;
            let uniform_width = bw.x0 == bw.y0 && bw.x0 == bw.x1 && bw.x0 == bw.y1 && bw.x0 > 0.0;
            if same_color && uniform_width && color.components[3] > 0.0 {
                let bb = self.frame.border_box;
                let pb = self.frame.padding_box;
                let width = (bb.width() - pb.width()) / 2.0;
                // Miter join keeps sharp corners square. It has no effect on rounded
                // corners, whose arcs meet the straight edges tangentially.
                let stroke = Stroke::new(width).with_join(Join::Miter);

                if self.frame.is_uniform_corner_border() {
                    let radii = self.frame.border_radii;
                    // The stroke matches the CSS border shape only when each corner is
                    // sharp or its radius is at least the border width (outer radius
                    // `r`, inner radius `r - width`, concentric). For 0 < r < width CSS
                    // draws a rounded outer edge against a sharp inner corner, which a
                    // stroke can't represent — leave those to the per-edge fill.
                    // pyro: and kurbo's `RoundedRect` keeps the radius: it clamps each to half
                    // the rect's smaller side, which a CSS corner beside a square one exceeds
                    // (`border-radius: 100% 0 0 0`).
                    let half_side = (bb.width().min(bb.height()) - width) / 2.0;
                    let is_exact = |r: Vec2| r.x == 0.0 || (r.x >= width && r.x - width / 2.0 <= half_side);
                    let stroke_is_exact = is_exact(radii.top_left)
                        && is_exact(radii.top_right)
                        && is_exact(radii.bottom_right)
                        && is_exact(radii.bottom_left);
                    let is_broken_slice = border.box_decoration_break
                        == style::values::computed::BoxDecorationBreak::Slice
                        && self.context.column_pass_container.get().is_some_and(|container| {
                            let dom = self.context.dom.as_ref();
                            let tree = dom.tree();
                            let Some(columns) = dom.column_fragments(container) else {
                                return false;
                            };
                            let vertical = tree[container].vertical_column_fragments().is_some();
                            let h = if vertical {
                                self.node.unrounded_layout().size.height
                            } else {
                                self.node.final_layout().size.height
                            };
                            super::static_top_in_container(tree, container, self.node.id, vertical)
                                .is_some_and(|top| {
                                    columns
                                        .fragments
                                        .iter()
                                        .filter(|f| {
                                            !f.spanner && top + h > f.start + 0.5 && top < f.end - 0.5
                                        })
                                        .count()
                                        > 1
                                })
                        });
                    if stroke_is_exact
                        && (!is_broken_slice
                            || !self.frame.has_border_radius()
                            || width < 2.0 * self.scale)
                    {
                        let half_width = width / 2.0;
                        // Center-line rect, and corner radii shrunk to match.
                        let centerline_box = bb - Insets::uniform(half_width);
                        let centerline_radius = |r: Vec2| (r.x - half_width).max(0.0);
                        let radii = kurbo::RoundedRectRadii::new(
                            centerline_radius(radii.top_left),
                            centerline_radius(radii.top_right),
                            centerline_radius(radii.bottom_right),
                            centerline_radius(radii.bottom_left),
                        );
                        let rr = kurbo::RoundedRect::from_rect(centerline_box, radii);
                        scene.stroke(&stroke, self.transform, color, None, &rr);
                        return;
                    }
                } else if self.frame.is_elliptical_border() {
                    // Center-line radii, straight from the boxes.
                    let rx = (bb.width() + pb.width()) / 4.0;
                    let ry = (bb.height() + pb.height()) / 4.0;
                    let e = kurbo::Ellipse::new(bb.center(), (rx, ry), 0.0);
                    scene.stroke(&stroke, self.transform, color, None, &e);
                    return;
                }
            }
        }

        // pyro: a border of one colour and solid sides around shaped corners (`corner-shape`) is
        // the area between the border edge and the padding edge, filled once.
        if self.frame.corner_curvature.is_some() {
            let sides = [
                (Edge::Top, &border.border_top_color, border.border_top_style),
                (Edge::Right, &border.border_right_color, border.border_right_style),
                (Edge::Bottom, &border.border_bottom_color, border.border_bottom_style),
                (Edge::Left, &border.border_left_color, border.border_left_style),
            ];
            let mut visible = sides.iter().filter(|(edge, color, style)| {
                self.edge_width(*edge) > 0.0
                    && !style.none_or_hidden()
                    && color.resolve_to_absolute(&current_color).alpha > 0.0
            });
            if let Some(first) = visible.clone().next() {
                let color = first.1.resolve_to_absolute(&current_color).as_srgb_color();
                let uniform = sides.iter().all(|(edge, c, style)| {
                    self.edge_width(*edge) <= 0.0
                        || style.none_or_hidden()
                        || (*style == BorderStyle::Solid
                            && c.resolve_to_absolute(&current_color).as_srgb_color() == color)
                });
                if uniform && visible.all(|(_, _, style)| *style == BorderStyle::Solid) {
                    scene.fill(Fill::NonZero, self.transform, color, None, &self.frame.border_ring());
                    return;
                }
            }
        }

        if self.draw_square_solid_sides_overdrawn(scene) {
            return;
        }

        // (colour, path) pairs to be filled. Several entries may share a colour;
        // they are grouped before filling so that adjacent same-coloured regions
        // are drawn together, avoiding anti-aliasing seams between them.
        //
        // At most 8 entries: 4 edges, each of which can contribute 2 (the outer
        // and inner halves of a `groove`/`ridge`).
        let mut borders: SmallVec<[(Color, BezPath); 8]> = SmallVec::new();
        let mut has_marks = false;

        for &edge in &[Edge::Top, Edge::Right, Edge::Bottom, Edge::Left] {
            let (color, edge_style) = match edge {
                Edge::Top => (&border.border_top_color, border.border_top_style),
                Edge::Right => (&border.border_right_color, border.border_right_style),
                Edge::Bottom => (&border.border_bottom_color, border.border_bottom_style),
                Edge::Left => (&border.border_left_color, border.border_left_style),
            };
            let color = color.resolve_to_absolute(&current_color).as_srgb_color();

            // A zero-width edge (Tailwind's preflight sets `border: 0 solid` on
            // every element) covers nothing, but its degenerate polygon is still
            // painted as a hairline by PDF rasterizers, which fill every pixel a
            // shape touches.
            if color.components[3] <= 0.0 || self.edge_width(edge) <= 0.0 {
                continue;
            }

            match edge_style {
                // `none`/`hidden` produce a zero-width border during layout, but
                // guard against drawing them anyway.
                BorderStyle::None | BorderStyle::Hidden => {}

                // Dashed and dotted edges are drawn together below, as their own
                // shapes rather than being batched with the solid edges.
                BorderStyle::Dotted | BorderStyle::Dashed => has_marks = true,

                // A double border is two solid lines separated by a gap, splitting
                // the border width into three equal parts (outer line / gap / inner
                // line). Both lines share a color, so both rings are placed into a
                // single path.
                BorderStyle::Double => {
                    // Needs at least 3px (one device pixel per line and per gap) to
                    // render as two lines; thinner borders fall back to a solid
                    // fill, matching browser behaviour.
                    let path = if self.edge_width(edge) < 3.0 * self.scale {
                        self.frame.border_edge_shape(edge)
                    } else {
                        let mut path = self
                            .frame
                            .border_slice(0.0, 1.0 / 3.0)
                            .border_edge_shape(edge);
                        path.extend(
                            &self
                                .frame
                                .border_slice(2.0 / 3.0, 1.0)
                                .border_edge_shape(edge),
                        );
                        path
                    };
                    borders.push((color, path));
                }

                // `inset`/`outset` are solid, but each edge is shaded lighter or
                // darker to give a bevelled (3D) appearance.
                BorderStyle::Inset | BorderStyle::Outset => {
                    let inset = edge_style == BorderStyle::Inset;
                    let shade = beveled_edge_color(color, edge, inset);
                    borders.push((shade, self.frame.border_edge_shape(edge)));
                }

                // `groove`/`ridge` split each edge into an outer and an inner half,
                // each shaded as if it were `inset`/`outset`, producing a carved or
                // raised ridge.
                BorderStyle::Groove | BorderStyle::Ridge => {
                    let ridge = edge_style == BorderStyle::Ridge;
                    let (outer, inner) = grooved_edge_colors(color, edge, ridge);
                    borders.push((
                        outer,
                        self.frame.border_slice(0.0, 0.5).border_edge_shape(edge),
                    ));
                    borders.push((
                        inner,
                        self.frame.border_slice(0.5, 1.0).border_edge_shape(edge),
                    ));
                }

                // Solid fills the whole edge region with the border colour.
                BorderStyle::Solid => {
                    borders.push((color, self.frame.border_edge_shape(edge)));
                }
            }
        }

        if has_marks {
            let side = |color: &style::values::computed::Color, style: BorderStyle, edge: Edge| {
                (!style.none_or_hidden() && self.edge_width(edge) > 0.0)
                    .then(|| (style, color.resolve_to_absolute(&current_color).as_srgb_color()))
            };
            let sides = [
                side(&border.border_top_color, border.border_top_style, Edge::Top),
                side(&border.border_right_color, border.border_right_style, Edge::Right),
                side(&border.border_bottom_color, border.border_bottom_style, Edge::Bottom),
                side(&border.border_left_color, border.border_left_style, Edge::Left),
            ];
            self.draw_dotted_dashed_sides(scene, &self.frame, sides);
        }

        if borders.is_empty() {
            return;
        }

        // Group together identical colors while preserving edge order, then fill
        // each group as a single path.
        let mut i = 0;
        while i < borders.len() {
            let color = borders[i].0;
            let mut path = std::mem::take(&mut borders[i].1);
            let mut j = i + 1;
            while j < borders.len() {
                if borders[j].0 == color {
                    path.extend(&borders[j].1);
                    borders.remove(j);
                } else {
                    j += 1;
                }
            }
            scene.fill(Fill::NonZero, self.transform, color, None, &path);
            i += 1;
        }
    }

    /// pyro: the area this element's border paints, which `background-clip: border-area` (CSS
    /// Backgrounds 4) clips to: each side with a style and a width, all of it whatever its
    /// colour; a `double` side its two lines; a dotted or dashed side its marks when the corners
    /// are square (with rounded corners, the whole side).
    pub(super) fn border_area_path(&self) -> BezPath {
        // pyro: with a `border-shape`, the area its border covers.
        if let Some(shape) = self.border_shape() {
            return shape.border_area_path();
        }
        let border = self.style.get_border();
        let sides = [
            (Edge::Top, border.border_top_style),
            (Edge::Right, border.border_right_style),
            (Edge::Bottom, border.border_bottom_style),
            (Edge::Left, border.border_left_style),
        ];
        let bb = self.frame.border_box;
        let mut path = BezPath::new();
        // The round dots already in `path`: two dotted sides share their corner's dot, which
        // must be in the path once (twice, its edge came out bolder).
        let mut dots = Vec::new();
        for (i, &(edge, style)) in sides.iter().enumerate() {
            let width = self.edge_width(edge);
            if style.none_or_hidden() || width <= 0.0 {
                continue;
            }
            match style {
                BorderStyle::Double if width >= 3.0 * self.scale => {
                    path.extend(&self.frame.border_slice(0.0, 1.0 / 3.0).border_edge_shape(edge));
                    path.extend(&self.frame.border_slice(2.0 / 3.0, 1.0).border_edge_shape(edge));
                }
                BorderStyle::Dotted | BorderStyle::Dashed if !self.frame.has_border_radius() => {
                    let (origin, along, across, length) = match edge {
                        Edge::Top => (Point::new(bb.x0, bb.y0), Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0), bb.width()),
                        Edge::Bottom => (Point::new(bb.x0, bb.y1), Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), bb.width()),
                        Edge::Left => (Point::new(bb.x0, bb.y0), Vec2::new(0.0, 1.0), Vec2::new(1.0, 0.0), bb.height()),
                        Edge::Right => (Point::new(bb.x1, bb.y0), Vec2::new(0.0, 1.0), Vec2::new(-1.0, 0.0), bb.height()),
                    };
                    let (before_edge, before_style) = sides[(i + 3) % 4];
                    let (after_edge, after_style) = sides[(i + 1) % 4];
                    let is_mitred = |n_edge: Edge, n_style: BorderStyle| {
                        !n_style.none_or_hidden() && self.edge_width(n_edge) > 0.0 && n_style != style
                    };
                    let miter_before = is_mitred(before_edge, before_style);
                    let miter_after = is_mitred(after_edge, after_style);
                    if !miter_before && !miter_after {
                        straight_side_marks(&mut path, &mut dots, style, origin, (along, across), (length, width), self.scale, None);
                    } else {
                        let mut marks = BezPath::new();
                        straight_side_marks(&mut marks, &mut Vec::new(), style, origin, (along, across), (length, width), self.scale, None);
                        // Clip the straight-side marks to the side's mitered trapezoid so they
                        // don't protrude into adjacent sides of a different border-style.
                        let clip = self.frame.border_edge_shape(edge);
                        use crate::kurbo_css::contoured::{boolean, flatten};
                        let shapes = [flatten(&marks), flatten(&clip)];
                        path.extend(&boolean(&shapes, |inside| inside[0] && inside[1]));
                    }
                }
                _ => path.extend(&self.frame.border_edge_shape(edge)),
            }
        }
        path
    }

    /// pyro: a border with square corners whose sides are all solid and opaque, in more than one
    /// colour, painted as Blink's `BoxBorderPainter` paints it, by overdraw: the sides go in its
    /// order (top, bottom, right, left), and a side reaches into a corner in full when the side
    /// beside it is painted later (which covers that corner) or has its colour, and stops at the
    /// corner's diagonal only against a side of another colour painted before it. The later
    /// side's antialiased diagonal then lies over the earlier side's colour: as two trapezoids,
    /// both diagonals were antialiased over the background, which showed through between them
    /// (WPT `CSS2/border-seams-001`: a red background along the seams of nearly white sides).
    /// Returns false, painting nothing, for any other border.
    fn draw_square_solid_sides_overdrawn(&self, scene: &mut impl PaintScene) -> bool {
        if self.frame.has_border_radius() {
            return false;
        }
        let border = self.style.get_border();
        let current_color = self.style.clone_color();
        // Top, right, bottom, left.
        let sides = [
            (Edge::Top, &border.border_top_color, border.border_top_style),
            (Edge::Right, &border.border_right_color, border.border_right_style),
            (Edge::Bottom, &border.border_bottom_color, border.border_bottom_style),
            (Edge::Left, &border.border_left_color, border.border_left_style),
        ];
        // (outer half, inner half) of each side: one colour but for `groove`/`ridge`.
        let mut colors = [None; 4];
        let mut inner_colors = [None; 4];
        let mut halves = false;
        for (i, (edge, color, style)) in sides.iter().enumerate() {
            if self.edge_width(*edge) <= 0.0 || style.none_or_hidden() {
                continue;
            }
            let color = color.resolve_to_absolute(&current_color).as_srgb_color();
            // pyro: `inset`/`outset` sides are solid in their shades (a text field's border:
            // the background no longer shows through the corner joins; WPT css-pseudo
            // `selection-input-011`).
            // pyro: and `groove`/`ridge` sides, each half ring painted so in its shades.
            let (color, inner) = match style {
                BorderStyle::Solid => (color, color),
                BorderStyle::Inset | BorderStyle::Outset => {
                    let shade = beveled_edge_color(color, *edge, *style == BorderStyle::Inset);
                    (shade, shade)
                }
                BorderStyle::Groove | BorderStyle::Ridge => {
                    halves = true;
                    grooved_edge_colors(color, *edge, *style == BorderStyle::Ridge)
                }
                _ => return false,
            };
            if color.components[3] < 1.0 || inner.components[3] < 1.0 {
                return false;
            }
            colors[i] = Some(color);
            inner_colors[i] = Some(inner);
        }
        let present: SmallVec<[Color; 8]> = colors.iter().chain(inner_colors.iter()).flatten().copied().collect();
        if present.len() < 2 || present.iter().all(|c| *c == present[0]) {
            return false;
        }
        if !halves {
            self.overdraw_square_sides(scene, self.frame.border_box, self.frame.border_width, colors);
            return true;
        }
        let outer = self.frame.border_slice(0.0, 0.5);
        let inner = self.frame.border_slice(0.5, 1.0);
        self.overdraw_square_sides(scene, outer.border_box, outer.border_width, colors);
        self.overdraw_square_sides(scene, inner.border_box, inner.border_width, inner_colors);
        true
    }

    /// pyro: one ring of square border sides (`bb` its outer edge, `w` its widths) in `colors`
    /// (top, right, bottom, left; `None` for a side without a line), by overdraw
    /// (`draw_square_solid_sides_overdrawn`).
    fn overdraw_square_sides(&self, scene: &mut impl PaintScene, bb: Rect, w: Insets, colors: [Option<Color>; 4]) {
        // Blink's side order for sides of one opacity and style (`kSidePriority`).
        const ORDER: [usize; 4] = [0, 2, 1, 3];
        let mut painted = [false; 4];
        for &i in &ORDER {
            let Some(color) = colors[i] else { continue };
            // A corner shared with side `j` is cut on its diagonal only when `j` is painted
            // already in another colour.
            let miter = |j: usize| painted[j] && colors[j].is_some_and(|c| c != color);
            let (before, after) = ((i + 3) % 4, (i + 1) % 4);
            let (mb, ma) = (miter(before), miter(after));
            let points = match i {
                // Top: left corner (side 3) to right corner (side 1).
                0 => [
                    Point::new(bb.x0, bb.y0),
                    Point::new(bb.x1, bb.y0),
                    Point::new(if ma { bb.x1 - w.x1 } else { bb.x1 }, bb.y0 + w.y0),
                    Point::new(if mb { bb.x0 + w.x0 } else { bb.x0 }, bb.y0 + w.y0),
                ],
                // Right: top corner (side 0) to bottom corner (side 2).
                1 => [
                    Point::new(bb.x1, bb.y0),
                    Point::new(bb.x1, bb.y1),
                    Point::new(bb.x1 - w.x1, if ma { bb.y1 - w.y1 } else { bb.y1 }),
                    Point::new(bb.x1 - w.x1, if mb { bb.y0 + w.y0 } else { bb.y0 }),
                ],
                // Bottom: right corner (side 1) to left corner (side 3).
                2 => [
                    Point::new(bb.x1, bb.y1),
                    Point::new(bb.x0, bb.y1),
                    Point::new(if ma { bb.x0 + w.x0 } else { bb.x0 }, bb.y1 - w.y1),
                    Point::new(if mb { bb.x1 - w.x1 } else { bb.x1 }, bb.y1 - w.y1),
                ],
                // Left: bottom corner (side 2) to top corner (side 0).
                _ => [
                    Point::new(bb.x0, bb.y1),
                    Point::new(bb.x0, bb.y0),
                    Point::new(bb.x0 + w.x0, if ma { bb.y0 + w.y0 } else { bb.y0 }),
                    Point::new(bb.x0 + w.x0, if mb { bb.y1 - w.y1 } else { bb.y1 }),
                ],
            };
            let mut path = BezPath::new();
            path.move_to(points[0]);
            for p in &points[1..] {
                path.line_to(*p);
            }
            path.close_path();
            scene.fill(Fill::NonZero, self.transform, color, None, &path);
            painted[i] = true;
        }
    }

    /// The border width (in device pixels) of a single edge.
    fn edge_width(&self, edge: Edge) -> f64 {
        match edge {
            Edge::Top => self.frame.border_width.y0,
            Edge::Bottom => self.frame.border_width.y1,
            Edge::Left => self.frame.border_width.x0,
            Edge::Right => self.frame.border_width.x1,
        }
    }

    /// Draw the dotted and dashed sides of `frame`'s border, which is this
    /// element's border or its outline, with Blink's geometry.
    ///
    /// On a box with square corners each side is a straight line from corner to
    /// corner over the whole side, so sides of one style and colour overlap in
    /// their corner (and a side is mitred only against a neighbour of another
    /// style or colour). On a box with rounded corners every side strokes one
    /// line around the whole box, clipped to the side.
    fn draw_dotted_dashed_sides(&self, scene: &mut impl PaintScene, frame: &CssBox, sides: [Side; 4]) {
        let scale = self.scale;
        // pyro: the part of the element's space that can show (its paint clip): a side a million
        // pixels long makes the marks in it only (`straight_side_marks`).
        let screen = Affine::translate((-self.context.initial_x, -self.context.initial_y));
        let seen = (screen * self.transform).inverse().transform_rect_bbox(self.context.paint_clip.get());
        let seen = (seen.x0.is_finite() && seen.y0.is_finite() && seen.x1.is_finite() && seen.y1.is_finite())
            .then_some(seen);
        // The visible interval of a side from `origin` along `along` (unit), when bounded.
        let visible = |origin: Point, along: Vec2| {
            seen.map(|r| {
                let ds = [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x0, r.y1), Point::new(r.x1, r.y1)]
                    .map(|p| (p - origin).dot(along));
                (ds.iter().copied().fold(f64::INFINITY, f64::min), ds.iter().copied().fold(f64::NEG_INFINITY, f64::max))
            })
        };
        let thickness = |edge: Edge| match edge {
            Edge::Top => frame.border_width.y0,
            Edge::Right => frame.border_width.x1,
            Edge::Bottom => frame.border_width.y1,
            Edge::Left => frame.border_width.x0,
        };
        let marked = |side: Side| {
            side.filter(|(style, color)| {
                matches!(style, BorderStyle::Dotted | BorderStyle::Dashed) && color.components[3] > 0.0
            })
        };
        let first_width = thickness(Edge::Top);
        let uniform = sides.iter().all(|side| *side == sides[0])
            && SIDES.iter().all(|&edge| thickness(edge) == first_width);

        if frame.has_border_radius() {
            let line = CenterLine::new(frame, scale);
            if line.blink_length <= 0.0 {
                return;
            }
            for (i, &edge) in SIDES.iter().enumerate() {
                let Some((style, color)) = marked(sides[i]) else {
                    continue;
                };
                // All four sides alike draw the same marks: once, in the ring.
                if uniform && i > 0 {
                    break;
                }
                let clip = if uniform {
                    frame.border_ring()
                } else {
                    frame.border_edge_shape(edge)
                };
                let width = (thickness(edge) / scale).round().max(1.0);
                scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
                if stroke_is_dashed(width, style) {
                    // As wide as the widest of the side and its neighbours, and
                    // then some: the line is not in the middle of the side, and
                    // the clip cuts the stroke to the side.
                    let widest = thickness(edge)
                        .max(thickness(SIDES[(i + 1) % 4]))
                        .max(thickness(SIDES[(i + 3) % 4]));
                    let stroke = Stroke::new(widest * 2.2).with_caps(Cap::Butt).with_join(Join::Bevel);
                    match dash_pattern(line.blink_length, width, style, true) {
                        None => scene.stroke(&stroke, self.transform, color, None, &line.path),
                        Some((dash, gap)) => {
                            // A dash wherever the pattern starts over before
                            // the end of the line, which is longer than Blink
                            // sized the pattern for: the last dash is a sliver
                            // that runs into the first.
                            let (dash, period) = (dash * scale, (dash + gap) * scale);
                            let mut dashes = BezPath::new();
                            let mut from = 0.0;
                            while from < line.length {
                                line.append_range(&mut dashes, from, (from + dash).min(line.length));
                                from += period;
                            }
                            scene.stroke(&stroke, self.transform, color, None, &dashes);
                        }
                    }
                } else {
                    // A dot wherever the pattern starts over, as for dashes:
                    // the last dot is short of the first.
                    let period = dot_period(line.blink_length, width, true) * scale;
                    let radius = thickness(edge) / 2.0;
                    let mut dots = BezPath::new();
                    let mut at = 0.0;
                    while at < line.length {
                        let center = line.point_at(at);
                        // (Only the dots that can show.)
                        if seen.is_none_or(|r| r.inflate(radius, radius).contains(center)) {
                            dots.extend(Circle::new(center, radius).path_elements(0.1));
                        }
                        at += period;
                    }
                    scene.fill(Fill::NonZero, self.transform, color, None, &dots);
                }
                scene.pop_layer();
            }
            return;
        }

        let bb = frame.border_box;
        // The sides that need no clip, by colour, each colour filled at once so
        // that the marks of two sides in a corner are not blended twice.
        let mut open: SmallVec<[(Color, BezPath, Vec<(Point, f64)>); 4]> = SmallVec::new();
        for (i, &edge) in SIDES.iter().enumerate() {
            let Some((style, color)) = marked(sides[i]) else {
                continue;
            };
            let (origin, along, across, length) = match edge {
                Edge::Top => (Point::new(bb.x0, bb.y0), Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0), bb.width()),
                Edge::Bottom => (Point::new(bb.x0, bb.y1), Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), bb.width()),
                Edge::Left => (Point::new(bb.x0, bb.y0), Vec2::new(0.0, 1.0), Vec2::new(1.0, 0.0), bb.height()),
                Edge::Right => (Point::new(bb.x1, bb.y0), Vec2::new(0.0, 1.0), Vec2::new(-1.0, 0.0), bb.height()),
            };
            let side = ((along, across), (length, thickness(edge)));
            // A neighbour of another style or colour meets this side in a
            // mitre; one alike is drawn over, and a missing one leaves the
            // corner to this side.
            let mitred = |neighbour: Side| neighbour.is_some_and(|other| other != (style, color));
            let (before, after) = (SIDES[(i + 3) % 4], SIDES[(i + 1) % 4]);
            let (miter_before, miter_after) = (mitred(sides[(i + 3) % 4]), mitred(sides[(i + 1) % 4]));
            if !miter_before && !miter_after {
                let group = match open.iter().position(|(c, ..)| *c == color) {
                    Some(group) => group,
                    None => {
                        open.push((color, BezPath::new(), Vec::new()));
                        open.len() - 1
                    }
                };
                let (_, marks, dots) = &mut open[group];
                straight_side_marks(marks, dots, style, origin, side.0, side.1, scale, visible(origin, side.0.0));
                continue;
            }
            let mut marks = BezPath::new();
            straight_side_marks(&mut marks, &mut Vec::new(), style, origin, side.0, side.1, scale, visible(origin, side.0.0));
            // The side's box, an end cut back along the corner's diagonal where
            // it is mitred. Clockwise, `before` is at the start of the top and
            // right sides and at the end of the bottom and left ones.
            let depth = thickness(edge);
            let cut = |mitred: bool, neighbour: Edge| if mitred { thickness(neighbour) } else { 0.0 };
            let (cut_before, cut_after) = (cut(miter_before, before), cut(miter_after, after));
            let (cut_start, cut_end) = match edge {
                Edge::Top | Edge::Right => (cut_before, cut_after),
                Edge::Bottom | Edge::Left => (cut_after, cut_before),
            };
            let mut clip = BezPath::new();
            clip.move_to(origin);
            clip.line_to(origin + along * length);
            clip.line_to(origin + along * (length - cut_end) + across * depth);
            clip.line_to(origin + along * cut_start + across * depth);
            clip.close_path();
            scene.push_clip_layer(Fill::NonZero, self.transform, &clip);
            scene.fill(Fill::NonZero, self.transform, color, None, &marks);
            scene.pop_layer();
        }
        for (color, marks, _) in open {
            scene.fill(Fill::NonZero, self.transform, color, None, &marks);
        }
    }

    pub(crate) fn draw_table_borders(&self, scene: &mut impl PaintScene) {
        let SpecialElementData::TableRoot(table) = &self.element.special_data else {
            return;
        };
        // Borders are only handled at the table level when BorderCollapse::Collapse
        if table.border_collapse != BorderCollapse::Collapse {
            return;
        }

        let Some(grid_info) = &mut *table.computed_grid_info.borrow_mut() else {
            return;
        };
        if let Some(edges) = &table.collapsed_edges {
            self.draw_collapsed_edges(scene, edges, grid_info);
            return;
        }
        let Some(border_style) = table.border_style.as_deref() else {
            return;
        };

        let outer_border_style = self.style.get_border();

        let cols = PhysicalTracks::from_tracks(&grid_info.columns);
        let rows = PhysicalTracks::from_tracks(&grid_info.rows);

        // pyro: the colour conflict resolution gave the borders (one, they are uniform), not the
        // first cell's top border's (which may be none, or lose to another).
        let border_color = match table.gutter_border_color() {
            Some(Some(color)) => color.as_srgb_color(),
            Some(None) => return,
            None => {
                // Border widths are not adjusted for border-style in computed styles,
                // so a border with `none`/`hidden` style must be treated as zero-width.
                if border_style.border_top_style.none_or_hidden() {
                    return;
                }
                let current_color = self.style.clone_color();
                border_style.border_top_color.resolve_to_absolute(&current_color).as_srgb_color()
            }
        };

        // No need to draw transparent borders (as they won't be visible anyway)
        if border_color == Color::TRANSPARENT {
            return;
        }

        // The borders are laid out as the gutters between the tracks, and as the border
        // of the table around them. Track positions are relative to the table's border box.
        let border_width = table.style.gap.map(|gap| gap.into_raw().value() as f64);
        // pyro: the grid sits below the captions above it.
        let grid_top = table.grid_box.borrow().map_or(0.0, |(top, _)| top as f64);
        let left = cols.origin() as f64 - border_width.width;
        let right = (cols.origin() + cols.span()) as f64 + border_width.width;
        let top = grid_top + rows.origin() as f64 - border_width.height;
        let bottom = grid_top + (rows.origin() + rows.span()) as f64 + border_width.height;

        // pyro: `double` rules are two lines a third of their width each, along their outer
        // sides (WPT css-tables `border-collapse-double-border`); thinner than 3px they are solid.
        let double = border_style.border_top_style == BorderStyle::Double;
        let mut fill = |x0: f64, y0: f64, x1: f64, y1: f64| {
            let rect = Rect::new(x0, y0, x1, y1);
            let thin = rect.width().min(rect.height());
            let line = (thin / 3.0).round();
            let shapes: Vec<Rect> = if double && line >= 1.0 {
                if rect.height() <= rect.width() {
                    vec![Rect::new(x0, y0, x1, y0 + line), Rect::new(x0, y1 - line, x1, y1)]
                } else {
                    vec![Rect::new(x0, y0, x0 + line, y1), Rect::new(x1 - line, y0, x1, y1)]
                }
            } else {
                vec![rect]
            };
            for shape in shapes {
                let shape = shape.scale_from_origin(self.scale);
                scene.fill(Fill::NonZero, self.transform, border_color, None, &shape);
            }
        };

        // Horizontal borders: the outer edges, then the gutters between adjacent row tracks.
        // The vertical borders are drawn between them so that no corner is painted twice.
        if outer_border_style.border_top_style != BorderStyle::Hidden {
            fill(left, top, right, top + border_width.height);
        }
        if outer_border_style.border_bottom_style != BorderStyle::Hidden {
            fill(left, bottom - border_width.height, right, bottom);
        }
        for (prev, next) in rows.iter().zip(rows.iter().skip(1)) {
            fill(left, grid_top + prev.end as f64, right, grid_top + next.start as f64);
        }

        // Vertical borders, one segment per row
        for row in rows.iter() {
            let (y0, y1) = (grid_top + row.start as f64, grid_top + row.end as f64);
            if outer_border_style.border_left_style != BorderStyle::Hidden {
                fill(left, y0, left + border_width.width, y1);
            }
            if outer_border_style.border_right_style != BorderStyle::Hidden {
                fill(right - border_width.width, y0, right, y1);
            }
            for (prev, next) in cols.iter().zip(cols.iter().skip(1)) {
                fill(prev.end as f64, y0, next.start as f64, y1);
            }
        }
    }

    /// The winning borders of a table without uniform ones, centered on the grid lines. Segments of one
    /// width and color are drawn as one rectangle, so that they have no seams.
    ///
    /// pyro: worked out in the grid's own space (Taffy's axes: x along the rows, y across them; the
    /// edges are indexed by the grid's rows and columns, in their order) and mapped to the table's
    /// box as each rectangle is filled (`CollapsedEdges::grid_to_physical`), so a table in a
    /// vertical writing mode or with `direction: rtl` draws the same rules where its tracks are.
    fn draw_collapsed_edges(
        &self,
        scene: &mut impl PaintScene,
        edges: &blitz_dom::CollapsedEdges,
        grid_info: &taffy::DetailedGridInfo<style::Atom>,
    ) {
        // The grid lines in the grid's order: line `i` is the side of track `i` that faces track
        // `i - 1` (its right in Taffy's axes when the tracks run from the right).
        let lines = |tracks: &[taffy::Line<f32>]| -> Vec<f64> {
            let reversed = tracks.first().zip(tracks.last()).is_some_and(|(first, last)| first.start > last.start);
            // (The side of a track that faces the one before it, and its other side.)
            let sides = |track: &taffy::Line<f32>| {
                let (lo, hi) = (track.start.min(track.end) as f64, track.start.max(track.end) as f64);
                if reversed { (hi, lo) } else { (lo, hi) }
            };
            let mut lines: Vec<f64> = tracks.iter().map(|track| sides(track).0).collect();
            if let Some(last) = tracks.last() {
                lines.push(sides(last).1);
            }
            lines
        };
        let xs = lines(&grid_info.columns.positions);
        // pyro: the grid sits below the captions above it.
        let SpecialElementData::TableRoot(table) = &self.element.special_data else { return };
        let grid_top = table.grid_box.borrow().map_or(0.0, |(top, _)| top as f64);
        let ys: Vec<f64> = lines(&grid_info.rows.positions).into_iter().map(|y| y + grid_top).collect();
        if xs.len() != edges.columns + 1 || ys.len() != edges.rows + 1 {
            return;
        }
        let position = self.context.dom.physical_unrounded_geometry(self.node.id).0;
        let (ax, ay) = (position.x as f64, position.y as f64);
        let table_width = self.node.final_layout().size.width as f64;
        // A rule is snapped to whole pixels of the page, as Chromium paints it: it starts at its centered
        // position, rounded, and is its width wide. `snap_x` and `snap_y` take where a rule `w` wide
        // starts on the grid's x and y axes and give where it starts once its physical start is
        // rounded (the grid's x axis is the page's y in a vertical writing mode, and its y axis runs
        // from the table's right in `vertical-rl`).
        let transposed = edges.is_transposed();
        let (_, _, far, _) = edges.grid_to_physical((0.0, 0.0, 0.0, 0.0), table_width);
        let block_reversed = transposed && far != 0.0;
        let col_offsets = (!transposed)
            .then(|| self.context.column_inline_offsets(self.node, self.node.final_layout().location.x, self.scale))
            .flatten();
        let snap = |origin: f64, at: f64| (origin + at).round() - origin.round();
        let snap_x = |x: f64, _w: f64| {
            if let Some((origin, exact_x, painted_left, _)) = col_offsets {
                ((f64::from(origin + exact_x) + x) * self.scale).round() / self.scale - painted_left / self.scale
            } else {
                snap(if transposed { ay } else { ax }, x)
            }
        };
        let snap_y = |y: f64, w: f64| {
            if block_reversed {
                table_width - w - snap(ax, table_width - y - w)
            } else {
                snap(if transposed { ax } else { ay }, y)
            }
        };
        let mut fill = |x0: f64, y0: f64, x1: f64, y1: f64, color: style::color::AbsoluteColor| {
            let (x0, y0, x1, y1) = edges.grid_to_physical((x0, y0, x1, y1), table_width);
            let shape = Rect::new(x0, y0, x1, y1).scale_from_origin(self.scale);
            scene.fill(Fill::NonZero, self.transform, color.as_srgb_color(), None, &shape);
        };
        // A rule along a grid line from the line at `from` to the one at `to`, `a` and `b` the widths
        // of the rules across it there: it starts and ends on their outer sides (whichever way the
        // tracks run).
        let span = |snap: &dyn Fn(f64, f64) -> f64, from: f64, a: f64, to: f64, b: f64| -> (f64, f64) {
            let (lo, lo_w, hi, hi_w) = if from <= to { (from, a, to, b) } else { (to, b, from, a) };
            (snap(lo - lo_w / 2.0, lo_w), snap(hi - hi_w / 2.0, hi_w) + hi_w)
        };
        // pyro: the runs of one grid line (`CollapsedEdges::*_runs`, only those some border reaches),
        // joined where they look the same, so that a long rule has no seams.
        let joined = |runs: Vec<(usize, usize, blitz_dom::CollapsedEdge)>| {
            let mut out: Vec<(usize, usize, blitz_dom::CollapsedEdge)> = Vec::with_capacity(runs.len());
            for (s, e, edge) in runs {
                match out.last_mut() {
                    Some(prev) if prev.1 == s && same_edge(&prev.2, &edge) => prev.1 = e,
                    _ => out.push((s, e, edge)),
                }
            }
            out
        };
        // pyro: grid lines on one coordinate (around a collapsed column or row, `visibility:
        // collapse`) are one rule: each segment is the edge that wins among theirs, and the
        // narrower ones do not stripe it. `group(i)` is the first and last line at line i's place.
        let groups = |at: &[f64]| -> Vec<(usize, usize)> {
            let mut out = vec![(0, 0); at.len()];
            let mut i = 0;
            while i < at.len() {
                let mut j = i;
                while j + 1 < at.len() && (at[j + 1] - at[i]).abs() < 1e-3 {
                    j += 1;
                }
                for slot in &mut out[i..=j] {
                    *slot = (i, j);
                }
                i = j + 1;
            }
            out
        };
        let (col_group, row_group) = (groups(&xs), groups(&ys));
        let best = |edges: &mut dyn Iterator<Item = blitz_dom::CollapsedEdge>| {
            edges.filter(|edge| edge.width > 0.0).reduce(|best, edge| if edge.outranks(&best) { edge } else { best })
        };
        let best_v = |r: usize, (l0, l1): (usize, usize)| best(&mut (l0..=l1).map(|l| *edges.vertical_at(r, l)));
        let best_h = |(l0, l1): (usize, usize), c: usize| best(&mut (l0..=l1).map(|l| *edges.horizontal_at(l, c)));
        // The runs of a group of lines: its one line's, or the winners segment by segment.
        let line_runs = |(l0, l1): (usize, usize), vertical: bool| -> Vec<(usize, usize, blitz_dom::CollapsedEdge)> {
            if l0 == l1 {
                let runs: Vec<_> = if vertical {
                    edges.vertical_runs(l0).map(|(s, e, edge)| (s, e, *edge)).collect()
                } else {
                    edges.horizontal_runs(l0).map(|(s, e, edge)| (s, e, *edge)).collect()
                };
                return joined(runs);
            }
            let len = if vertical { edges.rows } else { edges.columns };
            joined(
                (0..len)
                    .filter_map(|i| if vertical { best_v(i, (l0, l1)) } else { best_h((l0, l1), i) }.map(|edge| (i, i + 1, edge)))
                    .collect(),
            )
        };
        let frag_bounds = (!transposed)
            .then(|| self.context.transform_column_range.get())
            .flatten()
            .and_then(|(container, frag_start, frag_end)| {
                super::static_top_in_container(self.context.dom.as_ref().tree(), container, self.node.id, false)
                    .map(|sy| ((frag_start - sy) as f64, (frag_end - sy) as f64))
            });
        let at_frag_start = |y: f64| frag_bounds.is_some_and(|(lo, _)| lo.is_finite() && (y - lo).abs() < 0.5);
        let at_frag_end = |y: f64| frag_bounds.is_some_and(|(_, hi)| hi.is_finite() && (y - hi).abs() < 0.5);
        for line in 0..=edges.rows {
            if row_group[line].0 != line {
                continue;
            }
            let group = row_group[line];
            let frag_start = at_frag_start(ys[line]);
            let frag_end = at_frag_end(ys[line]);
            for (c, end, edge) in line_runs(group, false) {
                if edge.width > 0.0 {
                    let width = edge.width as f64;
                    let across = |col: usize| {
                        let up = (!frag_start)
                            .then(|| group.0.checked_sub(1).and_then(|r| best_v(r, col_group[col])))
                            .flatten()
                            .map_or(0.0, |e| e.width);
                        let down = (!frag_end && group.1 < edges.rows)
                            .then(|| best_v(group.1, col_group[col]))
                            .flatten()
                            .map_or(0.0, |e| e.width);
                        up.max(down) as f64
                    };
                    let (x0, x1) = span(&snap_x, xs[c], across(c), xs[end], across(end));
                    let y0 = snap_y(ys[line] - width / 2.0, width);
                    // pyro: a `double` rule is two lines a third of its width each.
                    let third = (width / 3.0).round();
                    if edge.is_double() && third >= 1.0 {
                        fill(x0, y0, x1, y0 + third, edge.color);
                        fill(x0, y0 + width - third, x1, y0 + width, edge.color);
                    } else {
                        fill(x0, y0, x1, y0 + width, edge.color);
                    }
                }
            }
        }
        for line in 0..=edges.columns {
            if col_group[line].0 != line {
                continue;
            }
            for (r, end, edge) in line_runs(col_group[line], true) {
                if edge.width > 0.0 {
                    let width = edge.width as f64;
                    let x0 = snap_x(xs[line] - width / 2.0, width);
                    let (y0, y1) = span(&snap_y, ys[r], 0.0, ys[end], 0.0);
                    let third = (width / 3.0).round();
                    if edge.is_double() && third >= 1.0 {
                        fill(x0, y0, x0 + third, y1, edge.color);
                        fill(x0 + width - third, y0, x0 + width, y1, edge.color);
                    } else {
                        fill(x0, y0, x0 + width, y1, edge.color);
                    }
                }
            }
        }
        // pyro: where rules cross, the square they share is the colour of the edge that wins there
        // (the widest, then by style; among equals the first of the row line's rule before the
        // crossing, the column line's before it, the row line's after and the column line's after:
        // the row-start and column-start ones win, as among the borders of cells).
        for hl in 0..=edges.rows {
            let hg = row_group[hl];
            if hg.0 != hl {
                continue;
            }
            // (Only where a row line's rule is: the column lines at its runs' ends and inside them.)
            let mut crossings: Vec<usize> = Vec::new();
            for h in hg.0..=hg.1 {
                for (s, e, edge) in edges.horizontal_runs(h) {
                    if edge.width > 0.0 {
                        crossings.extend(s..=e);
                    }
                }
            }
            crossings.sort_unstable();
            crossings.dedup();
            let frag_start = at_frag_start(ys[hl]);
            let frag_end = at_frag_end(ys[hl]);
            for vl in crossings {
                let vg = col_group[vl];
                if vg.0 != vl {
                    continue;
                }
                let left = vg.0.checked_sub(1).and_then(|c| best_h(hg, c));
                let right = (vg.1 < edges.columns).then(|| best_h(hg, vg.1)).flatten();
                let above = (!frag_start)
                    .then(|| hg.0.checked_sub(1).and_then(|r| best_v(r, vg)))
                    .flatten();
                let below = (!frag_end && hg.1 < edges.rows)
                    .then(|| best_v(hg.1, vg))
                    .flatten();
                let across = |a: Option<blitz_dom::CollapsedEdge>, b: Option<blitz_dom::CollapsedEdge>| {
                    a.map_or(0.0, |e| e.width).max(b.map_or(0.0, |e| e.width)) as f64
                };
                let (h, v) = (across(left, right), across(above, below));
                if h == 0.0 || v == 0.0 {
                    continue;
                }
                let ordered = if frag_start || frag_end {
                    [above, right, below, left]
                } else {
                    [left, above, right, below]
                };
                let meeting = ordered.into_iter().flatten().filter(|edge| edge.width > 0.0);
                // (Rules of one colour leave nothing to paint again: the common case.)
                let mut colors = meeting.clone().map(|edge| edge.color);
                let first = colors.next();
                if colors.all(|color| Some(color) == first) {
                    continue;
                }
                let Some(winner) = meeting.reduce(|best, edge| if edge.outranks(&best) { edge } else { best }) else {
                    continue;
                };
                let x0 = snap_x(xs[vl] - v / 2.0, v);
                let y0 = snap_y(ys[hl] - h / 2.0, h);
                fill(x0, y0, x0 + v, y0 + h, winner.color);
            }
        }
    }

    /// pyro: whether this is a text field of native appearance: a textarea or a text-like input
    /// (text, search, url, tel, email, password, number) whose `appearance` is not `none` and whose
    /// border and background no author or user rule sets (css-ui-4's appearance-disabling
    /// properties), with the UA sheet's border.
    pub(crate) fn native_textfield(&self) -> bool {
        use style::computed_values::appearance::T as Appearance;
        let name = &self.element.name.local;
        let text_like = if *name == blitz_dom::local_name!("textarea") {
            true
        } else if *name == blitz_dom::local_name!("input") {
            let ty = self.element.attr(blitz_dom::local_name!("type")).unwrap_or("text").trim().to_ascii_lowercase();
            matches!(ty.as_str(), "text" | "search" | "url" | "tel" | "email" | "password" | "number" | "")
                || !matches!(
                    ty.as_str(),
                    "checkbox" | "radio" | "range" | "color" | "file" | "hidden" | "image" | "button" | "submit"
                        | "reset" | "date" | "datetime-local" | "month" | "week" | "time"
                )
        } else {
            false
        };
        text_like
            && !matches!(
                *self.style.get_box().get_appearance(),
                Appearance::None | Appearance::Base
            )
            && !self
                .style
                .flags
                .contains(style::computed_value_flags::ComputedValueFlags::HAS_AUTHOR_OR_USER_SPECIFIED_BORDER_BACKGROUND)
            && self.frame.border_width.x0 > 0.0
    }

    /// The outline's style, colour and width (device px), and how far its
    /// outer edge is from the border box; `None` for an element that draws no
    /// outline.
    ///
    /// Blink has the width and the offset in whole pixels, and the offset no
    /// further in than to the middle of the box.
    pub(super) fn outline_line(&self) -> Option<(BorderStyle, Color, f64, f64)> {
        let outline = self.style.get_outline();
        // pyro: `outline-color: auto` is the accent colour of an `auto` outline (defaulting to the
        // UA focus-ring/accent colour when `accent-color` is `auto`, not `currentColor`), else
        // `currentColor` (CSS UI 4).
        let current = self.style.clone_color();
        let color = match (&outline.outline_color.0, outline.outline_style) {
            (ColorOrAuto::Color(color), _) => color.resolve_to_absolute(&current).as_srgb_color(),
            (ColorOrAuto::Auto, OutlineStyle::Auto) => match &self.style.get_inherited_ui().accent_color {
                ColorOrAuto::Color(accent) => accent.resolve_to_absolute(&current).as_srgb_color(),
                ColorOrAuto::Auto => {
                    if self.dark_color_scheme() {
                        Color::from_rgba8(0x99, 0xc8, 0xff, 255)
                    } else {
                        Color::from_rgba8(0, 0x75, 0xff, 255)
                    }
                }
            },
            (ColorOrAuto::Auto, _) => current.as_srgb_color(),
        };
        let style = match outline.outline_style {
            // pyro: `auto` is Chromium's focus ring: a 2px solid line in the outline's colour
            // whatever its width, across the edge `outline-offset` from the border box (one pixel
            // out, one in); `outline-offset: inset` keeps it inside the border box (CSS UI 4).
            OutlineStyle::Auto => {
                if color.components[3] <= 0.0 {
                    return None;
                }
                let scale = self.scale;
                let bb = self.frame.border_box;
                let offset = (outline.outline_offset.px(0.0).trunc() * scale)
                    .max(-(bb.width() / 2.0).floor())
                    .max(-(bb.height() / 2.0).floor());
                let outset = match outline.outline_offset {
                    style::values::computed::OutlineOffset::Inset => 0.0,
                    _ => offset + scale,
                };
                return Some((BorderStyle::Solid, color, 2.0 * scale, outset));
            }
            OutlineStyle::BorderStyle(style) => style,
        };
        if style.none_or_hidden() || self.frame.outline_width <= 0.0 || color.components[3] <= 0.0 {
            return None;
        }
        let scale = self.scale;
        let width = (self.frame.outline_width / scale).floor().max(1.0) * scale;
        let bb = self.frame.border_box;
        // (`inset`: minus the outline's used width, CSS UI 4.)
        let offset = (outline.outline_offset.px(width / scale).trunc() * scale)
            .max(-(bb.width() / 2.0).floor())
            .max(-(bb.height() / 2.0).floor());
        Some((style, color, width, offset + width))
    }

    /// Draw the outline: a line of the outline's width around the border box
    /// moved out by `outline-offset` (in, when negative), its corners rounded
    /// as the border's are, drawn as Blink draws a border of that style
    /// (`BoxBorderPainter::PaintSingleRectOutline`).
    ///
    /// ✅ dotted - Defines a dotted border
    /// ✅ dashed - Defines a dashed border
    /// ✅ solid - Defines a solid border
    /// ✅ double - Defines a double border
    /// ❌ groove - Defines a 3D grooved border. The effect depends on the border-color value
    /// ❌ ridge - Defines a 3D ridged border. The effect depends on the border-color value
    /// ❌ inset - Defines a 3D inset border. The effect depends on the border-color value
    /// ❌ outset - Defines a 3D outset border. The effect depends on the border-color value
    /// ✅ none - Defines no border
    /// ✅ hidden - Defines a hidden border
    /// pyro: the box an `auto` outline goes around: the border box, and the boxes of the
    /// element's descendants that overflow it unless it clips them.
    /// pyro: the rects an `auto` outline goes around (device px, in its border box's frame): its
    /// border box, and the border boxes of descendants reaching out of it (not into a box that
    /// clips them), as Chromium's outline rects with block ink overflow. One rect: none reach out.
    fn auto_outline_rects(&self) -> Vec<Rect> {
        use style::computed_values::overflow_x::T as Overflow;
        let bb = self.frame.border_box;
        let mut rects = vec![bb];
        let clips = |node: &blitz_dom::Node| {
            node.primary_styles().is_some_and(|s| {
                let b = s.get_box();
                b.overflow_x != Overflow::Visible || b.overflow_y != Overflow::Visible
            })
        };
        if self.text_input.is_some() || clips(self.node) {
            return rects;
        }
        let dom = self.context.dom.as_ref();
        let scale = self.scale;
        let mut stack: Vec<(blitz_dom::NodeId, f64, f64)> = Vec::new();
        let push_children = |stack: &mut Vec<(blitz_dom::NodeId, f64, f64)>, node: &blitz_dom::Node, x: f64, y: f64| {
            if let Some(children) = node.layout_children.borrow().as_ref() {
                for &c in children.iter() {
                    stack.push((c, x, y));
                }
            }
        };
        let outside = |r: &Rect| r.x0 < bb.x0 - 0.01 || r.y0 < bb.y0 - 0.01 || r.x1 > bb.x1 + 0.01 || r.y1 > bb.y1 + 0.01;
        // The content of each line of an inline root at (x, y) (CSS px): text reaching out counts
        // as boxes do (Chromium's line box fragments).
        let lines = |rects: &mut Vec<Rect>, node: &blitz_dom::Node, x: f64, y: f64| {
            let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) else { return };
            let l = node.final_layout();
            let ox = (x + (l.padding.left + l.border.left) as f64) * scale;
            let oy = (y + (l.padding.top + l.border.top) as f64) * scale + text.block_offset as f64;
            for line in text.layout.lines() {
                let m = line.metrics();
                if m.advance <= 0.0 {
                    continue;
                }
                let r = Rect::new(
                    ox + m.offset as f64,
                    oy + m.block_min_coord as f64,
                    ox + (m.offset + m.advance) as f64,
                    oy + m.block_max_coord as f64,
                );
                if outside(&r) {
                    rects.push(r);
                }
            }
        };
        lines(&mut rects, self.node, 0.0, 0.0);
        push_children(&mut stack, self.node, 0.0, 0.0);
        while let Some((id, x, y)) = stack.pop() {
            let Some(node) = dom.get_node(id) else { continue };
            let l = node.final_layout();
            let (cx, cy) = (x + l.location.x as f64, y + l.location.y as f64);
            if node.is_element() && l.size.width > 0.0 && l.size.height > 0.0 {
                let r = Rect::new(cx * scale, cy * scale, (cx + l.size.width as f64) * scale, (cy + l.size.height as f64) * scale);
                if outside(&r) {
                    rects.push(r);
                }
            }
            if !clips(node) {
                lines(&mut rects, node, cx, cy);
                push_children(&mut stack, node, cx, cy);
            }
        }
        rects
    }

    fn auto_outline_box(&self) -> Rect {
        use style::computed_values::overflow_x::T as Overflow;
        let bb = self.frame.border_box;
        let box_ = self.style.get_box();
        if self.text_input.is_none() && box_.overflow_x == Overflow::Visible && box_.overflow_y == Overflow::Visible {
            bb.union(*self.node.scrollable_overflow())
        } else {
            bb
        }
    }

    pub(crate) fn draw_outline(&self, scene: &mut impl PaintScene) {
        let Some((style, color, width, outset)) = self.outline_line() else {
            return;
        };
        // pyro: an `auto` ring across the edge itself (no offset) is a stroke of that edge: the
        // border shape's outer edge, or the rounded border box, the same curves either way (WPT
        // css-borders `border-shape/border-shape-outline-auto*` match `border-radius` boxes).
        if matches!(self.style.get_outline().outline_style, OutlineStyle::Auto)
            && (outset - width / 2.0).abs() < 1e-6
            && (self.border_shape().is_none() || self.auto_outline_box() == self.frame.border_box)
        {
            let outline_rects = if self.border_shape().is_none() { self.auto_outline_rects() } else { Vec::new() };
            let path = match self.border_shape() {
                Some(shape) => shape.outer_edge(),
                // pyro: descendants' boxes reach out of it: the ring is one path along the union
                // of the boxes (Chromium's focus ring over the element's outline rects, not their
                // bounding box), its joins round.
                None if outline_rects.len() > 1 => {
                    let union = rect_union_outline(&outline_rects);
                    let stroke = Stroke::new(width).with_join(Join::Round);
                    scene.stroke(&stroke, self.transform, color, None, &union);
                    return;
                }
                None => {
                    // (Around the overflowing descendants' boxes too: that box, its corners
                    // rounded as the border box's.)
                    // pyro: its corners shaped as the border box's (`corner-shape`), as Chromium
                    // draws the ring along the box's edge (WPT css-borders `corner-shape-outline-auto-001`).
                    let r = self.frame.border_radii;
                    CssBox::new(self.auto_outline_box(), Insets::ZERO, Insets::ZERO, 0.0, r)
                        .contoured_like(&self.frame)
                        .border_box_path()
                }
            };
            // (Each contour closed: an open end leaves a seam in the ring.)
            let mut closed = BezPath::new();
            let mut open = false;
            for el in path.elements() {
                match el {
                    kurbo::PathEl::MoveTo(_) if open => {
                        closed.close_path();
                        closed.push(*el);
                    }
                    kurbo::PathEl::MoveTo(_) => {
                        closed.push(*el);
                        open = true;
                    }
                    kurbo::PathEl::ClosePath => {
                        closed.close_path();
                        open = false;
                    }
                    _ => closed.push(*el),
                }
            }
            if open {
                closed.close_path();
            }
            scene.stroke(&Stroke::new(width), self.transform, color, None, &closed);
            return;
        }
        // pyro: around a `border-shape`, a solid or double outline is the band between the outer
        // edge grown by the offset and by the offset and the width
        // (`BorderShapePainter::PaintOutline`); other styles are drawn around the box.
        if matches!(style, BorderStyle::Solid | BorderStyle::Double) {
            if let Some(shape) = self.border_shape() {
                use crate::kurbo_css::contoured::{boolean, flatten};
                let offset = outset - width;
                // pyro: around an oval both edges are ovals (`border-radius: 50%` boxes), filled
                // even-odd as exact curves, as the outline of such a box is drawn.
                let oval = shape.oval.is_some();
                let band = |outer: f64, inner: f64| {
                    if oval {
                        let mut path = shape.outer_path_with_offset(outer);
                        path.extend(shape.outer_path_with_offset(inner).iter());
                        return path;
                    }
                    let shapes = [
                        flatten(&shape.outer_path_with_offset(outer)),
                        flatten(&shape.outer_path_with_offset(inner)),
                    ];
                    boolean(&shapes, |inside| inside[0] != inside[1])
                };
                let line = (width / 3.0).round();
                let path = if style == BorderStyle::Double && line >= 1.0 {
                    let mut path = band(offset + width, offset + width - line);
                    path.extend(&band(offset + line, offset));
                    path
                } else {
                    band(offset + width, offset)
                };
                let fill = if oval { Fill::EvenOdd } else { Fill::NonZero };
                scene.fill(fill, self.transform, color, None, &path);
                return;
            }
        }
        // pyro: an `auto` outline (a focus ring) goes around the boxes of the element's
        // descendants that overflow it too, unless it clips them (Chromium's outline rects with
        // block ink overflow; WPT css-ui `outline-with-padding-001`).
        let bb = match self.style.get_outline().outline_style {
            OutlineStyle::Auto => self.auto_outline_box(),
            _ => self.frame.border_box,
        };
        // A rounded corner grows with the outline, and a square one stays
        // square.
        let corner = |r: Vec2| {
            if r.x == 0.0 || r.y == 0.0 {
                r
            } else {
                Vec2::new((r.x + outset).max(0.0), (r.y + outset).max(0.0))
            }
        };
        let radii = self.frame.border_radii;
        // pyro: a negative `outline-offset` pulls the outline in no further than to the middle of
        // the box in each axis apart (Blink: a wide box's outline meets in the middle of its
        // height, not of its width; WPT css-ui `outline-014`, `-015`).
        let raw = match self.style.get_outline().outline_style {
            // (`auto`: its inner edge, [`Self::outline_line`].)
            OutlineStyle::Auto => outset - width,
            _ => self.style.get_outline().outline_offset.px(width / self.scale).trunc() * self.scale,
        };
        let (ox, oy) = if raw < 0.0 {
            (raw.max(-(bb.width() / 2.0).floor()) + width, raw.max(-(bb.height() / 2.0).floor()) + width)
        } else {
            (outset, outset)
        };
        let frame = CssBox::new(
            Rect::new(bb.x0 - ox, bb.y0 - oy, bb.x1 + ox, bb.y1 + oy),
            Insets::uniform(width),
            Insets::ZERO,
            0.0,
            NonUniformRoundedRectRadii {
                top_left: corner(radii.top_left),
                top_right: corner(radii.top_right),
                bottom_right: corner(radii.bottom_right),
                bottom_left: corner(radii.bottom_left),
            },
        )
        // pyro: shaped corners (`corner-shape`) stay parallel to the border box's.
        .contoured_like(&self.frame);

        match style {
            BorderStyle::None | BorderStyle::Hidden => {}
            BorderStyle::Dotted | BorderStyle::Dashed => {
                self.draw_dotted_dashed_sides(scene, &frame, [Some((style, color)); 4]);
            }
            // pyro: a double outline is two lines a third of its width each, as a double border
            // (WPT css-ui `outline-style-014`).
            BorderStyle::Double
                if width >= 3.0 * self.scale && frame.border_box.width().min(frame.border_box.height()) > 2.0 * width =>
            {
                let mut path = frame.border_slice(0.0, 1.0 / 3.0).border_ring();
                path.extend(&frame.border_slice(2.0 / 3.0, 1.0).border_ring());
                scene.fill(Fill::NonZero, self.transform, color, None, &path);
            }
            // TODO: Implement other border styles
            BorderStyle::Solid
            | BorderStyle::Inset
            | BorderStyle::Groove
            | BorderStyle::Outset
            | BorderStyle::Ridge
            | BorderStyle::Double => {
                // An outline pulled in to the middle of a small box leaves no
                // room inside it.
                let hollow = frame.border_box.width().min(frame.border_box.height()) > 2.0 * width;
                let path = if hollow { frame.border_ring() } else { frame.border_box_path() };
                scene.fill(Fill::NonZero, self.transform, color, None, &path);
            }
        }
    }
}

fn same_edge(a: &blitz_dom::CollapsedEdge, b: &blitz_dom::CollapsedEdge) -> bool {
    a.width == b.width && a.color == b.color && a.is_double() == b.is_double()
}


/// pyro: at most this many outline rects are united along their edges; more (an element of
/// thousands of line boxes) are outlined by their bounding box, keeping the ring's cost bounded.
const MAX_UNITED_OUTLINE_RECTS: usize = 256;

/// pyro: the outline of the union of axis-aligned `rects` (device px) as closed loops, for an
/// `auto` outline's ring: a sweep over the slabs between the rects' distinct x edges, the merged
/// y-intervals of each slab giving its horizontal edges and the change between neighbouring slabs
/// the vertical ones, chained into loops. Past [`MAX_UNITED_OUTLINE_RECTS`] rects, their
/// bounding box.
pub(crate) fn rect_union_outline(rects: &[Rect]) -> BezPath {
    use std::collections::HashMap;
    // Coordinates snapped to 1/64 px, compared exactly; whether a rect has an area is decided
    // after snapping (one thinner than the grid unites as nothing: it is a line).
    let q = |v: f64| (v * 64.0).round() as i64;
    let snapped = rects.iter().map(|r| [q(r.x0), q(r.y0), q(r.x1), q(r.y1)]);
    let (rects, lines): (Vec<[i64; 4]>, Vec<[i64; 4]>) =
        snapped.filter(|r| r[2] >= r[0] && r[3] >= r[1] && (r[2] > r[0] || r[3] > r[1])).partition(|r| r[2] > r[0] && r[3] > r[1]);
    let point = |(x, y): (i64, i64)| Point::new(x as f64 / 64.0, y as f64 / 64.0);
    if rects.len() + lines.len() > MAX_UNITED_OUTLINE_RECTS {
        let b = rects.iter().chain(&lines).fold([i64::MAX, i64::MAX, i64::MIN, i64::MIN], |b, r| {
            [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])]
        });
        return Rect::from_points(point((b[0], b[1])), point((b[2], b[3]))).to_path(0.1);
    }
    let mut path = BezPath::new();
    // A rect of no width or no height outside the others: its outline, a line (the ring around
    // it).
    for l in &lines {
        if !rects.iter().any(|r| r[0] <= l[0] && r[1] <= l[1] && l[2] <= r[2] && l[3] <= r[3]) {
            path.move_to(point((l[0], l[1])));
            path.line_to(point((l[2], l[3])));
            path.close_path();
        }
    }
    if rects.is_empty() {
        return path;
    }
    let mut xs: Vec<i64> = rects.iter().flat_map(|r| [r[0], r[2]]).collect();
    xs.sort_unstable();
    xs.dedup();
    // The merged y-intervals of each slab [xs[i], xs[i + 1]).
    let mut slabs: Vec<Vec<(i64, i64)>> = Vec::with_capacity(xs.len().saturating_sub(1));
    let mut by_x0: Vec<&[i64; 4]> = rects.iter().collect();
    by_x0.sort_by_key(|r| r[0]);
    let mut next = 0;
    let mut active: Vec<(i64, i64, i64)> = Vec::new(); // (y0, y1, x1)
    for w in xs.windows(2) {
        let (x0, _) = (w[0], w[1]);
        while next < by_x0.len() && by_x0[next][0] <= x0 {
            let r = by_x0[next];
            active.push((r[1], r[3], r[2]));
            next += 1;
        }
        active.retain(|&(_, _, x1)| x1 > x0);
        let mut intervals: Vec<(i64, i64)> = active.iter().map(|&(a, b, _)| (a, b)).collect();
        intervals.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::with_capacity(intervals.len());
        for (a, b) in intervals {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        slabs.push(merged);
    }
    // Directed boundary edges, the union on their right in y-down coordinates (clockwise loops):
    // a top edge runs +x, a bottom edge -x, a left edge -y, a right edge +y.
    let mut edges: Vec<((i64, i64), (i64, i64))> = Vec::new();
    for (i, merged) in slabs.iter().enumerate() {
        let (xa, xb) = (xs[i], xs[i + 1]);
        for &(a, b) in merged {
            edges.push(((xa, a), (xb, a)));
            edges.push(((xb, b), (xa, b)));
        }
    }
    // Vertical edges at each x: where only the slab on the right covers y, a left edge (upwards);
    // where only the slab on the left does, a right edge (downwards).
    let empty: Vec<(i64, i64)> = Vec::new();
    for (i, &x) in xs.iter().enumerate() {
        let left = if i > 0 { &slabs[i - 1] } else { &empty };
        let right = slabs.get(i).unwrap_or(&empty);
        let mut cuts: Vec<i64> = left.iter().chain(right.iter()).flat_map(|&(a, b)| [a, b]).collect();
        cuts.sort_unstable();
        cuts.dedup();
        let covers = |set: &[(i64, i64)], y: i64| set.iter().any(|&(a, b)| a <= y && y < b);
        for c in cuts.windows(2) {
            let (a, b) = (c[0], c[1]);
            match (covers(left, a), covers(right, a)) {
                (false, true) => edges.push(((x, b), (x, a))),
                (true, false) => edges.push(((x, a), (x, b))),
                _ => {}
            }
        }
    }
    // Chain the edges into loops (each point starts as many edges as it ends).
    let mut from: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, e) in edges.iter().enumerate() {
        from.entry(e.0).or_default().push(i);
    }
    let mut used = vec![false; edges.len()];
    for start in 0..edges.len() {
        if used[start] {
            continue;
        }
        let mut loop_points: Vec<(i64, i64)> = vec![edges[start].0];
        let mut at = start;
        loop {
            used[at] = true;
            let end = edges[at].1;
            if end == edges[start].0 {
                break;
            }
            loop_points.push(end);
            let Some(nexts) = from.get(&end) else { break };
            let Some(&n) = nexts.iter().find(|&&n| !used[n]) else { break };
            at = n;
        }
        // Collinear points dropped: the corners alone.
        let len = loop_points.len();
        let corners: Vec<(i64, i64)> = (0..len)
            .filter(|&k| {
                let (p, c, n) = (loop_points[(k + len - 1) % len], loop_points[k], loop_points[(k + 1) % len]);
                !((p.0 == c.0 && c.0 == n.0) || (p.1 == c.1 && c.1 == n.1))
            })
            .map(|k| loop_points[k])
            .collect();
        if corners.len() < 4 {
            continue;
        }
        path.move_to(point(corners[0]));
        for &c in &corners[1..] {
            path.line_to(point(c));
        }
        path.close_path();
    }
    path
}

#[cfg(test)]
mod rect_union_tests {
    use super::*;

    fn loops(path: &BezPath) -> Vec<usize> {
        let mut out = Vec::new();
        for el in path.elements() {
            match el {
                kurbo::PathEl::MoveTo(_) => out.push(1),
                kurbo::PathEl::LineTo(_) => *out.last_mut().unwrap() += 1,
                _ => {}
            }
        }
        out
    }

    #[test]
    fn overlapping_rects_make_one_l_shaped_loop() {
        let path = rect_union_outline(&[Rect::new(0.0, 0.0, 60.0, 10.0), Rect::new(10.0, 0.0, 60.0, 50.0)]);
        // An L: six corners.
        assert_eq!(loops(&path), vec![6]);
        let path = rect_union_outline(&[Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(5.0, 5.0, 15.0, 15.0)]);
        assert_eq!(loops(&path), vec![8]);
    }

    #[test]
    fn disjoint_rects_make_one_loop_each_and_contained_ones_none() {
        let path = rect_union_outline(&[
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(20.0, 0.0, 30.0, 10.0),
            Rect::new(2.0, 2.0, 8.0, 8.0),
        ]);
        assert_eq!(loops(&path), vec![4, 4]);
    }

    /// pyro: a rect thinner than the 1/64 px grid is a line once snapped: outlined as one (out and
    /// back) where no other rect covers it, not dropped with the degenerate loop its edges made.
    #[test]
    fn a_rect_that_snaps_to_no_height_or_width_is_outlined_as_a_line() {
        let path = rect_union_outline(&[Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(20.0, 0.0, 30.0, 0.004)]);
        assert_eq!(loops(&path), vec![2, 4]);
        let path = rect_union_outline(&[Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(20.0, 0.0, 20.0, 10.0)]);
        assert_eq!(loops(&path), vec![2, 4]);
        // Covered by the other rect, or alone: no ring beside it, or the line alone.
        let path = rect_union_outline(&[Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(2.0, 2.0, 2.004, 8.0)]);
        assert_eq!(loops(&path), vec![4]);
        assert_eq!(loops(&rect_union_outline(&[Rect::new(5.0, 0.0, 5.004, 8.0)])), vec![2]);
        // A rect just past the grid in both directions keeps its area.
        assert_eq!(loops(&rect_union_outline(&[Rect::new(5.0, 0.0, 5.01, 0.01)])), vec![4]);
    }

    #[test]
    fn ten_thousand_line_boxes_are_outlined_within_a_bound() {
        // An element of 10,000 overflowing line boxes: past the cap, their bounding box, at once.
        let rects: Vec<Rect> =
            (0..10_000).map(|i| Rect::new(0.0, i as f64 * 20.0, 100.0 + (i % 7) as f64, i as f64 * 20.0 + 18.0)).collect();
        let t = std::time::Instant::now();
        let path = rect_union_outline(&rects);
        assert_eq!(loops(&path), vec![4]);
        assert!(t.elapsed() < std::time::Duration::from_millis(50), "took {:?}", t.elapsed());
        // At the cap, the sweep: still fast, one loop per disjoint line.
        let rects: Vec<Rect> = rects.into_iter().take(MAX_UNITED_OUTLINE_RECTS).collect();
        let t = std::time::Instant::now();
        let path = rect_union_outline(&rects);
        assert_eq!(loops(&path).len(), MAX_UNITED_OUTLINE_RECTS);
        assert!(t.elapsed() < std::time::Duration::from_millis(200), "took {:?}", t.elapsed());
    }
}

#[cfg(test)]
mod side_marks_tests {
    use super::*;
    use kurbo::PathEl;

    fn starts(style: BorderStyle, length: f64, visible: Option<(f64, f64)>) -> (Vec<(i64, i64)>, usize) {
        let mut path = BezPath::new();
        let mut dots = Vec::new();
        let axes = (Vec2::new(0.0, 1.0), Vec2::new(1.0, 0.0));
        straight_side_marks(&mut path, &mut dots, style, Point::ZERO, axes, (length, 4.0), 1.0, visible);
        let starts = path
            .elements()
            .iter()
            .filter_map(|el| match el {
                PathEl::MoveTo(p) => Some(((p.x * 64.0).round() as i64, (p.y * 64.0).round() as i64)),
                _ => None,
            })
            .collect();
        (starts, dots.len())
    }

    /// pyro: a dotted or dashed side a million pixels long (a column rule) makes the marks in
    /// view only, where the whole side has them, and keeps only its corner dots for the
    /// corners it shares (the dedup is not quadratic).
    #[test]
    fn a_tall_side_makes_only_its_visible_marks_in_place() {
        for style in [BorderStyle::Dotted, BorderStyle::Dashed] {
            let (all, corner_dots) = starts(style, 20_000.0, None);
            let (seen, _) = starts(style, 20_000.0, Some((1_000.0, 2_000.0)));
            assert!(!seen.is_empty() && seen.len() * 10 < all.len(), "{style:?}: {} of {}", seen.len(), all.len());
            assert!(seen.iter().all(|s| all.contains(s)), "{style:?}: marks moved");
            assert!(corner_dots <= 2);
            let (huge, _) = starts(style, 4.0e6, Some((0.0, 1_000.0)));
            assert!(huge.len() < 400, "{style:?}: {}", huge.len());
        }
    }
}
