//! `SVGGraphicsElement.getBBox()`: the tight bounding box of an element's
//! geometry in its own user space (its `transform` excluded, its
//! descendants' transforms applied), as Blink's
//! `LayoutSVGShape::ObjectBoundingBox` and container union.
//!
//! Supported: `rect`, `circle`, `ellipse`, `line`, `polyline`, `polygon`,
//! `path` (all commands; curves and arcs use their exact extrema), the
//! containers `svg`, `g`, `a`, `switch` and `defs`, and `text`/`tspan`
//! (advance width from the text measure, height from the font's
//! ascent + descent). Lengths are user units; percentages and CSS-only
//! geometry properties are not resolved. Non-rendered children
//! (`display: none`) do not contribute.

use crate::layout::Rect;
use crate::style::StyleEngine;
use crate::{Dom, NodeId};

/// Axis-aligned bounds under construction.
#[derive(Copy, Clone, Debug)]
struct Bounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Bounds {
    fn point(x: f64, y: f64) -> Bounds {
        Bounds { min_x: x, min_y: y, max_x: x, max_y: y }
    }
    fn add(&mut self, x: f64, y: f64) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }
    fn union(a: Option<Bounds>, b: Bounds) -> Bounds {
        match a {
            Some(mut a) => {
                a.add(b.min_x, b.min_y);
                a.add(b.max_x, b.max_y);
                a
            }
            None => b,
        }
    }
    fn rect(self) -> Rect {
        Rect { x: self.min_x, y: self.min_y, width: self.max_x - self.min_x, height: self.max_y - self.min_y }
    }
}

/// What SMIL animation changes in an element's geometry at the document's current time. pyro-dom
/// knows no animations: the webapi layer implements this over its SMIL sampler and passes it to
/// [`bbox_animated`] and [`ctm_animated`]. A `None` is the value the attributes give.
pub trait Animated {
    /// The animated value, in user units, of the geometry attribute `name` (`x`, `width`, `cx`, `r`,
    /// ...) of `el`: what `animVal` has, when an animation of that attribute is in effect.
    fn number(&self, _el: NodeId, _name: &str) -> Option<f64> {
        None
    }

    /// The matrix of `el`'s `transform` attribute under the `<animateTransform>`s in effect on it (its
    /// `animVal`), replacing the attribute's.
    fn transform(&self, _el: NodeId) -> Option<[f64; 6]> {
        None
    }

    /// The supplemental transform of the `<animateMotion>`s in effect on `el` (SVG 2, "animateMotion"):
    /// applied after the element's `transform`, in the element's own user space.
    fn motion(&self, _el: NodeId) -> Option<[f64; 6]> {
        None
    }
}

/// No animation: what the attributes say.
pub struct Still;
impl Animated for Still {}

/// `el`'s transform: its `transform` attribute, else its CSS `transform` as a matrix (SVG content
/// without a CSS box places itself by it, with the origin at the viewport's 0 0: `transform-box:
/// view-box`, `transform-origin: 0 0`; WPT intersection-observer `svg-transformed-rect-target`).
/// A CSS transform that is 3D, or has percentages, is ignored.
fn transform_of(dom: &Dom, style: &StyleEngine, el: NodeId) -> Option<[f64; 6]> {
    if let Some(m) = dom.get_attribute(el, "transform").ok().flatten().and_then(parse_transform) {
        return Some(m);
    }
    let value = style.computed_value(dom, el, "transform")?;
    let value = value.trim();
    // (A percentage needs the reference box; the list functions take lengths in px and angles in deg.)
    if value == "none" || value.contains('%') || value.contains("3d") || value.contains("turn") || value.contains("rad") {
        return None;
    }
    parse_transform(value)
}

/// `el`'s `transform` (animated: `animVal`) as a matrix with its supplemental motion transform applied after it
/// (`transform` then motion: a point goes through the motion first, then through the attribute).
fn placement(dom: &Dom, style: &StyleEngine, animated: &dyn Animated, el: NodeId) -> Option<[f64; 6]> {
    let own = animated.transform(el).or_else(|| transform_of(dom, style, el));
    match (own, animated.motion(el)) {
        (Some(own), Some(motion)) => Some(multiply(own, motion)),
        (own, None) => own,
        (None, motion) => motion,
    }
}

/// `getBBox()` of `el`; an empty rect when it has no supported geometry.
pub fn bbox(dom: &Dom, style: &StyleEngine, el: NodeId) -> Rect {
    bbox_animated(dom, style, el, &Still)
}

/// Options for `SVGGraphicsElement.getBBox(options)` (`SVGBoundingBoxOptions`).
#[derive(Copy, Clone, Debug)]
pub struct BBoxOptions {
    pub fill: bool,
    pub stroke: bool,
    pub markers: bool,
    pub clipped: bool,
}

impl Default for BBoxOptions {
    fn default() -> Self {
        Self { fill: true, stroke: false, markers: false, clipped: false }
    }
}


/// [`bbox`] with the SMIL animations of `animated` applied to the descendants of `el`.
pub fn bbox_animated(dom: &Dom, style: &StyleEngine, el: NodeId, animated: &dyn Animated) -> Rect {
    bounds(dom, style, animated, el, 0).map_or(Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, Bounds::rect)
}

/// `SVGGraphicsElement.getBBox(options)` with `fill`, `stroke`, `markers`, and `clipped` support.
pub fn bbox_with_options(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    animated: &dyn Animated,
    options: BBoxOptions,
    text_rect: Option<Rect>,
) -> Rect {
    let empty = Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
    if !options.fill && !options.stroke && !options.markers {
        return empty;
    }
    let style = layout.style();
    if style.has_display_none(dom, el) {
        return empty;
    }
    let tag = local_name(dom, el);
    if tag.as_deref() == Some("use") {
        let Some(mut acc) = use_bbox_with_options(dom, layout, el, animated, options) else {
            return empty;
        };
        if options.clipped {
            let shift = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
            let fill_ref = bounds(dom, style, animated, el, 0).unwrap_or(acc);
            let Some(clipped) = apply_clips(dom, style, el, acc, fill_ref, shift) else {
                return empty;
            };
            acc = clipped;
        }
        return acc.rect();
    }
    let fill_bounds = match tag.as_deref() {
        Some("text" | "tspan") => text_rect
            .map(|r| Bounds { min_x: r.x, min_y: r.y, max_x: r.x + r.width, max_y: r.y + r.height })
            .or_else(|| bounds(dom, style, animated, el, 0)),
        _ => bounds(dom, style, animated, el, 0),
    };
    let Some(fill_b) = fill_bounds else { return empty };
    let mut acc: Option<Bounds> = if options.fill || options.markers { Some(fill_b) } else { None };
    if options.stroke {
        if let Some(sb) = stroke_bounds(dom, layout, el) {
            acc = Some(Bounds::union(acc, sb));
        } else if acc.is_none() {
            acc = Some(fill_b);
        }
    }
    if options.markers {
        if let Some(mb) = marker_bounds(dom, layout, el) {
            acc = Some(Bounds::union(acc, mb));
        }
    }
    let Some(mut acc) = acc else { return empty };
    if options.clipped {
        let Some(clipped) = apply_clips(dom, style, el, acc, fill_b, (0.0, 0.0)) else {
            return empty;
        };
        acc = clipped;
    }
    acc.rect()
}

/// Whether an SVG `systemLanguage` attribute value matches the user's language (`en-US`) per
/// BCP 47 basic filtering (RFC 4647 §3.3.1).
fn system_language_matches(list: &str) -> bool {
    list.split(',').map(str::trim).filter(|t| !t.is_empty()).any(|tag| {
        tag.eq_ignore_ascii_case("en-US")
            || tag.eq_ignore_ascii_case("en")
            || (tag.len() > 6 && tag.is_char_boundary(6) && tag[..6].eq_ignore_ascii_case("en-US-"))
    })
}

fn passes_conditional_processing(dom: &Dom, node: NodeId) -> bool {
    match dom.get_attribute(node, "systemLanguage").ok().flatten() {
        Some(list) => system_language_matches(list),
        None => true,
    }
}

fn is_rendered_svg(dom: &Dom, el: NodeId, svg: NodeId) -> bool {
    let mut cur = Some(el);
    while let Some(n) = cur {
        if matches!(
            local_name(dom, n).as_deref(),
            Some(
                "defs"
                    | "symbol"
                    | "pattern"
                    | "clipPath"
                    | "mask"
                    | "marker"
                    | "linearGradient"
                    | "radialGradient"
                    | "filter"
                    | "metadata"
                    | "title"
                    | "desc"
            )
        ) {
            return false;
        }
        if !passes_conditional_processing(dom, n) {
            return false;
        }
        if n == svg {
            break;
        }
        let parent = dom.parent_element(n).ok().flatten();
        if let Some(p) = parent {
            if local_name(dom, p).as_deref() == Some("switch") {
                let selected = dom
                    .children(p)
                    .ok()
                    .and_then(|kids| {
                        kids.into_iter()
                            .filter(|&k| dom.element(k).is_ok())
                            .find(|&k| passes_conditional_processing(dom, k))
                    });
                if selected != Some(n) {
                    return false;
                }
            }
        }
        cur = parent;
    }
    true
}

/// `el`'s bbox mapped into the content box of its `svg` ancestor (CSS px
/// from the box's content origin): `el`'s own `transform` and those of the
/// `g`/`a`/`switch` ancestors below `svg` apply, then the svg's `viewBox`
/// and `preserveAspectRatio` scale into `viewport` (its content-box width
/// and height). None when `el` has no supported geometry.
pub fn client_bounds(dom: &Dom, style: &StyleEngine, el: NodeId, svg: NodeId, viewport: (f64, f64)) -> Option<Rect> {
    if !is_rendered_svg(dom, el, svg) {
        return None;
    }
    // A nested `svg` is its viewport (x, y, width, height) in its parent's user space, not the
    // union of what it holds.
    let b = if local_name(dom, el).as_deref() == Some("svg") {
        let (x, y) = (num_len(dom, style, el, "x"), num_len(dom, style, el, "y"));
        let (w, h) = (num_len(dom, style, el, "width"), num_len(dom, style, el, "height"));
        let mut b = Bounds::point(x, y);
        b.add(x + w, y + h);
        b
    } else {
        bounds(dom, style, &Still, el, 0)?
    };
    Some(to_client(dom, style, b, el, svg, viewport))
}

/// `rect`, a box in `el`'s user space (a text's glyph cells), mapped as [`client_bounds`] maps `el`'s own.
pub fn client_rect_of(dom: &Dom, style: &StyleEngine, rect: Rect, el: NodeId, svg: NodeId, viewport: (f64, f64)) -> Rect {
    let mut b = Bounds::point(rect.x, rect.y);
    b.add(rect.x + rect.width, rect.y + rect.height);
    to_client(dom, style, b, el, svg, viewport)
}

/// The box of the `clipPath` that `el`'s `clip-path` names, mapped as [`client_bounds`] maps `el`'s
/// own (its user space is the clip's). None without one.
pub fn clip_client_bounds(dom: &Dom, style: &StyleEngine, el: NodeId, svg: NodeId, viewport: (f64, f64)) -> Option<Rect> {
    let b = clip_box(dom, style, el)?;
    Some(to_client(dom, style, b, el, svg, viewport))
}

/// `b`, in `el`'s user space, in the content box of its `svg` ancestor.
fn to_client(dom: &Dom, style: &StyleEngine, mut b: Bounds, el: NodeId, svg: NodeId, viewport: (f64, f64)) -> Rect {
    let mut cur = Some(el);
    while let Some(n) = cur.filter(|&n| n != svg) {
        if let Some(m) = transform_of(dom, style, n) {
            b = transform_bounds(m, b);
        }
        cur = dom.parent_element(n).ok().flatten();
    }
    if let Some(m) = view_box_transform(dom, svg, viewport) {
        b = transform_bounds(m, b);
    }
    b.rect()
}

/// The viewBox-to-viewport matrix of `svg` (SVG 2, 8.2), None without a
/// usable `viewBox`.
fn view_box_transform(dom: &Dom, svg: NodeId, viewport: (f64, f64)) -> Option<[f64; 6]> {
    let vb = dom.get_attribute(svg, "viewBox").ok().flatten()?;
    let [min_x, min_y, w, h] = numbers(vb)[..] else { return None };
    if w <= 0.0 || h <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return None;
    }
    let aspect = dom.svg_aspect_ratio(svg).ok()?;
    let (mut sx, mut sy) = (viewport.0 / w, viewport.1 / h);
    let (mut tx, mut ty) = (0.0, 0.0);
    if let Some((x, y)) = aspect.alignment() {
        let scale = if aspect.meet_or_slice() == 2 { sx.max(sy) } else { sx.min(sy) };
        (sx, sy) = (scale, scale);
        tx = x * (viewport.0 - w * scale);
        ty = y * (viewport.1 - h * scale);
    }
    Some([sx, 0.0, 0.0, sy, tx - min_x * sx, ty - min_y * sy])
}

fn attr(dom: &Dom, el: NodeId, name: &str) -> Option<f64> {
    let v = dom.get_attribute(el, name).ok().flatten()?.trim();
    let v = v.strip_suffix("px").unwrap_or(v);
    v.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// A length attribute with CSS units (`vh`, `vw`, `em`, `rem`, `in`, ...): the plain number or
/// `px` fast path first, then `resolve_len` against the element's font sizes and the viewport.
/// Percentages (relative to the SVG viewport) are not resolved here.
fn len_attr(dom: &Dom, style: &StyleEngine, el: NodeId, name: &str) -> Option<f64> {
    // SVG 2 geometry properties (`width`/`height`) can be specified via CSS.
    if matches!(name, "width" | "height") {
        if let Some(computed) = style.stylo_style(dom, el) {
            let size = if name == "width" {
                &computed.get_position().width
            } else {
                &computed.get_position().height
            };
            if let style::values::generics::length::GenericSize::LengthPercentage(lp) = size {
                if let Some(len) = lp.0.to_length() {
                    let zoom = f64::from(computed.effective_zoom.value());
                    let px = f64::from(len.px());
                    return Some(if zoom > 0.0 { px / zoom } else { px });
                }
            }
        }
    }
    if let Some(n) = attr(dom, el, name) {
        return Some(n);
    }
    let value = dom.get_attribute(el, name).ok().flatten()?;
    let root = dom.node_document(el).ok().and_then(|doc| dom.document_element(doc).ok().flatten());
    let cx = crate::computed::LengthContext {
        viewport_width: f64::from(style.viewport().width),
        viewport_height: f64::from(style.viewport().height),
        ..crate::computed::LengthContext::fonts(style.computed_font_size(dom, Some(el)), style.computed_font_size(dom, root))
    };
    let (px, pct) = crate::computed::resolve_len(value, &cx)?;
    (pct == 0.0 && px.is_finite()).then_some(px)
}

fn num_len(dom: &Dom, style: &StyleEngine, el: NodeId, name: &str) -> f64 {
    len_attr(dom, style, el, name).unwrap_or(0.0)
}

fn num(dom: &Dom, el: NodeId, name: &str) -> f64 {
    attr(dom, el, name).unwrap_or(0.0)
}

/// [`num`] under the SMIL animations of `animated`.
fn num_animated(dom: &Dom, style: &StyleEngine, animated: &dyn Animated, el: NodeId, name: &str) -> f64 {
    animated.number(el, name).unwrap_or_else(|| num_len(dom, style, el, name))
}

fn local_name(dom: &Dom, el: NodeId) -> Option<String> {
    let e = dom.element(el).ok()?;
    (e.name.ns == markup5ever::ns!(svg)).then(|| e.name.local.to_string())
}

/// Optional length attribute (animated if SMIL applies, None when missing, `auto`, or negative).
fn nonneg_len_animated(
    dom: &Dom,
    style: &StyleEngine,
    animated: &dyn Animated,
    el: NodeId,
    name: &str,
) -> Option<f64> {
    animated
        .number(el, name)
        .or_else(|| len_attr(dom, style, el, name))
        .filter(|&v| v >= 0.0)
}

fn bounds(dom: &Dom, style: &StyleEngine, animated: &dyn Animated, el: NodeId, depth: u8) -> Option<Bounds> {
    if depth > 64 || style.has_display_none(dom, el) {
        return None;
    }
    let tag = local_name(dom, el)?;
    match tag.as_str() {
        "rect" | "foreignObject" => {
            let (w, h) = (num_animated(dom, style, animated, el, "width"), num_animated(dom, style, animated, el, "height"));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let (x, y) = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
            let mut b = Bounds::point(x, y);
            b.add(x + w, y + h);
            Some(b)
        }
        "image" => {
            let specified_dim = |name: &str| -> Option<f64> {
                if let Some(a) = animated.number(el, name) {
                    return (a >= 0.0).then_some(a);
                }
                if let Some(computed) = style.stylo_style(dom, el) {
                    let size = if name == "width" {
                        &computed.get_position().width
                    } else {
                        &computed.get_position().height
                    };
                    return match size {
                        style::values::generics::length::GenericSize::LengthPercentage(lp) => {
                            lp.0.to_length().map(|len| {
                                let zoom = f64::from(computed.effective_zoom.value());
                                let px = f64::from(len.px());
                                if zoom > 0.0 { px / zoom } else { px }
                            })
                        }
                        _ => None,
                    };
                }
                attr(dom, el, name).filter(|v| *v >= 0.0)
            };
            let sw = specified_dim("width");
            let sh = specified_dim("height");
            let (w, h) = if let Some(nat) = dom.intrinsic_dims(el) {
                let ratio = nat.ratio.or_else(|| {
                    nat.width.zip(nat.height).and_then(|(w, h)| (w > 0.0 && h > 0.0).then_some(w / h))
                });
                match (sw, sh) {
                    (Some(w), Some(h)) => (w, h),
                    (Some(w), None) => (w, ratio.map_or_else(|| nat.height.unwrap_or(150.0), |r| w / r)),
                    (None, Some(h)) => (ratio.map_or_else(|| nat.width.unwrap_or(300.0), |r| h * r), h),
                    (None, None) => match (nat.width, nat.height) {
                        (Some(w), Some(h)) => (w, h),
                        (Some(w), None) => (w, ratio.map_or(150.0, |r| w / r)),
                        (None, Some(h)) => (ratio.map_or(300.0, |r| h * r), h),
                        (None, None) => match ratio {
                            Some(r) if r > 2.0 => (300.0, 300.0 / r),
                            Some(r) => (150.0 * r, 150.0),
                            None => (300.0, 150.0),
                        },
                    },
                }
            } else {
                (sw.unwrap_or(0.0), sh.unwrap_or(0.0))
            };
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let (x, y) = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
            let mut b = Bounds::point(x, y);
            b.add(x + w, y + h);
            Some(b)
        }
        "use" => {
            let (x, y) = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
            // Prefer the `<use>` element's cloned shadow child so targets inside `<defs>`
            // (`display: none`) still resolve CSS geometry properties like `width`/`height`.
            let shadow_target = dom
                .shadow_root(el)
                .ok()
                .flatten()
                .and_then(|shadow| dom.element_children(shadow).ok()?.into_iter().next());
            let target = shadow_target.or_else(|| {
                let xlink = dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten();
                let href = dom.get_attribute(el, "href").ok().flatten().or(xlink);
                href.and_then(|h| h.trim().strip_prefix('#')).and_then(|id| {
                    let root = dom.root_node(el, false).ok()?;
                    dom.get_element_by_id(root, id).ok().flatten()
                })
            });
            if let Some(target) = target.filter(|&t| t != el) {
                if let Some(mut tb) = bounds(dom, style, animated, target, depth + 1) {
                    if let Some(m) = dom.get_attribute(target, "transform").ok().flatten().and_then(parse_transform) {
                        tb = transform_bounds(m, tb);
                    }
                    return Some(Bounds {
                        min_x: tb.min_x + x,
                        min_y: tb.min_y + y,
                        max_x: tb.max_x + x,
                        max_y: tb.max_y + y,
                    });
                }
            }
            let (w, h) = (num_animated(dom, style, animated, el, "width"), num_animated(dom, style, animated, el, "height"));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let mut b = Bounds::point(x, y);
            b.add(x + w, y + h);
            Some(b)
        }
        "circle" => {
            let (cx, cy, r) = (num_animated(dom, style, animated, el, "cx"), num_animated(dom, style, animated, el, "cy"), num_animated(dom, style, animated, el, "r"));
            if r <= 0.0 {
                return None;
            }
            let mut b = Bounds::point(cx - r, cy - r);
            b.add(cx + r, cy + r);
            Some(b)
        }
        "ellipse" => {
            let (cx, cy) = (num_animated(dom, style, animated, el, "cx"), num_animated(dom, style, animated, el, "cy"));
            let valid_radius = |name: &str| {
                animated
                    .number(el, name)
                    .or_else(|| len_attr(dom, style, el, name))
                    .filter(|v| *v >= 0.0)
            };
            let (rx, ry) = match (valid_radius("rx"), valid_radius("ry")) {
                (Some(rx), Some(ry)) => (rx, ry),
                (Some(rx), None) => (rx, rx),
                (None, Some(ry)) => (ry, ry),
                (None, None) => return None,
            };
            if rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            let mut b = Bounds::point(cx - rx, cy - ry);
            b.add(cx + rx, cy + ry);
            Some(b)
        }
        "line" => {
            let mut b = Bounds::point(num_animated(dom, style, animated, el, "x1"), num_animated(dom, style, animated, el, "y1"));
            b.add(num_animated(dom, style, animated, el, "x2"), num_animated(dom, style, animated, el, "y2"));
            Some(b)
        }
        "polyline" | "polygon" => {
            let points = dom.get_attribute_ns(el, None, "points").ok().flatten()?;
            let mut b: Option<Bounds> = None;
            for (x, y) in crate::svg_point_list::parse_points(points) {
                b = Some(Bounds::union(b, Bounds::point(f64::from(x), f64::from(y))));
            }
            b
        }
        "path" => path_bounds(dom.get_attribute(el, "d").ok().flatten()?),
        "text" | "tspan" => text_bounds(dom, style, el),
        "svg" | "g" | "a" | "switch" | "defs" => {
            let mut b: Option<Bounds> = None;
            for c in dom.element_children(el).ok()? {
                if style.has_display_none(dom, c) {
                    continue;
                }
                let Some(cb) = bounds(dom, style, animated, c, depth + 1) else { continue };
                let cb = match placement(dom, style, animated, c) {
                    Some(m) => transform_bounds(m, cb),
                    None => cb,
                };
                b = Some(Bounds::union(b, cb));
            }
            b
        }
        _ => None,
    }
}

fn text_bounds(dom: &Dom, style: &StyleEngine, el: NodeId) -> Option<Bounds> {
    let text = dom.text_content(el).ok().flatten().unwrap_or_default();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (x, y) = (num_len(dom, style, el, "x"), num_len(dom, style, el, "y"));
    if text.is_empty() {
        return Some(Bounds::point(x, y));
    }
    let size = style.computed_font_size(dom, Some(el));
    let weight =
        style.stylo_style(dom, el).map_or(400, |s| (s.get_font().font_weight.value() as f64).clamp(1.0, 1000.0) as u16);
    let width = crate::text_metrics::text_width(&text, size, weight);
    let (ascent, descent) = crate::text_metrics::vertical_metrics(size);
    let x = match style.used_value(dom, el, "text-anchor").as_deref().map(str::trim) {
        Some("middle") => x - width / 2.0,
        Some("end") => x - width,
        _ => x,
    };
    let mut b = Bounds::point(x, y - ascent);
    b.add(x + width, y + descent);
    Some(b)
}

/// Numbers in an SVG number list (`points`, path data arguments).
fn numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() || c == b'.' || c == b'-' || c == b'+' {
            let start = i;
            i += 1;
            let mut dot = c == b'.';
            let mut exp = false;
            while i < b.len() {
                let d = b[i];
                if d.is_ascii_digit() {
                    i += 1;
                } else if d == b'.' && !dot && !exp {
                    dot = true;
                    i += 1;
                } else if (d == b'e' || d == b'E') && !exp {
                    exp = true;
                    i += 1;
                    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            if let Ok(n) = s[start..i].parse::<f64>() {
                out.push(n);
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Path data split into (command, arguments). Arc flags may be written
/// without separators ("a4 4 0 014 4").
fn path_segments(d: &str) -> Vec<(char, Vec<f64>)> {
    let mut out = Vec::new();
    let mut cmd: Option<char> = None;
    let mut args = String::new();
    for c in d.chars() {
        if c.is_ascii_alphabetic() && c != 'e' && c != 'E' {
            if let Some(k) = cmd {
                out.push((k, arc_aware_numbers(k, &args)));
            }
            cmd = Some(c);
            args.clear();
        } else {
            args.push(c);
        }
    }
    if let Some(k) = cmd {
        out.push((k, arc_aware_numbers(k, &args)));
    }
    out
}

fn arc_aware_numbers(cmd: char, s: &str) -> Vec<f64> {
    if !matches!(cmd, 'A' | 'a') {
        return numbers(s);
    }
    // Every 7 arguments, the 4th and 5th are single-character flags.
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let slot = out.len() % 7;
        if b[i].is_ascii_whitespace() || b[i] == b',' {
            i += 1;
            continue;
        }
        if slot == 3 || slot == 4 {
            match b[i] {
                b'0' => out.push(0.0),
                b'1' => out.push(1.0),
                _ => return out,
            }
            i += 1;
            continue;
        }
        let rest = &s[i..];
        let first = numbers(rest);
        let Some(&n) = first.first() else { return out };
        // Advance past the number just read.
        let mut j = 0;
        let rb = rest.as_bytes();
        let mut seen_digit = false;
        let mut dot = false;
        let mut exp = false;
        while j < rb.len() {
            let d = rb[j];
            if d.is_ascii_digit() {
                seen_digit = true;
                j += 1;
            } else if (d == b'-' || d == b'+') && (j == 0 || matches!(rb[j - 1], b'e' | b'E')) {
                j += 1;
            } else if d == b'.' && !dot && !exp {
                dot = true;
                j += 1;
            } else if (d == b'e' || d == b'E') && seen_digit && !exp {
                exp = true;
                j += 1;
            } else {
                break;
            }
        }
        out.push(n);
        i += j.max(1);
    }
    out
}

fn path_bounds(d: &str) -> Option<Bounds> {
    let mut b: Option<Bounds> = None;
    let (mut x, mut y) = (0.0f64, 0.0f64);
    let (mut sx, mut sy) = (0.0f64, 0.0f64);
    // Standalone MoveTo segments without following draw commands contribute only the final M position.
    let mut last_moveto: Option<(f64, f64)> = None;
    let mut pending_moveto: Option<(f64, f64)> = None;
    // Last control point, for S/s and T/t reflection.
    let mut last_cubic: Option<(f64, f64)> = None;
    let mut last_quad: Option<(f64, f64)> = None;
    let add = |b: &mut Option<Bounds>, px: f64, py: f64| *b = Some(Bounds::union(*b, Bounds::point(px, py)));
    let flush_start = |b: &mut Option<Bounds>, pending: &mut Option<(f64, f64)>| {
        if let Some((mx, my)) = pending.take() {
            add(b, mx, my);
        }
    };
    for (cmd, args) in path_segments(d) {
        let rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            'M' => {
                for (i, p) in args.as_chunks::<2>().0.iter().enumerate() {
                    let (px, py) = if rel { (x + p[0], y + p[1]) } else { (p[0], p[1]) };
                    x = px;
                    y = py;
                    last_moveto = Some((x, y));
                    if i == 0 {
                        sx = x;
                        sy = y;
                        pending_moveto = Some((x, y));
                    } else {
                        flush_start(&mut b, &mut pending_moveto);
                        add(&mut b, x, y);
                    }
                }
                last_cubic = None;
                last_quad = None;
                continue;
            }
            'L' => {
                for p in args.as_chunks::<2>().0 {
                    flush_start(&mut b, &mut pending_moveto);
                    if rel {
                        x += p[0];
                        y += p[1];
                    } else {
                        x = p[0];
                        y = p[1];
                    }
                    add(&mut b, x, y);
                }
            }
            'H' => {
                for &v in &args {
                    flush_start(&mut b, &mut pending_moveto);
                    x = if rel { x + v } else { v };
                    add(&mut b, x, y);
                }
            }
            'V' => {
                for &v in &args {
                    flush_start(&mut b, &mut pending_moveto);
                    y = if rel { y + v } else { v };
                    add(&mut b, x, y);
                }
            }
            'C' | 'S' => {
                let smooth = cmd.eq_ignore_ascii_case(&'S');
                let n = if smooth { 4 } else { 6 };
                for p in args.chunks_exact(n) {
                    flush_start(&mut b, &mut pending_moveto);
                    let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
                    let (c1x, c1y) = if smooth {
                        last_cubic.map_or((x, y), |(lx, ly)| (2.0 * x - lx, 2.0 * y - ly))
                    } else {
                        (ox + p[0], oy + p[1])
                    };
                    let k = if smooth { 0 } else { 2 };
                    let (c2x, c2y) = (ox + p[k], oy + p[k + 1]);
                    let (ex, ey) = (ox + p[k + 2], oy + p[k + 3]);
                    for t in cubic_extrema(x, c1x, c2x, ex).into_iter().chain(cubic_extrema(y, c1y, c2y, ey)) {
                        add(&mut b, cubic(x, c1x, c2x, ex, t), cubic(y, c1y, c2y, ey, t));
                    }
                    add(&mut b, ex, ey);
                    last_cubic = Some((c2x, c2y));
                    x = ex;
                    y = ey;
                }
                last_quad = None;
                continue;
            }
            'Q' | 'T' => {
                let smooth = cmd.eq_ignore_ascii_case(&'T');
                let n = if smooth { 2 } else { 4 };
                for p in args.chunks_exact(n) {
                    flush_start(&mut b, &mut pending_moveto);
                    let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
                    let (cx, cy) = if smooth {
                        last_quad.map_or((x, y), |(lx, ly)| (2.0 * x - lx, 2.0 * y - ly))
                    } else {
                        (ox + p[0], oy + p[1])
                    };
                    let k = if smooth { 0 } else { 2 };
                    let (ex, ey) = (ox + p[k], oy + p[k + 1]);
                    for t in quad_extremum(x, cx, ex).into_iter().chain(quad_extremum(y, cy, ey)) {
                        add(&mut b, quad(x, cx, ex, t), quad(y, cy, ey, t));
                    }
                    add(&mut b, ex, ey);
                    last_quad = Some((cx, cy));
                    x = ex;
                    y = ey;
                }
                last_cubic = None;
                continue;
            }
            'A' => {
                for p in args.as_chunks::<7>().0 {
                    flush_start(&mut b, &mut pending_moveto);
                    let (ex, ey) = if rel { (x + p[5], y + p[6]) } else { (p[5], p[6]) };
                    for (px, py) in arc_extrema(x, y, p[0], p[1], p[2], p[3] != 0.0, p[4] != 0.0, ex, ey) {
                        add(&mut b, px, py);
                    }
                    add(&mut b, ex, ey);
                    x = ex;
                    y = ey;
                }
            }
            'Z' => {
                flush_start(&mut b, &mut pending_moveto);
                x = sx;
                y = sy;
            }
            _ => return b.or_else(|| last_moveto.map(|(mx, my)| Bounds::point(mx, my))),
        }
        last_cubic = None;
        last_quad = None;
    }
    b.or_else(|| last_moveto.map(|(mx, my)| Bounds::point(mx, my)))
}

fn cubic(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3
}

fn quad(p0: f64, p1: f64, p2: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    u * u * p0 + 2.0 * u * t * p1 + t * t * p2
}

/// Parameters in (0, 1) where a cubic's derivative is zero on one axis.
fn cubic_extrema(p0: f64, p1: f64, p2: f64, p3: f64) -> Vec<f64> {
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    let mut ts = Vec::new();
    if a.abs() < 1e-12 {
        if b.abs() > 1e-12 {
            ts.push(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let r = disc.sqrt();
            ts.push((-b + r) / (2.0 * a));
            ts.push((-b - r) / (2.0 * a));
        }
    }
    ts.retain(|t| *t > 0.0 && *t < 1.0);
    ts
}

fn quad_extremum(p0: f64, p1: f64, p2: f64) -> Option<f64> {
    let den = p0 - 2.0 * p1 + p2;
    (den.abs() > 1e-12).then(|| (p0 - p1) / den).filter(|t| *t > 0.0 && *t < 1.0)
}

/// Axis extrema of an elliptical arc that lie on the drawn sweep
/// (SVG 2 implementation notes B.2.4/B.2.5: endpoint to center).
#[allow(clippy::too_many_arguments)]
fn arc_extrema(
    x1: f64,
    y1: f64,
    rx: f64,
    ry: f64,
    rotation: f64,
    large: bool,
    sweep: bool,
    x2: f64,
    y2: f64,
) -> Vec<(f64, f64)> {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
        return Vec::new();
    }
    let phi = rotation.to_radians();
    let (sin, cos) = phi.sin_cos();
    let dx = (x1 - x2) / 2.0;
    let dy = (y1 - y2) / 2.0;
    let x1p = cos * dx + sin * dy;
    let y1p = -sin * dx + cos * dy;
    let lambda = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut coef = if den == 0.0 { 0.0 } else { (num / den).max(0.0).sqrt() };
    if large == sweep {
        coef = -coef;
    }
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cos * cxp - sin * cyp + (x1 + x2) / 2.0;
    let cy = sin * cxp + cos * cyp + (y1 + y2) / 2.0;
    let angle = |ux: f64, uy: f64| uy.atan2(ux);
    let theta1 = angle((x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut delta = angle((-x1p - cxp) / rx, (-y1p - cyp) / ry) - theta1;
    let tau = std::f64::consts::TAU;
    if sweep && delta < 0.0 {
        delta += tau;
    } else if !sweep && delta > 0.0 {
        delta -= tau;
    }
    let point = |t: f64| {
        let (st, ct) = t.sin_cos();
        (cx + rx * cos * ct - ry * sin * st, cy + rx * sin * ct + ry * cos * st)
    };
    let on_sweep = |t: f64| {
        let mut d = (t - theta1).rem_euclid(tau);
        if delta < 0.0 {
            d = (theta1 - t).rem_euclid(tau);
        }
        d <= delta.abs()
    };
    let tx = (-ry * sin).atan2(rx * cos);
    let ty = (ry * cos).atan2(rx * sin);
    [tx, tx + std::f64::consts::PI, ty, ty + std::f64::consts::PI]
        .into_iter()
        .filter(|&t| on_sweep(t))
        .map(point)
        .collect()
}

/// Affine matrix [a b c d e f] from a `transform` attribute.
fn parse_transform(s: &str) -> Option<[f64; 6]> {
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let close = rest[open..].find(')')? + open;
        let v = numbers(&rest[open + 1..close]);
        let t = match (name, v.as_slice()) {
            ("matrix", [a, b, c, d, e, f]) => [*a, *b, *c, *d, *e, *f],
            ("translate", [tx]) => [1.0, 0.0, 0.0, 1.0, *tx, 0.0],
            ("translate", [tx, ty]) => [1.0, 0.0, 0.0, 1.0, *tx, *ty],
            ("scale", [s]) => [*s, 0.0, 0.0, *s, 0.0, 0.0],
            ("scale", [sx, sy]) => [*sx, 0.0, 0.0, *sy, 0.0, 0.0],
            ("rotate", [a]) => rotate(*a, 0.0, 0.0),
            ("rotate", [a, cx, cy]) => rotate(*a, *cx, *cy),
            ("skewX", [a]) => [1.0, 0.0, a.to_radians().tan(), 1.0, 0.0, 0.0],
            ("skewY", [a]) => [1.0, a.to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            _ => return None,
        };
        m = multiply(m, t);
        rest = &rest[close + 1..];
    }
    Some(m)
}

fn rotate(deg: f64, cx: f64, cy: f64) -> [f64; 6] {
    let (s, c) = deg.to_radians().sin_cos();
    let r = [c, s, -s, c, 0.0, 0.0];
    multiply(multiply([1.0, 0.0, 0.0, 1.0, cx, cy], r), [1.0, 0.0, 0.0, 1.0, -cx, -cy])
}

pub fn multiply(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

fn transform_bounds(m: [f64; 6], b: Bounds) -> Bounds {
    let map = |x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
    let (x0, y0) = map(b.min_x, b.min_y);
    let mut out = Bounds::point(x0, y0);
    for (x, y) in [(b.max_x, b.min_y), (b.min_x, b.max_y), (b.max_x, b.max_y)] {
        let (px, py) = map(x, y);
        out.add(px, py);
    }
    out
}

/// One character cell of an SVG `<text>` for hit testing: the glyph box of a character in the text's
/// user space, the element its text node is in (the `<text>`, a `<tspan>`, an `<a>`, a `<textPath>`:
/// the one whose `pointer-events`, `visibility` and paint decide whether the cell is hit), and the
/// character's origin and `rotate` (degrees) the box turns about.
#[derive(Clone, Debug)]
pub struct TextCell {
    pub owner: NodeId,
    /// `[x, y, width, height]`.
    pub rect: [f64; 4],
    pub origin: (f64, f64),
    pub rotate: f64,
}

/// Where the characters of an SVG `<text>` are: the text layout lives with the shaper, above this
/// crate.
pub trait TextCells {
    /// The cells of `text`'s characters, in document order (none for a text that is not rendered).
    fn cells(&self, dom: &Dom, layout: &crate::layout::Layout, text: NodeId) -> Vec<TextCell>;
    /// The union of the glyph cells of the `<text>` or `<tspan>` `el` (what `getBBox()` reports),
    /// in its user space; `None` when it has none or the source cannot tell.
    fn bbox(&self, _dom: &Dom, _layout: &crate::layout::Layout, _el: NodeId) -> Option<Rect> {
        None
    }
}

/// [`TextCells`] with the layout it is asked under.
pub(crate) struct TextHit<'a> {
    pub source: &'a dyn TextCells,
    pub layout: &'a crate::layout::Layout,
}

/// Hit-test SVG graphics in reverse paint order. The caller has resolved
/// the viewport's position among the surrounding CSS boxes.
pub(crate) fn hit_test(
    dom: &Dom,
    style: &StyleEngine,
    svg: NodeId,
    viewport: (f64, f64),
    x: f64,
    y: f64,
    text: Option<&TextHit<'_>>,
) -> Option<NodeId> {
    use kurbo::{Affine, Point};
    if x < 0. || y < 0. || x > viewport.0 || y > viewport.1 {
        return None;
    }
    let transform = view_box_transform(dom, svg, viewport).map(Affine::new).unwrap_or(Affine::IDENTITY);
    hit_children(dom, style, svg, Point::new(x, y), transform, 0, text, None)
}

/// [`hit_test`] for the list of `elementsFromPoint`: every element of `svg`'s content the point hits,
/// topmost first (Chrome lists each LayoutObject its list-based hit test reaches: a shape under
/// another, a container only where its own `pointer-events: bounding-box` hits).
pub(crate) fn hit_test_all(
    dom: &Dom,
    style: &StyleEngine,
    svg: NodeId,
    viewport: (f64, f64),
    x: f64,
    y: f64,
    text: Option<&TextHit<'_>>,
) -> Vec<NodeId> {
    use kurbo::{Affine, Point};
    let mut hits = Vec::new();
    if x < 0. || y < 0. || x > viewport.0 || y > viewport.1 {
        return hits;
    }
    let transform = view_box_transform(dom, svg, viewport).map(Affine::new).unwrap_or(Affine::IDENTITY);
    hit_children(dom, style, svg, Point::new(x, y), transform, 0, text, Some(&mut hits));
    hits
}

fn hit_children(
    dom: &Dom,
    style: &StyleEngine,
    parent: NodeId,
    point: kurbo::Point,
    parent_transform: kurbo::Affine,
    depth: u8,
    text: Option<&TextHit<'_>>,
    mut all: Option<&mut Vec<NodeId>>,
) -> Option<NodeId> {
    if depth >= 64 {
        return None;
    }
    // A hit: the first one ends the search; with `all`, each is listed and the search goes on below it.
    macro_rules! found {
        ($hit:expr) => {{
            let hit: NodeId = $hit;
            match all.as_deref_mut() {
                Some(list) => {
                    list.push(hit);
                    continue;
                }
                None => return Some(hit),
            }
        }};
    }
    let mut child = dom.last_child(parent).ok().flatten();
    while let Some(el) = child {
        child = dom.prev_sibling(el).ok().flatten();
        let Ok(element) = dom.element(el) else { continue };
        if element.name.ns != markup5ever::ns!(svg) {
            continue;
        }
        let tag = &*element.name.local;
        if !matches!(
            tag,
            "g" | "a" | "svg" | "use" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline" | "path" | "text" | "image" | "foreignObject"
        ) {
            continue;
        }
        let Some(computed) = style.stylo_style(dom, el) else { continue };
        // A `clip-path` that names a `<clipPath>` clips by that element's shapes (below); another
        // clip geometry (a basic shape, a geometry box) is not known here: leave it to the existing
        // viewport hit until it is.
        use style::values::computed::basic_shape::ClipPath;
        let clip_url = match computed.slow_clone_clip_path() {
            ClipPath::None => false,
            ClipPath::Url(_) => true,
            _ => continue,
        };
        if computed.get_box().display.is_none() {
            continue;
        }
        let transform = match dom.get_attribute(el, "transform").ok().flatten().and_then(parse_transform) {
            Some(matrix) => parent_transform * kurbo::Affine::new(matrix),
            None => parent_transform,
        };
        let p = transform.inverse() * point;
        if !p.x.is_finite() || !p.y.is_finite() {
            continue;
        }
        // The clip covers the element and what it contains (SVG 2: Masking, `clip-path`).
        if clip_url && !inside_clip_path(dom, style, el, &computed, p) {
            continue;
        }
        // A `<use>` instance paints its referenced target translated by `(x, y)` (and hosts a
        // closed UA shadow tree with the cloned subtree, which is not styled separately by Stylo).
        // Pointer hit-testing returns the cloned shadow element (so event dispatch runs its
        // activation behavior and retargets cleanly); `elementsFromPoint` (`all.is_some()`)
        // reports the `<use>` host in the light tree.
        if tag == "use" {
            use style::computed_values::pointer_events::T as Pe;
            if computed.get_inherited_ui().pointer_events != Pe::None
                && bounds(dom, style, &Still, el, 0)
                    .is_some_and(|b| p.x >= b.min_x && p.x <= b.max_x && p.y >= b.min_y && p.y <= b.max_y)
            {
                if let Some(list) = all.as_deref_mut() {
                    list.push(el);
                } else {
                    let target = dom
                        .shadow_root(el)
                        .ok()
                        .flatten()
                        .and_then(|shadow| dom.element_children(shadow).ok()?.into_iter().next())
                        .unwrap_or(el);
                    return Some(target);
                }
            }
            continue;
        }
        // A nested viewport (SVG 1.1 7.11): its content is placed at (x, y), mapped through its
        // `viewBox` into its width and height, and clipped to that box unless `overflow` shows it.
        let mut transform = transform;
        if tag == "svg" {
            let (x0, y0) = (num(dom, el, "x"), num(dom, el, "y"));
            let size = attr(dom, el, "width").zip(attr(dom, el, "height"));
            let overflow = computed.get_box();
            use style::values::computed::Overflow;
            let clips = overflow.overflow_x != Overflow::Visible || overflow.overflow_y != Overflow::Visible;
            if let Some((w, h)) = size.filter(|_| clips) {
                let q = p - kurbo::Vec2::new(x0, y0);
                if q.x < 0. || q.y < 0. || q.x > w || q.y > h {
                    continue;
                }
            }
            let map = size.and_then(|size| view_box_transform(dom, el, size)).map(kurbo::Affine::new);
            transform = transform * kurbo::Affine::translate((x0, y0)) * map.unwrap_or(kurbo::Affine::IDENTITY);
            if let Some(hit) = hit_children(dom, style, el, point, transform, depth + 1, text, all.as_deref_mut()) {
                return Some(hit);
            }
            // The viewport container itself, where its `pointer-events: bounding-box` holds the point: the box
            // of its content (in its own user space), also what a clip of its viewport leaves out.
            use style::computed_values::pointer_events::T as Pe;
            if computed.get_inherited_ui().pointer_events == Pe::BoundingBox {
                let inner = transform.inverse() * point;
                if bounds(dom, style, &Still, el, 0)
                    .is_some_and(|b| inner.x >= b.min_x && inner.x <= b.max_x && inner.y >= b.min_y && inner.y <= b.max_y)
                {
                    found!(el);
                }
            }
            continue;
        }
        if tag == "foreignObject" {
            use style::computed_values::pointer_events::T as Pe;
            let (x0, y0) = (num(dom, el, "x"), num(dom, el, "y"));
            let (w, h) = (attr(dom, el, "width").unwrap_or(0.0), attr(dom, el, "height").unwrap_or(0.0));
            if w > 0.0 && h > 0.0 && p.x >= x0 && p.x < x0 + w && p.y >= y0 && p.y < y0 + h {
                let local = kurbo::Point::new(p.x - x0, p.y - y0);
                if let Some(hit) = hit_foreign_object_children(dom, style, el, local, (w, h), all.as_deref_mut()) {
                    return Some(hit);
                }
                let pe = computed.get_inherited_ui().pointer_events;
                if pe != Pe::None
                    && (computed.get_inherited_box().visibility == style::computed_values::visibility::T::Visible
                        || !matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Visiblefill | Pe::Visiblestroke | Pe::Visible))
                {
                    found!(el);
                }
            }
            continue;
        }
        // The characters of a `<text>` are hit one by one, each under the style of the element that
        // holds it (a `<tspan>` can paint where its `<text>` does not).
        if tag == "text" {
            if let Some(text) = text {
                if let Some(hit) = hit_text(dom, style, &computed, el, p, text, all.as_deref_mut()) {
                    return Some(hit);
                }
                continue;
            }
        }
        // Non-graphics elements such as defs, clipPath and mask do not
        // participate in the viewport's painting order.
        let container = matches!(tag, "g" | "a");
        if container {
            if let Some(hit) = hit_children(dom, style, el, point, transform, depth + 1, text, all.as_deref_mut()) {
                return Some(hit);
            }
        }
        use style::computed_values::pointer_events::T as Pe;
        let pe = computed.get_inherited_ui().pointer_events;
        if pe == Pe::None
            || matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Visiblefill | Pe::Visiblestroke | Pe::Visible)
                && computed.get_inherited_box().visibility != style::computed_values::visibility::T::Visible
        {
            continue;
        }
        let in_bounds = || {
            bounds(dom, style, &Still, el, 0)
                .is_some_and(|b| p.x >= b.min_x && p.x <= b.max_x && p.y >= b.min_y && p.y <= b.max_y)
        };
        if pe == Pe::BoundingBox {
            if in_bounds() {
                found!(el);
            }
            continue;
        }
        if container {
            continue;
        }
        // Transparent paints and zero opacity still paint for pointer-events.
        use style::values::generics::svg::SVGPaintKind;
        let svg = computed.get_inherited_svg();
        let painted = matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Painted);
        let fill =
            !matches!(pe, Pe::Stroke | Pe::Visiblestroke) && (!painted || !matches!(svg.fill.kind, SVGPaintKind::None));
        let stroke =
            !matches!(pe, Pe::Fill | Pe::Visiblefill) && (!painted || !matches!(svg.stroke.kind, SVGPaintKind::None));
        if !fill && !stroke {
            continue;
        }
        if tag == "text" {
            // SVG text hits character cells for both fill and stroke.
            if in_bounds() {
                found!(el);
            }
            continue;
        }
        if let Some(path) = shape_path(dom, el, tag, false, |name| attr(dom, el, name)) {
            if fill
                && tag != "line"
                && fill_hit(&path, p, crate::stylo::serialize(&computed, "fill-rule").as_deref() == Some("evenodd"))
            {
                found!(el);
            }
            if stroke {
                let Some(outline) = stroke_style(&computed, 1.0) else { continue };
                // Non-scaling strokes are constructed in host coordinates.
                use style::values::specified::svg::VectorEffect;
                let (path, stroke_point) =
                    if computed.get_svg().vector_effect.contains(VectorEffect::NON_SCALING_STROKE) {
                        (transform * path, point)
                    } else {
                        (path, p)
                    };
                if path_hit_within(&kurbo::stroke(path.iter(), &outline, &Default::default(), 0.01), stroke_point, false, STROKE_SLACK) {
                    found!(el);
                }
            }
        }
    }
    None
}

/// SVG closes every open contour for fill. The stroke still follows the
/// original open path, including its end caps.
fn fill_hit(path: &kurbo::BezPath, p: kurbo::Point, evenodd: bool) -> bool {
    use kurbo::PathEl;
    let mut previous: Option<&PathEl> = None;
    let mut closed = None;
    for (i, el) in path.elements().iter().enumerate() {
        if matches!(el, PathEl::MoveTo(_)) && previous.is_some_and(|e| !matches!(e, PathEl::ClosePath)) {
            closed.get_or_insert_with(|| kurbo::BezPath::from_vec(path.elements()[..i].to_vec())).close_path();
        }
        if let Some(copy) = &mut closed {
            copy.push(*el);
        }
        previous = Some(el);
    }
    if previous.is_some_and(|e| !matches!(e, PathEl::ClosePath)) {
        closed.get_or_insert_with(|| path.clone()).close_path();
    }
    path_hit(closed.as_ref().unwrap_or(path), p, evenodd)
}

fn path_hit(path: &kurbo::BezPath, p: kurbo::Point, evenodd: bool) -> bool {
    path_hit_within(path, p, evenodd, 1e-6)
}

/// The distance a point may lie outside a stroke's outline and still be on it: the outline is built
/// to within the tolerance `kurbo::stroke` is given (0.01), so a point on the stroke's true edge (a
/// circle's inner edge at an integer radius, WPT `ellipse-hittest`) can be that far off the
/// outline's.
const STROKE_SLACK: f64 = 0.01;

/// [`path_hit`] counting a point within `slack` of the path as on it.
fn path_hit_within(path: &kurbo::BezPath, p: kurbo::Point, evenodd: bool, slack: f64) -> bool {
    use kurbo::{ParamCurveNearest, Shape};
    let bounds = path.bounding_box();
    if p.x < bounds.x0 - slack || p.x > bounds.x1 + slack || p.y < bounds.y0 - slack || p.y > bounds.y1 + slack {
        return false;
    }
    let winding = path.winding(p);
    (if evenodd { winding % 2 != 0 } else { winding != 0 })
        || path.segments().any(|s| s.nearest(p, 0.001).distance_sq < slack * slack)
}

/// Whether `p` (in `el`'s user space) is inside the region its `clip-path: url(#id)` leaves: the union
/// of the fill areas of the shapes of the `<clipPath>` (its `transform`, `clipPathUnits` and the
/// shapes' `transform` and `clip-rule`). A reference to nothing, or to what is no `<clipPath>`, clips
/// nothing: the element is drawn as it is (Chrome). A `clip-path` of the `<clipPath>` or of its
/// shapes, `<use>` and `<text>` shapes are not read.
fn inside_clip_path(dom: &Dom, style: &StyleEngine, el: NodeId, computed: &style::properties::ComputedValues, p: kurbo::Point) -> bool {
    use kurbo::Affine;
    let css = crate::stylo::serialize(computed, "clip-path").unwrap_or_default();
    let Some(id) = css.rfind('#').map(|i| css[i + 1..].trim_end_matches(|c: char| matches!(c, ')' | '"' | '\'')).to_owned()) else {
        return true;
    };
    let Ok(doc) = dom.node_document(el) else { return true };
    let clip = dom
        .get_element_by_id(doc, &id)
        .ok()
        .flatten()
        .filter(|&c| local_name(dom, c).as_deref() == Some("clipPath"));
    let Some(clip) = clip else { return true };
    let mut local = dom
        .get_attribute(clip, "transform")
        .ok()
        .flatten()
        .and_then(parse_transform)
        .map_or(Affine::IDENTITY, Affine::new);
    if dom.get_attribute(clip, "clipPathUnits").ok().flatten().map(str::trim) == Some("objectBoundingBox") {
        // The shapes' coordinates are fractions of the element's bounding box.
        let Some(b) = bounds(dom, style, &Still, el, 0) else { return false };
        let (w, h) = (b.max_x - b.min_x, b.max_y - b.min_y);
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        local = local * Affine::translate((b.min_x, b.min_y)) * Affine::scale_non_uniform(w, h);
    }
    let mut child = dom.last_child(clip).ok().flatten();
    while let Some(c) = child {
        child = dom.prev_sibling(c).ok().flatten();
        let Some(tag) = local_name(dom, c) else { continue };
        if !matches!(tag.as_str(), "rect" | "circle" | "ellipse" | "polygon" | "polyline" | "path") {
            continue;
        }
        let Some(shape_style) = style.stylo_style(dom, c) else { continue };
        if shape_style.get_box().display.is_none() {
            continue;
        }
        let own = dom.get_attribute(c, "transform").ok().flatten().and_then(parse_transform).map_or(Affine::IDENTITY, Affine::new);
        let total = local * own;
        if total.determinant().abs() < 1e-12 {
            continue;
        }
        let q = total.inverse() * p;
        let Some(path) = shape_path(dom, c, &tag, false, |name| attr(dom, c, name)) else { continue };
        if q.x.is_finite() && q.y.is_finite() && fill_hit(&path, q, crate::stylo::serialize(&shape_style, "clip-rule").as_deref() == Some("evenodd")) {
            return true;
        }
    }
    false
}

/// Hit-test HTML descendants inside an SVG `<foreignObject>` in its local coordinate space.
fn hit_foreign_object_children(
    dom: &Dom,
    style: &StyleEngine,
    parent: NodeId,
    p: kurbo::Point,
    size: (f64, f64),
    mut all: Option<&mut Vec<NodeId>>,
) -> Option<NodeId> {
    use style::computed_values::pointer_events::T as Pe;
    let mut child = dom.last_child(parent).ok().flatten();
    while let Some(el) = child {
        child = dom.prev_sibling(el).ok().flatten();
        if dom.element(el).is_err() {
            continue;
        }
        let Some(computed) = style.stylo_style(dom, el) else { continue };
        if computed.get_box().display.is_none() {
            continue;
        }
        let resolve_dim = |sz: &style::values::computed::Size, fallback: f64| match sz {
            style::values::computed::Size::LengthPercentage(lp) => {
                lp.0.to_length().map_or(fallback, |l| l.px() as f64)
            }
            _ => fallback,
        };
        let cw = resolve_dim(&computed.get_position().width, size.0);
        let ch = resolve_dim(&computed.get_position().height, size.1);
        if cw > 0.0 && ch > 0.0 && p.x >= 0.0 && p.x < cw && p.y >= 0.0 && p.y < ch {
            if let Some(hit) = hit_foreign_object_children(dom, style, el, p, (cw, ch), all.as_deref_mut()) {
                return Some(hit);
            }
            let pe = computed.get_inherited_ui().pointer_events;
            if pe != Pe::None
                && (computed.get_inherited_box().visibility == style::computed_values::visibility::T::Visible
                    || !matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Visiblefill | Pe::Visiblestroke | Pe::Visible))
            {
                match all.as_deref_mut() {
                    Some(list) => {
                        if !list.contains(&el) {
                            list.push(el);
                        }
                    }
                    None => return Some(el),
                }
            }
        }
    }
    None
}

/// The element of the `<text>` `el` whose character cell holds `p` (in the text's user space), the
/// topmost (later in document order) first; for `pointer-events: bounding-box` the text itself where
/// `p` is in the box of all its cells.
fn hit_text(
    dom: &Dom,
    style: &StyleEngine,
    computed: &style::properties::ComputedValues,
    el: NodeId,
    p: kurbo::Point,
    text: &TextHit<'_>,
    mut all: Option<&mut Vec<NodeId>>,
) -> Option<NodeId> {
    use style::computed_values::pointer_events::T as Pe;
    let cells = text.source.cells(dom, text.layout, el);
    for cell in cells.iter().rev() {
        // The point in the (unrotated) frame of the character's origin.
        let (dx, dy) = (p.x - cell.origin.0, p.y - cell.origin.1);
        let (sin, cos) = (-cell.rotate).to_radians().sin_cos();
        let (x, y) = (cell.origin.0 + dx * cos - dy * sin, cell.origin.1 + dx * sin + dy * cos);
        let [rx, ry, rw, rh] = cell.rect;
        if x < rx || x > rx + rw || y < ry || y > ry + rh {
            continue;
        }
        if style.stylo_style(dom, cell.owner).is_some_and(|owner| text_cell_hittable(&owner)) {
            match all.as_deref_mut() {
                Some(list) => {
                    if !list.contains(&cell.owner) {
                        list.push(cell.owner);
                    }
                }
                None => return Some(cell.owner),
            }
        }
    }
    if computed.get_inherited_ui().pointer_events == Pe::BoundingBox {
        let mut b: Option<Bounds> = None;
        for cell in &cells {
            let [x, y, w, h] = cell.rect;
            let mut cb = Bounds::point(x, y);
            cb.add(x + w, y + h);
            b = Some(Bounds::union(b, cb));
        }
        if b.is_some_and(|b| p.x >= b.min_x && p.x <= b.max_x && p.y >= b.min_y && p.y <= b.max_y) {
            match all.as_deref_mut() {
                Some(list) => {
                    if !list.contains(&el) {
                        list.push(el);
                    }
                }
                None => return Some(el),
            }
        }
    }
    None
}

/// Whether a character cell is hit under the style of the element holding it: `pointer-events`,
/// `visibility`, and the fill and stroke the value asks to be painted (the same rules as a shape's).
fn text_cell_hittable(computed: &style::properties::ComputedValues) -> bool {
    use style::computed_values::pointer_events::T as Pe;
    use style::values::generics::svg::SVGPaintKind;
    let pe = computed.get_inherited_ui().pointer_events;
    if pe == Pe::None {
        return false;
    }
    if pe == Pe::BoundingBox {
        return true;
    }
    if matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Visiblefill | Pe::Visiblestroke | Pe::Visible)
        && computed.get_inherited_box().visibility != style::computed_values::visibility::T::Visible
    {
        return false;
    }
    let svg = computed.get_inherited_svg();
    let painted = matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Painted);
    let fill = !matches!(pe, Pe::Stroke | Pe::Visiblestroke) && (!painted || !matches!(svg.fill.kind, SVGPaintKind::None));
    let stroke = !matches!(pe, Pe::Fill | Pe::Visiblefill) && (!painted || !matches!(svg.stroke.kind, SVGPaintKind::None));
    fill || stroke
}

/// Whether `el` has an SVG ancestor that never renders (SVG 2 § "Rendered vs. Non-rendered
/// Elements"): descendants of these containers generate no boxes.
pub fn has_non_rendered_svg_ancestor(dom: &Dom, el: NodeId) -> bool {
    let mut current = dom.parent_element(el).ok().flatten();
    let mut hops = 0;
    while let Some(id) = current {
        if let Some(tag) = local_name(dom, id) {
            if matches!(
                tag.as_str(),
                "defs" | "clipPath" | "mask" | "marker" | "pattern" | "symbol"
                    | "linearGradient" | "radialGradient" | "filter" | "title" | "desc" | "metadata"
            ) {
                return true;
            }
        }
        hops += 1;
        if hops > 4096 {
            break;
        }
        current = dom.parent_element(id).ok().flatten();
    }
    false
}

/// The resolved value `getComputedStyle` reports for the `width` or `height` of a `rect`, `image` or
/// `foreignObject` (SVG 2 geometry.html "Sizing"): the used size, `auto` being 0 and a percentage or
/// `calc()` resolved against the nearest viewport. None: the computed value stands.
pub fn resolved_geometry_value(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    name: &str,
    declared: Option<&str>,
) -> Option<String> {
    let tag = local_name(dom, el)?;
    if !matches!(name, "width" | "height") || !matches!(tag.as_str(), "rect" | "image" | "foreignObject") {
        return None;
    }
    if has_non_rendered_svg_ancestor(dom, el) {
        return None;
    }
    let value = declared.map(str::trim).filter(|v| !v.is_empty() && *v != "auto");
    let Some(value) = value else { return Some("0px".to_owned()) };
    let context = length_context(dom, layout, el);
    let (px, percent) = crate::computed::resolve_len(value, &context)?;
    let size = if percent == 0.0 {
        px
    } else {
        let (width, height) = user_viewport(dom, layout, el)?;
        px + percent * if name == "height" { height } else { width } / 100.0
    };
    Some(format!("{}px", crate::computed::fmt_num(size.max(0.0))))
}

/// The SVG elements from `el` up to the outermost one (`el` first): below the first ancestor that
/// is not in the SVG namespace (an HTML parent of an inline `<svg>`, `foreignObject` content).
fn svg_chain(dom: &Dom, el: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut current = Some(el);
    while let Some(id) = current.filter(|&id| local_name(dom, id).is_some()) {
        // `<foreignObject>` creates a CSS layout boundary; an `<svg>` inside it is outermost.
        if !chain.is_empty() && local_name(dom, id).as_deref() == Some("foreignObject") {
            break;
        }
        chain.push(id);
        current = dom.parent_element(id).ok().flatten();
        if chain.len() > 4096 {
            break;
        }
    }
    chain
}

/// `SVGGraphicsElement.getCTM()`: the matrix from `el`'s user space (its own `transform` included)
/// to the coordinate system of the outermost `<svg>`'s viewport: the `transform`s, nested viewports'
/// positions and `viewBox` mappings on the way up. The outermost `<svg>` contributes its `viewBox`
/// only (its `transform` and position are CSS boxes: [`screen_ctm`]). An element outside any `<svg>`
/// has the product of the `transform`s above it.
pub fn ctm(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> [f64; 6] {
    ctm_animated(dom, layout, el, &Still)
}

/// [`ctm`] with the supplemental motion transforms of `animated` applied after each element's `transform`.
pub fn ctm_animated(dom: &Dom, layout: &crate::layout::Layout, el: NodeId, animated: &dyn Animated) -> [f64; 6] {
    let chain = svg_chain(dom, el);
    let outermost = chain.last().copied().filter(|&id| local_name(dom, id).as_deref() == Some("svg"));
    let mut matrix = kurbo::Affine::IDENTITY;
    for &id in &chain {
        let is_svg = local_name(dom, id).as_deref() == Some("svg");
        let is_outermost = Some(id) == outermost;
        let mut local = kurbo::Affine::IDENTITY;
        if is_svg {
            let viewport = if is_outermost {
                layout.content_size(dom, id)
            } else {
                attr(dom, id, "width").zip(attr(dom, id, "height"))
            };
            if let Some(m) = viewport.and_then(|v| view_box_transform(dom, id, v)) {
                local = kurbo::Affine::new(m);
            }
            if !is_outermost {
                local = kurbo::Affine::translate((num(dom, id, "x"), num(dom, id, "y"))) * local;
            }
        }
        if !is_outermost {
            local = placement(dom, layout.style(), animated, id).map_or(kurbo::Affine::IDENTITY, kurbo::Affine::new) * local;
        }
        matrix = local * matrix;
    }
    matrix.as_coeffs()
}

/// The matrix from the content box of the outermost `<svg>` to the client (viewport) coordinates: its
/// border box's quad, which carries the CSS transforms of it and of its containing blocks, then the
/// border and padding. None when it has no box.
fn svg_content_to_client(dom: &Dom, layout: &crate::layout::Layout, svg: NodeId) -> Option<[f64; 6]> {
    let (ox, oy) = layout.content_offset(dom, svg)?;
    if let Some(q) = layout.box_quads(dom, svg).filter(|q| q.width > 0.0 && q.height > 0.0) {
        let b = q.border;
        let (a, bb) = ((b[2] - b[0]) / q.width, (b[3] - b[1]) / q.width);
        let (c, d) = ((b[6] - b[0]) / q.height, (b[7] - b[1]) / q.height);
        return Some([a, bb, c, d, b[0] + a * ox + c * oy, b[1] + bb * ox + d * oy]);
    }
    let rect = layout.bounding_client_rect(dom, svg);
    Some([1.0, 0.0, 0.0, 1.0, rect.x + ox, rect.y + oy])
}

/// `SVGGraphicsElement.getScreenCTM()`: [`ctm`] followed by the outermost `<svg>`'s content box in the
/// viewport (its position and the CSS transforms on it and its ancestors).
pub fn screen_ctm(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> [f64; 6] {
    screen_ctm_animated(dom, layout, el, &Still)
}

/// [`screen_ctm`] over [`ctm_animated`].
pub fn screen_ctm_animated(dom: &Dom, layout: &crate::layout::Layout, el: NodeId, animated: &dyn Animated) -> [f64; 6] {
    let inner = ctm_animated(dom, layout, el, animated);
    let outermost = svg_chain(dom, el).last().copied().filter(|&id| local_name(dom, id).as_deref() == Some("svg"));
    match outermost.and_then(|svg| svg_content_to_client(dom, layout, svg)) {
        Some(outer) => multiply(outer, inner),
        None => inner,
    }
}

/// The `stroke-*` properties of `computed` as a kurbo stroke; `dash_scale` converts `pathLength`
/// units to user units. None when the stroke is not wider than zero.
fn stroke_style(computed: &style::properties::ComputedValues, dash_scale: f64) -> Option<kurbo::Stroke> {
    use kurbo::{Cap, Join, Stroke};
    let property = |name: &str| crate::stylo::serialize(computed, name).unwrap_or_default();
    let length = |s: &str| s.trim_end_matches("px").parse::<f64>().ok();
    let width = length(&property("stroke-width")).unwrap_or(1.);
    if width <= 0. {
        return None;
    }
    let cap = match property("stroke-linecap").as_str() {
        "square" => Cap::Square,
        "round" => Cap::Round,
        _ => Cap::Butt,
    };
    let join = match property("stroke-linejoin").as_str() {
        "bevel" => Join::Bevel,
        "round" => Join::Round,
        _ => Join::Miter,
    };
    let mut outline = Stroke::new(width)
        .with_caps(cap)
        .with_join(join)
        .with_miter_limit(length(&property("stroke-miterlimit")).unwrap_or(4.));
    let dashes = property("stroke-dasharray");
    let dashes: Vec<f64> = dashes.split([',', ' ']).filter_map(length).map(|d| d * dash_scale).collect();
    if dashes.iter().any(|&n| n > 0.) {
        outline = outline.with_dashes(length(&property("stroke-dashoffset")).unwrap_or(0.) * dash_scale, dashes);
    }
    Some(outline)
}

/// User units per `pathLength` unit of `path` (1 without a positive `pathLength`).
fn path_length_scale(dom: &Dom, el: NodeId, path: &kurbo::BezPath) -> f64 {
    use kurbo::ParamCurveArclen;
    let Some(declared) = attr(dom, el, "pathLength").filter(|n| *n > 0.0) else { return 1.0 };
    let total: f64 = path.segments().map(|segment| segment.arclen(1e-3)).sum();
    if total > 0.0 { total / declared } else { 1.0 }
}

fn affine_of(dom: &Dom, el: NodeId) -> kurbo::Affine {
    dom.get_attribute(el, "transform").ok().flatten().and_then(parse_transform).map_or(kurbo::Affine::IDENTITY, kurbo::Affine::new)
}

/// The `transform`s of `el` and its SVG ancestors, up to the outermost: the matrix to the
/// outermost `svg`'s user space (no `viewBox`), what `vector-effect: non-scaling-stroke` measures in.
fn user_to_host(dom: &Dom, el: NodeId) -> kurbo::Affine {
    let mut matrix = kurbo::Affine::IDENTITY;
    let mut current = Some(el);
    while let Some(id) = current {
        if local_name(dom, id).is_none() {
            break;
        }
        matrix = affine_of(dom, id) * matrix;
        current = dom.parent_element(id).ok().flatten();
    }
    matrix
}

/// `SVGGeometryElement.isPointInFill`: (`x`, `y`) in the element's user space against the shape's
/// fill region (`fill-rule` decides; `pointer-events` and `visibility` do not apply).
pub fn is_point_in_fill(dom: &Dom, layout: &crate::layout::Layout, el: NodeId, x: f64, y: f64) -> bool {
    // A line encloses no area.
    if local_name(dom, el).as_deref() == Some("line") {
        return false;
    }
    let Some(path) = metric_path(dom, layout, el) else { return false };
    let evenodd = layout.style().stylo_style(dom, el)
        .is_some_and(|computed| crate::stylo::serialize(&computed, "fill-rule").as_deref() == Some("evenodd"));
    fill_hit(&path, kurbo::Point::new(x, y), evenodd)
}

/// `SVGGeometryElement.isPointInStroke`: (`x`, `y`) in the element's user space against the shape's
/// stroke outline (width, caps, joins, miter limit, dashes, `pathLength` and `non-scaling-stroke`).
pub fn is_point_in_stroke(dom: &Dom, layout: &crate::layout::Layout, el: NodeId, x: f64, y: f64) -> bool {
    let Some(path) = metric_path(dom, layout, el) else { return false };
    let Some(computed) = layout.style().stylo_style(dom, el) else { return false };
    let Some(outline) = stroke_style(&computed, path_length_scale(dom, el, &path)) else { return false };
    let point = kurbo::Point::new(x, y);
    use style::values::specified::svg::VectorEffect;
    let (path, point) = if computed.get_svg().vector_effect.contains(VectorEffect::NON_SCALING_STROKE) {
        let host = user_to_host(dom, el);
        (host * path, host * point)
    } else {
        (path, point)
    };
    path_hit(&kurbo::stroke(path.iter(), &outline, &Default::default(), 0.01), point, false)
}

/// Whether the filled or stroked region `path` has a point in `rect`: a corner of the rectangle
/// inside it, or its outline through the rectangle.
fn region_hits_rect(path: &kurbo::BezPath, rect: kurbo::Rect, evenodd: bool) -> bool {
    use kurbo::{PathEl, Point};
    for (x, y) in [(rect.x0, rect.y0), (rect.x1, rect.y0), (rect.x0, rect.y1), (rect.x1, rect.y1)] {
        if path_hit(path, Point::new(x, y), evenodd) {
            return true;
        }
    }
    let (mut hit, mut last, mut start) = (false, Point::ZERO, Point::ZERO);
    kurbo::flatten(path.iter(), 0.05, |el| match el {
        PathEl::MoveTo(p) => {
            start = p;
            last = p;
        }
        PathEl::LineTo(p) => {
            hit |= segment_hits_rect(last, p, rect);
            last = p;
        }
        PathEl::ClosePath => {
            hit |= segment_hits_rect(last, start, rect);
            last = start;
        }
        _ => {}
    });
    hit
}

/// Liang-Barsky: whether the segment `a`-`b` has a point in `r`.
fn segment_hits_rect(a: kurbo::Point, b: kurbo::Point, r: kurbo::Rect) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [(-dx, a.x - r.x0), (dx, r.x1 - a.x), (-dy, a.y - r.y0), (dy, r.y1 - a.y)] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
            continue;
        }
        let t = q / p;
        if p < 0.0 {
            if t > t1 {
                return false;
            }
            t0 = t0.max(t);
        } else {
            if t < t0 {
                return false;
            }
            t1 = t1.min(t);
        }
    }
    true
}

/// Closes every contour of `path` (the region SVG fills).
fn closed_contours(path: &kurbo::BezPath) -> kurbo::BezPath {
    use kurbo::PathEl;
    let mut out = kurbo::BezPath::new();
    let mut open = false;
    for el in path.elements() {
        if matches!(el, PathEl::MoveTo(_)) && open {
            out.close_path();
        }
        open = !matches!(el, PathEl::ClosePath);
        out.push(*el);
    }
    if open {
        out.close_path();
    }
    out
}

/// `getIntersectionList` / `getEnclosureList` of `svg` (`rect` in its user space, its own `viewBox`
/// and nested viewports not applied): the rendered graphics elements below `reference` (default `svg`)
/// whose painted geometry, in document order, intersects `rect` (or lies inside it, `enclosure`).
pub fn intersection_list(
    dom: &Dom,
    layout: &crate::layout::Layout,
    svg: NodeId,
    reference: Option<NodeId>,
    rect: Rect,
    enclosure: bool,
) -> Vec<NodeId> {
    let query = kurbo::Rect::new(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height).abs();
    let mut found = Vec::new();
    let root = reference.unwrap_or(svg);
    let mut emit = |id: NodeId| found.push(id);
    if root == svg {
        for child in dom.element_children(svg).into_iter().flatten() {
            visit_graphics(dom, layout, child, query, enclosure, kurbo::Affine::IDENTITY, 0, &mut emit);
        }
    } else {
        // The reference's ancestors below `svg` place it in `svg`'s user space.
        let mut to_svg = kurbo::Affine::IDENTITY;
        let mut ancestor = dom.parent_element(root).ok().flatten();
        while let Some(id) = ancestor.filter(|&id| id != svg) {
            to_svg = affine_of(dom, id) * to_svg;
            ancestor = dom.parent_element(id).ok().flatten();
        }
        visit_graphics(dom, layout, root, query, enclosure, to_svg, 0, &mut emit);
    }
    found
}

/// `checkIntersection` / `checkEnclosure`: whether `el` (when a graphics element) or every
/// rendered graphics element below `el` (when a container, with at least one) matches `rect`.
pub fn check_intersection(
    dom: &Dom,
    layout: &crate::layout::Layout,
    svg: NodeId,
    el: NodeId,
    rect: Rect,
    enclosure: bool,
) -> bool {
    let query = kurbo::Rect::new(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height).abs();
    let mut to_svg = kurbo::Affine::IDENTITY;
    let mut ancestor = dom.parent_element(el).ok().flatten();
    while let Some(id) = ancestor.filter(|&id| id != svg) {
        to_svg = affine_of(dom, id) * to_svg;
        ancestor = dom.parent_element(id).ok().flatten();
    }
    let mut seen = false;
    let mut all_match = true;
    check_graphics_all(dom, layout, el, query, enclosure, to_svg, 0, &mut seen, &mut all_match);
    seen && all_match
}

#[allow(clippy::too_many_arguments)]
fn check_graphics_all(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    query: kurbo::Rect,
    enclosure: bool,
    to_svg: kurbo::Affine,
    depth: u8,
    seen: &mut bool,
    all_match: &mut bool,
) {
    if depth > 32 || !*all_match {
        return;
    }
    let Some(tag) = local_name(dom, el) else { return };
    if matches!(
        tag.as_str(),
        "defs" | "clipPath" | "mask" | "marker" | "pattern" | "symbol" | "linearGradient" | "radialGradient"
            | "filter" | "style" | "script" | "title" | "desc" | "metadata"
    ) || layout.style().has_display_none(dom, el)
    {
        return;
    }
    let mut matrix = to_svg * affine_of(dom, el);
    match tag.as_str() {
        "g" | "a" | "switch" | "svg" => {
            if tag == "svg" {
                matrix = matrix * kurbo::Affine::translate((num(dom, el, "x"), num(dom, el, "y")));
            }
            for child in dom.element_children(el).into_iter().flatten() {
                check_graphics_all(dom, layout, child, query, enclosure, matrix, depth + 1, seen, all_match);
            }
        }
        "use" => {
            let xlink = dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten();
            let href = dom.get_attribute(el, "href").ok().flatten().or(xlink);
            let target = href.and_then(|h| h.strip_prefix('#')).and_then(|id| {
                let doc = dom.node_document(el).ok()?;
                dom.get_element_by_id(doc, id).ok().flatten()
            });
            let Some(target) = target else { return };
            let placed = matrix * kurbo::Affine::translate((num(dom, el, "x"), num(dom, el, "y")));
            let mut any = false;
            visit_graphics(dom, layout, target, query, enclosure, placed, depth + 1, &mut |_| any = true);
            *seen = true;
            if !any {
                *all_match = false;
            }
        }
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" | "text" | "image" | "foreignObject" => {
            *seen = true;
            if !leaf_matches(dom, layout, el, &tag, query, enclosure, matrix) {
                *all_match = false;
            }
        }
        _ => {}
    }
}

/// Reports `el` when it is a graphics element that matches, or the matching ones below a container.
/// `to_svg` maps the user space of `el`'s parent to the query's.
#[allow(clippy::too_many_arguments)]
fn visit_graphics(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    query: kurbo::Rect,
    enclosure: bool,
    to_svg: kurbo::Affine,
    depth: u8,
    emit: &mut dyn FnMut(NodeId),
) {
    if depth > 32 {
        return;
    }
    let Some(tag) = local_name(dom, el) else { return };
    if matches!(
        tag.as_str(),
        "defs" | "clipPath" | "mask" | "marker" | "pattern" | "symbol" | "linearGradient" | "radialGradient"
            | "filter" | "style" | "script" | "title" | "desc" | "metadata"
    ) || layout.style().has_display_none(dom, el)
    {
        return;
    }
    let mut matrix = to_svg * affine_of(dom, el);
    match tag.as_str() {
        "g" | "a" | "switch" | "svg" => {
            if tag == "svg" {
                matrix = matrix * kurbo::Affine::translate((num(dom, el, "x"), num(dom, el, "y")));
            }
            for child in dom.element_children(el).into_iter().flatten() {
                visit_graphics(dom, layout, child, query, enclosure, matrix, depth + 1, emit);
            }
        }
        "use" => {
            let xlink = dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten();
            let href = dom.get_attribute(el, "href").ok().flatten().or(xlink);
            let target = href.and_then(|h| h.strip_prefix('#')).and_then(|id| {
                let doc = dom.node_document(el).ok()?;
                dom.get_element_by_id(doc, id).ok().flatten()
            });
            let Some(target) = target else { return };
            let placed = matrix * kurbo::Affine::translate((num(dom, el, "x"), num(dom, el, "y")));
            let mut any = false;
            // The reference's own `transform` applies inside the instance, below the use's.
            visit_graphics(dom, layout, target, query, enclosure, placed, depth + 1, &mut |_| any = true);
            if any {
                emit(el);
            }
        }
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" | "text" | "image" | "foreignObject" => {
            if leaf_matches(dom, layout, el, &tag, query, enclosure, matrix) {
                emit(el);
            }
        }
        _ => {}
    }
}

/// The user-space box of the `clipPath` that `el`'s `clip-path` names (the union of its
/// children's boxes), None without one (or without any shape in it).
fn clip_box(dom: &Dom, style: &StyleEngine, el: NodeId) -> Option<Bounds> {
    let clip = resolve_clip_path_node(dom, style, el)?;
    let mut union: Option<Bounds> = None;
    for child in dom.element_children(clip).ok()? {
        let Some(b) = bounds(dom, style, &Still, child, 0) else { continue };
        let b = match dom.get_attribute(child, "transform").ok().flatten().and_then(parse_transform) {
            Some(m) => transform_bounds(m, b),
            None => b,
        };
        union = Some(Bounds::union(union, b));
    }
    union
}

fn use_bbox_with_options(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    animated: &dyn Animated,
    options: BBoxOptions,
) -> Option<Bounds> {
    let style = layout.style();
    let (x, y) = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
    let shadow_target = dom
        .shadow_root(el)
        .ok()
        .flatten()
        .and_then(|shadow| dom.element_children(shadow).ok()?.into_iter().next());
    let target = shadow_target.or_else(|| {
        let xlink = dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten();
        let href = dom.get_attribute(el, "href").ok().flatten().or(xlink);
        href.and_then(|h| h.trim().strip_prefix('#')).and_then(|id| {
            let root = dom.root_node(el, false).ok()?;
            dom.get_element_by_id(root, id).ok().flatten()
        })
    });
    if let Some(target) = target.filter(|&t| t != el) {
        let mut tb = bounds(dom, style, animated, target, 1)?;
        let mut acc: Option<Bounds> = if options.fill || options.markers { Some(tb) } else { None };
        if options.stroke {
            if let Some(sb) = stroke_bounds(dom, layout, target) {
                acc = Some(Bounds::union(acc, sb));
            } else if acc.is_none() {
                acc = Some(tb);
            }
        }
        if options.markers {
            if let Some(mb) = marker_bounds(dom, layout, target) {
                acc = Some(Bounds::union(acc, mb));
            }
        }
        let mut out = acc?;
        if let Some(m) = dom.get_attribute(target, "transform").ok().flatten().and_then(parse_transform) {
            out = transform_bounds(m, out);
            tb = transform_bounds(m, tb);
        }
        let _ = tb;
        return Some(Bounds { min_x: out.min_x + x, min_y: out.min_y + y, max_x: out.max_x + x, max_y: out.max_y + y });
    }
    bounds(dom, style, animated, el, 0)
}

fn stroke_bounds(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Option<Bounds> {
    use kurbo::{Cap, PathEl, Shape};
    let path = metric_path(dom, layout, el)?;
    let computed = layout.style().stylo_style(dom, el)?;
    let paint = &computed.get_inherited_svg().stroke.kind;
    if matches!(paint, style::values::generics::svg::SVGPaintKind::None) {
        return None;
    }
    let outline = stroke_style(&computed, path_length_scale(dom, el, &path))?;
    let stroked = kurbo::stroke(path.iter(), &outline, &Default::default(), 0.05);
    let r = stroked.bounding_box();
    let mut out = (!stroked.elements().is_empty()
        && !(r.is_zero_area() && r.x0 == 0.0 && r.y0 == 0.0 && r.x1 == 0.0 && r.y1 == 0.0 && path.elements().len() <= 1))
    .then_some(Bounds { min_x: r.x0, min_y: r.y0, max_x: r.x1, max_y: r.y1 });
    // SVG 2: a zero-length draw subpath with non-butt linecap renders a cap of diameter `stroke-width`.
    if !matches!(outline.start_cap, Cap::Butt) || !matches!(outline.end_cap, Cap::Butt) {
        let half = outline.width / 2.0;
        let mut sub_start = None;
        let mut cur = None;
        let mut has_draw = false;
        let mut all_same = true;
        let flush_sub = |out: &mut Option<Bounds>, has_draw: bool, all_same: bool, pt: Option<kurbo::Point>| {
            if has_draw && all_same {
                if let Some(p) = pt {
                    let mut b = Bounds::point(p.x - half, p.y - half);
                    b.add(p.x + half, p.y + half);
                    *out = Some(Bounds::union(*out, b));
                }
            }
        };
        for seg in path.elements() {
            match *seg {
                PathEl::MoveTo(p) => {
                    flush_sub(&mut out, has_draw, all_same, sub_start);
                    sub_start = Some(p);
                    cur = Some(p);
                    has_draw = false;
                    all_same = true;
                }
                PathEl::LineTo(p) | PathEl::QuadTo(_, p) | PathEl::CurveTo(_, _, p) => {
                    has_draw = true;
                    if cur.is_some_and(|c| (c.x - p.x).abs() > 1e-9 || (c.y - p.y).abs() > 1e-9) {
                        all_same = false;
                    }
                    cur = Some(p);
                }
                PathEl::ClosePath => {
                    if let (Some(c), Some(s)) = (cur, sub_start) {
                        has_draw = true;
                        if (c.x - s.x).abs() > 1e-9 || (c.y - s.y).abs() > 1e-9 {
                            all_same = false;
                        }
                        cur = Some(s);
                    }
                }
            }
        }
        flush_sub(&mut out, has_draw, all_same, sub_start);
    }
    out
}

fn resolve_url_fragment_id(dom: &Dom, style: &StyleEngine, el: NodeId, prop: &str) -> Option<(bool, Option<NodeId>)> {
    let raw = style
        .used_value(dom, el, prop)
        .filter(|v| !v.trim().is_empty() && v.trim() != "none")
        .or_else(|| dom.get_attribute(el, prop).ok().flatten().filter(|v| !v.trim().is_empty() && v.trim() != "none").map(str::to_owned))?;
    let Some(start) = raw.find('#') else { return Some((true, None)) };
    let id = &raw[start + 1..];
    let end = id.find(['"', '\'', ')']).unwrap_or(id.len());
    let doc = dom.node_document(el).ok()?;
    Some((true, dom.get_element_by_id(doc, &id[..end]).ok().flatten()))
}

fn resolve_clip_path_node(dom: &Dom, style: &StyleEngine, el: NodeId) -> Option<NodeId> {
    let (_, target) = resolve_url_fragment_id(dom, style, el, "clip-path")?;
    target.filter(|&c| local_name(dom, c).as_deref() == Some("clipPath"))
}

fn marker_bounds(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Option<Bounds> {
    let style = layout.style();
    let path = metric_path(dom, layout, el)?;
    let vertices = path_vertices(&path);
    if vertices.is_empty() {
        return None;
    }
    let marker_for = |prop: &str| {
        let (_, node) = resolve_url_fragment_id(dom, style, el, prop)?;
        node.filter(|&n| local_name(dom, n).as_deref() == Some("marker"))
    };
    let start_m = marker_for("marker-start");
    let mid_m = marker_for("marker-mid");
    let end_m = marker_for("marker-end");
    if start_m.is_none() && mid_m.is_none() && end_m.is_none() {
        return None;
    }
    let stroke_w = style
        .stylo_style(dom, el)
        .and_then(|c| crate::stylo::serialize(&c, "stroke-width"))
        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
        .unwrap_or(1.0);
    let mut out: Option<Bounds> = None;
    for (i, &(vx, vy)) in vertices.iter().enumerate() {
        let marker = if i == 0 {
            start_m
        } else if i + 1 == vertices.len() {
            end_m
        } else {
            mid_m
        };
        let Some(m) = marker else { continue };
        let Some(mb) = single_marker_bounds(dom, style, m, stroke_w, vx, vy) else { continue };
        out = Some(Bounds::union(out, mb));
    }
    out
}

fn path_vertices(path: &kurbo::BezPath) -> Vec<(f64, f64)> {
    use kurbo::PathEl;
    let mut pts = Vec::new();
    let mut start = None;
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                start = Some((p.x, p.y));
                pts.push((p.x, p.y));
            }
            PathEl::LineTo(p) => pts.push((p.x, p.y)),
            PathEl::QuadTo(_, p) => pts.push((p.x, p.y)),
            PathEl::CurveTo(_, _, p) => pts.push((p.x, p.y)),
            PathEl::ClosePath => {
                if let Some(s) = start {
                    pts.push(s);
                }
            }
        }
    }
    pts
}

fn single_marker_bounds(
    dom: &Dom,
    style: &StyleEngine,
    marker: NodeId,
    stroke_w: f64,
    vx: f64,
    vy: f64,
) -> Option<Bounds> {
    let mut children: Option<Bounds> = None;
    for c in dom.element_children(marker).ok()? {
        if style.has_display_none(dom, c) {
            continue;
        }
        let Some(mut cb) = bounds(dom, style, &Still, c, 0) else { continue };
        if let Some(m) = placement(dom, style, &Still, c) {
            cb = transform_bounds(m, cb);
        }
        children = Some(Bounds::union(children, cb));
    }
    let cb = children?;
    let unit_scale = if dom.get_attribute(marker, "markerUnits").ok().flatten().is_some_and(|u| u.trim() == "userSpaceOnUse") {
        1.0
    } else {
        stroke_w
    };
    let mw = attr(dom, marker, "markerWidth").unwrap_or(3.0) * unit_scale;
    let mh = attr(dom, marker, "markerHeight").unwrap_or(3.0) * unit_scale;
    if mw <= 0.0 || mh <= 0.0 {
        return None;
    }
    let vb = view_box_transform(dom, marker, (mw, mh)).unwrap_or([unit_scale, 0.0, 0.0, unit_scale, 0.0, 0.0]);
    let ref_x = attr(dom, marker, "refX").unwrap_or(0.0);
    let ref_y = attr(dom, marker, "refY").unwrap_or(0.0);
    let mapped_ref_x = vb[0] * ref_x + vb[2] * ref_y + vb[4];
    let mapped_ref_y = vb[1] * ref_x + vb[3] * ref_y + vb[5];
    let m = [vb[0], vb[1], vb[2], vb[3], vb[4] - mapped_ref_x + vx, vb[5] - mapped_ref_y + vy];
    Some(transform_bounds(m, cb))
}

fn apply_clips_depth(
    dom: &Dom,
    style: &StyleEngine,
    el: NodeId,
    mut acc: Bounds,
    fill_b: Bounds,
    use_shift: (f64, f64),
    depth: u8,
) -> Option<Bounds> {
    if depth > 16 {
        return Some(acc);
    }
    // CSS `clip: rect(top, right, bottom, left)` (relative to element geometry origin).
    let clip_css = style
        .used_value(dom, el, "clip")
        .filter(|v| v.contains("rect("))
        .or_else(|| dom.get_attribute(el, "clip").ok().flatten().filter(|v| v.contains("rect(")).map(str::to_owned));
    if let Some(raw) = clip_css {
        if let Some(inner) = raw.find("rect(").and_then(|s| raw[s + 5..].split(')').next()) {
            let parts: Vec<&str> = inner.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|s| !s.is_empty()).collect();
            if parts.len() == 4 {
                let parse_edge = |s: &str| s.trim_end_matches("px").parse::<f64>().ok();
                let (ox, oy) = (fill_b.min_x, fill_b.min_y);
                let top = if parts[0] == "auto" { acc.min_y } else { oy + parse_edge(parts[0]).unwrap_or(0.0) };
                let right = if parts[1] == "auto" { acc.max_x } else { ox + parse_edge(parts[1]).unwrap_or(0.0) };
                let bottom = if parts[2] == "auto" { acc.max_y } else { oy + parse_edge(parts[2]).unwrap_or(0.0) };
                let left = if parts[3] == "auto" { acc.min_x } else { ox + parse_edge(parts[3]).unwrap_or(0.0) };
                acc = intersect_bounds(acc, Bounds { min_x: left, min_y: top, max_x: right, max_y: bottom })?;
            }
        }
    }
    // SVG `clip-path`.
    if let Some((has_ref, target)) = resolve_url_fragment_id(dom, style, el, "clip-path") {
        if !has_ref {
            return Some(acc);
        }
        let Some(clip) = target.filter(|&c| local_name(dom, c).as_deref() == Some("clipPath")) else {
            return None;
        };
        let mut union: Option<Bounds> = None;
        for child in dom.element_children(clip).ok()? {
            if style.has_display_none(dom, child) {
                continue;
            }
            let Some(raw_cb) = bounds(dom, style, &Still, child, 0) else { continue };
            let child_shift = if local_name(dom, child).as_deref() == Some("use") {
                (num(dom, child, "x"), num(dom, child, "y"))
            } else {
                (0.0, 0.0)
            };
            let Some(mut cb) = apply_clips_depth(dom, style, child, raw_cb, raw_cb, child_shift, depth + 1) else {
                continue;
            };
            if let Some(m) = dom.get_attribute(child, "transform").ok().flatten().and_then(parse_transform) {
                cb = transform_bounds(m, cb);
            }
            union = Some(Bounds::union(union, cb));
        }
        let mut cb = union?;
        cb = apply_clips_depth(dom, style, clip, cb, cb, (0.0, 0.0), depth + 1)?;
        let obj_bbox = dom
            .get_attribute(clip, "clipPathUnits")
            .ok()
            .flatten()
            .is_some_and(|u| u.trim() == "objectBoundingBox");
        if obj_bbox {
            let (fw, fh) = (fill_b.max_x - fill_b.min_x, fill_b.max_y - fill_b.min_y);
            cb = Bounds {
                min_x: fill_b.min_x + cb.min_x * fw,
                min_y: fill_b.min_y + cb.min_y * fh,
                max_x: fill_b.min_x + cb.max_x * fw,
                max_y: fill_b.min_y + cb.max_y * fh,
            };
        } else {
            cb = Bounds {
                min_x: cb.min_x + use_shift.0,
                min_y: cb.min_y + use_shift.1,
                max_x: cb.max_x + use_shift.0,
                max_y: cb.max_y + use_shift.1,
            };
        }
        acc = intersect_bounds(acc, cb)?;
    }
    Some(acc)
}

fn apply_clips(
    dom: &Dom,
    style: &StyleEngine,
    el: NodeId,
    acc: Bounds,
    fill_b: Bounds,
    use_shift: (f64, f64),
) -> Option<Bounds> {
    apply_clips_depth(dom, style, el, acc, fill_b, use_shift, 0)
}

fn intersect_bounds(a: Bounds, b: Bounds) -> Option<Bounds> {
    let min_x = a.min_x.max(b.min_x);
    let min_y = a.min_y.max(b.min_y);
    let max_x = a.max_x.min(b.max_x);
    let max_y = a.max_y.min(b.max_y);
    (max_x >= min_x && max_y >= min_y).then_some(Bounds { min_x, min_y, max_x, max_y })
}

fn leaf_matches(
    dom: &Dom,
    layout: &crate::layout::Layout,
    el: NodeId,
    tag: &str,
    query: kurbo::Rect,
    enclosure: bool,
    to_svg: kurbo::Affine,
) -> bool {
    use kurbo::Shape;
    use style::computed_values::pointer_events::T as Pe;
    use style::values::generics::svg::SVGPaintKind;
    let Some(computed) = layout.style().stylo_style(dom, el) else { return false };
    let pe = computed.get_inherited_ui().pointer_events;
    if pe == Pe::None
        || matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Visiblefill | Pe::Visiblestroke | Pe::Visible)
            && computed.get_inherited_box().visibility != style::computed_values::visibility::T::Visible
    {
        return false;
    }
    // The clip path's box limits the part of the element that counts.
    let mut query = query;
    let clipped = clip_box(dom, layout.style(), el).map(|b| {
        let b = transform_bounds(to_svg.as_coeffs(), b);
        kurbo::Rect::new(b.min_x, b.min_y, b.max_x, b.max_y)
    });
    if let Some(clip) = clipped {
        if !enclosure {
            if query.x0 > clip.x1 || clip.x0 > query.x1 || query.y0 > clip.y1 || clip.y0 > query.y1 {
                return false;
            }
            query = query.intersect(clip);
        }
    }
    let svg_paint = computed.get_inherited_svg();
    let painted = matches!(pe, Pe::Auto | Pe::Visiblepainted | Pe::Painted);
    let fill = !matches!(pe, Pe::Stroke | Pe::Visiblestroke) && (!painted || !matches!(svg_paint.fill.kind, SVGPaintKind::None));
    let stroke = !matches!(pe, Pe::Fill | Pe::Visiblefill) && (!painted || !matches!(svg_paint.stroke.kind, SVGPaintKind::None));
    if matches!(tag, "text" | "image" | "foreignObject") {
        let Some(b) = bounds(dom, layout.style(), &Still, el, 0) else { return false };
        let b = transform_bounds(to_svg.as_coeffs(), b);
        let r = kurbo::Rect::new(b.min_x, b.min_y, b.max_x, b.max_y);
        return if enclosure {
            r.x0 >= query.x0 && r.y0 >= query.y0 && r.x1 <= query.x1 && r.y1 <= query.y1
        } else {
            r.x0 <= query.x1 && r.x1 >= query.x0 && r.y0 <= query.y1 && r.y1 >= query.y0
        };
    }
    let Some(path) = metric_path(dom, layout, el) else { return false };
    let evenodd = crate::stylo::serialize(&computed, "fill-rule").as_deref() == Some("evenodd");
    let mut regions: Vec<(kurbo::BezPath, bool)> = Vec::new();
    if fill && tag != "line" {
        regions.push((to_svg * closed_contours(&path), evenodd));
    }
    if stroke {
        if let Some(outline) = stroke_style(&computed, path_length_scale(dom, el, &path)) {
            use style::values::specified::svg::VectorEffect;
            let region = if computed.get_svg().vector_effect.contains(VectorEffect::NON_SCALING_STROKE) {
                kurbo::stroke((to_svg * path.clone()).iter(), &outline, &Default::default(), 0.01)
            } else {
                to_svg * kurbo::stroke(path.iter(), &outline, &Default::default(), 0.01)
            };
            regions.push((region, false));
        }
    }
    if enclosure {
        // Everything the element paints lies inside the rectangle (the clip box narrows nothing).
        let inside = |b: kurbo::Rect| b.x0 >= query.x0 && b.y0 >= query.y0 && b.x1 <= query.x1 && b.y1 <= query.y1;
        return !regions.is_empty() && regions.iter().all(|(region, _)| inside(region.bounding_box()));
    }
    regions.iter().any(|(region, evenodd)| region_hits_rect(region, query, *evenodd))
}

/// Path metrics use the element's equivalent path in local user coordinates.
/// Author calibration via pathLength affects rendering, not these DOM APIs.
pub fn total_length(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> f64 {
    use kurbo::ParamCurveArclen;
    metric_path(dom, layout, el).map_or(0.0, |path| {
        path.segments().fold(0.0, |total, segment| total + segment.arclen(1e-5))
    })
}

pub fn point_at_length(dom: &Dom, layout: &crate::layout::Layout, el: NodeId, distance: f64) -> Option<kurbo::Point> {
    use kurbo::{ParamCurve, ParamCurveArclen, PathEl};
    let path = metric_path(dom, layout, el)?;
    let PathEl::MoveTo(mut endpoint) = *path.elements().first()? else { return None };
    if distance <= 0.0 {
        return Some(endpoint);
    }
    let mut remaining = distance;
    for segment in path.segments() {
        let length = segment.arclen(1e-5);
        if remaining < length {
            return Some(segment.eval(segment.inv_arclen(remaining, 1e-5)));
        }
        endpoint = segment.end();
        if remaining == length {
            break;
        }
        remaining -= length;
    }
    Some(endpoint)
}

/// The path of an `<animateMotion>` (its `path` attribute, or the shape an `<mpath>` names): the
/// position and direction `distance` along it (SVG 2, "animateMotion": "the point which is t/dur
/// distance along the motion path"), and the end points `calcMode="discrete"` steps through.
pub struct MotionPath {
    path: kurbo::BezPath,
    length: f64,
    /// The `moveto` points and the end of every segment (a `closepath` ends at the start of its subpath).
    points: Vec<(f64, f64)>,
}

/// Extracts the path data string from an inline `style` declaration `d: path("...")` / `d: path('...')`.
fn extract_css_d_path(style: &str) -> Option<String> {
    for decl in style.split(';') {
        let Some((name, val)) = decl.split_once(':') else { continue };
        if !name.trim().eq_ignore_ascii_case("d") {
            continue;
        }
        let val = val.trim();
        let rest = val
            .strip_prefix("path(")
            .or_else(|| val.get(..5).filter(|p| p.eq_ignore_ascii_case("path(")).map(|_| &val[5..]))?;
        let inner = rest.trim().strip_suffix(')')?.trim();
        let (q, body) = if let Some(b) = inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            ('"', b)
        } else if let Some(b) = inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            ('\'', b)
        } else {
            return None;
        };
        let _ = q;
        return Some(body.replace("\\\"", "\"").replace("\\'", "'").replace("\\\\", "\\"));
    }
    None
}

impl MotionPath {
    /// The path of path data `data`; None when it has no `moveto` (an error: the animation has no effect).
    pub fn parse(data: &str) -> Option<MotionPath> {
        MotionPath::from_path(parse_shape_path(data))
    }

    /// The path of the shape `el` (`path`'s CSS `d` or `d` attribute, else the equivalent path of a basic shape).
    pub fn of_element(dom: &Dom, el: NodeId) -> Option<MotionPath> {
        let tag = local_name(dom, el)?;
        if tag == "path" {
            if let Some(style) = dom.get_attribute(el, "style").ok().flatten() {
                if let Some(d) = extract_css_d_path(style) {
                    return MotionPath::parse(&d);
                }
            }
            return MotionPath::parse(dom.get_attribute(el, "d").ok().flatten()?);
        }
        MotionPath::from_path(shape_path(dom, el, &tag, true, |name| attr(dom, el, name))?)
    }

    fn from_path(path: kurbo::BezPath) -> Option<MotionPath> {
        use kurbo::{ParamCurveArclen, PathEl};
        let mut points = Vec::new();
        let mut start = kurbo::Point::ZERO;
        for element in path.elements() {
            match *element {
                PathEl::MoveTo(p) => {
                    start = p;
                    points.push((p.x, p.y));
                }
                PathEl::LineTo(p) | PathEl::QuadTo(_, p) | PathEl::CurveTo(_, _, p) => points.push((p.x, p.y)),
                PathEl::ClosePath => points.push((start.x, start.y)),
            }
        }
        if points.is_empty() {
            return None;
        }
        let length: f64 = path.segments().map(|segment| segment.arclen(1e-5)).sum();
        Some(MotionPath { path, length, points })
    }

    /// The path's length in user units.
    pub fn length(&self) -> f64 {
        self.length
    }

    /// The end points of the path's segments, in order (the first is its `moveto`).
    pub fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    /// Where the path ends.
    pub fn end(&self) -> (f64, f64) {
        self.points.last().copied().unwrap_or((0.0, 0.0))
    }

    /// The position and the direction (degrees) at `fraction` of the path's length. The direction of a
    /// path without a tangent (no length) is 0.
    pub fn at(&self, fraction: f64) -> (f64, f64, f64) {
        use kurbo::{ParamCurve, ParamCurveArclen};
        // The direction of `segment` at `t`: from a little before to a little after, within it.
        let direction = |segment: kurbo::PathSeg, t: f64| {
            let (a, b) = (segment.eval((t - 1e-4).max(0.0)), segment.eval((t + 1e-4).min(1.0)));
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            if dx.hypot(dy) < 1e-9 { 0.0 } else { dy.atan2(dx).to_degrees() }
        };
        let mut remaining = fraction.clamp(0.0, 1.0) * self.length;
        let mut last = None;
        for segment in self.path.segments() {
            let length = segment.arclen(1e-5);
            if remaining < length {
                let t = segment.inv_arclen(remaining, 1e-5);
                let p = segment.eval(t);
                return (p.x, p.y, direction(segment, t));
            }
            remaining -= length;
            last = Some(segment);
        }
        match last {
            Some(segment) => {
                let p = segment.end();
                (p.x, p.y, direction(segment, 1.0))
            }
            None => (self.points[0].0, self.points[0].1, 0.0),
        }
    }
}

fn metric_path(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Option<kurbo::BezPath> {
    let tag = local_name(dom, el)?;
    let css = geometry_properties(dom, layout, el);
    let property = |name: &str| css.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str());
    if tag == "path" {
        if let Some(value) = property("d") {
            let data = value.strip_prefix("path(")?.strip_suffix(')')?.trim().trim_matches('"');
            return Some(parse_shape_path(data));
        }
    }
    let viewport = std::cell::OnceCell::new();
    let font_context = std::cell::OnceCell::new();
    let length = |name: &str| {
        let value = property(name).or_else(|| dom.get_attribute(el, name).ok().flatten())?.trim();
        if let Ok(n) = value.parse::<f64>() {
            return n.is_finite().then_some(n);
        }
        let cx = font_context.get_or_init(|| length_context(dom, layout, el));
        let (px, pct) = crate::computed::resolve_len(value, cx)?;
        if pct == 0.0 {
            return Some(px);
        }
        let (w, h) = (*viewport.get_or_init(|| user_viewport(dom, layout, el)))?;
        let axis = match name {
            "y" | "y1" | "y2" | "cy" | "ry" | "height" => h,
            "r" => w.hypot(h) / 2.0_f64.sqrt(),
            _ => w,
        };
        Some(px + pct * axis / 100.0)
    };
    shape_path(dom, el, &tag, true, length)
}

fn geometry_properties(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Vec<(&'static str, String)> {
    layout.synced_geometry_source(dom)
        .map(|source| source.svg_geometry_properties(crate::snapshot::render_key(el)))
        .unwrap_or_default()
}

fn length_context(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> crate::computed::LengthContext {
    let root = dom.node_document(el).ok().and_then(|doc| dom.document_element(doc).ok().flatten());
    crate::computed::LengthContext {
        viewport_width: f64::from(layout.inner_width()),
        viewport_height: f64::from(layout.inner_height()),
        ..crate::computed::LengthContext::fonts(
            layout.style().computed_font_size(dom, Some(el)),
            layout.style().computed_font_size(dom, root),
        )
    }
}

pub(crate) fn user_viewport(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Option<(f64, f64)> {
    let mut ancestor = dom.parent_element(el).ok()?;
    let mut viewports = Vec::new();
    let mut basis = (f64::from(layout.inner_width()), f64::from(layout.inner_height()));
    while let Some(id) = ancestor {
        if local_name(dom, id).as_deref() == Some("svg") {
            if let Some(vb) = dom.get_attribute(id, "viewBox").ok()?.and_then(|v| v.parse::<svgtypes::ViewBox>().ok()) {
                basis = (vb.w, vb.h);
                break;
            }
            viewports.push(id);
        }
        ancestor = dom.parent_element(id).ok()?;
    }
    if ancestor.is_none() && viewports.is_empty() {
        return None;
    }
    for id in viewports.into_iter().rev() {
        // In HTML layout, an inline SVG's percentage width and height are
        // already resolved against its CSS containing block. The content box
        // is the resulting SVG viewport, before transforms or borders.
        if dom.parent_element(id).ok().flatten().is_some_and(|parent| dom.element(parent).is_ok_and(|e| e.is_html())) {
            if let Some(size) = layout.content_size(dom, id) {
                basis = size;
                continue;
            }
        }
        let css = geometry_properties(dom, layout, id);
        let cx = length_context(dom, layout, id);
        let (w, h) = layout.content_size(dom, id).unwrap_or(basis);
        let size = |name: &str, reference: f64, fallback| {
            let value = css.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
                .or_else(|| dom.get_attribute(id, name).ok().flatten());
            let Some(value) = value else { return fallback };
            value.trim().parse::<f64>().ok().filter(|n| n.is_finite()).or_else(|| {
                crate::computed::resolve_len(value, &cx).map(|(px, pct)| px + pct * reference / 100.0)
            }).unwrap_or(fallback)
        };
        basis = (size("width", basis.0, w), size("height", basis.1, h));
    }
    Some(basis)
}

/// SVG path error handling keeps every complete segment before the first
/// malformed command. The parser expands relative and shorthand commands.
fn parse_shape_path(data: &str) -> kurbo::BezPath {
    use style::values::generics::basic_shape::{ArcSize, ArcSweep, ShapeCommand};
    use style::values::specified::svg_path::{CoordPair, SVGPathData};
    let (data, _) = SVGPathData::parse_bytes(data.as_bytes());
    let mut path = kurbo::BezPath::new();
    let coord = |p: CoordPair| kurbo::Point::new(f64::from(p.x), f64::from(p.y));
    for &command in data.normalize(true).commands() {
        match command {
            ShapeCommand::Move { point } => path.move_to(coord(point.into())),
            ShapeCommand::Line { point } => path.line_to(coord(point.into())),
            ShapeCommand::CubicCurve { point, control1, control2 } => {
                path.curve_to(coord(control1.into()), coord(control2.into()), coord(point.into()));
            }
            ShapeCommand::Arc { point, radii, arc_sweep, arc_size, rotate } => {
                let to = coord(point.into());
                let arc = kurbo::SvgArc {
                    from: path.current_position().unwrap_or_default(), to,
                    radii: kurbo::Vec2::new(f64::from(radii.rx), f64::from(radii.ry.as_ref().copied().unwrap_or(radii.rx))),
                    x_rotation: f64::from(rotate).to_radians(),
                    large_arc: arc_size == ArcSize::Large,
                    sweep: arc_sweep == ArcSweep::Cw,
                };
                if let Some(arc) = kurbo::Arc::from_svg_arc(&arc) {
                    path.extend(arc.append_iter(0.001));
                } else {
                    path.line_to(to);
                }
            }
            ShapeCommand::Close => path.close_path(),
            _ => unreachable!("normalized SVG path contains only M, L, C, A and Z"),
        }
    }
    path
}

fn shape_path(dom: &Dom, el: NodeId, tag: &str, allow_degenerate: bool, length: impl Fn(&str) -> Option<f64>) -> Option<kurbo::BezPath> {
    use kurbo::{Arc, BezPath, Circle, Line, Rect, Shape};
    let v = |name| length(name).unwrap_or(0.0);
    let path = match tag {
        "rect" => {
            let (w, h) = (v("width"), v("height"));
            if w < 0.0 || h < 0.0 || w == 0.0 && h == 0.0 || !allow_degenerate && (w == 0.0 || h == 0.0) {
                return None;
            }
            let rect = Rect::new(v("x"), v("y"), v("x") + w, v("y") + h);
            let rx = length("rx").unwrap_or(v("ry")).clamp(0., w / 2.);
            let ry = length("ry").unwrap_or(v("rx")).clamp(0., h / 2.);
            if rx > 0. && ry > 0. {
                // The SVG equivalent path starts on the top edge after the
                // upper-left arc. That origin matters for distance queries.
                use std::f64::consts::{FRAC_PI_2, PI};
                let mut path = BezPath::new();
                path.move_to((rect.x0 + rx, rect.y0));
                for (edge, center, angle) in [
                    ((rect.x1 - rx, rect.y0), (rect.x1 - rx, rect.y0 + ry), -FRAC_PI_2),
                    ((rect.x1, rect.y1 - ry), (rect.x1 - rx, rect.y1 - ry), 0.0),
                    ((rect.x0 + rx, rect.y1), (rect.x0 + rx, rect.y1 - ry), FRAC_PI_2),
                    ((rect.x0, rect.y0 + ry), (rect.x0 + rx, rect.y0 + ry), PI),
                ] {
                    path.line_to(edge);
                    path.extend(Arc::new(center, (rx, ry), angle, FRAC_PI_2, 0.0).append_iter(0.001));
                }
                path.close_path();
                path
            } else {
                rect.to_path(0.01)
            }
        }
        "circle" if v("r") > 0. => Circle::new((v("cx"), v("cy")), v("r")).to_path(0.01),
        "ellipse" => {
            // Hit testing only supplies the XML lengths. Inferring an auto
            // radius there would also override a CSS radius of zero. Metrics
            // receive the cascade, so can resolve SVG 2's auto radii.
            let (rx, ry) = if allow_degenerate {
                (length("rx").unwrap_or(v("ry")), length("ry").unwrap_or(v("rx")))
            } else {
                (v("rx"), v("ry"))
            };
            if rx < 0.0 || ry < 0.0 || rx == 0.0 && ry == 0.0 || !allow_degenerate && (rx == 0.0 || ry == 0.0) {
                return None;
            }
            if rx == 0.0 || ry == 0.0 {
                let (cx, cy) = (v("cx"), v("cy"));
                let mut path = BezPath::new();
                path.move_to((cx + rx, cy));
                path.line_to((cx, cy + ry));
                path.line_to((cx - rx, cy));
                path.line_to((cx, cy - ry));
                path.close_path();
                return Some(path);
            }
            // An ellipse begins on its positive x-axis even when ry > rx.
            let mut path = Arc::new((v("cx"), v("cy")), (rx, ry), 0.0, std::f64::consts::TAU, 0.0).to_path(0.001);
            path.close_path();
            path
        }
        "line" => Line::new((v("x1"), v("y1")), (v("x2"), v("y2"))).to_path(0.01),
        "path" => parse_shape_path(dom.get_attribute(el, "d").ok()??),
        "polygon" | "polyline" => {
            let mut coords = crate::svg_point_list::parse_points(dom.get_attribute_ns(el, None, "points").ok()??).map(|(x, y)| (f64::from(x), f64::from(y)));
            let start = coords.next()?;
            let mut path = BezPath::new();
            path.move_to(start);
            for pt in coords {
                path.line_to(pt);
            }
            if tag == "polygon" {
                path.close_path();
            }
            path
        }
        _ => return None,
    };
    Some(path)
}

/// One `SVGPathSegment` of the SVG Paths path data API: a command letter (case = absolute or
/// relative) and its values; an arc's two flags are 0 or 1.
#[derive(Clone, Debug, PartialEq)]
pub struct PathSeg {
    pub cmd: char,
    pub values: Vec<f64>,
}

/// The number of values of path command `cmd` (None for a letter that is no command).
pub fn path_command_arity(cmd: char) -> Option<usize> {
    Some(match cmd.to_ascii_uppercase() {
        'M' | 'L' | 'T' => 2,
        'H' | 'V' => 1,
        'C' => 6,
        'S' | 'Q' => 4,
        'A' => 7,
        'Z' => 0,
        _ => return None,
    })
}

/// SVG Paths "parse path data" for `getPathData()`: the segments of `d` up to the first error
/// (SVG 2 §9.5 error handling: render up to the error), with the implicit commands after a
/// moveto/lineto/curve written out. Data that does not begin with a moveto has no segments.
pub fn parse_path_data(d: &str) -> Vec<PathSeg> {
    use svgtypes::PathSegment as S;
    let mut out = Vec::new();
    for segment in svgtypes::PathParser::from(d) {
        let Ok(segment) = segment else { break };
        let values = match segment {
            S::MoveTo { x, y, .. } | S::LineTo { x, y, .. } | S::SmoothQuadratic { x, y, .. } => vec![x, y],
            S::HorizontalLineTo { x, .. } => vec![x],
            S::VerticalLineTo { y, .. } => vec![y],
            S::CurveTo { x1, y1, x2, y2, x, y, .. } => vec![x1, y1, x2, y2, x, y],
            S::SmoothCurveTo { x2, y2, x, y, .. } | S::Quadratic { x1: x2, y1: y2, x, y, .. } => vec![x2, y2, x, y],
            S::EllipticalArc { rx, ry, x_axis_rotation, large_arc, sweep, x, y, .. } => {
                vec![rx, ry, x_axis_rotation, f64::from(u8::from(large_arc)), f64::from(u8::from(sweep)), x, y]
            }
            S::ClosePath { .. } => Vec::new(),
        };
        // A closepath is "Z" whichever case it was written in (SVG Paths: it takes no values, so
        // the case carries nothing).
        let cmd = if values.is_empty() { 'Z' } else { char::from(segment.command()) };
        out.push(PathSeg { cmd, values });
    }
    out
}

/// `d` text for `setPathData()`: commands and values separated by spaces, the values as the
/// `float`s they were converted to, and a closepath always as "Z".
pub fn serialize_path_data(segments: &[PathSeg]) -> String {
    let mut out = String::new();
    for segment in segments {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push(if segment.cmd == 'z' { 'Z' } else { segment.cmd });
        for &value in &segment.values {
            out.push(' ');
            out.push_str(&(value as f32).to_string());
        }
    }
    out
}

/// The cubic Béziers (control 1, control 2, end) of the SVG elliptical arc from `from` to `to`
/// (SVG 2 appendix B.2.4 endpoint-to-center conversion, at most a quarter turn each). `None` for
/// an arc that is a straight line (a zero radius): the caller draws a line. An arc whose
/// endpoints coincide is omitted.
fn arc_to_cubics(from: (f64, f64), to: (f64, f64), rx: f64, ry: f64, rotation: f64, large: bool, sweep: bool) -> Option<Vec<[f64; 6]>> {
    if from == to {
        return Some(Vec::new());
    }
    let svg_arc = kurbo::SvgArc {
        from: kurbo::Point::new(from.0, from.1),
        to: kurbo::Point::new(to.0, to.1),
        radii: kurbo::Vec2::new(rx, ry),
        x_rotation: rotation.to_radians(),
        large_arc: large,
        sweep,
    };
    let arc = kurbo::Arc::from_svg_arc(&svg_arc)?;
    let (sin_r, cos_r) = arc.x_rotation.sin_cos();
    let (rx, ry) = (arc.radii.x, arc.radii.y);
    let point = |a: f64| {
        let (s, c) = a.sin_cos();
        (arc.center.x + cos_r * rx * c - sin_r * ry * s, arc.center.y + sin_r * rx * c + cos_r * ry * s)
    };
    let tangent = |a: f64| {
        let (s, c) = a.sin_cos();
        (-cos_r * rx * s - sin_r * ry * c, -sin_r * rx * s + cos_r * ry * c)
    };
    let count = ((arc.sweep_angle.abs() / std::f64::consts::FRAC_PI_2) - 1e-6).ceil().max(1.0) as usize;
    let step = arc.sweep_angle / count as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let mut out = Vec::with_capacity(count);
    for j in 0..count {
        let a0 = arc.start_angle + step * j as f64;
        let a1 = a0 + step;
        let (p0, p3) = (point(a0), point(a1));
        let (t0, t1) = (tangent(a0), tangent(a1));
        let end = if j + 1 == count { to } else { p3 };
        out.push([p0.0 + k * t0.0, p0.1 + k * t0.1, p3.0 - k * t1.0, p3.1 - k * t1.1, end.0, end.1]);
    }
    Some(out)
}

/// What `getPathData({normalize: true})` reduces `segments` to: absolute M, L, C and Z only
/// (H/V become L, Q/T/S/A become C; a leading relative moveto is relative to the origin, so also
/// absolute). Each output segment comes with the index of the input segment it was made from.
fn normalize_with_origin(segments: &[PathSeg]) -> Vec<(usize, PathSeg)> {
    let mut out = Vec::new();
    let (mut x, mut y) = (0.0f64, 0.0f64);
    let (mut start_x, mut start_y) = (0.0f64, 0.0f64);
    // The reflection points of S/s and T/t: the previous C/S's second control point and the
    // previous Q/T's control point (the current point when the previous command is another).
    let mut last_cubic: Option<(f64, f64)> = None;
    let mut last_quad: Option<(f64, f64)> = None;
    let mut push = |index: usize, cmd: char, values: Vec<f64>| out.push((index, PathSeg { cmd, values }));
    for (index, segment) in segments.iter().enumerate() {
        let v = &segment.values;
        if path_command_arity(segment.cmd) != Some(v.len()) {
            continue;
        }
        let (ox, oy) = if segment.cmd.is_ascii_lowercase() { (x, y) } else { (0.0, 0.0) };
        let mut cubic = None;
        let mut quad = None;
        match segment.cmd.to_ascii_uppercase() {
            'M' => {
                (x, y) = (ox + v[0], oy + v[1]);
                (start_x, start_y) = (x, y);
                push(index, 'M', vec![x, y]);
            }
            'L' => {
                (x, y) = (ox + v[0], oy + v[1]);
                push(index, 'L', vec![x, y]);
            }
            'H' => {
                x = ox + v[0];
                push(index, 'L', vec![x, y]);
            }
            'V' => {
                y = oy + v[0];
                push(index, 'L', vec![x, y]);
            }
            'C' => {
                let c = [ox + v[0], oy + v[1], ox + v[2], oy + v[3], ox + v[4], oy + v[5]];
                cubic = Some((c[2], c[3]));
                (x, y) = (c[4], c[5]);
                push(index, 'C', c.to_vec());
            }
            'S' => {
                let (c1x, c1y) = last_cubic.map_or((x, y), |(px, py)| (2.0 * x - px, 2.0 * y - py));
                let c = [c1x, c1y, ox + v[0], oy + v[1], ox + v[2], oy + v[3]];
                cubic = Some((c[2], c[3]));
                (x, y) = (c[4], c[5]);
                push(index, 'C', c.to_vec());
            }
            'Q' | 'T' => {
                let (control, end) = if segment.cmd.eq_ignore_ascii_case(&'Q') {
                    ((ox + v[0], oy + v[1]), (ox + v[2], oy + v[3]))
                } else {
                    (last_quad.map_or((x, y), |(px, py)| (2.0 * x - px, 2.0 * y - py)), (ox + v[0], oy + v[1]))
                };
                // A quadratic raised to a cubic: the controls are 2/3 of the way to its control point.
                let c = [
                    x + 2.0 / 3.0 * (control.0 - x),
                    y + 2.0 / 3.0 * (control.1 - y),
                    end.0 + 2.0 / 3.0 * (control.0 - end.0),
                    end.1 + 2.0 / 3.0 * (control.1 - end.1),
                    end.0,
                    end.1,
                ];
                quad = Some(control);
                (x, y) = end;
                push(index, 'C', c.to_vec());
            }
            'A' => {
                let end = (ox + v[5], oy + v[6]);
                match arc_to_cubics((x, y), end, v[0], v[1], v[2], v[3] != 0.0, v[4] != 0.0) {
                    Some(cubics) => {
                        for c in cubics {
                            push(index, 'C', c.to_vec());
                        }
                    }
                    None => push(index, 'L', vec![end.0, end.1]),
                }
                (x, y) = end;
            }
            _ => {
                (x, y) = (start_x, start_y);
                push(index, 'Z', Vec::new());
            }
        }
        last_cubic = cubic;
        last_quad = quad;
    }
    out
}

/// `getPathData({normalize: true})`: see [`normalize_with_origin`].
pub fn normalize_path_data(segments: &[PathSeg]) -> Vec<PathSeg> {
    normalize_with_origin(segments).into_iter().map(|(_, segment)| segment).collect()
}

/// `getPathSegmentAtLength()`: the index of the segment of `segments` that contains `distance`
/// along the path, measured as the path is drawn (a moveto adds no length). The first segment
/// whose end is at or past `distance`, so a distance on a boundary is in the earlier segment, a
/// negative one in the first and one past the end in the last. None for an empty path.
pub fn path_segment_index_at_length(segments: &[PathSeg], distance: f64) -> Option<usize> {
    use kurbo::ParamCurveArclen;
    if segments.is_empty() {
        return None;
    }
    let mut lengths = vec![0.0f64; segments.len()];
    let (mut x, mut y) = (0.0f64, 0.0f64);
    let (mut start_x, mut start_y) = (0.0f64, 0.0f64);
    for (index, segment) in normalize_with_origin(segments) {
        let v = &segment.values;
        lengths[index] += match segment.cmd {
            'M' => {
                (x, y) = (v[0], v[1]);
                (start_x, start_y) = (x, y);
                0.0
            }
            'L' => {
                let length = (v[0] - x).hypot(v[1] - y);
                (x, y) = (v[0], v[1]);
                length
            }
            'C' => {
                let curve = kurbo::CubicBez::new((x, y), (v[0], v[1]), (v[2], v[3]), (v[4], v[5]));
                (x, y) = (v[4], v[5]);
                curve.arclen(1e-6)
            }
            _ => {
                let length = (start_x - x).hypot(start_y - y);
                (x, y) = (start_x, start_y);
                length
            }
        };
    }
    let mut end = 0.0;
    for (index, length) in lengths.iter().enumerate() {
        end += length;
        if distance <= end {
            return Some(index);
        }
    }
    Some(segments.len() - 1)
}

fn kurbo_rect_to_bounds(r: kurbo::Rect) -> Option<Bounds> {
    (r.x0 <= r.x1 && r.y0 <= r.y1 && r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite())
        .then_some(Bounds { min_x: r.x0, min_y: r.y0, max_x: r.x1, max_y: r.y1 })
}

/// Union of the stroke outline's bounding box for a rendered leaf shape/path.
fn stroke_bounds(dom: &Dom, layout: &crate::layout::Layout, el: NodeId) -> Option<Bounds> {
    use kurbo::{BezPath, Cap, PathEl, Shape};
    use style::values::generics::svg::SVGPaintKind;
    let computed = layout.style().stylo_style(dom, el)?;
    if matches!(computed.get_inherited_svg().stroke.kind, SVGPaintKind::None) {
        return None;
    }
    let path = metric_path(dom, layout, el)?;
    let outline = stroke_style(&computed, path_length_scale(dom, el, &path))?;
    let mut non_degen = BezPath::new();
    let mut has_non_degen = false;
    let mut has_zero_seg = false;
    let mut cur = kurbo::Point::ZERO;
    let mut start = kurbo::Point::ZERO;
    let mut cap_points = Vec::new();
    for el_p in path.elements() {
        match *el_p {
            PathEl::MoveTo(p) => {
                cur = p;
                start = p;
                non_degen.move_to(p);
            }
            PathEl::LineTo(p) => {
                if cur.distance(p) > 0.0 {
                    non_degen.line_to(p);
                    has_non_degen = true;
                } else {
                    has_zero_seg = true;
                    cap_points.push(p);
                }
                cur = p;
            }
            PathEl::QuadTo(c, p) => {
                if cur.distance(c) > 0.0 || c.distance(p) > 0.0 {
                    non_degen.quad_to(c, p);
                    has_non_degen = true;
                } else {
                    has_zero_seg = true;
                    cap_points.push(p);
                }
                cur = p;
            }
            PathEl::CurveTo(c1, c2, p) => {
                if cur.distance(c1) > 0.0 || c1.distance(c2) > 0.0 || c2.distance(p) > 0.0 {
                    non_degen.curve_to(c1, c2, p);
                    has_non_degen = true;
                } else {
                    has_zero_seg = true;
                    cap_points.push(p);
                }
                cur = p;
            }
            PathEl::ClosePath => {
                non_degen.close_path();
                cur = start;
            }
        }
    }
    let mut b = has_non_degen
        .then(|| kurbo::stroke(non_degen.iter(), &outline, &Default::default(), 0.01).bounding_box())
        .and_then(kurbo_rect_to_bounds);
    // Zero-length path commands (such as `h0`) may be stripped by normalization; recover them for round/square caps.
    if outline.start_cap != Cap::Butt || outline.end_cap != Cap::Butt {
        let hw = outline.width / 2.0;
        for p in cap_points {
            b = Some(Bounds::union(b, Bounds { min_x: p.x - hw, min_y: p.y - hw, max_x: p.x + hw, max_y: p.y + hw }));
        }
        if !has_zero_seg && local_name(dom, el).as_deref() == Some("path") {
            if let Some(d) = dom.get_attribute(el, "d").ok().flatten() {
                let (mut px, mut py) = (0.0f64, 0.0f64);
                let (mut sx, mut sy) = (0.0f64, 0.0f64);
                for seg in parse_path_data(d) {
                    let rel = seg.cmd.is_ascii_lowercase();
                    match seg.cmd.to_ascii_uppercase() {
                        'M' if seg.values.len() >= 2 => {
                            px = if rel { px + seg.values[0] } else { seg.values[0] };
                            py = if rel { py + seg.values[1] } else { seg.values[1] };
                            (sx, sy) = (px, py);
                        }
                        'L' | 'T' if seg.values.len() >= 2 => {
                            let nx = if rel { px + seg.values[0] } else { seg.values[0] };
                            let ny = if rel { py + seg.values[1] } else { seg.values[1] };
                            if nx == px && ny == py {
                                b = Some(Bounds::union(b, Bounds { min_x: px - hw, min_y: py - hw, max_x: px + hw, max_y: py + hw }));
                            }
                            (px, py) = (nx, ny);
                        }
                        'H' if !seg.values.is_empty() => {
                            let nx = if rel { px + seg.values[0] } else { seg.values[0] };
                            if nx == px {
                                b = Some(Bounds::union(b, Bounds { min_x: px - hw, min_y: py - hw, max_x: px + hw, max_y: py + hw }));
                            }
                            px = nx;
                        }
                        'V' if !seg.values.is_empty() => {
                            let ny = if rel { py + seg.values[0] } else { seg.values[0] };
                            if ny == py {
                                b = Some(Bounds::union(b, Bounds { min_x: px - hw, min_y: py - hw, max_x: px + hw, max_y: py + hw }));
                            }
                            py = ny;
                        }
                        'Z' => (px, py) = (sx, sy),
                        _ => {}
                    }
                }
            }
        }
    }
    b
}

fn marker_ref(dom: &Dom, style: &StyleEngine, el: NodeId, prop: &str) -> Option<NodeId> {
    let val = style.used_value(dom, el, prop)
        .or_else(|| dom.get_attribute(el, prop).ok().flatten().map(str::to_owned))?;
    let start = val.find('#')? + 1;
    let end = val[start..].find(['"', '\'', ')']).map_or(val.len(), |n| start + n);
    let doc = dom.node_document(el).ok()?;
    let m = dom.get_element_by_id(doc, &val[start..end]).ok().flatten()?;
    (local_name(dom, m).as_deref() == Some("marker")).then_some(m)
}

fn single_marker_bounds(
    dom: &Dom,
    style: &StyleEngine,
    animated: &dyn Animated,
    marker: NodeId,
    stroke_w: f64,
    vx: f64,
    vy: f64,
    angle: f64,
) -> Option<Bounds> {
    let units = dom.get_attribute(marker, "markerUnits").ok().flatten().unwrap_or("strokeWidth");
    let scale = if units == "userSpaceOnUse" { 1.0 } else { stroke_w };
    if scale <= 0.0 {
        return None;
    }
    let mw = attr(dom, marker, "markerWidth").unwrap_or(3.0) * scale;
    let mh = attr(dom, marker, "markerHeight").unwrap_or(3.0) * scale;
    if mw <= 0.0 || mh <= 0.0 {
        return None;
    }
    let mut inner: Option<Bounds> = None;
    for child in dom.element_children(marker).ok()? {
        let Some(cb) = bounds(dom, style, animated, child, 0) else { continue };
        let cb = match placement(dom, style, animated, child) {
            Some(m) => transform_bounds(m, cb),
            None => cb,
        };
        inner = Some(Bounds::union(inner, cb));
    }
    let inner = inner?;
    let vb = view_box_transform(dom, marker, (mw, mh)).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let ref_x = attr(dom, marker, "refX").unwrap_or(0.0);
    let ref_y = attr(dom, marker, "refY").unwrap_or(0.0);
    let rx = vb[0] * ref_x + vb[2] * ref_y + vb[4];
    let ry = vb[1] * ref_x + vb[3] * ref_y + vb[5];
    let local = transform_bounds([vb[0], vb[1], vb[2], vb[3], vb[4] - rx, vb[5] - ry], inner);
    let orient = dom.get_attribute(marker, "orient").ok().flatten().map(str::trim).unwrap_or("0");
    let rot_rad = match orient {
        "auto" => angle,
        "auto-start-reverse" => angle,
        other => other.trim_end_matches("deg").parse::<f64>().unwrap_or(0.0).to_radians(),
    };
    let (s, c) = rot_rad.sin_cos();
    let placed = transform_bounds([c, s, -s, c, vx, vy], local);
    Some(placed)
}

fn marker_bounds(dom: &Dom, layout: &crate::layout::Layout, animated: &dyn Animated, el: NodeId) -> Option<Bounds> {
    use kurbo::{ParamCurve, PathEl};
    let style = layout.style();
    let ms = marker_ref(dom, style, el, "marker-start");
    let mm = marker_ref(dom, style, el, "marker-mid");
    let me = marker_ref(dom, style, el, "marker-end");
    if ms.is_none() && mm.is_none() && me.is_none() {
        return None;
    }
    let path = metric_path(dom, layout, el)?;
    let stroke_w = style.stylo_style(dom, el)
        .and_then(|c| crate::stylo::serialize(&c, "stroke-width"))
        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
        .unwrap_or(1.0);
    let mut vertices: Vec<(f64, f64, f64)> = Vec::new();
    let mut sub_start = kurbo::Point::ZERO;
    for el_p in path.elements() {
        match *el_p {
            PathEl::MoveTo(p) => { sub_start = p; vertices.push((p.x, p.y, 0.0)); }
            PathEl::LineTo(p) => vertices.push((p.x, p.y, 0.0)),
            PathEl::QuadTo(_, p) => vertices.push((p.x, p.y, 0.0)),
            PathEl::CurveTo(_, _, p) => vertices.push((p.x, p.y, 0.0)),
            PathEl::ClosePath => vertices.push((sub_start.x, sub_start.y, 0.0)),
        }
    }
    // Refine tangent angles from kurbo path segments where available.
    let segs: Vec<_> = path.segments().collect();
    if !segs.is_empty() && !vertices.is_empty() {
        let tangent = |seg: kurbo::PathSeg, t: f64| -> f64 {
            let a = seg.eval((t - 1e-4).max(0.0));
            let b = seg.eval((t + 1e-4).min(1.0));
            (b.y - a.y).atan2(b.x - a.x)
        };
        vertices[0].2 = tangent(segs[0], 0.0);
        let n = vertices.len();
        if n > 1 {
            vertices[n - 1].2 = tangent(*segs.last().unwrap(), 1.0);
        }
        for i in 1..vertices.len().saturating_sub(1) {
            if let Some(&seg) = segs.get(i.saturating_sub(1)) {
                vertices[i].2 = tangent(seg, 1.0);
            }
        }
    }
    let _ = PathEl::ClosePath;
    if vertices.is_empty() {
        return None;
    }
    let mut out: Option<Bounds> = None;
    if let Some(m) = ms {
        let (vx, vy, a) = vertices[0];
        if let Some(mb) = single_marker_bounds(dom, style, animated, m, stroke_w, vx, vy, a) {
            out = Some(Bounds::union(out, mb));
        }
    }
    if let Some(m) = mm {
        for &(vx, vy, a) in vertices.iter().skip(1).take(vertices.len().saturating_sub(2)) {
            if let Some(mb) = single_marker_bounds(dom, style, animated, m, stroke_w, vx, vy, a) {
                out = Some(Bounds::union(out, mb));
            }
        }
    }
    if let Some(m) = me {
        let (vx, vy, a) = *vertices.last().unwrap();
        if let Some(mb) = single_marker_bounds(dom, style, animated, m, stroke_w, vx, vy, a) {
            out = Some(Bounds::union(out, mb));
        }
    }
    out
}

fn clip_path_bounds_bbox(
    dom: &Dom,
    style: &StyleEngine,
    el: NodeId,
    target_box: Bounds,
    depth: u8,
) -> Option<Option<Bounds>> {
    // Returns None if `el` has no `clip-path`, Some(None) if clipped away to empty, Some(Some(b)) if clip box.
    if depth > 16 {
        return Some(None);
    }
    let value = style.used_value(dom, el, "clip-path").filter(|v| v.contains('#'))
        .or_else(|| dom.get_attribute(el, "clip-path").ok().flatten().map(str::to_owned))?;
    let start = value.find('#')? + 1;
    let end = value[start..].find(['"', '\'', ')']).map_or(value.len(), |n| start + n);
    let doc = dom.node_document(el).ok()?;
    let Some(clip) = dom.get_element_by_id(doc, &value[start..end]).ok().flatten() else {
        return Some(None);
    };
    if local_name(dom, clip).as_deref() != Some("clipPath") {
        return Some(None);
    }
    let mut union: Option<Bounds> = None;
    for child in dom.element_children(clip).ok()? {
        if style.has_display_none(dom, child) {
            continue;
        }
        let Some(mut b) = bounds(dom, style, &Still, child, 0) else { continue };
        if let Some(m) = dom.get_attribute(child, "transform").ok().flatten().and_then(parse_transform) {
            b = transform_bounds(m, b);
        }
        if let Some(child_clip) = clip_path_bounds_bbox(dom, style, child, b, depth + 1) {
            let Some(cc) = child_clip else { continue };
            b = Bounds {
                min_x: b.min_x.max(cc.min_x),
                min_y: b.min_y.max(cc.min_y),
                max_x: b.max_x.min(cc.max_x),
                max_y: b.max_y.min(cc.max_y),
            };
            if b.min_x >= b.max_x || b.min_y >= b.max_y {
                continue;
            }
        }
        union = Some(Bounds::union(union, b));
    }
    let Some(mut cb) = union else { return Some(None) };
    if dom.get_attribute(clip, "clipPathUnits").ok().flatten().is_some_and(|u| u.trim() == "objectBoundingBox") {
        let w = target_box.max_x - target_box.min_x;
        let h = target_box.max_y - target_box.min_y;
        cb = Bounds {
            min_x: target_box.min_x + cb.min_x * w,
            min_y: target_box.min_y + cb.min_y * h,
            max_x: target_box.min_x + cb.max_x * w,
            max_y: target_box.min_y + cb.max_y * h,
        };
    }
    if let Some(nested) = clip_path_bounds_bbox(dom, style, clip, target_box, depth + 1) {
        let Some(nb) = nested else { return Some(None) };
        cb = Bounds {
            min_x: cb.min_x.max(nb.min_x),
            min_y: cb.min_y.max(nb.min_y),
            max_x: cb.max_x.min(nb.max_x),
            max_y: cb.max_y.min(nb.max_y),
        };
        if cb.min_x >= cb.max_x || cb.min_y >= cb.max_y {
            return Some(None);
        }
    }
    Some(Some(cb))
}

fn css_clip_rect(dom: &Dom, style: &StyleEngine, el: NodeId, box_b: Bounds) -> Option<Bounds> {
    let val = dom.get_attribute(el, "clip").ok().flatten().map(str::to_owned)
        .or_else(|| style.used_value(dom, el, "clip").filter(|v| v.contains("rect(")))?;
    let inner = val.trim().strip_prefix("rect(")?.strip_suffix(')')?;
    let parts: Vec<f64> = inner.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches("px").parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 4 {
        return None;
    }
    // CSS 2.1 `rect(top, right, bottom, left)` relative to the element's border box origin.
    Some(Bounds {
        min_x: box_b.min_x + parts[3],
        min_y: box_b.min_y + parts[0],
        max_x: box_b.min_x + parts[1],
        max_y: box_b.min_y + parts[2],
    })
}

fn apply_clip_bbox(
    dom: &Dom,
    style: &StyleEngine,
    el: NodeId,
    fill_b: Option<Bounds>,
    mut out: Bounds,
) -> Option<Bounds> {
    let ref_box = fill_b.unwrap_or(out);
    if let Some(r) = css_clip_rect(dom, style, el, ref_box) {
        out = Bounds {
            min_x: out.min_x.max(r.min_x),
            min_y: out.min_y.max(r.min_y),
            max_x: out.max_x.min(r.max_x),
            max_y: out.max_y.min(r.max_y),
        };
        if out.min_x >= out.max_x || out.min_y >= out.max_y {
            return None;
        }
    }
    if let Some(clip) = clip_path_bounds_bbox(dom, style, el, ref_box, 0) {
        let clip = clip?;
        out = Bounds {
            min_x: out.min_x.max(clip.min_x),
            min_y: out.min_y.max(clip.min_y),
            max_x: out.max_x.min(clip.max_x),
            max_y: out.max_y.min(clip.max_y),
        };
        if out.min_x >= out.max_x || out.min_y >= out.max_y {
            return None;
        }
    }
    Some(out)
}

fn bounds_with_options(
    dom: &Dom,
    layout: &crate::layout::Layout,
    animated: &dyn Animated,
    el: NodeId,
    depth: u8,
    opts: BBoxOptions,
) -> Option<Bounds> {
    if depth > 64 {
        return None;
    }
    let style = layout.style();
    let tag = local_name(dom, el)?;
    let inner_opts = BBoxOptions { clipped: false, ..opts };
    let mut out: Option<Bounds> = None;
    let fill_b = match tag.as_str() {
        "svg" | "g" | "a" | "switch" | "defs" => {
            for c in dom.element_children(el).ok()? {
                if style.has_display_none(dom, c) {
                    continue;
                }
                let Some(cb) = bounds_with_options(dom, layout, animated, c, depth + 1, inner_opts) else { continue };
                let cb = match placement(dom, style, animated, c) {
                    Some(m) => transform_bounds(m, cb),
                    None => cb,
                };
                out = Some(Bounds::union(out, cb));
            }
            if opts.clipped {
                bounds(dom, style, animated, el, depth)
            } else {
                out
            }
        }
        "use" => {
            let (x, y) = (num_animated(dom, style, animated, el, "x"), num_animated(dom, style, animated, el, "y"));
            let shadow_target = dom.shadow_root(el).ok().flatten()
                .and_then(|shadow| dom.element_children(shadow).ok()?.into_iter().next());
            let target = shadow_target.or_else(|| {
                let xlink = dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten();
                let href = dom.get_attribute(el, "href").ok().flatten().or(xlink);
                href.and_then(|h| h.trim().strip_prefix('#')).and_then(|id| {
                    let root = dom.root_node(el, false).ok()?;
                    dom.get_element_by_id(root, id).ok().flatten()
                })
            });
            if let Some(target) = target.filter(|&t| t != el) {
                if let Some(mut tb) = bounds_with_options(dom, layout, animated, target, depth + 1, inner_opts) {
                    if let Some(m) = dom.get_attribute(target, "transform").ok().flatten().and_then(parse_transform) {
                        tb = transform_bounds(m, tb);
                    }
                    out = Some(Bounds { min_x: tb.min_x + x, min_y: tb.min_y + y, max_x: tb.max_x + x, max_y: tb.max_y + y });
                }
            }
            let fb = bounds(dom, style, animated, el, depth)?;
            if opts.clipped {
                if let Some(clip) = clip_path_bounds_bbox(dom, style, el, fb, 0) {
                    let clip = clip?;
                    let is_obb = dom.get_attribute(el, "clip-path").ok().flatten().is_some(); // checked below via unit attr
                    let _ = is_obb;
                    let shifted = {
                        // `<use x y>` places its target in its own (x,y)-translated coordinate space.
                        let is_obb = {
                            let val = style.used_value(dom, el, "clip-path").filter(|v| v.contains('#'))
                                .or_else(|| dom.get_attribute(el, "clip-path").ok().flatten().map(str::to_owned));
                            val.and_then(|v| {
                                let s = v.find('#')? + 1;
                                let e = v[s..].find(['"', '\'', ')']).map_or(v.len(), |n| s + n);
                                let doc = dom.node_document(el).ok()?;
                                let c = dom.get_element_by_id(doc, &v[s..e]).ok().flatten()?;
                                Some(dom.get_attribute(c, "clipPathUnits").ok().flatten().is_some_and(|u| u.trim() == "objectBoundingBox"))
                            }).unwrap_or(false)
                        };
                        if is_obb { clip } else { Bounds { min_x: clip.min_x + x, min_y: clip.min_y + y, max_x: clip.max_x + x, max_y: clip.max_y + y } }
                    };
                    let mut o = out?;
                    o = Bounds { min_x: o.min_x.max(shifted.min_x), min_y: o.min_y.max(shifted.min_y), max_x: o.max_x.min(shifted.max_x), max_y: o.max_y.min(shifted.max_y) };
                    return (o.min_x < o.max_x && o.min_y < o.max_y).then_some(o);
                }
            }
            return out;
        }
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" => {
            let fb = bounds(dom, style, animated, el, depth)?;
            if opts.fill {
                out = Some(fb);
            }
            if opts.stroke {
                if let Some(sb) = stroke_bounds(dom, layout, el) {
                    out = Some(Bounds::union(out, sb));
                } else if !opts.fill {
                    // Stroked degenerate/point geometry with zero-length stroke keeps fill bbox when stroke exists.
                    if layout.style().stylo_style(dom, el).is_some_and(|c| !matches!(c.get_inherited_svg().stroke.kind, style::values::generics::svg::SVGPaintKind::None)) {
                        out = Some(Bounds::union(out, fb));
                    }
                }
            }
            if opts.markers && matches!(tag.as_str(), "path" | "line" | "polyline" | "polygon") {
                if let Some(mb) = marker_bounds(dom, layout, animated, el) {
                    out = Some(Bounds::union(out, fb));
                    out = Some(Bounds::union(out, mb));
                }
            }
            Some(fb)
        }
        "image" | "foreignObject" | "text" | "tspan" => {
            let fb = bounds(dom, style, animated, el, depth)?;
            if opts.fill {
                out = Some(fb);
            }
            Some(fb)
        }
        _ => return None,
    };
    let out = out?;
    if opts.clipped {
        apply_clip_bbox(dom, style, el, fill_b, out)
    } else {
        Some(out)
    }
}

#[cfg(test)]
mod path_data_tests {
    use super::*;

    fn seg(cmd: char, values: &[f64]) -> PathSeg {
        PathSeg { cmd, values: values.to_vec() }
    }

    #[test]
    fn parse_stops_at_the_first_error_and_expands_implicit_commands() {
        assert_eq!(parse_path_data("M 10 20 L"), vec![seg('M', &[10., 20.])]);
        assert!(parse_path_data("Z").is_empty());
        assert_eq!(
            parse_path_data("M 0 0 100 100 L 10 10 20 20"),
            vec![seg('M', &[0., 0.]), seg('L', &[100., 100.]), seg('L', &[10., 10.]), seg('L', &[20., 20.])]
        );
        assert_eq!(parse_path_data("m1 2a5 5 0 1010 10"), vec![seg('m', &[1., 2.]), seg('a', &[5., 5., 0., 1., 0., 10., 10.])]);
    }

    #[test]
    fn normalize_reduces_to_absolute_m_l_c_z() {
        let n = normalize_path_data(&parse_path_data("m 10 20 l 30 0 H 0 z"));
        assert_eq!(n, vec![seg('M', &[10., 20.]), seg('L', &[40., 20.]), seg('L', &[0., 20.]), seg('Z', &[])]);
        let n = normalize_path_data(&parse_path_data("M 0 0 Q 30 30 30 60 t 30 0"));
        assert_eq!(n[1].values, vec![20., 20., 30., 40., 30., 60.]);
        assert_eq!(n[2].values, vec![30., 80., 40., 80., 60., 60.]);
        let n = normalize_path_data(&parse_path_data("M 6 10 A 10 10 10 0 0 15 10"));
        let expected = [8.8305, 11.4263, 12.1695, 11.4263, 15.0, 10.0];
        assert_eq!(n.len(), 2);
        for (got, want) in n[1].values.iter().zip(expected) {
            assert!((got - want).abs() < 0.0005, "{got} vs {want}");
        }
        let n = normalize_path_data(&parse_path_data("M 0 0 A 10 10 0 1 0 20 0"));
        assert!(n.len() > 2 && n[1..].iter().all(|s| s.cmd == 'C'));
        assert_eq!(&n.last().unwrap().values[4..], &[20., 0.]);
    }

    #[test]
    fn segment_at_length_prefers_the_earlier_segment_on_a_boundary() {
        let d = parse_path_data("M 0 0 L 100 0 L 100 100");
        assert_eq!(path_segment_index_at_length(&d, 0.0), Some(0));
        assert_eq!(path_segment_index_at_length(&d, 100.0), Some(1));
        assert_eq!(path_segment_index_at_length(&d, 150.0), Some(2));
        assert_eq!(path_segment_index_at_length(&d, -10.0), Some(0));
        assert_eq!(path_segment_index_at_length(&d, 1000.0), Some(2));
        assert_eq!(path_segment_index_at_length(&[], 1.0), None);
        let z = parse_path_data("M 0 0 L 100 0 Z M 200 0 L 300 0");
        assert_eq!(path_segment_index_at_length(&z, 150.0), Some(2));
        assert_eq!(path_segment_index_at_length(&z, 250.0), Some(4));
    }

    #[test]
    fn serialize_spaces_commands_and_writes_closepath_upper_case() {
        let segments = vec![seg('m', &[5., 5.]), seg('l', &[3., 4.]), seg('z', &[])];
        assert_eq!(serialize_path_data(&segments), "m 5 5 l 3 4 Z");
        assert_eq!(serialize_path_data(&[seg('A', &[25., 25., 0., 1., 1., 50., 50.])]), "A 25 25 0 1 1 50 50");
    }
}

#[cfg(test)]
mod aspect_ratio_tests {
    use super::*;

    #[test]
    fn none_slice_maps_each_axis_independently() {
        let mut dom = Dom::new();
        let doc = dom.create_document(crate::DocumentKind::Html, "about:blank");
        let svg = dom.create_element_ns(doc, Some("http://www.w3.org/2000/svg"), "svg").unwrap();
        dom.set_attribute(svg, "viewBox", "10 20 100 100").unwrap();
        dom.set_attribute(svg, "preserveAspectRatio", "none slice").unwrap();
        assert_eq!(view_box_transform(&dom, svg, (300., 100.)), Some([3., 0., 0., 1., -30., -20.]));
    }
}
