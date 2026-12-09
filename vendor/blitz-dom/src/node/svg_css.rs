//! pyro: an inline `<svg>` subtree as a standalone SVG document for usvg, with
//! the page's CSS applied.
//!
//! usvg resolves presentation attributes, `style` attributes and the `<style>`
//! sheets inside the SVG, but it never sees the page's style sheets. So each SVG
//! element's properties that author CSS sets (style sheets, its `style`
//! attribute, animations) are written out with their computed values: painting
//! and text properties as declarations appended to its `style` attribute (usvg
//! ranks those above presentation attributes, as CSS does), geometry properties
//! as the attributes themselves. Transforms are resolved here, against the
//! reference box `transform-box` names (usvg knows neither the property nor CSS
//! transform syntax), and written as a `transform` matrix. A CSS `clip-path`
//! basic shape becomes a `<clipPath>` of its own, and `mask-image: url(#m)` the
//! `mask` attribute. Properties the page's CSS sets on the root's HTML ancestors
//! reach the root as inherited values.
//!
//! The fill and stroke boxes (`transform-box: fill-box`, `clip-path: circle()
//! fill-box`) are an element's bounding boxes. When an element needs one, the
//! subtree is written twice: the first document is parsed by usvg for its
//! elements' boxes, the second uses them.

use std::collections::HashMap;
use std::fmt::Write as _;

use html_escape::{encode_quoted_attribute_to_string, encode_text_to_string};
use kurbo::{Affine, Rect, Shape};
use markup5ever::{QualName, local_name, ns};
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId};
use style::rule_tree::CascadeOrigin;
use style::servo_arc::Arc as ServoArc;
use style::shared_lock::SharedRwLockReadGuard;
use style::values::computed::basic_shape::{BasicShape, ClipPath};
use style::values::computed::{CSSPixelLength, LengthPercentage};
use style::values::generics::basic_shape::{
    GenericBasicShape, GenericPathOrShapeFunction, GenericShapeRadius, ShapeBox, ShapeGeometryBox,
};
use style::values::generics::image::GenericImage;
use style::values::generics::position::GenericPositionOrAuto;
use style::values::specified::TransformBox;
use style_traits::ToCss;
use stylo_taffy::CopyStyleGetters;

use super::serialize::{XLINK_NS, is_xlink_ns_decl, replace_current_color, write_attr_name};
use super::{ElementData, Node, NodeData};
use crate::util::ToColorColor;
use blitz_traits::node_id::NodeId;

/// Properties written as `style` declarations when author CSS sets them.
const STYLE_PROPERTIES: &[(LonghandId, &str)] = &[
    (LonghandId::Fill, "fill"),
    (LonghandId::FillOpacity, "fill-opacity"),
    (LonghandId::FillRule, "fill-rule"),
    (LonghandId::Stroke, "stroke"),
    (LonghandId::StrokeWidth, "stroke-width"),
    (LonghandId::StrokeOpacity, "stroke-opacity"),
    (LonghandId::StrokeDasharray, "stroke-dasharray"),
    (LonghandId::StrokeDashoffset, "stroke-dashoffset"),
    (LonghandId::StrokeLinecap, "stroke-linecap"),
    (LonghandId::StrokeLinejoin, "stroke-linejoin"),
    (LonghandId::StrokeMiterlimit, "stroke-miterlimit"),
    (LonghandId::Opacity, "opacity"),
    (LonghandId::Visibility, "visibility"),
    (LonghandId::Display, "display"),
    (LonghandId::MixBlendMode, "mix-blend-mode"),
    (LonghandId::Isolation, "isolation"),
    (LonghandId::Color, "color"),
    (LonghandId::Filter, "filter"),
    (LonghandId::MaskType, "mask-type"),
    (LonghandId::FontFamily, "font-family"),
    (LonghandId::FontSize, "font-size"),
    (LonghandId::FontStyle, "font-style"),
    (LonghandId::FontWeight, "font-weight"),
    (LonghandId::LetterSpacing, "letter-spacing"),
    (LonghandId::WordSpacing, "word-spacing"),
    // pyro: SVG properties Stylo parses for servo since lane F1 (they were dropped with the sheet).
    (LonghandId::StopColor, "stop-color"),
    (LonghandId::StopOpacity, "stop-opacity"),
    (LonghandId::PaintOrder, "paint-order"),
    (LonghandId::MarkerStart, "marker-start"),
    (LonghandId::MarkerMid, "marker-mid"),
    (LonghandId::MarkerEnd, "marker-end"),
    (LonghandId::FloodColor, "flood-color"),
    (LonghandId::FloodOpacity, "flood-opacity"),
    (LonghandId::LightingColor, "lighting-color"),
    (LonghandId::ClipRule, "clip-rule"),
    (LonghandId::ShapeRendering, "shape-rendering"),
    (LonghandId::TextAnchor, "text-anchor"),
    (LonghandId::ColorInterpolationFilters, "color-interpolation-filters"),
];

/// The properties of `STYLE_PROPERTIES` written on the root `<svg>`: those
/// its content inherits. Its box effects are blitz-paint's.
const ROOT_PROPERTIES: &[LonghandId] = &[
    LonghandId::Fill,
    LonghandId::FillOpacity,
    LonghandId::FillRule,
    LonghandId::Stroke,
    LonghandId::StrokeWidth,
    LonghandId::StrokeOpacity,
    LonghandId::StrokeDasharray,
    LonghandId::StrokeDashoffset,
    LonghandId::StrokeLinecap,
    LonghandId::StrokeLinejoin,
    LonghandId::StrokeMiterlimit,
    LonghandId::Visibility,
    LonghandId::Color,
    LonghandId::FontFamily,
    LonghandId::FontSize,
    LonghandId::FontStyle,
    LonghandId::FontWeight,
    LonghandId::LetterSpacing,
    LonghandId::WordSpacing,
    LonghandId::PaintOrder,
    LonghandId::MarkerStart,
    LonghandId::MarkerMid,
    LonghandId::MarkerEnd,
    LonghandId::ClipRule,
    LonghandId::ShapeRendering,
    LonghandId::TextAnchor,
    LonghandId::ColorInterpolationFilters,
];

/// Inherited properties whose values the root gets from its HTML ancestors,
/// with the value usvg assumes without one (as stylo serializes it): the
/// root's computed value is written when it differs.
const INHERITED_FROM_HTML: &[(LonghandId, &str, &str)] = &[
    (LonghandId::Fill, "fill", "rgb(0, 0, 0)"),
    (LonghandId::FillOpacity, "fill-opacity", "1"),
    (LonghandId::FillRule, "fill-rule", "nonzero"),
    (LonghandId::Stroke, "stroke", "none"),
    (LonghandId::StrokeWidth, "stroke-width", "1px"),
    (LonghandId::StrokeOpacity, "stroke-opacity", "1"),
    (LonghandId::StrokeDasharray, "stroke-dasharray", "none"),
    (LonghandId::StrokeDashoffset, "stroke-dashoffset", "0px"),
    (LonghandId::StrokeLinecap, "stroke-linecap", "butt"),
    (LonghandId::StrokeLinejoin, "stroke-linejoin", "miter"),
    (LonghandId::StrokeMiterlimit, "stroke-miterlimit", "4"),
    (LonghandId::Visibility, "visibility", "visible"),
    // usvg's text defaults are 12px Times New Roman; the page's are its own.
    (LonghandId::FontSize, "font-size", "12px"),
    (LonghandId::FontFamily, "font-family", "\"Times New Roman\""),
    (LonghandId::FontWeight, "font-weight", "400"),
    (LonghandId::FontStyle, "font-style", "normal"),
    (LonghandId::PaintOrder, "paint-order", "normal"),
    (LonghandId::ClipRule, "clip-rule", "nonzero"),
    (LonghandId::TextAnchor, "text-anchor", "start"),
];

/// The properties that make up an SVG element's transform.
const TRANSFORM_PROPERTIES: &[LonghandId] = &[
    LonghandId::Transform,
    LonghandId::Translate,
    LonghandId::Rotate,
    LonghandId::Scale,
    LonghandId::TransformOrigin,
    LonghandId::TransformBox,
    // pyro: `offset-path` places the element too (CSS Motion Path 1 § 4: the offset transform).
    LonghandId::OffsetPath,
];

/// An element's object bounding box (fill box) and stroke bounding box, in its
/// own user space.
#[derive(Clone, Copy, Debug, Default)]
struct Boxes {
    fill: Rect,
    stroke: Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Writes ids on the elements whose boxes are needed.
    Boxes,
    Final,
}

#[derive(Clone)]
struct ContextPaint {
    fill: Option<String>,
    stroke: Option<String>,
    bbox: Rect,
    to_context: Affine,
}

struct Writer<'a> {
    out: String,
    guard: Option<SharedRwLockReadGuard<'a>>,
    /// The `<svg>` being written.
    root: &'a Node,
    /// The local names of its elements, by id (the first of an id), when needed.
    ids: Option<HashMap<String, String>>,
    /// The nodes of its elements, by id (the first of an id), when needed (paint server templates).
    node_ids: Option<HashMap<String, NodeId>>,
    pass: Pass,
    /// Set in the first pass: some element needs its fill or stroke box.
    needs_boxes: bool,
    /// The id each element whose box is needed has in the first pass's document.
    box_ids: HashMap<String, NodeId>,
    boxes: HashMap<NodeId, Boxes>,
    /// `<clipPath>` elements made for CSS basic shapes, written at the end.
    defs: String,
    next_id: usize,
    /// The nearest viewport's reference box size (`transform-box: view-box`).
    viewports: Vec<(f64, f64)>,
    /// pyro: per entry of `viewports`, whether its size is the root's CSS box guessed before layout (a root
    /// without a `viewBox` and without plain length sizes, or an `<svg>` sized in percentages in one)
    viewport_guessed: Vec<bool>,
    /// The root's `perspective`, which its children's 3D transforms are seen through.
    root_perspective: Option<euclid::default::Transform3D<f64>>,
    /// Set while a text's shadow copy is written (see [`text_shadow`]).
    shadow_copy: Option<TextShadow>,
    /// The SVG documents (URLs without their fragments) written into `defs` for elements that
    /// reference elements of them (see [`Writer::external_reference_rewrites`]).
    imported: Vec<String>,
    /// The copies of `<mask>` elements written into `defs` with another `mask-type`: (the
    /// mask's id, the type, the copy's id). See [`Writer::mask_of_type`].
    typed_masks: Vec<(String, &'static str, String)>,
    /// Depth inside an expanded `<svg:use>` shadow tree (suppresses `id` emission so shadow
    /// clones do not collide with light-tree IDs).
    in_use_shadow: usize,
    /// `<use>` `width`/`height` overrides passed down to a direct `<symbol>` or `<svg>` shadow child.
    use_size_override: Option<(Option<String>, Option<String>)>,
    /// CSS declarations from `<text>::first-letter` to wrap the first letter in `<tspan>`.
    pending_first_letter: Option<String>,
    /// Active SVG 2 `context-fill`/`context-stroke` paint while expanding a `<marker>`.
    context_paint: Option<ContextPaint>,
    /// Rewrites a `<textPath>` child onto linear `<tspan>` while inside a straight-line
    /// `<textPath>`-to-`<text>` fast path.
    linear_text_path: bool,
    /// Stylo stylist for resolving CSS length attributes (font-relative, viewport, `calc()`).
    stylist: Option<&'a style::stylist::Stylist>,
}

/// The side, in pixels, of the stand-in image a `<foreignObject>` is drawn as (see
/// [`foreign_object_href`]); it is stretched to the element's box (`preserveAspectRatio="none"`).
pub const FOREIGN_OBJECT_IMAGE_SIZE: u32 = 1024;

/// A `data:` URL of the stand-in image of the `<foreignObject>` `id`: a PNG header (signature
/// and `IHDR`, all usvg reads of it) of a [`FOREIGN_OBJECT_IMAGE_SIZE`] square, then a `pyFo`
/// chunk holding the id (8 bytes, big-endian) and `IEND`. anyrender_svg's
/// `foreign_object_id` reads it back; nothing decodes its pixels.
pub fn foreign_object_href(id: NodeId) -> String {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]);
    }
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&FOREIGN_OBJECT_IMAGE_SIZE.to_be_bytes());
    header.extend_from_slice(&FOREIGN_OBJECT_IMAGE_SIZE.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"pyFo", &id.as_u64().to_be_bytes());
    chunk(&mut png, b"IEND", &[]);
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::from("data:image/png;base64,");
    for group in png.chunks(3) {
        let b = [group[0], *group.get(1).unwrap_or(&0), *group.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= group.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// The source of the `<svg>` subtree at `root` for usvg (see the module docs).
thread_local! {
    /// pyro: set while serializing when a `view-box` reference box was the root's CSS box guessed before
    /// layout: the source then depends on the root's laid-out size ([`svg_source_for_viewport`]).
    static VIEWPORT_DEPENDENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// pyro: the selected text nodes to write in their `::selection` paint, with the UTF-16 range
    /// selected and the attributes (`BaseDocument::inline_svg_with_selection`).
    pub(crate) static SELECTED_SVG_TEXT: std::cell::RefCell<std::collections::HashMap<NodeId, SelectedSvgText>> = std::cell::RefCell::new(std::collections::HashMap::new());
    /// pyro: the root's laid-out content box size to serialize with ([`svg_source_for_viewport`]).
    static ROOT_VIEWPORT: std::cell::Cell<Option<(f64, f64)>> = const { std::cell::Cell::new(None) };
}

/// pyro: [`svg_source`], and whether it depends on the root's laid-out size (a `view-box` reference box,
/// percentages in `transform` say, of a root sized in percentages or not at all), serialized with the root's
/// viewport `viewport` when given (WPT css-transforms `transform-percent-010`).
pub(crate) fn svg_source_for_viewport(
    root: &Node,
    viewport: Option<(f64, f64)>,
    stylist: Option<&style::stylist::Stylist>,
) -> (String, bool) {
    VIEWPORT_DEPENDENT.with(|d| d.set(false));
    let old = ROOT_VIEWPORT.with(|v| v.replace(viewport));
    let source = svg_source(root, stylist);
    ROOT_VIEWPORT.with(|v| v.set(old));
    (source, VIEWPORT_DEPENDENT.with(|d| d.replace(false)))
}

pub(crate) fn svg_source(root: &Node, stylist: Option<&style::stylist::Stylist>) -> String {
    svg_source_at(root, 0, stylist)
}

thread_local! {
    /// pyro (SECURITY): the source being written has no SVG `filter` below its root
    /// ([`svg_source_without_filters`]).
    static NO_FILTERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// pyro (SECURITY): [`svg_source_for_viewport`] with no SVG `filter` anywhere below the root, for an
/// `<svg>` with a `<foreignObject>` holding a frame the embedder may not read (a filter graph would
/// read the frame's pixels through an ancestor of it, or a `<use>`, `<symbol>` or `<marker>`
/// instantiating it, or an `!important` rule of the `<svg>`'s own `<style>`, which usvg lets beat any
/// `filter` the writer puts in the `style` attribute). Every non-root element is written with
/// `filter: none` (its attribute left out), and the text of the `<svg>`'s `<style>` elements is left
/// out: the page's cascade (those rules included) is already written into the elements' `style`.
pub(crate) fn svg_source_without_filters(
    root: &Node,
    viewport: Option<(f64, f64)>,
    stylist: Option<&style::stylist::Stylist>,
) -> (String, bool) {
    let old = NO_FILTERS.with(|flag| flag.replace(true));
    let source = svg_source_for_viewport(root, viewport, stylist);
    NO_FILTERS.with(|flag| flag.set(old));
    source
}

/// pyro: the source of `node`, an element of another `<svg>` of the page that a `<use>` references
/// (`BaseDocument::with_cross_svg_references`), to stand inside a `<defs>` of the referencing
/// `<svg>`: written as a descendant (nesting 1, as [`Writer::clip_in_user_space`] writes a
/// `<clipPath>`), not as the root of a document: a root's own CSS is its box's and is not written,
/// so the page's rules on a `<g>` or `<symbol>` would be lost.
pub(crate) fn svg_fragment_source(node: &Node, stylist: Option<&style::stylist::Stylist>) -> String {
    svg_source_at(node, 1, stylist)
}

/// Locale-appropriate CJK fallback font family list for SVG `lang` / `xml:lang`.
fn svg_lang_cjk_fallback(lang: &str) -> Option<&'static str> {
    let lower = lang.trim().to_ascii_lowercase();
    let primary = lower.split('-').next().unwrap_or("");
    match primary {
        "ja" => Some("'Hiragino Kaku Gothic ProN','Hiragino Sans','Hiragino Sans GB','Noto Sans CJK JP',sans-serif"),
        "zh" => {
            if lower.contains("tw") || lower.contains("hk") || lower.contains("mo") || lower.contains("hant") {
                Some("'PingFang TC','Songti TC','Noto Sans CJK TC',sans-serif")
            } else {
                Some("'PingFang SC','Songti SC','STHeiti','Noto Sans CJK SC',sans-serif")
            }
        }
        "ko" => Some("'Apple SD Gothic Neo','AppleGothic','Noto Sans CJK KR',sans-serif"),
        _ => None,
    }
}

/// Whether `c` is a Unicode combining mark (Mn, Mc, Me) that attaches to the preceding
/// base character rather than forming its own addressable SVG character.
fn is_svg_combining_mark(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}

/// Splits an SVG `<text>`/`<tspan>` with a single text child and a multi-value `x` or `y` list
/// into `<tspan>` clusters when the text contains combining marks, so `usvg` does not detach
/// combining marks from their base characters.
fn split_text_combining_clusters(
    text: &str,
    x_attr: Option<&str>,
    y_attr: Option<&str>,
) -> Option<Vec<(Option<String>, Option<String>, String)>> {
    if !text.chars().any(is_svg_combining_mark) {
        return None;
    }
    let parse_list = |attr: Option<&str>| -> Vec<String> {
        attr.map(|s| {
            s.split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
    };
    let xs = parse_list(x_attr);
    let ys = parse_list(y_attr);
    if xs.len() <= 1 && ys.len() <= 1 {
        return None;
    }
    let mut clusters: Vec<(usize, String)> = Vec::new();
    for (idx, ch) in text.chars().enumerate() {
        if is_svg_combining_mark(ch) && let Some(last) = clusters.last_mut() {
            last.1.push(ch);
        } else {
            clusters.push((idx, ch.to_string()));
        }
    }
    let mut out = Vec::with_capacity(clusters.len());
    for (i, (cp_idx, cluster)) in clusters.into_iter().enumerate() {
        let x = if xs.len() > 1 {
            xs.get(cp_idx).cloned()
        } else if i == 0 {
            xs.first().cloned()
        } else {
            None
        };
        let y = if ys.len() > 1 {
            ys.get(cp_idx).cloned()
        } else if i == 0 {
            ys.first().cloned()
        } else {
            None
        };
        out.push((x, y, cluster));
    }
    Some(out)
}

/// Expands consecutive `Z`/`z` commands in an SVG path `d` attribute into explicit
/// zero-length subpaths (`M x y L x y Z`) so `usvg` places `marker-mid` at each
/// implicit subpath vertex (SVG 2 § 9.3.3). Returns `None` if no consecutive `Z`/`z` exist.
fn expand_consecutive_closepath_for_markers(d: &str) -> Option<String> {
    use svgtypes::{PathParser, PathSegment};
    let mut segs = Vec::new();
    let mut prev_close = false;
    let mut has_consecutive = false;
    for seg in PathParser::from(d) {
        let seg = seg.ok()?;
        let is_close = matches!(seg, PathSegment::ClosePath { .. });
        if is_close && prev_close {
            has_consecutive = true;
        }
        prev_close = is_close;
        segs.push(seg);
    }
    if !has_consecutive {
        return None;
    }
    let mut out = String::with_capacity(d.len() + 32);
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut prev_was_close = false;
    for seg in segs {
        match seg {
            PathSegment::MoveTo { abs, x, y } => {
                if abs {
                    cx = x;
                    cy = y;
                } else {
                    cx += x;
                    cy += y;
                }
                sx = cx;
                sy = cy;
                prev_was_close = false;
                let _ = write!(out, "M{} {} ", num(cx), num(cy));
            }
            PathSegment::LineTo { abs, x, y } => {
                if abs { cx = x; cy = y; } else { cx += x; cy += y; }
                prev_was_close = false;
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            PathSegment::HorizontalLineTo { abs, x } => {
                if abs { cx = x; } else { cx += x; }
                prev_was_close = false;
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            PathSegment::VerticalLineTo { abs, y } => {
                if abs { cy = y; } else { cy += y; }
                prev_was_close = false;
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            PathSegment::CurveTo { abs, x1, y1, x2, y2, x, y } => {
                let (ax1, ay1, ax2, ay2, ax, ay) = if abs {
                    (x1, y1, x2, y2, x, y)
                } else {
                    (cx + x1, cy + y1, cx + x2, cy + y2, cx + x, cy + y)
                };
                cx = ax;
                cy = ay;
                prev_was_close = false;
                let _ = write!(out, "C{} {} {} {} {} {} ", num(ax1), num(ay1), num(ax2), num(ay2), num(ax), num(ay));
            }
            PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                let (ax2, ay2, ax, ay) = if abs { (x2, y2, x, y) } else { (cx + x2, cy + y2, cx + x, cy + y) };
                cx = ax;
                cy = ay;
                prev_was_close = false;
                let _ = write!(out, "S{} {} {} {} ", num(ax2), num(ay2), num(ax), num(ay));
            }
            PathSegment::Quadratic { abs, x1, y1, x, y } => {
                let (ax1, ay1, ax, ay) = if abs { (x1, y1, x, y) } else { (cx + x1, cy + y1, cx + x, cy + y) };
                cx = ax;
                cy = ay;
                prev_was_close = false;
                let _ = write!(out, "Q{} {} {} {} ", num(ax1), num(ay1), num(ax), num(ay));
            }
            PathSegment::SmoothQuadratic { abs, x, y } => {
                if abs { cx = x; cy = y; } else { cx += x; cy += y; }
                prev_was_close = false;
                let _ = write!(out, "T{} {} ", num(cx), num(cy));
            }
            PathSegment::EllipticalArc { abs, rx, ry, x_axis_rotation, large_arc, sweep, x, y } => {
                if abs { cx = x; cy = y; } else { cx += x; cy += y; }
                prev_was_close = false;
                let _ = write!(
                    out,
                    "A{} {} {} {} {} {} {} ",
                    num(rx),
                    num(ry),
                    num(x_axis_rotation),
                    u8::from(large_arc),
                    u8::from(sweep),
                    num(cx),
                    num(cy),
                );
            }
            PathSegment::ClosePath { .. } => {
                cx = sx;
                cy = sy;
                if prev_was_close {
                    // Implicit zero-length subpath at `(sx, sy)` -> emit explicit vertex for `marker-mid`.
                    let _ = write!(out, "M{} {} L{} {} Z ", num(sx), num(sy), num(sx), num(sy));
                } else {
                    out.push_str("Z ");
                }
                prev_was_close = true;
            }
        }
    }
    Some(out)
}

/// Whether any descendant of `root` uses `context-fill` or `context-stroke` paint keywords
/// (which `usvg` only resolves on native `<use>` elements, not expanded `<g>` shadow trees).
fn subtree_uses_context_paint(root: &Node) -> bool {
    let mut stack: Vec<&Node> = root.children.iter().map(|&id| &root.tree()[id]).collect();
    while let Some(node) = stack.pop() {
        if let Some(data) = node.element_data() {
            for attr in data.attrs() {
                let local = attr.name.local.as_ref();
                if matches!(local, "fill" | "stroke" | "style")
                    && (attr.value.contains("context-fill") || attr.value.contains("context-stroke"))
                {
                    return true;
                }
            }
            if let Some(style) = node.primary_styles() {
                use style::values::generics::svg::SVGPaintKind;
                let svg = style.get_inherited_svg();
                if matches!(svg.fill.kind, SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke)
                    || matches!(svg.stroke.kind, SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke)
                {
                    return true;
                }
            }
        }
        stack.extend(node.children.iter().map(|&id| &node.tree()[id]));
    }
    false
}

fn svg_source_at(root: &Node, nesting: usize, stylist: Option<&style::stylist::Stylist>) -> String {
    let guard = root.element_data().and_then(|data| data.guard.as_ref()).map(|lock| lock.read());
    let mut writer = Writer {
        out: String::new(),
        guard,
        root,
        ids: None,
        node_ids: None,
        pass: Pass::Boxes,
        needs_boxes: false,
        box_ids: HashMap::new(),
        boxes: HashMap::new(),
        defs: String::new(),
        next_id: 0,
        viewports: Vec::new(),
        viewport_guessed: Vec::new(),
        root_perspective: None,
        shadow_copy: None,
        imported: Vec::new(),
        typed_masks: Vec::new(),
        in_use_shadow: 0,
        use_size_override: None,
        pending_first_letter: None,
        context_paint: None,
        linear_text_path: false,
        stylist,
    };
    writer.write_node(root, nesting);
    if !writer.needs_boxes {
        return writer.finish();
    }
    // The boxes come from usvg's own parse of the first document.
    let first = writer.finish();
    if let Ok(svg) = crate::util::parse_svg_image_for_page(first.as_bytes(), &root.tree().raster_budget) {
        writer.boxes = collect_boxes(&svg.tree, &writer.box_ids);
    }
    writer.out.clear();
    writer.defs.clear();
    writer.imported.clear();
    writer.typed_masks.clear();
    writer.next_id = 0;
    writer.linear_text_path = false;
    writer.pass = Pass::Final;
    writer.write_node(root, nesting);
    writer.finish()
}

/// pyro: a `calc()` of percentages and lengths in a `<filter>` or `<mask>` region attribute
/// (`width="calc(25% + 0.25px)"`) as the number usvg reads: in `objectBoundingBox` units (the
/// default) a percentage is a fraction of the box and a length a number of boxes, as Chromium
/// resolves them; in user space only lengths. `None` for anything else.
fn region_calc(data: &crate::node::ElementData, tag: &str, value: &str) -> Option<String> {
    let units = match tag {
        "filter" => "filterUnits",
        "mask" => "maskUnits",
        _ => return None,
    };
    let inner = value.trim().strip_prefix("calc(")?.strip_suffix(')')?;
    let bounding_box = data.attr(markup5ever::LocalName::from(units)).is_none_or(|u| u.trim() != "userSpaceOnUse");
    let mut total = 0.0f32;
    let mut sign = 1.0f32;
    let mut expect_term = true;
    for token in inner.split_whitespace() {
        if !expect_term {
            sign = match token {
                "+" => 1.0,
                "-" => -1.0,
                _ => return None,
            };
            expect_term = true;
            continue;
        }
        let (number, scale) = if let Some(n) = token.strip_suffix('%') {
            if !bounding_box {
                return None;
            }
            (n, 0.01)
        } else if let Some(n) = token.strip_suffix("px") {
            (n, 1.0)
        } else {
            (token, 1.0)
        };
        total += sign * number.parse::<f32>().ok()? * scale;
        expect_term = false;
    }
    (!expect_term).then(|| total.to_string())
}

/// SVG presentation/geometry attributes whose values are `<length>` or `<length-percentage>`.
fn is_svg_length_attr(local: &str) -> bool {
    matches!(
        local,
        "x" | "y"
            | "width"
            | "height"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "dx"
            | "dy"
            | "fx"
            | "fy"
            | "fr"
            | "refX"
            | "refY"
            | "markerWidth"
            | "markerHeight"
            | "textLength"
            | "startOffset"
    )
}

/// Resolves a CSS `<length>` (including font-relative units `em`, `ex`, `cap`, `ch`, `ic`, `lh`,
/// `rem`, `rex`, `rcap`, `rch`, `ric`, `rlh`, viewport units, and `calc()`) in an SVG attribute
/// into an unzoomed CSS px number for `usvg`. Leaves unitless numbers and percentages untouched.
fn resolve_svg_length(
    node: &Node,
    style: &ComputedValues,
    stylist: &style::stylist::Stylist,
    value: &str,
) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let device = stylist.device();
    let url_data = crate::url::DocumentUrl::default().url_extra_data();
    let parser_context = style::parser::ParserContext::new(
        style::stylesheets::Origin::Author,
        &url_data,
        Some(style::stylesheets::CssRuleType::Style),
        style_traits::ParsingMode::DEFAULT,
        device.quirks_mode(),
        Default::default(),
        None,
        None,
        Default::default(),
    );
    use style::parser::Parse as _;
    let mut parser = cssparser::Parser::new(trimmed);
    let specified = parser
        .parse_entirely(|p| style::values::specified::Length::parse(&parser_context, p))
        .ok()?;
    let parent_style = node.parent.and_then(|pid| node.tree()[pid].primary_styles());
    let builder = style::properties::StyleBuilder::for_derived_style(
        device,
        Some(stylist),
        style,
        parent_style.as_deref().map(|v| &**v),
    );
    let mut conditions = style::rule_cache::RuleCacheConditions::default();
    let mut tree_counting_caches = style::context::TreeCountingCaches::default();
    let context = style::values::computed::Context::new(
        builder,
        device.quirks_mode(),
        &mut conditions,
        style::stylesheets::container_rule::ContainerSizeQuery::none(),
        style::rule_tree::RuleCascadeFlags::empty(),
        &style::dom::DummyElementContext,
        &mut tree_counting_caches,
    );
    let computed = style::values::computed::ToComputedValue::to_computed_value(&specified, &context);
    let zoom = style.effective_zoom.value();
    let px = computed.px() / if zoom > 0.0 { zoom } else { 1.0 };
    Some(num(f64::from(px)))
}

/// The boxes of the elements named in `ids`, from a parsed tree.
fn collect_boxes(tree: &usvg::Tree, ids: &HashMap<String, NodeId>) -> HashMap<NodeId, Boxes> {
    fn rect(r: usvg::Rect) -> Rect {
        Rect::new(r.left() as f64, r.top() as f64, r.right() as f64, r.bottom() as f64)
    }
    fn walk(group: &usvg::Group, ids: &HashMap<String, NodeId>, out: &mut HashMap<NodeId, Boxes>) {
        for node in group.children() {
            if let Some(&id) = ids.get(node.id()) {
                out.entry(id)
                    .or_insert(Boxes { fill: rect(node.bounding_box()), stroke: rect(node.stroke_bounding_box()) });
            }
            if let usvg::Node::Group(g) = node {
                walk(g, ids, out);
                if let Some(clip) = g.clip_path() {
                    walk(clip.root(), ids, out);
                }
                if let Some(mask) = g.mask() {
                    walk(mask.root(), ids, out);
                }
            }
        }
    }
    let mut out = HashMap::new();
    walk(tree.root(), ids, &mut out);
    for clip in tree.clip_paths() {
        walk(clip.root(), ids, &mut out);
    }
    for mask in tree.masks() {
        walk(mask.root(), ids, &mut out);
    }
    for pattern in tree.patterns() {
        walk(pattern.root(), ids, &mut out);
    }
    out
}

/// The longhands that author-level declarations (style sheets, `style`
/// attributes, animations and SVG presentation attributes) set on the element.
fn author_longhands(style: &ComputedValues, guard: &SharedRwLockReadGuard) -> Vec<LonghandId> {
    let mut set = Vec::new();
    for node in style.rules().self_and_ancestors() {
        let Some(source) = node.style_source() else {
            continue;
        };
        // Serialize computed presentation values too: usvg cannot resolve their
        // custom properties, and must see the result of the page's cascade.
        let hints_only = match node.cascade_level().origin() {
            CascadeOrigin::UA | CascadeOrigin::User => continue,
            CascadeOrigin::PresHints => true,
            _ => false,
        };
        for declaration in source.read(guard).declarations() {
            if let PropertyDeclarationId::Longhand(id) = declaration.id() {
                if hints_only
                    && !matches!(id, LonghandId::ClipPath | LonghandId::TransformOrigin)
                    && !STYLE_PROPERTIES.iter().any(|&(property, _)| property == id)
                {
                    continue;
                }
                if !set.contains(&id) {
                    set.push(id);
                }
            }
        }
    }
    set
}

/// A computed value as CSS, with `url(...)` references reduced to their
/// fragment (`url(#id)`), the only form usvg follows.
fn computed_value(style: &ComputedValues, id: LonghandId) -> String {
    let value = style.computed_value_to_string(PropertyDeclarationId::Longhand(id));
    local_urls(&value)
}

/// Percent-decodes an SVG URL fragment (`%66%6f%6f` -> `foo`) per WHATWG URL / SVG 2.
fn percent_decode_fragment(frag: &str) -> std::borrow::Cow<'_, str> {
    if !frag.contains('%') {
        return std::borrow::Cow::Borrowed(frag);
    }
    let bytes = frag.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::borrow::Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// Escapes ASCII whitespace in an SVG `id` or `#fragment` so `svgtypes::IRI` / `FuncIRI`
/// (which reject whitespace) can resolve references like `<rect id="a b">` + `<use href="#a%20b">`.
fn usvg_safe_id(id: &str) -> std::borrow::Cow<'_, str> {
    if !id.bytes().any(|b| b.is_ascii_whitespace()) {
        return std::borrow::Cow::Borrowed(id);
    }
    let mut out = String::with_capacity(id.len() + 4);
    for c in id.chars() {
        if c.is_ascii_whitespace() {
            let _ = write!(out, "%{:02X}", c as u32);
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// `value` with each `url(...)` written as `url(#fragment)`.
fn local_urls(value: &str) -> String {
    if !value.contains("url(") {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("url(") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        let Some(end) = super::svg::find_url_closing_paren(after) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = after[..end].trim().trim_matches(|c| c == '"' || c == '\'').trim();
        match inner.rfind('#') {
            Some(hash) => {
                out.push_str("url(#");
                let decoded = percent_decode_fragment(&inner[hash + 1..]);
                out.push_str(&usvg_safe_id(&decoded));
                out.push(')');
            }
            None => out.push_str(&rest[start..start + 4 + end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Returns the fallback `<paint>` after an unresolved external `url(...)` value
/// (e.g. `url('http://.../resources.svg#g') green` -> `Some("green")`).
fn paint_fallback_after_external_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let after = trimmed.strip_prefix("url(")?;
    let end = super::svg::find_url_closing_paren(after)?;
    let inner = after[..end].trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if inner.starts_with('#') {
        return None;
    }
    let fallback = after[end + 1..].trim();
    (!fallback.is_empty()).then(|| fallback.to_string())
}

/// The byte offset in `content` of the UTF-16 offset `utf16` (the end past its end).
fn utf16_to_byte(content: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, c) in content.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += c.len_utf16();
    }
    content.len()
}

/// pyro: a selected SVG text node written in its `::selection` paint (`inline_svg_with_selection`):
/// the UTF-16 range selected, the paint attributes, and the highlight's `text-shadow`s.
#[derive(Clone, Default)]
pub(crate) struct SelectedSvgText {
    pub from: usize,
    pub to: Option<usize>,
    pub attrs: String,
    pub shadows: Vec<TextShadow>,
}

/// An SVG `<text>`'s `text-shadow`s, each written as a copy of the text before it, the last at
/// the bottom, moved by the offset and painted in the shadow's colour (blurred by half the blur
/// radius), as Chromium draws text shadows: what the text paints, its fill and stroke with their
/// opacities and dashes. `root` is the `<text>` (for a highlight's style, any node).
pub(crate) fn text_shadows(style: &ComputedValues, root: NodeId) -> Vec<TextShadow> {
    use crate::util::ToColorColor as _;
    let text = style.get_inherited_text();
    // In CSS px without the `zoom` Stylo's computed lengths have (see [`filter_value`]).
    let zoom = f64::from(style.effective_zoom.value());
    text.text_shadow
        .0
        .iter()
        .map(|shadow| {
            let c = shadow.color.resolve_to_absolute(&text.color).as_color_color().to_rgba8();
            TextShadow {
                dx: f64::from(shadow.horizontal.px()) / zoom,
                dy: f64::from(shadow.vertical.px()) / zoom,
                deviation: f64::from(shadow.blur.px()) / zoom / 2.0,
                color: [c.r, c.g, c.b, c.a],
                root,
                selected_only: false,
            }
        })
        .filter(|shadow| shadow.color[3] > 0)
        .collect()
}

/// A `<text>`'s `text-shadow` (see [`text_shadows`]).
#[derive(Clone, Copy)]
pub(crate) struct TextShadow {
    dx: f64,
    dy: f64,
    /// Half the blur radius: the standard deviation Chromium blurs text shadows by.
    deviation: f64,
    color: [u8; 4],
    /// The `<text>`.
    root: NodeId,
    /// pyro: a `::selection` shadow: cast by the selected text alone (the rest is written
    /// without paint, where it is).
    selected_only: bool,
}

/// Whether a `<g>` written around `node` (or next to it) is drawn as `node` would be: its parent
/// is a container that draws its children in order. Not in a `<switch>` (which would choose the
/// `<g>`, without `node`'s conditions, over `node`), a `<clipPath>` (which drops it), a `<text>`
/// or a gradient.
fn in_group_container(node: &Node) -> bool {
    let Some(parent) = node.parent.and_then(|id| node.tree()[id].element_data()) else {
        return false;
    };
    parent.name.ns == ns!(svg)
        && matches!(&*parent.name.local, "svg" | "g" | "a" | "symbol" | "defs" | "mask" | "pattern" | "marker")
}

/// Whether a paint server or resource container is inside a valid SVG container element
/// (and thus part of the render tree; e.g. a gradient inside `<text>` is not).
fn in_svg_resource_container(node: &Node) -> bool {
    let Some(parent) = node.parent.and_then(|id| node.tree()[id].element_data()) else {
        return false;
    };
    parent.name.ns == ns!(svg)
        && matches!(
            &*parent.name.local,
            "svg" | "g" | "a" | "symbol" | "defs" | "mask" | "pattern" | "marker" | "switch"
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintLayer {
    Fill,
    Stroke,
    Markers,
}

fn parse_paint_order(val: &str) -> [PaintLayer; 3] {
    let mut out = Vec::with_capacity(3);
    for tok in val.split_ascii_whitespace() {
        let layer = match tok {
            "fill" => PaintLayer::Fill,
            "stroke" => PaintLayer::Stroke,
            "markers" => PaintLayer::Markers,
            _ => continue,
        };
        if !out.contains(&layer) {
            out.push(layer);
        }
    }
    for d in [PaintLayer::Fill, PaintLayer::Stroke, PaintLayer::Markers] {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    [out[0], out[1], out[2]]
}

fn with_appended_svg_style(shape_xml: &str, decl: &str, strip_opacity: bool) -> String {
    let mut s = shape_xml.to_string();
    if strip_opacity {
        // When wrapped in an outer `<g opacity="...">`, reset `opacity` on the split copies.
        // Appending `opacity:1;` overrides any earlier `opacity` declaration in `style`.
        return with_appended_svg_style(&s, &format!("{decl}opacity:1;"), false);
    }
    if let Some(style_pos) = s.find(" style=\"") {
        let val_start = style_pos + " style=\"".len();
        if let Some(rel_end) = s[val_start..].find('"') {
            let insert_at = val_start + rel_end;
            let needs_semi = insert_at > val_start && !s[val_start..insert_at].ends_with(';');
            let mut ins = String::new();
            if needs_semi {
                ins.push(';');
            }
            ins.push_str(decl);
            s.insert_str(insert_at, &ins);
            return s;
        }
    }
    // No `style="..."` attribute on the shape tag: insert before `/>` or `>`.
    if let Some(gt) = s.find('>') {
        let insert_at = if s[..gt].ends_with('/') { gt - 1 } else { gt };
        s.insert_str(insert_at, &format!(" style=\"{decl}\""));
    }
    s
}

/// Encodes a CSS `backdrop-filter` list on an SVG element into a group id suffix for `anyrender_svg`.
fn svg_backdrop_marker(filters: &[style::values::computed::Filter]) -> Option<String> {
    use style::values::computed::Filter as F;
    if filters.is_empty() {
        return None;
    }
    let mut out = String::new();
    for filter in filters {
        if !out.is_empty() {
            out.push('+');
        }
        match filter {
            F::Blur(r) => { let _ = write!(out, "b:{}", num(f64::from(r.px()))); }
            F::Brightness(a) => { let _ = write!(out, "br:{}", num(f64::from(a.0))); }
            F::Contrast(a) => { let _ = write!(out, "c:{}", num(f64::from(a.0))); }
            F::Grayscale(a) => { let _ = write!(out, "g:{}", num(f64::from(a.0))); }
            F::HueRotate(a) => { let _ = write!(out, "h:{}", num(f64::from(a.degrees()))); }
            F::Invert(a) => { let _ = write!(out, "i:{}", num(f64::from(a.0))); }
            F::Opacity(a) => { let _ = write!(out, "o:{}", num(f64::from(a.0))); }
            F::Saturate(a) => { let _ = write!(out, "sa:{}", num(f64::from(a.0))); }
            F::Sepia(a) => { let _ = write!(out, "se:{}", num(f64::from(a.0))); }
            _ => return None,
        }
    }
    Some(out)
}

/// An element's own fill (or stroke) as usvg reads it: from author CSS (which is written for it)
/// or else its attribute; `Some(None)` for `none`, `Some(Some(alpha))` for a paint (its colour's
/// alpha, 1 for others), `None` when it has none of its own (it inherits).
fn own_paint(data: &ElementData, style: &ComputedValues, author: &[LonghandId], fill: bool) -> Option<Option<f64>> {
    use style::values::generics::svg::SVGPaintKind;
    let (id, name) = if fill { (LonghandId::Fill, "fill") } else { (LonghandId::Stroke, "stroke") };
    if author.contains(&id) {
        let svg = style.get_inherited_svg();
        let paint = if fill { &svg.fill } else { &svg.stroke };
        return Some(match &paint.kind {
            SVGPaintKind::None => None,
            SVGPaintKind::Color(color) => Some(f64::from(color.resolve_to_absolute(&style.clone_color()).alpha)),
            _ => Some(1.0),
        });
    }
    let value = data.attr(markup5ever::LocalName::from(name))?.trim();
    match svgtypes::Paint::from_str(value) {
        Ok(svgtypes::Paint::None) => Some(None),
        Ok(svgtypes::Paint::Color(color)) => Some(Some(f64::from(color.alpha) / 255.0)),
        Ok(_) => Some(Some(1.0)),
        Err(_) => None,
    }
}

/// The declarations that paint an element of a text's shadow copy: its fills and strokes that
/// are not `none` in the shadow's colour, with their colours' alphas times its alpha. The text
/// itself (`top`) gets the paints it has, inherited ones included (`inherited`); an element in
/// it only those it has of its own (it inherits the rest from the copy). When `suppress_fill` is
/// true (`paint-order` puts `stroke` before `fill` and a stroke is painted), only the stroke casts
/// the shadow, matching Chromium.
fn shadow_paint_declarations(
    own: [Option<Option<f64>>; 2],
    inherited: [Option<f64>; 2],
    top: bool,
    suppress_fill: bool,
    [r, g, b, a]: [u8; 4],
    out: &mut String,
) {
    for (i, name) in ["fill", "stroke"].into_iter().enumerate() {
        if i == 0 && suppress_fill {
            out.push_str("fill:none;");
            continue;
        }
        let paint = match (own[i], top) {
            (Some(paint), _) => paint,
            (None, true) => inherited[i],
            (None, false) => continue,
        };
        if let Some(alpha) = paint {
            let _ = write!(out, "{name}:rgba({r},{g},{b},{});", num(alpha * f64::from(a) / 255.0));
        }
    }
}

/// A `drop-shadow()` usvg reads: its colour resolved to `#rrggbbaa` (usvg knows neither
/// `currentcolor` nor `color-mix()`, and a colour function's parentheses would end the value in
/// a `style` attribute: [`nested_parentheses`]), its third length the standard deviation (as
/// usvg, and Chromium, take it). The lengths are in CSS px, as SVG user units are.
fn drop_shadow_function(
    x: f64,
    y: f64,
    deviation: f64,
    color: &style::values::computed::Color,
    current_color: &style::color::AbsoluteColor,
) -> String {
    use crate::util::ToColorColor as _;
    let c = color.resolve_to_absolute(current_color).as_color_color().to_rgba8();
    format!("drop-shadow({}px {}px {}px #{:02x}{:02x}{:02x}{:02x})", num(x), num(y), num(deviation), c.r, c.g, c.b, c.a)
}

/// An element's computed `filter` for usvg: `url()`s as their fragment, drop shadows with
/// their colours resolved ([`drop_shadow_function`]), the other functions as CSS writes them.
/// Lengths in CSS px without the element's `zoom` (Stylo's computed lengths have it; the
/// resolved value does not): the `<svg>`'s box scales its user units by it.
/// pyro: the id of the identity filter whose result is tainted (anyrender_svg `TAINT_MARK`), which
/// [`filter_value`] puts after a `drop-shadow()` coloured from `currentcolor` (Filter Effects:
/// such a shadow taints the filters after it): usvg resolves the colour, and the filter it makes
/// of the function says nothing of where its colour came from.
const TAINT_MARK: &str = "__pyro_taint";

/// pyro: whether a computed colour is `currentcolor` or made from it.
fn uses_current_color(color: &style::values::computed::Color) -> bool {
    use style::values::generics::color::GenericColor;
    match color {
        GenericColor::Absolute(_) => false,
        GenericColor::CurrentColor => true,
        GenericColor::ColorMix(mix) => mix.items.iter().any(|item| uses_current_color(&item.color)),
        GenericColor::ContrastColor(color) => uses_current_color(color),
        GenericColor::ColorLayers(layers) => layers.iter().any(uses_current_color),
        GenericColor::ColorFunction(function) => function.origin_color().is_some_and(uses_current_color),
    }
}

/// pyro: whether `style`'s `filter` has a `drop-shadow()` coloured from `currentcolor`.
fn taints_filters(style: &ComputedValues) -> bool {
    use style::computed_values::filter::single_value::T as Filter;
    style
        .get_effects()
        .filter
        .0
        .iter()
        .any(|filter| matches!(filter, Filter::DropShadow(shadow) if uses_current_color(&shadow.color)))
}

fn filter_value(style: &ComputedValues) -> String {
    use style::computed_values::filter::single_value::T as Filter;
    let current_color = style.clone_color();
    let filters = &style.get_effects().filter.0;
    if filters.is_empty() {
        return "none".to_string();
    }
    let zoom = f64::from(style.effective_zoom.value());
    let unzoom = |px: f32| f64::from(px) / zoom;
    filters
        .iter()
        .map(|filter| match filter {
            Filter::DropShadow(shadow) => {
                let function = drop_shadow_function(
                    unzoom(shadow.horizontal.px()),
                    unzoom(shadow.vertical.px()),
                    unzoom(shadow.blur.px()),
                    &shadow.color,
                    &current_color,
                );
                // pyro: its result tainted (`TAINT_MARK`).
                if uses_current_color(&shadow.color) {
                    format!("{function} url(#{TAINT_MARK})")
                } else {
                    function
                }
            }
            Filter::Blur(length) => format!("blur({}px)", num(unzoom(length.0.px()))),
            Filter::Url(_) => local_urls(&filter.to_css_string()),
            filter => filter.to_css_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `value` has parentheses in parentheses (`drop-shadow(rgb(0, 0, 0) 1px 1px)`): usvg's
/// `style` attribute tokenizer ends a function at its first `)`, and drops the declaration.
fn nested_parentheses(value: &str) -> bool {
    let mut depth = 0usize;
    for c in value.chars() {
        match c {
            '(' => {
                depth += 1;
                if depth > 1 {
                    return true;
                }
            }
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// The fragment of a lone `url(...)` value (`url(#a)`, `url("#a")`, `url(doc.svg#a)`).
fn url_fragment(value: &str) -> Option<String> {
    let inner = value.trim().strip_prefix("url(")?.strip_suffix(')')?;
    let inner = inner.trim().trim_matches(|c| c == '"' || c == '\'');
    let (_, fragment) = inner.rsplit_once('#')?;
    (!fragment.is_empty()).then(|| fragment.to_string())
}

/// Whether a `<mask>` element (or an SVG ancestor of it, excluding `<defs>`) has `display: none`.
fn is_display_none_svg_mask(mask: &Node) -> bool {
    let tree = mask.tree();
    let mut cur = Some(mask.id);
    while let Some(id) = cur {
        let n = &tree[id];
        if let Some(data) = n.element_data() {
            if data.name.ns == ns!(svg) {
                let tag: &str = data.name.local.as_ref();
                if tag != "defs" && n.primary_styles().is_some_and(|s| s.clone_display().is_none()) {
                    return true;
                }
                if tag == "svg"
                    && n.parent
                        .is_some_and(|p| tree[p].element_data().is_none_or(|e| e.name.ns != ns!(svg)))
                {
                    break;
                }
            }
        }
        cur = n.parent;
    }
    false
}

/// pyro: whether the first element with the id `id` (in tree order, as `getElementById` finds it)
/// of the node tree `node` is in (the document's, or a shadow tree: ids are scoped to their tree)
/// is an SVG `<mask>` (returning `Some(display_none)` if found, `None` otherwise).
fn document_svg_mask_state(node: &Node, id: &str) -> Option<bool> {
    let tree = node.tree();
    let scope = node.containing_shadow_host_id();
    let mut top = node;
    while let Some(parent) = top.parent {
        top = &tree[parent];
    }
    let mut stack = vec![top];
    while let Some(node) = stack.pop() {
        if let Some(data) = node.element_data() {
            if data.attr(local_name!("id")) == Some(id) && node.containing_shadow_host_id() == scope {
                return (data.name.ns == ns!(svg) && &*data.name.local == "mask")
                    .then(|| is_display_none_svg_mask(node));
            }
        }
        stack.extend(node.children.iter().rev().map(|&child| &tree[child]));
    }
    None
}

/// Whether `value` is a transform list as SVG's grammar has it (and Chromium's parser): what
/// svgtypes reads, without a comma that separates nothing (`rotate(90,)`, `scale(,2)`,
/// `translate(1,,2)`, a list ending in one), which svgtypes lets through.
fn is_transform_list(value: &str) -> bool {
    if value.parse::<svgtypes::Transform>().is_err() {
        return false;
    }
    // The previous character that is not white space.
    let mut previous = None;
    for c in value.chars() {
        if c.is_ascii_whitespace() {
            continue;
        }
        let separates_nothing = match (previous, c) {
            (Some('(' | ','), ',') | (Some(','), ')') => true,
            _ => false,
        };
        if separates_nothing {
            return false;
        }
        previous = Some(c);
    }
    previous != Some(',')
}

/// Rewrites SVG 2 bearing commands (`B`/`b`) in a path `d` string into standard
/// absolute commands (`M`, `L`, `C`, `S`, `Q`, `T`, `A`, `Z`) so `usvg` can parse them.
/// Returns `None` if `d` contains no `B` or `b` command.
fn rewrite_bearing_commands(d: &str) -> Option<String> {
    if !d.as_bytes().iter().any(|&b| b == b'B' || b == b'b') {
        return None;
    }
    let bytes = d.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let skip_wsp_comma = |i: &mut usize| {
        while *i < len && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
            *i += 1;
        }
    };
    let parse_num = |i: &mut usize| -> Option<f64> {
        skip_wsp_comma(i);
        let start = *i;
        if *i < len && (bytes[*i] == b'+' || bytes[*i] == b'-') {
            *i += 1;
        }
        let mut has_digits = false;
        while *i < len && bytes[*i].is_ascii_digit() {
            has_digits = true;
            *i += 1;
        }
        if *i < len && bytes[*i] == b'.' {
            *i += 1;
            while *i < len && bytes[*i].is_ascii_digit() {
                has_digits = true;
                *i += 1;
            }
        }
        if !has_digits {
            *i = start;
            return None;
        }
        if *i < len && (bytes[*i] == b'e' || bytes[*i] == b'E') {
            let exp_start = *i;
            *i += 1;
            if *i < len && (bytes[*i] == b'+' || bytes[*i] == b'-') {
                *i += 1;
            }
            let mut exp_digits = false;
            while *i < len && bytes[*i].is_ascii_digit() {
                exp_digits = true;
                *i += 1;
            }
            if !exp_digits {
                *i = exp_start;
            }
        }
        d[start..*i].parse::<f64>().ok().filter(|v| v.is_finite())
    };
    let parse_flag = |i: &mut usize| -> Option<u8> {
        skip_wsp_comma(i);
        if *i < len && (bytes[*i] == b'0' || bytes[*i] == b'1') {
            let f = bytes[*i] - b'0';
            *i += 1;
            Some(f)
        } else {
            None
        }
    };

    let mut out = String::with_capacity(d.len() + 16);
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut bearing_deg = 0.0f64;
    let mut cmd: Option<u8> = None;

    let rot = |dx: f64, dy: f64, deg: f64| -> (f64, f64) {
        if deg == 0.0 {
            (dx, dy)
        } else {
            let rad = deg.to_radians();
            let (s, c) = rad.sin_cos();
            (dx * c - dy * s, dx * s + dy * c)
        }
    };

    loop {
        skip_wsp_comma(&mut i);
        if i >= len {
            break;
        }
        let b = bytes[i];
        if b.is_ascii_alphabetic() {
            cmd = Some(b);
            i += 1;
            if b == b'Z' || b == b'z' {
                cx = sx;
                cy = sy;
                out.push('Z');
                cmd = None;
                continue;
            }
        }
        let Some(c) = cmd else {
            break;
        };
        match c {
            b'B' => {
                let Some(a) = parse_num(&mut i) else { break; };
                bearing_deg = a;
            }
            b'b' => {
                let Some(a) = parse_num(&mut i) else { break; };
                bearing_deg += a;
            }
            b'M' | b'm' => {
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                if c == b'M' {
                    cx = x;
                    cy = y;
                    cmd = Some(b'L');
                } else {
                    let (rx, ry) = rot(x, y, bearing_deg);
                    cx += rx;
                    cy += ry;
                    cmd = Some(b'l');
                }
                sx = cx;
                sy = cy;
                let _ = write!(out, "M{} {} ", num(cx), num(cy));
            }
            b'L' | b'l' => {
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                if c == b'L' {
                    cx = x;
                    cy = y;
                } else {
                    let (rx, ry) = rot(x, y, bearing_deg);
                    cx += rx;
                    cy += ry;
                }
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            b'H' | b'h' => {
                let Some(x) = parse_num(&mut i) else { break; };
                if c == b'H' {
                    cx = x;
                } else {
                    let (rx, ry) = rot(x, 0.0, bearing_deg);
                    cx += rx;
                    cy += ry;
                }
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            b'V' | b'v' => {
                let Some(y) = parse_num(&mut i) else { break; };
                if c == b'V' {
                    cy = y;
                } else {
                    let (rx, ry) = rot(0.0, y, bearing_deg);
                    cx += rx;
                    cy += ry;
                }
                let _ = write!(out, "L{} {} ", num(cx), num(cy));
            }
            b'C' | b'c' => {
                let Some(x1) = parse_num(&mut i) else { break; };
                let Some(y1) = parse_num(&mut i) else { break; };
                let Some(x2) = parse_num(&mut i) else { break; };
                let Some(y2) = parse_num(&mut i) else { break; };
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                let (ax1, ay1, ax2, ay2, ax, ay) = if c == b'C' {
                    (x1, y1, x2, y2, x, y)
                } else {
                    let (rx1, ry1) = rot(x1, y1, bearing_deg);
                    let (rx2, ry2) = rot(x2, y2, bearing_deg);
                    let (rx, ry) = rot(x, y, bearing_deg);
                    (cx + rx1, cy + ry1, cx + rx2, cy + ry2, cx + rx, cy + ry)
                };
                cx = ax;
                cy = ay;
                let _ = write!(out, "C{} {} {} {} {} {} ", num(ax1), num(ay1), num(ax2), num(ay2), num(ax), num(ay));
            }
            b'S' | b's' => {
                let Some(x2) = parse_num(&mut i) else { break; };
                let Some(y2) = parse_num(&mut i) else { break; };
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                let (ax2, ay2, ax, ay) = if c == b'S' {
                    (x2, y2, x, y)
                } else {
                    let (rx2, ry2) = rot(x2, y2, bearing_deg);
                    let (rx, ry) = rot(x, y, bearing_deg);
                    (cx + rx2, cy + ry2, cx + rx, cy + ry)
                };
                cx = ax;
                cy = ay;
                let _ = write!(out, "S{} {} {} {} ", num(ax2), num(ay2), num(ax), num(ay));
            }
            b'Q' | b'q' => {
                let Some(x1) = parse_num(&mut i) else { break; };
                let Some(y1) = parse_num(&mut i) else { break; };
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                let (ax1, ay1, ax, ay) = if c == b'Q' {
                    (x1, y1, x, y)
                } else {
                    let (rx1, ry1) = rot(x1, y1, bearing_deg);
                    let (rx, ry) = rot(x, y, bearing_deg);
                    (cx + rx1, cy + ry1, cx + rx, cy + ry)
                };
                cx = ax;
                cy = ay;
                let _ = write!(out, "Q{} {} {} {} ", num(ax1), num(ay1), num(ax), num(ay));
            }
            b'T' | b't' => {
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                if c == b'T' {
                    cx = x;
                    cy = y;
                } else {
                    let (rx, ry) = rot(x, y, bearing_deg);
                    cx += rx;
                    cy += ry;
                }
                let _ = write!(out, "T{} {} ", num(cx), num(cy));
            }
            b'A' | b'a' => {
                let Some(rx) = parse_num(&mut i) else { break; };
                let Some(ry) = parse_num(&mut i) else { break; };
                let Some(x_rot) = parse_num(&mut i) else { break; };
                let Some(large) = parse_flag(&mut i) else { break; };
                let Some(sweep) = parse_flag(&mut i) else { break; };
                let Some(x) = parse_num(&mut i) else { break; };
                let Some(y) = parse_num(&mut i) else { break; };
                let (ax, ay, rot_deg) = if c == b'A' {
                    (x, y, x_rot)
                } else {
                    let (dx, dy) = rot(x, y, bearing_deg);
                    (cx + dx, cy + dy, x_rot + bearing_deg)
                };
                cx = ax;
                cy = ay;
                let _ = write!(out, "A{} {} {} {} {} {} {} ", num(rx), num(ry), num(rot_deg), large, sweep, num(ax), num(ay));
            }
            _ => break,
        }
    }
    Some(out)
}

/// The path data `d` up to its first error (SVG 2 paths.html#PathDataErrorHandling).
fn parse_path_prefix(d: &str) -> kurbo::BezPath {
    use svgtypes::SimplePathSegment::*;
    let rewritten = rewrite_bearing_commands(d);
    let d = rewritten.as_deref().unwrap_or(d);
    let mut path = kurbo::BezPath::new();
    for segment in svgtypes::SimplifyingPathParser::from(d) {
        let Ok(segment) = segment else {
            break;
        };
        match segment {
            MoveTo { x, y } => path.move_to((x, y)),
            LineTo { x, y } => path.line_to((x, y)),
            CurveTo { x1, y1, x2, y2, x, y } => path.curve_to((x1, y1), (x2, y2), (x, y)),
            Quadratic { x1, y1, x, y } => path.quad_to((x1, y1), (x, y)),
            ClosePath => path.close_path(),
        }
    }
    path
}

/// Reverses both subpath order and each subpath's direction (SVG 2 `<textPath side="right">`).
fn reverse_bez_path(path: &kurbo::BezPath) -> kurbo::BezPath {
    let mut subpaths: Vec<kurbo::BezPath> = Vec::new();
    for el in path.elements() {
        if matches!(el, kurbo::PathEl::MoveTo(_)) || subpaths.is_empty() {
            subpaths.push(kurbo::BezPath::new());
        }
        if let Some(last) = subpaths.last_mut() {
            last.push(*el);
        }
    }
    let mut out = kurbo::BezPath::new();
    for sub in subpaths.into_iter().rev() {
        out.extend(sub.reverse_subpaths().elements().iter().copied());
    }
    out
}

/// The length of an ellipse as usvg draws it: four quarter arcs, each as cubic curves.
fn oval_length(cx: f64, cy: f64, rx: f64, ry: f64) -> f64 {
    let (rx, ry) = (rx.max(0.0), ry.max(0.0));
    let d = format!(
        "M{} {} A{rx} {ry} 0 0 1 {} {} A{rx} {ry} 0 0 1 {} {} A{rx} {ry} 0 0 1 {} {} A{rx} {ry} 0 0 1 {} {} Z",
        cx + rx,
        cy,
        cx,
        cy + ry,
        cx - rx,
        cy,
        cx,
        cy - ry,
        cx + rx,
        cy
    );
    parse_path_prefix(&d).perimeter(1.0e-7)
}

/// The length of a shape's outline in user units, from its geometry attributes in user units
/// (`None` when they are not, or the element is no basic shape or path).
fn shape_length(data: &ElementData) -> Option<f64> {
    use kurbo::Ellipse;
    const ACCURACY: f64 = 1.0e-7;
    let number = |name: &str| -> Option<f64> {
        let value = data.attr(markup5ever::LocalName::from(name))?.trim();
        value.strip_suffix("px").unwrap_or(value).trim().parse::<f64>().ok().filter(|n| n.is_finite())
    };
    let or_zero = |name: &str| number(name).unwrap_or(0.0);
    let length = match data.name.local.as_ref() {
        "path" => parse_path_prefix(data.attr(markup5ever::LocalName::from("d"))?).perimeter(ACCURACY),
        "line" => (or_zero("x2") - or_zero("x1")).hypot(or_zero("y2") - or_zero("y1")),
        // The quarter arcs usvg draws them with (as cubics), so that dashes measured along them
        // end where the drawn outline does.
        "circle" => oval_length(or_zero("cx"), or_zero("cy"), number("r")?, number("r")?),
        "ellipse" => oval_length(or_zero("cx"), or_zero("cy"), number("rx")?, number("ry")?),
        "rect" => {
            let (w, h) = (number("width")?.max(0.0), number("height")?.max(0.0));
            // An `auto` radius is the other one's; both are at most half the side.
            let (rx, ry) = match (number("rx"), number("ry")) {
                (None, None) => (0.0, 0.0),
                (Some(r), None) | (None, Some(r)) => (r, r),
                (Some(rx), Some(ry)) => (rx, ry),
            };
            let (rx, ry) = (rx.clamp(0.0, w / 2.0), ry.clamp(0.0, h / 2.0));
            if rx == 0.0 || ry == 0.0 {
                2.0 * (w + h)
            } else {
                2.0 * (w - 2.0 * rx) + 2.0 * (h - 2.0 * ry) + Ellipse::new((0.0, 0.0), (rx, ry), 0.0).perimeter(ACCURACY)
            }
        }
        "polyline" | "polygon" => {
            let points: Vec<(f64, f64)> = svgtypes::PointsParser::from(data.attr(markup5ever::LocalName::from("points"))?).collect();
            let mut length: f64 = points.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum();
            if &*data.name.local == "polygon" && points.len() > 2 {
                let (first, last) = (points[0], points[points.len() - 1]);
                length += (first.0 - last.0).hypot(first.1 - last.1);
            }
            length
        }
        _ => return None,
    };
    length.is_finite().then_some(length)
}

/// How `pathLength` rescales distances along a shape (SVG 2 paths.html#PathLengthAttribute):
/// the factor the shape's own length is over `pathLength`, infinity for a `pathLength` of zero
/// ("a scaling factor of infinity"). `None` without a valid (not negative) one, or when the
/// shape's length is not known.
fn path_length_scale(data: &ElementData, style: Option<&ComputedValues>) -> Option<f64> {
    use style::values::generics::length::GenericLengthOrNumber;
    use style::values::generics::svg::GenericSVGPathLength;

    let css_declared = style.and_then(|s| match s.get_svg().path_length {
        GenericSVGPathLength::None => None,
        GenericSVGPathLength::Value(GenericLengthOrNumber::Length(l)) => {
            let zoom = f64::from(s.effective_zoom.value());
            Some(f64::from(l.0.px()) / zoom)
        }
        GenericSVGPathLength::Value(GenericLengthOrNumber::Number(n)) => Some(f64::from(n.0)),
    });
    let declared: f64 = css_declared
        .or_else(|| {
            data.attr(local_name!("style")).and_then(|style| {
                style.split(';').rev().find_map(|decl| {
                    let (name, val) = decl.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("path-length") {
                        let v = val.trim();
                        v.strip_suffix("px").unwrap_or(v).trim().parse::<f64>().ok()
                    } else {
                        None
                    }
                })
            })
        })
        .or_else(|| {
            data.attr(markup5ever::LocalName::from("pathLength"))
                .and_then(|s| s.trim().parse().ok())
        })?;
    if !declared.is_finite() || declared < 0.0 {
        return None;
    }
    let length = shape_length(data)?;
    if declared == 0.0 {
        return Some(f64::INFINITY);
    }
    (length > 0.0).then(|| length / declared)
}

/// A computed `stroke-dasharray` (`stroke-dashoffset`) value with its distances scaled by
/// `factor`, a shape's `pathLength` scale: a dash pattern of infinite length is a solid line.
/// Values that are not plain lengths (percentages) are kept.
fn scale_dash(id: LonghandId, value: String, factor: f64) -> String {
    let offset = id == LonghandId::StrokeDashoffset;
    if value == "none" {
        return value;
    }
    if !factor.is_finite() {
        return if offset { "0".to_string() } else { "none".to_string() };
    }
    let scaled: Option<Vec<String>> = value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|token| !token.is_empty())
        .map(|token| token.strip_suffix("px").unwrap_or(token).parse::<f64>().ok().map(|n| num(n * factor)))
        .collect();
    match scaled {
        Some(parts) if !parts.is_empty() => parts.join(","),
        _ => value,
    }
}

/// Whether a `viewBox` value is four numbers of which the width or the height is zero (the
/// others are invalid, and ignored): the same test as `SvgIntrinsicDimensions::degenerate_view_box`.
fn is_degenerate_view_box(value: &str) -> bool {
    let mut numbers = svgtypes::NumberListParser::from(value);
    let mut next = || numbers.next()?.ok();
    let (Some(_), Some(_), Some(w), Some(h)) = (next(), next(), next(), next()) else {
        return false;
    };
    numbers.next().is_none() && w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0 && (w == 0.0 || h == 0.0)
}

/// Whether a `gradientTransform`/`patternTransform` attribute value is specified: a transform
/// list that is not blank. Anything else is an invalid CSS declaration, which is ignored, so the
/// paint server's template (`href`) supplies the value (SVG 2 pservers.html#PaintServerTemplates).
fn is_specified_transform(value: &str) -> bool {
    !value.trim().is_empty() && is_transform_list(value)
}

/// Whether the transform list `value` can be inverted: a paint server whose transform cannot is
/// invalid (CSS Transforms 1: a non-invertible matrix cannot map the paint), and paints its
/// fallback.
fn is_invertible_transform(value: &str) -> bool {
    value.parse::<svgtypes::Transform>().map_or(true, |t| {
        let determinant = t.a * t.d - t.b * t.c;
        determinant.is_finite() && determinant != 0.0
    })
}

/// An SVG `transform` attribute value as the CSS transform list it is (SVG 2 coords.html
/// #TransformProperty), or `None` when it is no transform list. SVG's list takes unitless
/// lengths and angles (`translate(10 20)`, `rotate(45)`) and a three-argument `rotate`, which
/// CSS's grammar does not, so each function is written out in CSS's (as svgtypes splits them): a
/// `translate` stays a function of lengths, which a `zoom` scales, as the `transform` property's.
pub(crate) fn transform_attribute_as_css(value: &str) -> Option<String> {
    use svgtypes::TransformListToken::*;
    // An empty list is the identity: no transform, not a stacking context.
    if value.trim().is_empty() || !is_transform_list(value) {
        return None;
    }
    let mut css = String::new();
    for token in svgtypes::TransformListParser::from(value) {
        if !css.is_empty() {
            css.push(' ');
        }
        let _ = match token.ok()? {
            Matrix { a, b, c, d, e, f } => write!(css, "matrix({a}, {b}, {c}, {d}, {e}, {f})"),
            Translate { tx, ty } => write!(css, "translate({tx}px, {ty}px)"),
            Scale { sx, sy } => write!(css, "scale({sx}, {sy})"),
            Rotate { angle } => write!(css, "rotate({angle}deg)"),
            SkewX { angle } => write!(css, "skewX({angle}deg)"),
            SkewY { angle } => write!(css, "skewY({angle}deg)"),
        };
    }
    Some(css)
}

/// The property names this module writes itself (from computed values), as
/// usvg reads them from a `style` attribute.
fn is_handled_property(name: &str) -> bool {
    STYLE_PROPERTIES.iter().any(|&(_, n)| n == name)
        || matches!(
            name,
            "transform" | "translate" | "rotate" | "scale" | "transform-origin" | "transform-box"
                | "clip-path" | "mask" | "mask-image" | "x" | "y" | "width" | "height" | "cx" | "cy"
                | "r" | "rx" | "ry" | "d" | "baseline-shift"
                // Its longhands are written instead (usvg reads no line height in it).
                | "font"
        )
}

/// An element's `style` attribute without the declarations of the properties
/// this module writes itself: Stylo parsed those, and those it rejected
/// (`transform: scale(invalid)`) must not reach usvg either (which would read
/// `transform` in CSS syntax as an invalid transform attribute). The others
/// (`stop-color`, `marker-end`, ... which Stylo does not parse for servo) stay.
fn without_handled_declarations(style: &str) -> String {
    let mut out = String::with_capacity(style.len());
    let (mut depth, mut quote, mut start) = (0usize, None, 0usize);
    let mut declarations = Vec::new();
    for (i, c) in style.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => {
                declarations.push(&style[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    declarations.push(&style[start..]);
    for declaration in declarations {
        let name = declaration.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        if declaration.trim().is_empty() || is_handled_property(&name) {
            continue;
        }
        out.push_str(declaration.trim());
        out.push(';');
    }
    out
}

/// A number for SVG source: no exponent, and short.
fn num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let rounded = (v * 1e6).round() / 1e6;
    let s = format!("{rounded:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

/// An element's property written from CSS in place of its own attribute of
/// that name: as that attribute, or (for presentation attributes, which a
/// declaration of the element's own `style` attribute would override) as a
/// declaration after the `style` attribute's own.
struct Rewrite {
    name: &'static str,
    value: Option<String>,
    in_style: bool,
}

/// pyro: whether `node` is inside an SVG `<text>`.
fn in_text(node: &Node) -> bool {
    let mut parent = node.parent;
    while let Some(id) = parent {
        let p = &node.tree()[id];
        match p.element_data() {
            Some(data) if data.name.ns == ns!(svg) && &*data.name.local == "text" => return true,
            Some(data) if data.name.ns == ns!(svg) => parent = p.parent,
            _ => return false,
        }
    }
    false
}

/// pyro: applies CSS `text-transform` (uppercase, lowercase, capitalize) from `node`'s parent
/// element to SVG text content.
fn apply_svg_text_transform<'a>(node: &Node, text: &'a str) -> std::borrow::Cow<'a, str> {
    use style::values::specified::text::TextTransformCase;
    let Some(parent) = node.parent else {
        return std::borrow::Cow::Borrowed(text);
    };
    let Some(style) = node.tree()[parent].primary_styles() else {
        return std::borrow::Cow::Borrowed(text);
    };
    match style.get_inherited_text().text_transform.case() {
        TextTransformCase::None | TextTransformCase::MathAuto => std::borrow::Cow::Borrowed(text),
        TextTransformCase::Uppercase => std::borrow::Cow::Owned(text.to_uppercase()),
        TextTransformCase::Lowercase => std::borrow::Cow::Owned(text.to_lowercase()),
        TextTransformCase::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut start_of_word = true;
            for ch in text.chars() {
                if ch.is_alphanumeric() {
                    if start_of_word {
                        for up in ch.to_uppercase() {
                            out.push(up);
                        }
                        start_of_word = false;
                    } else {
                        out.push(ch);
                    }
                } else {
                    out.push(ch);
                    if ch.is_whitespace() || ch.is_ascii_punctuation() {
                        start_of_word = true;
                    }
                }
            }
            std::borrow::Cow::Owned(out)
        }
    }
}

impl<'a> Writer<'a> {
    fn finish(&mut self) -> String {
        let mut out = std::mem::take(&mut self.out);
        if !self.defs.is_empty() {
            // Before the root's end tag (or as its children when it had none). pyro: the root
            // is not always an `<svg>`: a `<symbol>` or `<g>` a `<use>` of another `<svg>`
            // references is written as a root too (`with_cross_svg_references`).
            let tag = self.root.element_data().map_or("svg", |data| data.name.local.as_ref());
            if let Some(end) = out.rfind(&format!("</{tag}>")) {
                out.insert_str(end, &format!("<defs>{}</defs>", self.defs));
            } else if let Some(end) = out.rfind("/>") {
                out.replace_range(end..end + 2, &format!("><defs>{}</defs></{tag}>", self.defs));
            }
        }
        out
    }

    /// A `<path>` of the data of a `<textPath path="...">` (or reversed `<textPath side="right">`)
    /// in `defs` (SVG 2 text.html#TextPathElementPathAttribute / #TextPathElementSideAttribute:
    /// usvg reads `href` only). Path data is used up to its first error (paths.html#PathDataErrorHandling);
    /// data with no valid segment (empty, blank, `Invalid path`) is no path: `None`, and the `href` is used.
    fn text_path_definition(&mut self, path: &str, reverse: bool, extra_attrs: Option<(&str, Option<&str>)>) -> Option<String> {
        let mut path = parse_path_prefix(path);
        if path.elements().is_empty() {
            return None;
        }
        if reverse {
            path = reverse_bez_path(&path);
        }
        let id = self.new_id("textpath");
        let _ = write!(self.defs, "<path id=\"{id}\" d=\"{}\"", path.to_svg());
        if let Some((transform, path_length)) = extra_attrs {
            if !transform.is_empty() {
                self.defs.push_str(" transform=\"");
                encode_quoted_attribute_to_string(transform, &mut self.defs);
                self.defs.push('"');
            }
            if let Some(pl) = path_length {
                self.defs.push_str(" pathLength=\"");
                encode_quoted_attribute_to_string(pl, &mut self.defs);
                self.defs.push('"');
            }
        }
        self.defs.push_str("/>");
        Some(id)
    }

    /// Rewrites a `<text>` wrapping a single horizontal LTR `<textPath>` (without overflow
    /// clipping) onto exact linear `(x, y)` positioning so `usvg` does not approximate the
    /// straight line with `0.33/0.66` cubic Beziers and `inv_arclen`.
    fn straight_line_text_path(
        &mut self,
        node: &Node,
        data: &ElementData,
        style: &ComputedValues,
    ) -> Option<(f64, f64)> {
        use style::computed_values::{direction, white_space_collapse, writing_mode};
        use style::values::specified::svg::TextAnchor;

        if style.get_inherited_box().writing_mode != writing_mode::T::HorizontalTb
            || style.get_inherited_box().direction != direction::T::Ltr
            || style.get_inherited_text().white_space_collapse != white_space_collapse::T::Collapse
            || !style.get_text().text_decoration_line.is_empty()
        {
            return None;
        }
        if ["dx", "dy", "rotate", "textLength"]
            .iter()
            .any(|name| data.attr(markup5ever::LocalName::from(*name)).is_some())
        {
            return None;
        }
        let parse_single_coord = |attr: Option<&str>| -> Option<f64> {
            let Some(raw) = attr else { return Some(0.0); };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Some(0.0);
            }
            let mut parts = trimmed
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty());
            let first = parts.next()?;
            if parts.next().is_some() {
                return None;
            }
            first
                .strip_suffix("px")
                .unwrap_or(first)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
        };
        let chunk_x = parse_single_coord(data.attr(local_name!("x")))?;
        parse_single_coord(data.attr(local_name!("y")))?;

        let mut tp_node: Option<&Node> = None;
        for &child_id in &node.children {
            let child = &node.tree()[child_id];
            match &child.data {
                NodeData::Text(t) if t.content.chars().all(|c| c.is_ascii_whitespace()) => {}
                NodeData::Element(el)
                    if el.name.ns == ns!(svg)
                        && &*el.name.local == "textPath"
                        && tp_node.is_none()
                        && child.primary_styles().is_some_and(|s| !s.clone_display().is_none()) =>
                {
                    tp_node = Some(child);
                }
                _ => return None,
            }
        }
        let tp_node = tp_node?;
        let tp_data = tp_node.element_data()?;
        let tp_style = tp_node.primary_styles()?;
        if tp_style.get_inherited_box().writing_mode != writing_mode::T::HorizontalTb
            || tp_style.get_inherited_box().direction != direction::T::Ltr
            || tp_style.get_inherited_text().white_space_collapse != white_space_collapse::T::Collapse
            || !tp_style.get_text().text_decoration_line.is_empty()
            || tp_data
                .attr(markup5ever::LocalName::from("side"))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("right"))
            || ["dx", "dy", "rotate", "textLength"]
                .iter()
                .any(|name| tp_data.attr(markup5ever::LocalName::from(*name)).is_some())
        {
            return None;
        }

        let mut tp_text = String::new();
        for &child_id in &tp_node.children {
            let NodeData::Text(t) = &tp_node.tree()[child_id].data else {
                return None;
            };
            tp_text.push_str(&t.content);
        }
        if tp_text.is_empty()
            || tp_text.starts_with(|c: char| c.is_ascii_whitespace())
            || tp_text.ends_with(|c: char| c.is_ascii_whitespace())
            || tp_text.contains(['\n', '\r', '\t'])
            || tp_text.contains("  ")
            || tp_text.chars().any(|c| {
                matches!(
                    c as u32,
                    0x0590..=0x08FF | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
                )
            })
        {
            return None;
        }

        let inline_bez = tp_data
            .attr(markup5ever::LocalName::from("path"))
            .map(parse_path_prefix)
            .filter(|p| !p.elements().is_empty());
        let (bez, pl_scale) = if let Some(bez) = inline_bez {
            (bez, None)
        } else {
            let href = tp_data.attr(local_name!("href")).or_else(|| {
                tp_data
                    .attrs()
                    .iter()
                    .find(|a| &*a.name.local == "href")
                    .map(|a| a.value.as_str())
            })?;
            let id = href.trim().strip_prefix('#')?;
            let target_node = self.element_node(id)?;
            let target_data = target_node.element_data()?;
            if target_data.name.ns != ns!(svg) || &*target_data.name.local != "path" {
                return None;
            }
            let d = target_data.attr(local_name!("d"))?;
            let mut bez = parse_path_prefix(d);
            let transform = if let Some(target_style) = target_node.primary_styles() {
                if !matches!(
                    target_style.get_box().offset_path,
                    style::values::generics::motion::GenericOffsetPath::None
                ) {
                    return None;
                }
                let target_author = match &self.guard {
                    Some(guard) => author_longhands(&target_style, guard),
                    None => Vec::new(),
                };
                if TRANSFORM_PROPERTIES.iter().any(|p| target_author.contains(p)) {
                    let under_root = target_node.parent.is_some_and(|p| p == self.root.id);
                    let mut unused_id = None;
                    self.compute_transform_matrix(
                        target_node,
                        target_data,
                        "path",
                        "transform",
                        &target_style,
                        &target_author,
                        &mut unused_id,
                        under_root,
                    )
                    .unwrap_or(Affine::IDENTITY)
                } else {
                    target_data
                        .attr(local_name!("transform"))
                        .filter(|v| is_transform_list(v))
                        .and_then(|v| v.parse::<svgtypes::Transform>().ok())
                        .map(|t| Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]))
                        .unwrap_or(Affine::IDENTITY)
                }
            } else {
                if target_data
                    .attr(local_name!("style"))
                    .is_some_and(|s| s.to_ascii_lowercase().contains("transform"))
                {
                    return None;
                }
                target_data
                    .attr(local_name!("transform"))
                    .filter(|v| is_transform_list(v))
                    .and_then(|v| v.parse::<svgtypes::Transform>().ok())
                    .map(|t| Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]))
                    .unwrap_or(Affine::IDENTITY)
            };
            if transform != Affine::IDENTITY {
                bez.apply_affine(transform);
            }
            let pl = path_length_scale(
                target_data,
                target_node.primary_styles().as_deref().map(|s| &**s),
            );
            (bez, pl)
        };

        let [kurbo::PathEl::MoveTo(p0), kurbo::PathEl::LineTo(p1)] = bez.elements() else {
            return None;
        };
        let dx = p1.x - p0.x;
        let dy = p1.y - p0.y;
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 || dy.abs() > 1e-6 || dx <= 0.0 {
            return None;
        }

        let start_offset = match tp_data
            .attr(markup5ever::LocalName::from("startOffset"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => 0.0,
            Some(raw) => {
                if let Some(pct) = raw.strip_suffix('%') {
                    let pct = pct.trim().parse::<f64>().ok()?;
                    len * (pct / 100.0)
                } else {
                    let offset = raw.strip_suffix("px").unwrap_or(raw).trim().parse::<f64>().ok()?;
                    if let Some(factor) = pl_scale {
                        match (factor.is_finite(), offset == 0.0) {
                            (true, _) => offset * factor,
                            (false, true) => 0.0,
                            (false, false) => return None,
                        }
                    } else {
                        offset
                    }
                }
            }
        };
        if !start_offset.is_finite() || start_offset < 0.0 || start_offset >= len {
            return None;
        }

        let clusters = super::svg_text_layout::shape_cluster_advances(tp_node, &tp_text)?;
        let total_adv: f64 = clusters.iter().map(|(_, a)| *a).sum();
        if !total_adv.is_finite() || total_adv <= 0.0 {
            return None;
        }
        let anchor_shift = match style.get_inherited_svg().text_anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -0.5 * total_adv,
            TextAnchor::End => -total_adv,
        };
        let effective_start = chunk_x + start_offset + anchor_shift;
        let effective_end = effective_start + total_adv;
        if effective_start < 0.0 || effective_end > len {
            return None;
        }

        Some((p0.x + chunk_x + start_offset, p0.y))
    }

    fn new_id(&mut self, kind: &str) -> String {
        self.next_id += 1;
        format!("__pyro_{kind}_{}", self.next_id)
    }

    fn write_node(&mut self, node: &Node, nesting: usize) {
        match &node.data {
            NodeData::Text(data) => {
                // pyro (SECURITY): no style sheet text in a source without filters
                // (`svg_source_without_filters`): a rule's `!important` filter would beat the writer's.
                // Also omit `<style>` text whenever Stylo's guard is active (`self.guard.is_some()`),
                // because the page's cascade (including these rules) is already written onto every
                // element's `style` attribute; keeping `<style>` would let `usvg` re-apply root
                // `transform` / `filter` rules on `<svg>` a second time (WPT `non-scaling-stroke-004`).
                if (NO_FILTERS.with(|flag| flag.get()) || self.guard.is_some())
                    && node
                        .parent
                        .and_then(|parent| node.tree()[parent].element_data())
                        .is_some_and(|parent| parent.name.ns == ns!(svg) && &*parent.name.local == "style")
                {
                    return;
                }
                // pyro: selected text in its `::selection` paint (`inline_svg_with_selection`).
                let selected = SELECTED_SVG_TEXT.with(|cell| cell.borrow().get(&node.id).cloned());
                // pyro: a `::selection` shadow's copy: the text outside the selection unpainted.
                if self.shadow_copy.is_some_and(|shadow| shadow.selected_only) {
                    let content = data.content.as_str();
                    let (from, to) = match &selected {
                        Some(selected) => {
                            let byte = |utf16: usize| utf16_to_byte(content, utf16);
                            let from = byte(selected.from);
                            (from, selected.to.map_or(content.len(), byte).max(from))
                        }
                        None => (content.len(), content.len()),
                    };
                    for (part, painted) in [(&content[..from], false), (&content[from..to], true), (&content[to..], false)] {
                        if part.is_empty() {
                            continue;
                        }
                        if painted {
                            encode_text_to_string(part, &mut self.out);
                        } else {
                            self.out.push_str("<tspan fill=\"none\" stroke=\"none\">");
                            encode_text_to_string(part, &mut self.out);
                            self.out.push_str("</tspan>");
                        }
                    }
                    return;
                }
                // pyro: apply CSS `text-transform` to SVG `<text>` / `<tspan>` text (CSS Text 3).
                let transformed: std::borrow::Cow<'_, str> = if in_text(node) {
                    apply_svg_text_transform(node, data.content.as_str())
                } else {
                    std::borrow::Cow::Borrowed(data.content.as_str())
                };
                match selected.filter(|_| in_text(node) && self.shadow_copy.is_none()) {
                    Some(SelectedSvgText { from, to, attrs, .. }) => {
                        let content = transformed.as_ref();
                        let byte = |utf16: usize| utf16_to_byte(content, utf16);
                        let (from, to) = (byte(from), to.map_or(content.len(), byte));
                        encode_text_to_string(&content[..from], &mut self.out);
                        let _ = write!(self.out, "<tspan{attrs}>");
                        encode_text_to_string(&content[from..to.max(from)], &mut self.out);
                        self.out.push_str("</tspan>");
                        let _ = encode_text_to_string(&content[to.max(from)..], &mut self.out);
                    }
                    None => {
                        let content = transformed.as_ref();
                        if in_text(node)
                            && self.pending_first_letter.is_some()
                            && let Some((idx, ch)) = content.char_indices().find(|(_, c)| !c.is_whitespace())
                            && let Some(fl_style) = self.pending_first_letter.take()
                        {
                            let end = idx + ch.len_utf8();
                            let _ = encode_text_to_string(&content[..idx], &mut self.out);
                            self.out.push_str("<tspan style=\"");
                            encode_quoted_attribute_to_string(&fl_style, &mut self.out);
                            self.out.push_str("\">");
                            let _ = encode_text_to_string(&content[idx..end], &mut self.out);
                            self.out.push_str("</tspan>");
                            let _ = encode_text_to_string(&content[end..], &mut self.out);
                        } else {
                            let _ = encode_text_to_string(content, &mut self.out);
                        }
                    }
                }
            }
            NodeData::Element(data) => self.write_element(node, data, nesting),
            _ => {}
        }
    }

    fn write_element(&mut self, node: &Node, data: &ElementData, nesting: usize) {
        // pyro: `display: contents` on an SVG element (CSS Display 3, appendix B): a `<g>`,
        // `<tspan>`, `<a>` or nested `<svg>` is unboxed (its children render in its place, without
        // its own attributes or effects); a `<use>` renders its reference without its own
        // effects; any other element renders nothing (WPT css-display
        // `display-contents-svg-elements`).
        if nesting > 0
            && data.name.ns == ns!(svg)
            && node.primary_styles().is_some_and(|style| style.clone_display().is_contents())
        {
            match data.name.local.as_ref() {
                "g" | "tspan" | "a" | "svg" => {
                    // Its children still inherit from it: a bare wrapper (a `<tspan>` in text, else
                    // a `<g>`) carries the inherited properties declared on it, nothing else
                    // (WPT css-display `display-contents-svg-tspan-text-fill`).
                    let wrapper = if matches!(data.name.local.as_ref(), "tspan" | "a") && in_text(node) { "tspan" } else { "g" };
                    let mut declarations = String::new();
                    if let (Some(style), Some(guard)) = (node.primary_styles(), &self.guard) {
                        let author = author_longhands(&style, guard);
                        for &(id, name) in STYLE_PROPERTIES {
                            if id.inherited() && author.contains(&id) {
                                let _ = write!(declarations, "{name}:{};", computed_value(&style, id));
                            }
                        }
                    }
                    let _ = write!(self.out, "<{wrapper}");
                    if !declarations.is_empty() {
                        self.out.push_str(" style=\"");
                        encode_quoted_attribute_to_string(&declarations, &mut self.out);
                        self.out.push('"');
                    }
                    self.out.push('>');
                    for &child_id in &node.children {
                        self.write_node(&node.tree()[child_id], nesting + 1);
                    }
                    let _ = write!(self.out, "</{wrapper}>");
                }
                "use" => {
                    self.out.push_str("<use");
                    for attr in data.attrs() {
                        let name = attr.name.local.as_ref();
                        if matches!(name, "href" | "x" | "y" | "width" | "height") {
                            let _ = write!(self.out, " {}=\"", if name == "href" { "href" } else { name });
                            encode_quoted_attribute_to_string(&attr.value, &mut self.out);
                            self.out.push('"');
                        }
                    }
                    self.out.push_str(" />");
                }
                _ => {}
            }
            return;
        }
        // A `<text>`'s `text-shadow`: a copy of it before it, moved by the offset and painted
        // in the shadow's colour ([`text_shadow`]).
        if nesting > 0
            && self.shadow_copy.is_none()
            && data.name.ns == ns!(svg)
            && &*data.name.local == "text"
            && in_group_container(node)
        {
            let mut shadows = node.primary_styles().map(|style| text_shadows(&style, node.id)).unwrap_or_default();
            // pyro: the shadows of its selected text's `::selection` style, under its own (as
            // Chromium paints them; WPT css-pseudo `svg-text-selection-shadow`).
            let selection_shadows = SELECTED_SVG_TEXT.with(|cell| {
                let selected = cell.borrow();
                if selected.is_empty() {
                    return Vec::new();
                }
                let mut stack = vec![node.id];
                while let Some(id) = stack.pop() {
                    if let Some(found) = selected.get(&id).filter(|found| !found.shadows.is_empty()) {
                        return found.shadows.clone();
                    }
                    stack.extend(node.tree()[id].children.iter().copied());
                }
                Vec::new()
            });
            shadows.extend(selection_shadows.into_iter().map(|shadow| TextShadow { root: node.id, selected_only: true, ..shadow }));
            for shadow in shadows.into_iter().rev() {
                let _ = write!(self.out, "<g transform=\"translate({} {})\"", num(shadow.dx), num(shadow.dy));
                if shadow.deviation > 0.0 {
                    let filter_id = self.new_id("ts");
                    let _ = write!(
                        self.defs,
                        "<filter id=\"{filter_id}\" color-interpolation-filters=\"sRGB\" x=\"-100%\" y=\"-100%\" width=\"300%\" height=\"300%\"><feGaussianBlur stdDeviation=\"{}\"/></filter>",
                        num(shadow.deviation)
                    );
                    let _ = write!(self.out, " filter=\"url(#{filter_id})\"");
                }
                self.out.push('>');
                self.shadow_copy = Some(shadow);
                self.write_element(node, data, nesting);
                self.shadow_copy = None;
                self.out.push_str("</g>");
            }
        }
        let styles = node.primary_styles().map(|s| ServoArc::clone(&*s));
        let is_svg = data.name.ns == ns!(svg);
        let is_root = nesting == 0;
        let orig_tag = data.name.local.as_ref();
        // SVG 2 / Blink: paint servers and resource containers placed inside non-container
        // elements (e.g. `<linearGradient>` inside `<text>`) are not in the render tree and
        // must not be referenced or inherited from.
        if is_svg
            && !is_root
            && matches!(orig_tag, "linearGradient" | "radialGradient")
            && !in_svg_resource_container(node)
        {
            return;
        }
        // Consume any `<use>` size override handed to this direct shadow child.
        let direct_use_size = self.use_size_override.take();
        if is_svg && !is_root && orig_tag == "symbol" && direct_use_size.is_some() {
            if styles.as_ref().is_some_and(|s| s.clone_display().is_none()) {
                return;
            }
        }
        let parent_is_clip_path = node
            .parent
            .and_then(|p| node.tree()[p].element_data())
            .is_some_and(|e| e.name.ns == ns!(svg) && &*e.name.local == "clipPath");
        let expand_use_shadow = is_svg
            && !is_root
            && orig_tag == "use"
            && node.is_shadow_host()
            && !node.children.is_empty()
            && !parent_is_clip_path
            && !subtree_uses_context_paint(node);
        let tag = if expand_use_shadow {
            "g"
        } else if is_svg && !is_root && orig_tag == "symbol" && direct_use_size.is_some() {
            "svg"
        } else {
            orig_tag
        };
        // pyro: SVG 2 § 5.6: a `<use>` referencing a `<symbol>` with `display: none` renders
        // nothing (usvg ignores `display="none"` on `<symbol>` when expanding `<use>`).
        // Also inherit the `<symbol>`'s `width`/`height` attributes when `<use>` omits them,
        // since usvg otherwise sizes `<use>` to 100% of the viewport instead of the symbol's box.
        let mut use_symbol_size: (Option<String>, Option<String>) = (None, None);
        let mut use_target_color: Option<String> = None;
        if is_svg && !is_root && tag == "use" {
            let href = data.attr(local_name!("href")).or_else(|| {
                data.attrs().iter().find(|a| &*a.name.local == "href").map(|a| a.value.as_str())
            });
            if let Some(fragment) = href.and_then(|h| h.trim().strip_prefix('#')) {
                if let Some(target) = self.element_node(fragment) {
                    if !expand_use_shadow {
                        use_target_color = target
                            .primary_styles()
                            .map(|s| s.clone_color().to_css_string())
                            .or_else(|| target.element_data().and_then(|e| e.attr(local_name!("color"))).map(str::to_owned));
                    }
                    if let Some(sym) = target.element_data().filter(|e| e.name.ns == ns!(svg) && &*e.name.local == "symbol") {
                        if target.primary_styles().is_some_and(|s| s.clone_display().is_none()) {
                            return;
                        }
                        if data.attr(local_name!("width")).is_none() {
                            use_symbol_size.0 = sym.attr(local_name!("width")).map(str::to_owned);
                        }
                        if data.attr(local_name!("height")).is_none() {
                            use_symbol_size.1 = sym.attr(local_name!("height")).map(str::to_owned);
                        }
                    }
                }
            }
        }
        let author = match (&styles, &self.guard) {
            (Some(style), Some(guard)) if is_svg => author_longhands(style, guard),
            _ => Vec::new(),
        };
        let current_color = styles.as_ref().map(|style| style.clone_color().to_css_string());

        // A `<foreignObject>` is written as an `<image>` of its geometry whose data names it
        // ([`foreign_object_href`]): usvg applies its transform, clip path, mask, filter and
        // opacity, and anyrender_svg has blitz-paint paint its HTML content where the image is
        // (a box of the element's `width` and `height`, laid out as a root). Without a width
        // or a height it renders nothing (`auto` is 0, SVG 2).
        // One of no size is an empty group, which still paints its filter's region (as Chromium
        // does; WPT filter-effects `svg-empty-hidden-foreignobject-with-filter-001`).
        let foreign_object = is_svg && !is_root && tag == "foreignObject";
        let mut unsized_foreign_object = false;
        if foreign_object {
            // pyro: a percentage too (of the viewport; WPT css-transforms `view-box-mutation-003`)
            let size = |name: markup5ever::LocalName| {
                data.attr(name).and_then(|v| v.trim().trim_end_matches(['%']).trim_end_matches("px").parse::<f64>().ok())
            };
            let sized = |name: markup5ever::LocalName, id: LonghandId| {
                author.contains(&id) || size(name).is_some_and(|v| v > 0.0)
            };
            unsized_foreign_object =
                !sized(local_name!("width"), LonghandId::Width) || !sized(local_name!("height"), LonghandId::Height);
        }
        let foreign_object = foreign_object && !unsized_foreign_object;
        let active_linear_tp_child = self.linear_text_path && is_svg && orig_tag == "textPath";
        let tag = if active_linear_tp_child {
            "tspan"
        } else if foreign_object {
            "image"
        } else if unsized_foreign_object {
            "g"
        } else {
            tag
        };

        // Viewports for `transform-box: view-box`.
        let pushed_viewport = is_svg && tag == "svg";
        if pushed_viewport {
            let (viewport, guessed) = self.viewport_size(data, styles.as_deref(), is_root);
            self.viewports.push(viewport);
            self.viewport_guessed.push(guessed);
            if is_root {
                // In the root's box, which its user space is (without a `viewBox`).
                self.root_perspective = styles.as_deref().and_then(|style| {
                    let size = euclid::default::Rect::new(
                        euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
                        euclid::default::Size2D::new(
                            CSSPixelLength::new(viewport.0 as f32),
                            CSSPixelLength::new(viewport.1 as f32),
                        ),
                    );
                    crate::stylo_to_kurbo::resolve_perspective_matrix(style.get_box(), size)
                });
            }
        }

        let mut rewrites: Vec<Rewrite> = Vec::new();
        if let Some(w) = use_symbol_size.0 {
            rewrites.push(Rewrite { name: "width", value: Some(w), in_style: false });
        }
        if let Some(h) = use_symbol_size.1 {
            rewrites.push(Rewrite { name: "height", value: Some(h), in_style: false });
        }
        if let Some((ow, oh)) = direct_use_size {
            if is_svg && matches!(orig_tag, "symbol" | "svg") {
                if let Some(w) = ow {
                    rewrites.push(Rewrite { name: "width", value: Some(w), in_style: false });
                }
                if let Some(h) = oh {
                    rewrites.push(Rewrite { name: "height", value: Some(h), in_style: false });
                }
            }
        }
        let mut declarations = String::new();
        let mut temp_id = None;
        // pyro: a clip path that must clip the element's markers too: a group around it.
        let mut marker_clip: Option<String> = None;
        // pyro: CSS `outline` on an SVG descendant element (rendered around its fill bbox).
        let mut svg_outline: Option<(Rect, f64, f64, [u8; 4])> = None;
        if let (Some(style), true) = (&styles, is_svg) {
            if !is_root && in_group_container(node) {
                use style::values::computed::{BorderStyle, OutlineStyle};
                use style::values::generics::color::GenericColorOrAuto;
                let outline = style.get_outline();
                let w = outline.outline_width.0.to_f64_px();
                if w > 0.0 && !matches!(outline.outline_style, OutlineStyle::BorderStyle(BorderStyle::None | BorderStyle::Hidden)) {
                    let bbox = self.boxes(node, data, &mut temp_id).fill;
                    let offset = outline.outline_offset.px(w);
                    let cc = style.clone_color();
                    let abs = match &outline.outline_color.0 {
                        GenericColorOrAuto::Color(c) => c.resolve_to_absolute(&cc),
                        GenericColorOrAuto::Auto => cc,
                    };
                    let rgba = abs.as_color_color().to_rgba8();
                    svg_outline = Some((bbox, w, offset, [rgba.r, rgba.g, rgba.b, rgba.a]));
                }
            }
            // `filter` is a declaration of the `style` attribute (which wins over the `<svg>`'s
            // own style sheets, as the page's value does), or the attribute when it has
            // parentheses in parentheses, which usvg's `style` tokenizer cannot read
            // ([`nested_parentheses`]).
            if !is_root && author.contains(&LonghandId::Filter) {
                let value = filter_value(style);
                if taints_filters(style) && !self.defs.contains(TAINT_MARK) {
                    // The identity filter, over all the element can paint.
                    let _ = write!(
                        self.defs,
                        "<filter id=\"{TAINT_MARK}\" filterUnits=\"userSpaceOnUse\" x=\"-1000000\" y=\"-1000000\" \
                         width=\"2000000\" height=\"2000000\"><feOffset dx=\"0\" dy=\"0\" /></filter>"
                    );
                }
                let value = match current_color.as_deref().and_then(|c| replace_current_color(&value, c)) {
                    Some(replaced) => replaced,
                    None => value,
                };
                let in_style = !nested_parentheses(&value);
                rewrites.push(Rewrite { name: "filter", value: Some(value), in_style });
            }
            let forced_auto = node.tree().forced_colors
                && style.get_inherited_text().forced_color_adjust
                    != style::values::computed::ForcedColorAdjust::None;
            let format_srgb = |c: style::color::AbsoluteColor| {
                let rgba = c.as_color_color().to_rgba8();
                if rgba.a == 255 {
                    format!("rgb({},{},{})", rgba.r, rgba.g, rgba.b)
                } else {
                    format!("rgba({},{},{},{:.6})", rgba.r, rgba.g, rgba.b, f32::from(rgba.a) / 255.0)
                }
            };
            let dash_scale = (!is_root
                && matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"))
            .then(|| path_length_scale(data, Some(style)))
            .flatten();
            for &(id, name) in STYLE_PROPERTIES {
                // The root's box effects (`opacity`, `display`, `filter`, ...) are
                // its CSS box's, which blitz-paint applies.
                if is_root && !ROOT_PROPERTIES.contains(&id) {
                    continue;
                }
                if id == LonghandId::Filter {
                    continue;
                }
                // pyro: the dashes of a shape with `pathLength` are in its scaled distances.
                let dashed = dash_scale.is_some()
                    && matches!(id, LonghandId::StrokeDasharray | LonghandId::StrokeDashoffset);
                let modern_color_attr = matches!(id, LonghandId::Fill | LonghandId::Stroke)
                    && data.attr(markup5ever::LocalName::from(name)).is_some_and(|v| {
                        let lower = v.to_ascii_lowercase();
                        lower.contains("color-mix(")
                            || lower.contains("light-dark(")
                            || lower.contains("oklch(")
                            || lower.contains("oklab(")
                            || lower.contains("lab(")
                            || lower.contains("lch(")
                            || lower.contains("color(")
                    });
                let forced_svg_color = forced_auto
                    && matches!(
                        id,
                        LonghandId::StopColor | LonghandId::FloodColor | LonghandId::LightingColor
                    )
                    && (author.contains(&id) || data.attr(markup5ever::LocalName::from(name)).is_some())
                    && !data.attr(markup5ever::LocalName::from(name)).is_some_and(|v| {
                        matches!(
                            v.trim().to_ascii_lowercase().as_str(),
                            "currentcolor"
                                | "accentcolor"
                                | "accentcolortext"
                                | "activetext"
                                | "buttonborder"
                                | "buttonface"
                                | "buttontext"
                                | "canvas"
                                | "canvastext"
                                | "field"
                                | "fieldtext"
                                | "graytext"
                                | "highlight"
                                | "highlighttext"
                                | "linktext"
                                | "mark"
                                | "marktext"
                                | "selecteditem"
                                | "selecteditemtext"
                                | "visitedtext"
                                | "activeborder"
                                | "activecaption"
                                | "appworkspace"
                                | "background"
                                | "buttonhighlight"
                                | "buttonshadow"
                                | "captiontext"
                                | "inactiveborder"
                                | "inactivecaption"
                                | "inactivecaptiontext"
                                | "infobackground"
                                | "infotext"
                                | "menu"
                                | "menutext"
                                | "scrollbar"
                                | "threeddarkshadow"
                                | "threedface"
                                | "threedhighlight"
                                | "threedlightshadow"
                                | "threedshadow"
                                | "window"
                                | "windowframe"
                                | "windowtext"
                        )
                    });
                let adjusted_fs = if id == LonghandId::FontSize
                    && (author.contains(&LonghandId::FontSize)
                        || author.contains(&LonghandId::FontSizeAdjust))
                {
                    super::svg_text_layout::adjusted_font_size_px(node, style)
                } else {
                    None
                };
                if author.contains(&id) || dashed || modern_color_attr || forced_svg_color || adjusted_fs.is_some() {
                    let value = if let Some(px) = adjusted_fs {
                        format!("{}px", num(px))
                    } else if forced_svg_color {
                        format_srgb(style.clone_color())
                    } else if matches!(id, LonghandId::StrokeDasharray | LonghandId::StrokeDashoffset) {
                        self.resolved_dash(id, style, dash_scale)
                            .unwrap_or_else(|| {
                                let v = computed_value(style, id);
                                match dash_scale {
                                    Some(factor) if dashed => scale_dash(id, v, factor),
                                    _ => v,
                                }
                            })
                    } else if matches!(id, LonghandId::Fill | LonghandId::Stroke)
                        && (forced_auto || modern_color_attr || {
                            let v = computed_value(style, id);
                            let l = v.to_ascii_lowercase();
                            l.contains("color-mix(") || l.contains("oklch(") || l.contains("oklab(") || l.contains("lab(") || l.contains("lch(") || l.contains("color(")
                        })
                    {
                        use style::values::generics::svg::SVGPaintKind;
                        let paint = if id == LonghandId::Fill {
                            &style.get_inherited_svg().fill
                        } else {
                            &style.get_inherited_svg().stroke
                        };
                        match &paint.kind {
                            SVGPaintKind::Color(c) => {
                                let abs = if forced_auto {
                                    let resolved = c.resolve_to_absolute(&style.clone_color());
                                    if resolved.alpha > 0.0 {
                                        style.clone_color()
                                    } else {
                                        resolved
                                    }
                                } else {
                                    c.resolve_to_absolute(&style.clone_color())
                                };
                                format_srgb(abs)
                            }
                            _ => computed_value(style, id),
                        }
                    } else {
                        let v = computed_value(style, id);
                        if orig_tag == "use"
                            && !expand_use_shadow
                            && matches!(id, LonghandId::Fill | LonghandId::Stroke)
                            && let Some(ref tc) = use_target_color
                        {
                            use style::values::generics::svg::SVGPaintKind;
                            let paint = if id == LonghandId::Fill {
                                &style.get_inherited_svg().fill
                            } else {
                                &style.get_inherited_svg().stroke
                            };
                            if matches!(&paint.kind, SVGPaintKind::Color(c) if c.is_currentcolor()) {
                                tc.clone()
                            } else {
                                replace_current_color(&v, tc).unwrap_or(v)
                            }
                        } else {
                            v
                        }
                    };
                    // pyro: usvg reads these keywords only in their SVG spelling, which
                    // Stylo serializes in lower case.
                    let value = match (id, value.as_str()) {
                        (LonghandId::ColorInterpolationFilters, "srgb") => "sRGB".to_string(),
                        (LonghandId::ColorInterpolationFilters, "linearrgb") => "linearRGB".to_string(),
                        (LonghandId::ShapeRendering, "optimizespeed") => "optimizeSpeed".to_string(),
                        (LonghandId::ShapeRendering, "crispedges") => "crispEdges".to_string(),
                        (LonghandId::ShapeRendering, "geometricprecision") => "geometricPrecision".to_string(),
                        _ => value,
                    };
                    if matches!(id, LonghandId::Fill | LonghandId::Stroke) && self.context_paint.is_some() {
                        let trimmed = value.trim();
                        if trimmed.eq_ignore_ascii_case("context-fill") {
                            let resolved = self.resolve_active_context_paint(true);
                            let _ = write!(declarations, "{name}:{resolved};");
                            continue;
                        } else if trimmed.eq_ignore_ascii_case("context-stroke") {
                            let resolved = self.resolve_active_context_paint(false);
                            let _ = write!(declarations, "{name}:{resolved};");
                            continue;
                        }
                    }
                    let _ = write!(declarations, "{name}:{value};");
                }
            }
            // pyro: usvg does not recognize CSS `overflow: clip` on nested `<svg>` elements,
            // and skips clipping nested `<svg>` elements that omit `width`/`height` attributes.
            // Rewrite `overflow: clip` to `overflow: hidden` and supply the default `100%`
            // parent-viewport dimensions when clipping is active so usvg clips natively.
            // pyro: usvg treats `overflow="auto"` / `"clip"` on `<marker>` as `visible` instead
            // of clipping to the marker's viewBox/viewport.
            if !is_root
                && tag == "marker"
                && data
                    .attr(markup5ever::LocalName::from("overflow"))
                    .is_some_and(|v| matches!(v.trim(), "clip" | "scroll"))
            {
                rewrites.push(Rewrite { name: "overflow", value: Some("hidden".into()), in_style: false });
            }
            if !is_root && tag == "svg" {
                use style::values::computed::Overflow;
                let bx = style.get_box();
                let clips = matches!(bx.overflow_x, Overflow::Clip | Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
                    || matches!(bx.overflow_y, Overflow::Clip | Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
                if matches!(bx.overflow_x, Overflow::Clip | Overflow::Auto)
                    || matches!(bx.overflow_y, Overflow::Clip | Overflow::Auto)
                {
                    rewrites.push(Rewrite { name: "overflow", value: Some("hidden".into()), in_style: true });
                }
                if clips {
                    let parent_vp = self
                        .viewports
                        .len()
                        .checked_sub(2)
                        .and_then(|i| self.viewports.get(i).copied())
                        .unwrap_or_else(|| self.view_box_size());
                    if data.attr(local_name!("width")).is_none()
                        && !author.contains(&LonghandId::Width)
                        && !rewrites.iter().any(|r| r.name == "width")
                    {
                        rewrites.push(Rewrite { name: "width", value: Some(num(parent_vp.0)), in_style: false });
                    }
                    if data.attr(local_name!("height")).is_none()
                        && !author.contains(&LonghandId::Height)
                        && !rewrites.iter().any(|r| r.name == "height")
                    {
                        rewrites.push(Rewrite { name: "height", value: Some(num(parent_vp.1)), in_style: false });
                    }
                }
            }
            // pyro: usvg ignores `lang` / `xml:lang` when selecting CJK fallback fonts.
            // When a text element has an explicit `xml:lang` or `lang` (with `xml:lang`
            // taking precedence per SVG 2 § 5.10.2) and no author `font-family`, supply
            // a locale-appropriate CJK fallback family list.
            if !is_root
                && matches!(tag, "text" | "tspan" | "textPath")
                && !author.contains(&LonghandId::FontFamily)
                && data.attr(local_name!("font-family")).is_none()
            {
                let xml_lang = data
                    .attrs()
                    .iter()
                    .find(|a| a.name.ns == markup5ever::ns!(xml) && &*a.name.local == "lang")
                    .map(|a| a.value.as_str());
                let lang = xml_lang.or_else(|| data.attr(local_name!("lang")));
                if let Some(family) = lang.and_then(svg_lang_cjk_fallback) {
                    let _ = write!(declarations, "font-family:{family};");
                }
            }
            // pyro: usvg drops consecutive `Z`/`z` commands (implicit zero-length subpaths),
            // omitting `marker-mid` markers at those vertices (SVG 2 § 9.3.3). Expand
            // pyro: rewrite SVG 2 bearing commands (`B`/`b`) and expand consecutive `Z`/`z` into
            // explicit zero-length subpaths when markers are active.
            if !is_root && tag == "path" && let Some(d) = data.attr(local_name!("d")) {
                let bearing_rewritten = rewrite_bearing_commands(d);
                let effective_d = bearing_rewritten.as_deref().unwrap_or(d);
                let marker_active = data.attr(markup5ever::LocalName::from("marker-mid")).is_some()
                    || data.attr(markup5ever::LocalName::from("marker")).is_some()
                    || author.contains(&LonghandId::MarkerMid);
                if marker_active && let Some(expanded) = expand_consecutive_closepath_for_markers(effective_d) {
                    rewrites.push(Rewrite { name: "d", value: Some(expanded), in_style: false });
                } else if let Some(rewritten) = bearing_rewritten {
                    rewrites.push(Rewrite { name: "d", value: Some(rewritten), in_style: false });
                }
            }
            // pyro: usvg ignores `opacity` on `<tspan>`, `<textPath>`, and `<a>` inside `<text>`.
            // Fold their effective `opacity` into `fill-opacity` and `stroke-opacity`.
            if !is_root && matches!(tag, "tspan" | "textPath" | "a") {
                let op = style.get_effects().opacity;
                if op < 1.0 {
                    let mut in_text = false;
                    let mut cur = node.parent;
                    let mut extra_op = 1.0f32;
                    while let Some(pid) = cur {
                        let p = &node.tree()[pid];
                        let Some(pe) = p.element_data() else { break };
                        if pe.name.ns != ns!(svg) {
                            break;
                        }
                        if &*pe.name.local == "text" {
                            in_text = true;
                            break;
                        }
                        if matches!(&*pe.name.local, "tspan" | "textPath" | "a")
                            && let Some(ps) = p.primary_styles()
                        {
                            extra_op *= ps.get_effects().opacity;
                        }
                        cur = p.parent;
                    }
                    if in_text {
                        use style::values::generics::svg::GenericSVGOpacity;
                        let eff_op = (op * extra_op).clamp(0.0, 1.0);
                        let svg_s = style.get_inherited_svg();
                        let base_fo = match svg_s.fill_opacity {
                            GenericSVGOpacity::Opacity(o) => o,
                            _ => 1.0,
                        };
                        let base_so = match svg_s.stroke_opacity {
                            GenericSVGOpacity::Opacity(o) => o,
                            _ => 1.0,
                        };
                        let fo = base_fo.clamp(0.0, 1.0) * eff_op;
                        let so = base_so.clamp(0.0, 1.0) * eff_op;
                        let _ = write!(declarations, "fill-opacity:{};stroke-opacity:{};", num(f64::from(fo)), num(f64::from(so)));
                    }
                }
            }
            // pyro: SVG 2 paint server fallback with `currentColor` inherited from an ancestor
            // with a different `color`: usvg resolves `currentColor` on the ancestor, so write the
            // shape's own resolved `fill`/`stroke` when its `color` overrides the ancestor's.
            if !is_root
                && matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polygon" | "polyline" | "text" | "tspan")
                && (data.attr(local_name!("color")).is_some() || author.contains(&LonghandId::Color))
            {
                use style::values::generics::svg::{GenericSVGPaintFallback, SVGPaintKind};
                let svg_style = style.get_inherited_svg();
                for (id, prop_name, paint) in [
                    (LonghandId::Fill, "fill", &svg_style.fill),
                    (LonghandId::Stroke, "stroke", &svg_style.stroke),
                ] {
                    if !author.contains(&id)
                        && data.attr(markup5ever::LocalName::from(prop_name)).is_none()
                        && let SVGPaintKind::PaintServer(_) = &paint.kind
                        && let GenericSVGPaintFallback::Color(fallback) = &paint.fallback
                        && fallback.is_currentcolor()
                    {
                        let cc = style.clone_color().as_color_color().to_rgba8();
                        let val = computed_value(style, id);
                        let color_str = if cc.a == 255 {
                            format!("rgb({},{},{})", cc.r, cc.g, cc.b)
                        } else {
                            format!("rgba({},{},{},{:.6})", cc.r, cc.g, cc.b, f32::from(cc.a) / 255.0)
                        };
                        let resolved = replace_current_color(&val, &color_str).unwrap_or(val);
                        let _ = write!(declarations, "{prop_name}:{resolved};");
                    }
                }
            }
            // pyro: `vector-effect: non-scaling-stroke` (SVG 2 § 13.3), which usvg does not read:
            // shapes in a group container are wrapped in `<g id="__pyro_nss_...">` so anyrender_svg
            // strokes their screen-space path directly (handling non-uniform scales and
            // `preserveAspectRatio="none"`). Outside a group container, fall back to uniform scaling.
            if !is_root
                && !in_group_container(node)
                && let Some(width) = self.non_scaling_stroke_width(node, tag, style)
            {
                let _ = write!(declarations, "stroke-width:{};", num(width));
            }
            if let (Some(shadow), false) = (self.shadow_copy, is_root) {
                let own = [own_paint(data, style, &author, true), own_paint(data, style, &author, false)];
                let top = shadow.root == node.id;
                let inherited = if top { self.inherited_paints(node) } else { [None, None] };
                let order = parse_paint_order(&computed_value(style, LonghandId::PaintOrder));
                let stroke_first = order.iter().position(|&p| p == PaintLayer::Stroke)
                    < order.iter().position(|&p| p == PaintLayer::Fill);
                let has_stroke = own[1]
                    .unwrap_or_else(|| if top { inherited[1] } else { self.inherited_paints(node)[1] })
                    .is_some();
                shadow_paint_declarations(
                    own,
                    inherited,
                    top,
                    stroke_first && has_stroke,
                    shadow.color,
                    &mut declarations,
                );
            }
            if is_root {
                for &(id, name, initial) in INHERITED_FROM_HTML {
                    if author.contains(&id) || data.attr(markup5ever::LocalName::from(name)).is_some() {
                        continue;
                    }
                    let value = if forced_auto && matches!(id, LonghandId::Fill | LonghandId::Stroke) {
                        use style::values::generics::svg::SVGPaintKind;
                        let paint = if id == LonghandId::Fill {
                            &style.get_inherited_svg().fill
                        } else {
                            &style.get_inherited_svg().stroke
                        };
                        match &paint.kind {
                            SVGPaintKind::Color(c)
                                if c.resolve_to_absolute(&style.clone_color()).alpha > 0.0 =>
                            {
                                format_srgb(style.clone_color())
                            }
                            _ => computed_value(style, id),
                        }
                    } else {
                        computed_value(style, id)
                    };
                    if value != initial {
                        if matches!(id, LonghandId::Fill | LonghandId::Stroke) && self.context_paint.is_some() {
                        let trimmed = value.trim();
                        if trimmed.eq_ignore_ascii_case("context-fill") {
                            let resolved = self.resolve_active_context_paint(true);
                            let _ = write!(declarations, "{name}:{resolved};");
                            continue;
                        } else if trimmed.eq_ignore_ascii_case("context-stroke") {
                            let resolved = self.resolve_active_context_paint(false);
                            let _ = write!(declarations, "{name}:{resolved};");
                            continue;
                        }
                    }
                    let _ = write!(declarations, "{name}:{value};");
                    }
                }
            } else {
                // A `transform-origin` attribute Stylo rejected (`top 100%`) is ignored, as
                // in CSS; usvg would read some of them.
                if !author.contains(&LonghandId::TransformOrigin)
                    && data.attr(local_name!("transform-origin")).is_some()
                {
                    rewrites.push(Rewrite { name: "transform-origin", value: None, in_style: false });
                }
                let quirks_mode = style::dom::TDocument::quirks_mode(&style::dom::TNode::owner_doc(&node)) == style::context::QuirksMode::Quirks;
                self.geometry_rewrites(tag, data, style, &author, quirks_mode, &mut rewrites);
                if matches!(tag, "tspan" | "text" | "textPath" | "a")
                    && (author.contains(&LonghandId::BaselineShift) || data.attr(local_name!("baseline-shift")).is_some())
                {
                    if let Some(val) = self.baseline_shift_value(node, style) {
                        rewrites.push(Rewrite { name: "baseline-shift", value: Some(val), in_style: true });
                    }
                }
                // pyro: `usvg` ignores `direction: rtl` for `text-anchor` (`start` <-> `end`).
                if matches!(tag, "text" | "tspan" | "textPath" | "a")
                    && style.get_inherited_box().direction == style::computed_values::direction::T::Rtl
                {
                    use style::values::specified::svg::TextAnchor;
                    let flipped = match style.get_inherited_svg().text_anchor {
                        TextAnchor::Start => Some("end"),
                        TextAnchor::End => Some("start"),
                        TextAnchor::Middle => None,
                    };
                    if let Some(val) = flipped {
                        rewrites.retain(|r| r.name != "text-anchor");
                        rewrites.push(Rewrite { name: "text-anchor", value: Some(val.into()), in_style: true });
                    }
                }
                // A shape of no geometry renders nothing, its filter included (SVG 2, as
                // Chromium paints it); usvg keeps the group the filter makes, where a flood
                // would show.
                if (author.contains(&LonghandId::Filter) || data.attr(local_name!("filter")).is_some())
                    && empty_shape(tag, data, &rewrites)
                {
                    rewrites.push(Rewrite { name: "filter", value: None, in_style: true });
                }
                if TRANSFORM_PROPERTIES.iter().any(|id| author.contains(id)) {
                    let under_root = nesting == 1;
                    self.transform_rewrite(node, data, tag, style, &author, &mut rewrites, &mut temp_id, under_root);
                }
            }
            // pyro: an element without a box (`display: contents`) decorates nothing: line
            // decorations propagate through boxes (CSS Text Decoration 3 § 2.1).
            if !is_root
                && style.clone_display().is_contents()
                && (author.contains(&LonghandId::TextDecorationLine) || data.attr(local_name!("text-decoration")).is_some())
            {
                rewrites.push(Rewrite { name: "text-decoration", value: None, in_style: true });
            }
            // Not on the root: its CSS box's.
            if !is_root {
                if author.contains(&LonghandId::ClipPath) {
                    marker_clip = self.clip_path_rewrite(node, data, tag, style, &mut rewrites, &mut temp_id);
                }
                if author.contains(&LonghandId::MaskImage) {
                    if !self.css_mask_rewrite(node, data, style, &mut rewrites, &mut temp_id) {
                        self.mask_rewrite(style, &mut rewrites);
                    }
                }
            }
        }
        let expand_markers = if is_svg
            && !is_root
            && matches!(tag, "path" | "line" | "polyline" | "polygon")
            && in_group_container(node)
            && self.shadow_copy.is_none()
            && let Some(ref style) = styles
        {
            self.prepare_marker_expansion(node, tag, data, style, &mut rewrites, &mut declarations)
        } else {
            None
        };
        // A paint server whose transform cannot be inverted is invalid and paints its fallback;
        // written without its stops (patterns: content) it is no paint server to usvg, which
        // takes the fallback then.
        let mut invalid_server = false;
        // pyro (SECURITY): nor a `filter` ATTRIBUTE on the root, which stylo does not map to its CSS
        // box (its `filter` property is the box's, painted and dropped by blitz-paint
        // `applicable_filters`): it would reach usvg's root group.
        if is_svg && is_root && NO_FILTERS.with(|flag| flag.get()) {
            rewrites.push(Rewrite { name: "filter", value: None, in_style: false });
        }
        if is_svg && !is_root {
            // pyro (SECURITY): no filter below the root (`svg_source_without_filters`); `filter: none`
            // in the style wins over the attribute, as the other filter rewrites do.
            if NO_FILTERS.with(|flag| flag.get()) {
                rewrites.retain(|r| r.name != "filter");
                rewrites.push(Rewrite { name: "filter", value: None, in_style: true });
            }
            self.external_reference_rewrites(data, &mut declarations, &mut rewrites);
            self.invalid_reference_rewrites(data, &mut rewrites);
            // The transform of a paint server is the attribute when it is a (non-blank)
            // transform list, else the template's: usvg takes no template's.
            let server_transform = match tag {
                "linearGradient" | "radialGradient" => Some("gradientTransform"),
                "pattern" => Some("patternTransform"),
                _ => None,
            };
            if let Some(name) = server_transform
                && !rewrites.iter().any(|r| r.name == name)
            {
                let own = data.attr(markup5ever::LocalName::from(name));
                let effective = match own {
                    Some(value) if is_specified_transform(value) => Some(value.to_string()),
                    _ => {
                        let inherited = self.inherited_server_transform(data, tag, name);
                        if inherited.is_some() || own.is_some() {
                            rewrites.push(Rewrite { name, value: inherited.clone(), in_style: false });
                        }
                        inherited
                    }
                };
                invalid_server = effective.is_some_and(|value| !is_invertible_transform(&value));
            }
            // A transform attribute that is no transform list (`rotate(90,)`) is ignored, as
            // in Chromium; usvg reads some of them.
            for name in ["transform", "patternTransform", "gradientTransform"] {
                if rewrites.iter().any(|r| r.name == name) {
                    continue;
                }
                if data.attr(markup5ever::LocalName::from(name)).is_some_and(|v| !is_transform_list(v)) {
                    rewrites.push(Rewrite { name, value: None, in_style: false });
                }
            }
        }
        let combining_clusters = if is_svg
            && matches!(tag, "text" | "tspan")
            && node.children.len() == 1
            && let Some(NodeData::Text(text_data)) = Some(&node.tree()[node.children[0]].data)
        {
            split_text_combining_clusters(
                &text_data.content,
                data.attr(local_name!("x")),
                data.attr(local_name!("y")),
            )
        } else {
            None
        };
        if combining_clusters.is_some() {
            rewrites.push(Rewrite { name: "x", value: None, in_style: false });
            rewrites.push(Rewrite { name: "y", value: None, in_style: false });
        }
        let text_length_list_markup = if is_svg
            && tag == "text"
            && combining_clusters.is_none()
            && data.attr(markup5ever::LocalName::from("textLength")).is_some()
        {
            super::svg_text_layout::rewrite_text_length_list(
                node,
                data.attr(local_name!("x")),
                data.attr(local_name!("y")),
                data.attr(markup5ever::LocalName::from("textLength")),
                data.attr(markup5ever::LocalName::from("lengthAdjust")),
            )
        } else {
            None
        };
        if text_length_list_markup.is_some() {
            rewrites.push(Rewrite { name: "textLength", value: None, in_style: false });
            rewrites.push(Rewrite { name: "lengthAdjust", value: None, in_style: false });
        }
        let shape_inside_markup = if is_svg
            && tag == "text"
            && combining_clusters.is_none()
            && text_length_list_markup.is_none()
        {
            super::svg_text_layout::rewrite_shape_inside_text(node)
        } else {
            None
        };
        let shape_inside_inner = match shape_inside_markup {
            Some((markup, anchor)) => {
                if let Some(a) = anchor {
                    rewrites.retain(|r| r.name != "text-anchor");
                    rewrites.push(Rewrite { name: "text-anchor", value: Some(a.into()), in_style: true });
                }
                Some(markup)
            }
            None => None,
        };
        let inline_size_markup = if is_svg
            && tag == "text"
            && combining_clusters.is_none()
            && text_length_list_markup.is_none()
            && shape_inside_inner.is_none()
        {
            super::svg_text_layout::rewrite_inline_size_text(node, self.view_box_size())
        } else {
            None
        };
        let mut inline_size_rotate = None;
        let inline_size_inner = match inline_size_markup {
            Some((markup, rot)) => {
                inline_size_rotate = rot;
                if rot.is_some() {
                    rewrites.retain(|r| r.name != "writing-mode");
                    rewrites.push(Rewrite { name: "writing-mode", value: Some("horizontal-tb".into()), in_style: true });
                }
                Some(markup)
            }
            None => None,
        };
        let preline_rotate = if is_svg
            && tag == "text"
            && combining_clusters.is_none()
            && text_length_list_markup.is_none()
            && shape_inside_inner.is_none()
            && inline_size_inner.is_none()
            && let Some(ref style) = styles
            && style.get_inherited_text().white_space_collapse != style::computed_values::white_space_collapse::T::Collapse
            && node.children.len() == 1
            && let Some(NodeData::Text(text_data)) = Some(&node.tree()[node.children[0]].data)
            && text_data.content.contains('\n')
            && style.get_inherited_box().writing_mode != style::computed_values::writing_mode::T::HorizontalTb
            && !super::svg_text_layout::has_upright_vertical_chars(&text_data.content)
        {
            let parse_num = |name: &str| -> f64 {
                data.attr(markup5ever::LocalName::from(name))
                    .and_then(|v| v.split(|c: char| c == ',' || c.is_ascii_whitespace()).next())
                    .and_then(|v| v.trim().strip_suffix("px").unwrap_or(v.trim()).parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            rewrites.retain(|r| r.name != "writing-mode");
            rewrites.push(Rewrite { name: "writing-mode", value: Some("horizontal-tb".into()), in_style: true });
            Some((parse_num("x"), parse_num("y")))
        } else {
            None
        };
        let inline_size_rotate = inline_size_rotate.or(preline_rotate);
        let straight_text_path = if is_svg
            && !is_root
            && tag == "text"
            && combining_clusters.is_none()
            && text_length_list_markup.is_none()
            && shape_inside_inner.is_none()
            && inline_size_inner.is_none()
            && preline_rotate.is_none()
            && let Some(style) = styles.as_deref()
        {
            self.straight_line_text_path(node, data, style)
        } else {
            None
        };
        if let Some((lin_x, lin_y)) = straight_text_path {
            rewrites.retain(|r| !matches!(r.name, "x" | "y"));
            rewrites.push(Rewrite { name: "x", value: Some(num(lin_x)), in_style: false });
            rewrites.push(Rewrite { name: "y", value: Some(num(lin_y)), in_style: false });
        }
        let bidi_text_markup = if is_svg
            && tag == "text"
            && combining_clusters.is_none()
            && text_length_list_markup.is_none()
            && shape_inside_inner.is_none()
            && inline_size_inner.is_none()
            && straight_text_path.is_none()
            && styles.as_ref().is_some_and(|s| {
                s.get_inherited_text().white_space_collapse
                    == style::computed_values::white_space_collapse::T::Collapse
            })
        {
            super::svg_text_layout::rewrite_bidi_text(node)
        } else {
            None
        };

        // `mix-blend-mode: plus-lighter`, which usvg does not know: a group anyrender_svg
        // composites with the operator its id names.
        let plus_lighter = is_svg
            && !is_root
            && in_group_container(node)
            && author.contains(&LonghandId::MixBlendMode)
            && styles.as_ref().is_some_and(|style| {
                style.get_effects().mix_blend_mode == style::computed_values::mix_blend_mode::T::PlusLighter
            });
        let non_scaling_stroke = is_svg
            && !is_root
            && in_group_container(node)
            && matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon")
            && styles.as_ref().is_some_and(|style| {
                style
                    .get_svg()
                    .vector_effect
                    .contains(style::values::specified::svg::VectorEffect::NON_SCALING_STROKE)
            });
        let backdrop_filter = if is_svg && !is_root && in_group_container(node) {
            styles.as_ref().and_then(|style| {
                let mut ops = svg_backdrop_marker(&style.get_effects().backdrop_filter.0)?;
                let op = style.get_effects().opacity;
                if op < 1.0 {
                    rewrites.push(Rewrite { name: "opacity", value: None, in_style: false });
                    rewrites.push(Rewrite { name: "opacity", value: None, in_style: true });
                    let _ = write!(ops, "+ea:{}", num(f64::from(op)));
                }
                Some(ops)
            })
        } else {
            None
        };
        let paint_order = if expand_markers.is_some() {
            styles
                .as_ref()
                .map(|s| parse_paint_order(&computed_value(s, LonghandId::PaintOrder)))
        } else {
            None
        };
        if let Some(clip) = &marker_clip {
            let _ = write!(self.out, "<g clip-path=\"url(#{clip})\">");
        }
        let marker_filter = if expand_markers.is_some() {
            let f = match rewrites.iter().find(|r| r.name == "filter") {
                Some(r) => r.value.clone(),
                None => data.attr(markup5ever::LocalName::from("filter")).map(str::to_string),
            };
            if let Some(val) = f.filter(|v| !v.trim().eq_ignore_ascii_case("none")) {
                rewrites.retain(|r| r.name != "filter");
                rewrites.push(Rewrite { name: "filter", value: None, in_style: true });
                let in_style = !nested_parentheses(&val);
                if in_style {
                    self.out.push_str("<g style=\"filter:");
                    encode_quoted_attribute_to_string(&val, &mut self.out);
                    self.out.push_str(";\">");
                } else {
                    self.out.push_str("<g filter=\"");
                    encode_quoted_attribute_to_string(&val, &mut self.out);
                    self.out.push_str("\">");
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        let in_clip_path = {
            let mut cur = node.parent;
            let mut found = false;
            while let Some(pid) = cur {
                let p = &node.tree()[pid];
                if let Some(pe) = p.element_data()
                    && pe.name.ns == ns!(svg)
                    && &*pe.name.local == "clipPath"
                {
                    found = true;
                    break;
                }
                cur = p.parent;
            }
            found
        };
        let use_transform = if is_svg && !is_root && orig_tag == "use" && !expand_use_shadow && !in_clip_path {
            let tr = match rewrites.iter().find(|r| r.name == "transform") {
                Some(r) => r.value.as_ref().map(|v| (v.clone(), r.in_style)),
                None => data
                    .attr(local_name!("transform"))
                    .filter(|v| is_transform_list(v))
                    .map(|v| (v.to_string(), false)),
            };
            if let Some((val, in_style)) = tr {
                rewrites.retain(|r| !matches!(r.name, "transform" | "transform-origin"));
                rewrites.push(Rewrite { name: "transform", value: None, in_style: false });
                rewrites.push(Rewrite { name: "transform-origin", value: None, in_style: false });
                if in_style {
                    self.out.push_str("<g style=\"transform:");
                    encode_quoted_attribute_to_string(&val, &mut self.out);
                    self.out.push_str(";transform-origin:0 0;\">");
                } else {
                    self.out.push_str("<g transform=\"");
                    encode_quoted_attribute_to_string(&val, &mut self.out);
                    self.out.push_str("\">");
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if let Some(ops) = &backdrop_filter {
            let id = self.new_id("backdrop");
            let _ = write!(self.out, "<g id=\"__pyro_backdrop_{ops}_{}\">", &id["__pyro_backdrop_".len()..]);
        }
        if plus_lighter {
            let id = self.new_id("compose");
            let _ = write!(self.out, "<g id=\"__pyro_compose_pluslighter_{}\">", &id["__pyro_compose_".len()..]);
        }
        let mut expand_markers = expand_markers;
        let had_expanded_markers = expand_markers.is_some();
        if paint_order.is_some_and(|o| o[0] == PaintLayer::Markers)
            && let Some(expansion) = expand_markers.take()
        {
            self.emit_expanded_markers(expansion);
        }
        let split_markers_middle = paint_order.is_some_and(|o| o[1] == PaintLayer::Markers) && expand_markers.is_some();
        let split_opacity_group = if split_markers_middle
            && let Some(op) = expand_markers.as_ref().and_then(|e| e.shape_opacity)
        {
            let _ = write!(self.out, "<g opacity=\"{}\">", num(op));
            if let Some(ref mut e) = expand_markers {
                e.shape_opacity = None;
            }
            true
        } else {
            false
        };
        let shape_capture_start = split_markers_middle.then_some(self.out.len());
        if non_scaling_stroke {
            let id = self.new_id("nss");
            let _ = write!(self.out, "<g id=\"{id}\">");
        }
        if let Some((rx, ry)) = inline_size_rotate {
            let _ = write!(
                self.out,
                "<g transform=\"rotate(90,{},{})\">",
                num(rx),
                num(ry)
            );
        }
        self.out.push('<');
        self.out.push_str(tag);
        if is_root && !data.attrs().iter().any(|attr| is_xlink_ns_decl(&attr.name)) {
            self.out.push_str(" xmlns:xlink=\"");
            self.out.push_str(XLINK_NS);
            self.out.push('"');
        }
        for rewrite in rewrites.iter().filter(|r| r.in_style) {
            let _ = write!(declarations, "{}:{};", rewrite.name, rewrite.value.as_deref().unwrap_or("none"));
        }
        // SVG 2 (coords.html#ViewBoxAttribute) and Chrome: a `viewBox` of zero width or height
        // disables the rendering of the element (an `<svg>`, `<symbol>`, `<marker>` or
        // `<pattern>`), where usvg would ignore the `viewBox` and draw the content. An element
        // written without its content draws nothing (a pattern of none is no paint server).
        let disabled = is_svg
            && matches!(tag, "svg" | "symbol" | "marker" | "pattern")
            && data.attr(markup5ever::LocalName::from("viewBox")).is_some_and(is_degenerate_view_box);
        let disabled = disabled || invalid_server;
        let mut style_attr = None;
        let side_right = is_svg
            && tag == "textPath"
            && data
                .attr(markup5ever::LocalName::from("side"))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("right"));
        // `<textPath path>` is written as the `href` of a path of its data.
        let mut text_path = match data.attr(markup5ever::LocalName::from("path")) {
            Some(path) if is_svg && tag == "textPath" => self.text_path_definition(path, side_right, None),
            _ => None,
        };
        let inline_text_path = text_path.is_some();
        // A `startOffset` that is a distance is in the units `pathLength` gives the path the text
        // follows (SVG 2 text.html#TextPathElementStartOffsetAttribute), which usvg does not
        // scale; one along inline `path` data is not (that data has no `pathLength`).
        if is_svg
            && tag == "textPath"
            && !inline_text_path
            && let Some(offset) = data
                .attr(markup5ever::LocalName::from("startOffset"))
                .map(str::trim)
                .and_then(|v| v.strip_suffix("px").unwrap_or(v).trim().parse::<f64>().ok())
            && let Some(target_node) = data
                .attr(local_name!("href"))
                .and_then(|href| href.trim().strip_prefix('#'))
                .and_then(|id| self.element_node(id))
            && let Some(target) = target_node.element_data()
            && target.name.ns == ns!(svg)
            && let Some(factor) = path_length_scale(target, target_node.primary_styles().as_deref().map(|s| &**s))
        {
            // An infinite factor (`pathLength="0"`) puts any offset but zero out of the path
            // (the text of it is not drawn, as Chrome, Firefox and Safari have it).
            let scaled = match (factor.is_finite(), offset == 0.0) {
                (true, _) => offset * factor,
                (false, true) => 0.0,
                (false, false) => offset.signum() * 1.0e9,
            };
            rewrites.push(Rewrite { name: "startOffset", value: Some(num(scaled)), in_style: false });
        }
        if is_svg
            && tag == "textPath"
            && side_right
            && text_path.is_none()
            && let Some(href) = data
                .attr(local_name!("href"))
                .or_else(|| data.attrs().iter().find(|a| &*a.name.local == "href").map(|a| a.value.as_str()))
            && let Some(id) = href.trim().strip_prefix('#')
            && let Some(target) = self.element_node(id)
            && let Some(target_data) = target.element_data()
            && target_data.name.ns == ns!(svg)
            && &*target_data.name.local == "path"
            && let Some(d) = target_data.attr(local_name!("d"))
        {
            let transform = target_data.attr(local_name!("transform")).unwrap_or("");
            let path_length = target_data.attr(markup5ever::LocalName::from("pathLength"));
            text_path = self.text_path_definition(d, true, Some((transform, path_length)));
        }
        if foreign_object {
            // pyro: `<foreignObject visibility="hidden">` still paints `visibility: visible` HTML
            // descendants (SVG 2 / CSS Display); keep the stand-in `<image>` visible to usvg so
            // blitz-paint invokes HTML painting (which enforces inherited `visibility: hidden`).
            rewrites.retain(|r| r.name != "visibility");
            rewrites.push(Rewrite { name: "visibility", value: Some("visible".into()), in_style: false });
        }
        for attr in data.attrs() {
            let local: &str = attr.name.local.as_ref();
            if active_linear_tp_child
                && (local == "href"
                    || (attr.name.ns == ns!()
                        && matches!(
                            local,
                            "path" | "startOffset" | "method" | "spacing" | "side" | "x" | "y"
                        )))
            {
                continue;
            }
            if text_path.is_some() && matches!(local, "path" | "href") {
                continue;
            }
            if is_svg && attr.name.ns == ns!() && local == "id" && attr.value.bytes().any(|b| b.is_ascii_whitespace()) {
                let safe = usvg_safe_id(&attr.value);
                self.write_attr(&attr.name, &safe, None);
                continue;
            }
            if is_svg && local == "href" && attr.value.trim().starts_with('#') && (attr.value.contains('%') || attr.value.bytes().any(|b| b.is_ascii_whitespace())) {
                let decoded = percent_decode_fragment(attr.value.trim().strip_prefix('#').unwrap_or(""));
                let safe = format!("#{}", usvg_safe_id(&decoded));
                self.write_attr(&attr.name, &safe, None);
                continue;
            }
            if is_svg && attr.name.ns == ns!() && matches!(local, "patternTransform" | "gradientTransform") && attr.value.trim().is_empty() {
                // SVG 2: an empty `patternTransform`/`gradientTransform` attribute (or one
                // cleared via `baseVal.clear()`) must not block inheritance from a template.
                continue;
            }
            // pyro: `data:image/svg+xml,...#view` on `<image>`/`<feImage>`: usvg ignores fragments on
            // data URLs, so apply `#view` / `#svgView(...)` to the embedded SVG source directly.
            // Also, SVG 2 § 10.2: `<image>` without `defer` in `preserveAspectRatio` ignores the
            // referenced SVG root's `preserveAspectRatio` (treating it as `none`).
            if is_svg
                && matches!(tag, "image" | "feImage")
                && local == "href"
                && let Some((base_data, fragment_opt)) = match attr.value.trim().rsplit_once('#') {
                    Some((b, f)) if !f.is_empty() => Some((b, Some(f))),
                    _ => Some((attr.value.trim(), None)),
                }
                && base_data.get(..18).is_some_and(|p| p.eq_ignore_ascii_case("data:image/svg+xml"))
                && let Some((header, payload)) = base_data.split_once(',')
                && !header.to_ascii_lowercase().contains(";base64")
            {
                let ignore_root_par = tag == "image"
                    && data
                        .attr(markup5ever::LocalName::from("preserveAspectRatio"))
                        .is_none_or(|p| !p.trim_start().starts_with("defer"));
                if fragment_opt.is_some() || ignore_root_par {
                    let decoded = percent_encoding::percent_decode_str(payload).decode_utf8_lossy();
                    let mut rewritten = fragment_opt
                        .and_then(|f| super::svg::apply_svg_fragment(&decoded, f))
                        .unwrap_or_else(|| decoded.into_owned());
                    let mut changed = fragment_opt.is_some();
                    if ignore_root_par
                        && let Some(par_rewritten) =
                            super::svg::with_root_attrs(&rewritten, &[("preserveAspectRatio", "none".to_string())])
                    {
                        rewritten = par_rewritten;
                        changed = true;
                    }
                    if changed {
                        let encoded = percent_encoding::utf8_percent_encode(
                            &rewritten,
                            percent_encoding::NON_ALPHANUMERIC,
                        )
                        .to_string();
                        self.write_attr(&attr.name, &format!("{header},{encoded}"), None);
                        continue;
                    }
                }
            }
            if is_svg && matches!(tag, "image" | "feImage") && local == "href" && !attr.value.starts_with('#') && !attr.value.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:")) && styles.as_ref().is_some_and(|style| crate::util::image_unoriented(style)) {
                self.write_attr(&attr.name, &format!("pyro-unoriented:{}", attr.value), None);
                continue;
            }
            if is_svg && attr.name.ns == ns!() && local == "requiredExtensions" {
                // pyro: SVG 2 § 5.8.2: usvg drops any element with `requiredExtensions`. Strip it
                // when every listed extension URI is supported (XHTML, MathML, SVG).
                let mut tokens = attr.value.split_ascii_whitespace().peekable();
                if tokens.peek().is_some()
                    && tokens.all(|u| {
                        matches!(
                            u,
                            "http://www.w3.org/1999/xhtml"
                                | "http://www.w3.org/1998/Math/MathML"
                                | "http://www.w3.org/2000/svg"
                        )
                    })
                {
                    continue;
                }
            }
            if attr.name.ns == ns!() && local == "style" && is_svg {
                style_attr = data.inline_declarations();
                continue;
            }
            if attr.name.ns == ns!() && rewrites.iter().any(|r| r.name == local) {
                continue;
            }
            // A disabled paint server takes nothing from its template either (usvg would find
            // the template's stops or content).
            if disabled && local == "href" && matches!(tag, "pattern" | "linearGradient" | "radialGradient") {
                continue;
            }
            // The outermost `<svg>`'s `transform` attribute is a presentation attribute of its
            // CSS box (SVG 2 coords.html#TransformProperty; the hint is in stylo.rs), which
            // blitz-paint applies as it does `style="transform"`: usvg would apply it a second
            // time, inside the image.
            if is_root && is_svg && tag == "svg" && attr.name.ns == ns!() && local == "transform" {
                continue;
            }
            if (temp_id.is_some() || self.shadow_copy.is_some() || self.in_use_shadow > 0) && attr.name.ns == ns!() && local == "id" {
                continue;
            }
            if expand_use_shadow && matches!(local, "href" | "x" | "y" | "width" | "height") {
                continue;
            }
            // pyro: a `calc()` filter or mask region, which usvg cannot read.
            if attr.name.ns == ns!()
                && matches!(local, "x" | "y" | "width" | "height")
                && let Some(value) = region_calc(data, tag, &attr.value)
            {
                self.write_attr(&attr.name, &value, None);
                continue;
            }
            if is_svg
                && attr.name.ns == ns!()
                && matches!(local, "fill" | "stroke")
                && self.context_paint.is_some()
            {
                let trimmed = attr.value.trim();
                if trimmed.eq_ignore_ascii_case("context-fill") {
                    let resolved = self.resolve_active_context_paint(true);
                    self.write_attr(&attr.name, &resolved, None);
                    continue;
                } else if trimmed.eq_ignore_ascii_case("context-stroke") {
                    let resolved = self.resolve_active_context_paint(false);
                    self.write_attr(&attr.name, &resolved, None);
                    continue;
                }
            }
            // pyro: resolve CSS length attributes with font-relative (`em`, `ex`, `cap`, `ch`,
            // `ic`, `lh`, `rem`, `rex`, `rcap`, `rch`, `ric`, `rlh`), viewport (`vw`, `vh`, ...),
            // or `calc()` units into unzoomed CSS px numbers so usvg uses the page's font metrics,
            // root font, and viewport.
            if is_svg
                && attr.name.ns == ns!()
                && is_svg_length_attr(local)
                && let (Some(stylist), Some(style)) = (self.stylist, styles.as_deref())
                && let Some(resolved) = resolve_svg_length(node, style, stylist, &attr.value)
            {
                self.write_attr(&attr.name, &resolved, None);
                continue;
            }
            // pyro: on SVG container elements, preserve `currentColor` inheritance for `fill`/`stroke`
            // (canonicalizing case for usvg) instead of baking the container's own `color` so
            // descendants with their own `color` resolve the inherited fallback properly.
            let attr_cc = if is_svg
                && attr.name.ns == ns!()
                && matches!(local, "fill" | "stroke")
                && orig_tag == "use"
                && !expand_use_shadow
                && use_target_color.is_some()
            {
                use_target_color.as_deref()
            } else if is_svg
                && attr.name.ns == ns!()
                && matches!(local, "fill" | "stroke")
                && matches!(tag, "g" | "svg" | "use" | "a" | "symbol" | "switch" | "defs" | "marker" | "pattern" | "mask" | "clipPath" | "text" | "tspan")
            {
                Some("currentColor")
            } else {
                current_color.as_deref()
            };
            self.write_attr(&attr.name, &attr.value, attr_cc);
        }
        if is_svg && matches!(tag, "image" | "feImage") {
            let mut lp = styles
                .as_ref()
                .map(|s| s.get_ui().link_parameters.clone())
                .filter(|lp| !lp.0.is_empty());
            if lp.is_none()
                && let (Some(style_lock), Some(guard)) = (data.style_attribute(), &self.guard)
            {
                let block = style_lock.read_with(guard);
                for decl in block.declarations() {
                    if let style::properties::PropertyDeclaration::LinkParameters(val) = decl
                        && !val.0.is_empty()
                    {
                        lp = Some(val.clone());
                    }
                }
            }
            if lp.is_none()
                && let Some(inline_style) = data.inline_declarations()
                && inline_style.contains("link-parameters")
            {
                let url = style::stylesheets::UrlExtraData(style::servo_arc::Arc::new(
                    url::Url::parse("about:blank").unwrap(),
                ));
                let block = style::properties::parse_style_attribute(
                    inline_style,
                    &url,
                    None,
                    style::context::QuirksMode::NoQuirks,
                    style::stylesheets::CssRuleType::Style,
                );
                for decl in block.declarations() {
                    if let style::properties::PropertyDeclaration::LinkParameters(val) = decl
                        && !val.0.is_empty()
                    {
                        lp = Some(val.clone());
                    }
                }
            }
            if let Some(lp) = lp {
                let encoded = crate::util::encode_pyro_link_params(&lp);
                let _ = write!(self.out, " pyro-link-params=\"{encoded}\"");
            }
        }
        if let Some(id) = &text_path {
            let _ = write!(self.out, " href=\"#{id}\"");
        }
        for rewrite in rewrites.iter().filter(|r| !r.in_style) {
            if let Some(value) = &rewrite.value {
                self.out.push(' ');
                self.out.push_str(rewrite.name);
                self.out.push_str("=\"");
                encode_quoted_attribute_to_string(value, &mut self.out);
                self.out.push('"');
            }
        }
        if foreign_object {
            self.out.push_str(" preserveAspectRatio=\"none\" href=\"");
            self.out.push_str(&foreign_object_href(node.id));
            self.out.push('"');
        }
        if let (Some(id), None) = (&temp_id, self.shadow_copy) {
            self.out.push_str(" id=\"");
            encode_quoted_attribute_to_string(id, &mut self.out);
            self.out.push('"');
        }
        let style_attr = style_attr.map(without_handled_declarations).filter(|v| !v.trim().is_empty());
        // pyro: a rewritten `text-decoration`, `overflow`, or stripped `marker*` replaces the element's own declarations of it.
        let strip_td = rewrites.iter().any(|r| r.in_style && r.name == "text-decoration");
        let strip_ov = rewrites.iter().any(|r| r.in_style && r.name == "overflow");
        let strip_ta = rewrites.iter().any(|r| r.in_style && r.name == "text-anchor");
        let strip_wm = rewrites.iter().any(|r| r.in_style && r.name == "writing-mode");
        let strip_op = rewrites.iter().any(|r| r.in_style && r.name == "opacity");
        let strip_mk = had_expanded_markers;
        let strip_decls = |s: &str| {
            s.split(';')
                .filter(|d| {
                    let k = d.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
                    !(strip_td && k.starts_with("text-decoration"))
                        && !(strip_ov && k.starts_with("overflow"))
                        && !(strip_ta && k == "text-anchor")
                        && !(strip_wm && k == "writing-mode")
                        && !(strip_op && k == "opacity")
                        && !(marker_filter && k == "filter")
                        && !(use_transform && matches!(k.as_str(), "transform" | "transform-origin"))
                        && !(strip_mk
                            && matches!(
                                k.as_str(),
                                "marker" | "marker-start" | "marker-mid" | "marker-end"
                            ))
                })
                .filter(|d| !d.trim().is_empty())
                .map(|d| format!("{};", d.trim()))
                .collect::<String>()
        };
        let style_attr = match style_attr {
            Some(style)
                if strip_td
                    || strip_ov
                    || strip_ta
                    || strip_wm
                    || strip_op
                    || strip_mk
                    || marker_filter
                    || use_transform =>
            {
                Some(strip_decls(&style)).filter(|v| !v.is_empty())
            }
            other => other,
        };
        if strip_op && !declarations.is_empty() {
            declarations = strip_decls(&declarations);
        }
        match (style_attr, declarations.is_empty()) {
            (None, true) => {}
            (style_attr, _) => {
                // The computed declarations first: what is left of the element's own
                // declarations sets other properties, and usvg's tokenizer stops at
                // one it cannot read.
                let mut value = declarations.clone();
                value.push_str(style_attr.as_deref().unwrap_or(""));
                let value = match current_color.as_deref().and_then(|c| replace_current_color(&value, c)) {
                    Some(replaced) => replaced,
                    None => value,
                };
                self.out.push_str(" style=\"");
                encode_quoted_attribute_to_string(&value, &mut self.out);
                self.out.push('"');
            }
        }

        let empty_gradient = is_svg
            && matches!(tag, "linearGradient" | "radialGradient")
            && !invalid_server
            && !self.gradient_has_effective_stops(node);
        let cv_skipped = {
            use style::values::specified::box_::{ContentVisibility, DisplayInside, DisplayOutside};
            let hidden = node.flags.contains(crate::node::NodeFlags::CV_SKIPPED)
                || (!node.flags.contains(crate::node::NodeFlags::CV_HIDDEN_FORCED)
                    && node.primary_styles().is_some_and(|style| {
                        style.get_box().slow_clone_content_visibility() == ContentVisibility::Hidden
                    }));
            hidden
                && node.display_style().is_some_and(|display| {
                    !display.is_contents()
                        && !display.is_none()
                        && ((is_svg && tag == "svg")
                            || !(display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow))
                })
        };
        if (node.children.is_empty() && !empty_gradient)
            || cv_skipped
            || foreign_object
            || unsized_foreign_object
            || disabled
            || (is_svg && orig_tag == "use" && !expand_use_shadow)
        {
            self.out.push_str(" />");
        } else {
            self.out.push('>');
            let use_translate = if expand_use_shadow {
                let (vw, vh) = self.view_box_size();
                let parse_coord = |name: markup5ever::LocalName, basis: f64| -> f64 {
                    data.attr(name)
                        .and_then(|v| v.trim().parse::<svgtypes::Length>().ok())
                        .map(|len| match len.unit {
                            svgtypes::LengthUnit::Percent => basis * len.number / 100.0,
                            _ => len.number,
                        })
                        .unwrap_or(0.0)
                };
                let tx = parse_coord(local_name!("x"), vw);
                let ty = parse_coord(local_name!("y"), vh);
                (tx != 0.0 || ty != 0.0).then_some((tx, ty))
            } else {
                None
            };
            if let Some((tx, ty)) = use_translate {
                let _ = write!(self.out, "<g transform=\"translate({} {})\">", num(tx), num(ty));
            }
            // pyro: a `<filter>` whose primitive subregions are fractions of the bounding box
            // (`primitiveUnits="objectBoundingBox"`) starts with a marker primitive (it passes the
            // source graphic on, as the first primitive's input is): usvg resolves those subregions
            // against the filter region, and anyrender_svg puts them back on the bounding box
            // (`filter::OBB_MARK`; WPT filter-effects `filter-subregion-01`).
            if tag == "filter"
                && data.name.ns == ns!(svg)
                && data
                    .attr(markup5ever::LocalName::from("primitiveUnits"))
                    .is_some_and(|units| units.trim() == "objectBoundingBox")
            {
                self.out.push_str("<feOffset result=\"__pyro_obb\"/>");
            }
            // pyro: the root's pan and zoom by script (`currentTranslate`, `currentScale`; pyro-dom
            // `SVG_PAN_ATTR`), applied to its content outside its own viewBox transform, only
            // when this `<svg>` is the document's root element (not embedded in HTML).
            let pan = (is_root
                && node
                    .parent
                    .is_some_and(|pid| matches!(node.tree()[pid].data, NodeData::Document(_))))
            .then(|| data.attrs.state("svg-pan"))
            .flatten()
            .map(str::to_owned);
            if let Some(pan) = &pan {
                let parts: Vec<f64> = pan.split_ascii_whitespace().filter_map(|v| v.parse().ok()).collect();
                if let [tx, ty, scale] = parts[..] {
                    let _ = write!(self.out, "<g transform=\"translate({} {}) scale({})\">", num(tx), num(ty), num(scale));
                }
            }
            let linear_rgb_gradient = is_svg
                && matches!(tag, "linearGradient" | "radialGradient")
                && data
                    .attr(markup5ever::LocalName::from("color-interpolation"))
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("linearrgb"));
            if linear_rgb_gradient && self.write_linear_rgb_stops(node) {
                // LinearRGB-subdivided stops emitted directly.
            } else if expand_use_shadow {
                let use_w = data.attr(local_name!("width")).map(str::to_owned);
                let use_h = data.attr(local_name!("height")).map(str::to_owned);
                self.in_use_shadow += 1;
                for &child_id in &node.children {
                    self.use_size_override = Some((use_w.clone(), use_h.clone()));
                    self.write_node(&node.tree()[child_id], nesting + 1);
                    self.use_size_override = None;
                }
                self.in_use_shadow -= 1;
            } else {
                let prev_fl = if is_svg && tag == "text" {
                    let fl = self.guard.as_ref().and_then(|guard| {
                        let stylo_data = node.try_stylo_element_data()?.get()?;
                        let fl_style = stylo_data
                            .styles
                            .pseudos
                            .get(&style::selector_parser::PseudoElement::FirstLetter)?;
                        let fl_author = author_longhands(fl_style, guard);
                        let mut fl_decls = String::new();
                        for &(id, name) in STYLE_PROPERTIES {
                            if fl_author.contains(&id) {
                                let val = computed_value(fl_style, id);
                                let _ = write!(fl_decls, "{name}:{val};");
                            }
                        }
                        (!fl_decls.is_empty()).then_some(fl_decls)
                    });
                    Some(std::mem::replace(&mut self.pending_first_letter, fl))
                } else {
                    None
                };
                if let Some(clusters) = combining_clusters {
                    for (cx, cy, cluster) in clusters {
                        self.out.push_str("<tspan");
                        if let Some(x) = cx {
                            let _ = write!(self.out, " x=\"{x}\"");
                        }
                        if let Some(y) = cy {
                            let _ = write!(self.out, " y=\"{y}\"");
                        }
                        self.out.push('>');
                        let _ = encode_text_to_string(&cluster, &mut self.out);
                        self.out.push_str("</tspan>");
                    }
                } else if is_svg
                    && tag == "text"
                    && let Some(ref style) = styles
                    && style.get_inherited_text().white_space_collapse != style::computed_values::white_space_collapse::T::Collapse
                    && node.children.len() == 1
                    && let Some(NodeData::Text(text_data)) = Some(&node.tree()[node.children[0]].data)
                    && text_data.content.contains('\n')
                {
                    let zoom = f64::from(style.effective_zoom.value());
                    let font_size = f64::from(style.get_font().font_size.used_size().px()) / zoom;
                    let line_step = font_size * 1.25;
                    let parse_num = |name: &str| -> f64 {
                        data.attr(markup5ever::LocalName::from(name))
                            .and_then(|v| v.split(|c: char| c == ',' || c.is_ascii_whitespace()).next())
                            .and_then(|v| v.trim().strip_suffix("px").unwrap_or(v.trim()).parse::<f64>().ok())
                            .unwrap_or(0.0)
                    };
                    let base_x = parse_num("x");
                    let base_y = parse_num("y");
                    let vertical = style.get_inherited_box().writing_mode != style::computed_values::writing_mode::T::HorizontalTb;
                    let rotate_latin = preline_rotate.is_some();
                    let central_shift = if rotate_latin
                        && style.get_inherited_box().text_orientation
                            != style::properties::longhands::text_orientation::computed_value::T::Sideways
                    {
                        0.3 * font_size
                    } else {
                        0.0
                    };
                    let collapse_spaces = matches!(
                        style.get_inherited_text().white_space_collapse,
                        style::computed_values::white_space_collapse::T::PreserveBreaks
                    );
                    for (i, raw_line) in text_data.content.split('\n').enumerate() {
                        let line = if collapse_spaces {
                            raw_line.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
                        } else {
                            raw_line.to_string()
                        };
                        let (lx, ly) = if rotate_latin {
                            (base_x, base_y + central_shift + (i as f64) * line_step)
                        } else if vertical {
                            (base_x - (i as f64) * line_step, base_y)
                        } else {
                            (base_x, base_y + (i as f64) * line_step)
                        };
                        let _ = write!(self.out, "<tspan x=\"{}\" y=\"{}\">", num(lx), num(ly));
                        let _ = encode_text_to_string(&line, &mut self.out);
                        self.out.push_str("</tspan>");
                    }
                } else if let Some(markup) = text_length_list_markup {
                    self.out.push_str(&markup);
                } else if let Some(markup) = shape_inside_inner {
                    self.out.push_str(&markup);
                } else if let Some(markup) = inline_size_inner {
                    self.out.push_str(&markup);
                } else if let Some(markup) = bidi_text_markup {
                    self.out.push_str(&markup);
                } else {
                    let prev_linear_tp = self.linear_text_path;
                    if straight_text_path.is_some() {
                        self.linear_text_path = true;
                    }
                    let collapse_ws = is_svg
                        && tag == "text"
                        && styles.as_ref().is_some_and(|s| {
                            s.get_inherited_text().white_space_collapse
                                == style::computed_values::white_space_collapse::T::Collapse
                        });
                    for (idx, &child_id) in node.children.iter().enumerate() {
                        if straight_text_path.is_some()
                            && matches!(&node.tree()[child_id].data, NodeData::Text(t) if t.content.chars().all(|c| c.is_ascii_whitespace()))
                        {
                            continue;
                        }
                        if collapse_ws
                            && let NodeData::Text(t) = &node.tree()[child_id].data
                            && t.content.chars().all(|c| c.is_ascii_whitespace())
                            && let Some(&next_id) = node.children.get(idx + 1)
                            && let NodeData::Element(next_el) = &node.tree()[next_id].data
                            && next_el.name.ns == ns!(svg)
                            && matches!(&*next_el.name.local, "tspan" | "a" | "textPath")
                            && (next_el.attr(local_name!("x")).is_some()
                                || next_el.attr(local_name!("y")).is_some()
                                || &*next_el.name.local == "textPath")
                        {
                            continue;
                        }
                        self.write_node(&node.tree()[child_id], nesting + 1);
                    }
                    self.linear_text_path = prev_linear_tp;
                }
                if empty_gradient {
                    self.out.push_str("<stop offset=\"0\" stop-opacity=\"0\"/>");
                }
                if let Some(prev) = prev_fl {
                    self.pending_first_letter = prev;
                }
            }
            if use_translate.is_some() {
                self.out.push_str("</g>");
            }
            if pan.is_some() {
                self.out.push_str("</g>");
            }
            self.out.push_str("</");
            self.out.push_str(tag);
            self.out.push('>');
        }
        if inline_size_rotate.is_some() {
            self.out.push_str("</g>");
        }
        if non_scaling_stroke {
            self.out.push_str("</g>");
        }
        if let Some(start) = shape_capture_start
            && let Some(expansion) = expand_markers.take()
        {
            let shape_xml = self.out.split_off(start);
            let first_is_fill = paint_order.is_some_and(|o| o[0] == PaintLayer::Fill);
            let first_decl = if first_is_fill { "stroke:none;" } else { "fill:none;" };
            let second_decl = if first_is_fill { "fill:none;" } else { "stroke:none;" };
            self.out.push_str(&with_appended_svg_style(&shape_xml, first_decl, split_opacity_group));
            self.emit_expanded_markers(expansion);
            self.out.push_str(&with_appended_svg_style(&shape_xml, second_decl, split_opacity_group));
            if split_opacity_group {
                self.out.push_str("</g>");
            }
        }
        if plus_lighter {
            self.out.push_str("</g>");
        }
        if backdrop_filter.is_some() {
            self.out.push_str("</g>");
        }
        if use_transform {
            self.out.push_str("</g>");
        }
        if let Some(expansion) = expand_markers {
            self.emit_expanded_markers(expansion);
        }
        if marker_filter {
            self.out.push_str("</g>");
        }
        if marker_clip.is_some() {
            self.out.push_str("</g>");
        }
        if let Some((bbox, w, offset, [r, g, b, a])) = svg_outline
            && (bbox.width() > 0.0 || bbox.height() > 0.0)
            && a > 0
        {
            let x = bbox.x0 - offset - w * 0.5;
            let y = bbox.y0 - offset - w * 0.5;
            let bw = bbox.width() + 2.0 * offset + w;
            let bh = bbox.height() + 2.0 * offset + w;
            let opacity = f64::from(a) / 255.0;
            let _ = write!(
                self.out,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"rgb({r},{g},{b})\" stroke-opacity=\"{}\" stroke-width=\"{}\" />",
                num(x),
                num(y),
                num(bw),
                num(bh),
                num(opacity),
                num(w),
            );
        }
        if pushed_viewport {
            self.viewports.pop();
            self.viewport_guessed.pop();
        }
    }

    fn write_attr(&mut self, name: &QualName, value: &str, current_color: Option<&str>) {
        self.out.push(' ');
        write_attr_name(name, &mut self.out);
        self.out.push_str("=\"");
        // pyro: the keyword in any case (`currentcolor` is how CSSOM, and so
        // React's `style`, writes it); usvg knows only `currentColor`.
        match current_color.and_then(|color| replace_current_color(value, color)) {
            Some(value) => encode_quoted_attribute_to_string(&value, &mut self.out),
            None => encode_quoted_attribute_to_string(value, &mut self.out),
        };
        self.out.push('"');
    }

    /// pyro: subdivides `<stop>` children of a `color-interpolation="linearRGB"` gradient in
    /// linearRGB space so usvg's sRGB stop interpolation matches linearRGB interpolation.
    fn write_linear_rgb_stops(&mut self, node: &Node) -> bool {
        fn srgb_to_linear(u: f32) -> f32 {
            if u <= 0.04045 { u / 12.92 } else { ((u + 0.055) / 1.055).powf(2.4) }
        }
        fn linear_to_srgb(v: f32) -> f32 {
            let v = v.clamp(0.0, 1.0);
            if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
        }
        let mut stops: Vec<(f32, [f32; 3], f32)> = Vec::new();
        let mut last_offset = 0.0f32;
        for &child_id in &node.children {
            let child = &node.tree()[child_id];
            let Some(data) = child.element_data() else { continue };
            if data.name.ns != ns!(svg) || &*data.name.local != "stop" {
                continue;
            }
            let Some(style) = child.primary_styles() else { return false };
            let raw_offset = data.attr(local_name!("offset")).unwrap_or("0").trim();
            let offset = if let Some(pct) = raw_offset.strip_suffix('%') {
                pct.trim().parse::<f32>().ok().map(|v| v / 100.0)
            } else {
                raw_offset.parse::<f32>().ok()
            }
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
            .max(last_offset);
            last_offset = offset;
            let svg_style = style.get_svg();
            let rgba = svg_style
                .stop_color
                .resolve_to_absolute(&style.clone_color())
                .as_color_color()
                .to_rgba8();
            let opacity = (f32::from(rgba.a) / 255.0) * svg_style.stop_opacity.clamp(0.0, 1.0);
            let lin = [
                srgb_to_linear(f32::from(rgba.r) / 255.0),
                srgb_to_linear(f32::from(rgba.g) / 255.0),
                srgb_to_linear(f32::from(rgba.b) / 255.0),
            ];
            stops.push((offset, lin, opacity));
        }
        if stops.len() < 2 {
            return false;
        }
        const STEPS: usize = 32;
        let emit = |out: &mut String, offset: f32, lin: [f32; 3], opacity: f32| {
            let r = (linear_to_srgb(lin[0]) * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = (linear_to_srgb(lin[1]) * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = (linear_to_srgb(lin[2]) * 255.0).round().clamp(0.0, 255.0) as u8;
            let _ = write!(
                out,
                "<stop offset=\"{offset:.6}\" stop-color=\"rgb({r},{g},{b})\" stop-opacity=\"{opacity:.6}\"/>"
            );
        };
        emit(&mut self.out, stops[0].0, stops[0].1, stops[0].2);
        for pair in stops.windows(2) {
            let (o0, c0, a0) = pair[0];
            let (o1, c1, a1) = pair[1];
            if (o1 - o0) <= 1e-6 {
                emit(&mut self.out, o1, c1, a1);
                continue;
            }
            for step in 1..=STEPS {
                let t = step as f32 / STEPS as f32;
                let o = o0 + (o1 - o0) * t;
                let c = [
                    c0[0] + (c1[0] - c0[0]) * t,
                    c0[1] + (c1[1] - c0[1]) * t,
                    c0[2] + (c1[2] - c0[2]) * t,
                ];
                let a = a0 + (a1 - a0) * t;
                emit(&mut self.out, o, c, a);
            }
        }
        true
    }

    /// The reference box size of `transform-box: view-box` inside this `<svg>`:
    /// its `viewBox` size, else its own size.
    /// pyro: the size of the innermost viewport, for a `view-box` reference box; noted
    /// ([`VIEWPORT_DEPENDENT`]) when it is the root's CSS box guessed before layout.
    fn view_box_size(&self) -> (f64, f64) {
        if self.viewport_guessed.last().copied().unwrap_or(false) {
            VIEWPORT_DEPENDENT.with(|d| d.set(true));
        }
        self.viewports.last().copied().unwrap_or((300.0, 150.0))
    }

    /// pyro: the `stroke-width` in its own user space of a shape with `vector-effect:
    /// non-scaling-stroke`: its width over the scale its transforms and its ancestors' (up to
    /// this `<svg>`) apply. `None` for any other element, a width that is no length, or
    /// transforms that do not scale uniformly (a skew, a nested `<svg>`'s `viewBox` or this
    /// one's), which keep the width as it is.
    fn non_scaling_stroke_width(&self, node: &Node, tag: &str, style: &ComputedValues) -> Option<f64> {
        use style::values::generics::svg::SVGLength;
        use style::values::specified::svg::VectorEffect;
        if !matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon") {
            return None;
        }
        let svg = style.get_svg();
        if !svg.vector_effect.contains(VectorEffect::NON_SCALING_STROKE) {
            return None;
        }
        let SVGLength::LengthPercentage(width) = &style.get_inherited_svg().stroke_width else {
            return None;
        };
        let width = width.0.to_length()?.px() as f64;
        // The linear part of an element's transform: its CSS transform, else its attribute.
        let linear = |node: &Node, style: &ComputedValues| -> Option<Affine> {
            let data = node.element_data()?;
            let css = !style.get_box().transform.0.is_empty()
                || !matches!(style.get_box().rotate, style::values::generics::transform::Rotate::None)
                || !matches!(style.get_box().scale, style::values::generics::transform::Scale::None);
            let transform = if css {
                let zero = euclid::default::Rect::new(
                    euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
                    euclid::default::Size2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
                );
                match crate::stylo_to_kurbo::resolve_transform(style.get_box(), zero) {
                    crate::stylo_to_kurbo::ResolvedTransform::Flat(transform) => transform.unwrap_or(Affine::IDENTITY),
                    crate::stylo_to_kurbo::ResolvedTransform::Spatial(_) => return None,
                }
            } else {
                data.attr(local_name!("transform"))
                    .filter(|v| is_transform_list(v))
                    .and_then(|v| v.parse::<svgtypes::Transform>().ok())
                    .map_or(Affine::IDENTITY, |t| Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]))
            };
            let [a, b, c, d, _, _] = transform.as_coeffs();
            Some(Affine::new([a, b, c, d, 0.0, 0.0]))
        };
        let mut matrix = linear(node, style)?;
        let tree = node.tree();
        let mut parent = node.parent;
        // The place in `viewports` of the next `<svg>` up: each pushes one.
        let mut depth = self.viewports.len();
        while let Some(id) = parent {
            let ancestor = &tree[id];
            let data = ancestor.element_data()?;
            if data.name.ns != ns!(svg) {
                return None;
            }
            let ancestor_style = ancestor.primary_styles()?;
            let is_root = id == self.root.id;
            // The ancestor's own transform (the root's is its CSS box's, which blitz-paint applies
            // to the image, so the stroke, which keeps its width on the screen, must make up for
            // it: WPT painting `non-scaling-stroke-004`) after its `viewBox`'s scale.
            if &*data.name.local == "svg" {
                depth = depth.checked_sub(1)?;
                let (sx, sy) = self.view_box_scale(data, &ancestor_style, depth)?;
                matrix = Affine::scale_non_uniform(sx, sy) * matrix;
            }
            matrix = linear(ancestor, &ancestor_style)? * matrix;
            if is_root {
                break;
            }
            parent = ancestor.parent;
        }
        let [a, b, c, d, _, _] = matrix.as_coeffs();
        // A rotation and one scale: the columns orthogonal and of one length.
        let (sx, sy) = ((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
        if !(sx > 1e-9) || (sx - sy).abs() > 1e-6 * sx || (a * c + b * d).abs() > 1e-6 * sx * sy {
            return None;
        }
        if (sx - 1.0).abs() < 1e-12 {
            return None;
        }
        Some(width / sx)
    }

    /// The scale the `viewBox` of an `<svg>` applies to its content (SVG 2 coords.html
    /// #ComputingAViewportsTransform): its viewport's size over the `viewBox`'s, the one scale
    /// of `meet` and `slice` or both of `none`. (1, 1) without a valid `viewBox`; `None` when
    /// the viewport's size is not known.
    fn view_box_scale(&self, data: &ElementData, style: &ComputedValues, depth: usize) -> Option<(f64, f64)> {
        let Some(view_box) = data.attr(local_name!("viewBox")) else {
            return Some((1.0, 1.0));
        };
        let numbers: Vec<f64> = view_box
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        let [_, _, w, h] = numbers[..] else {
            return Some((1.0, 1.0));
        };
        if !(w > 0.0 && h > 0.0) {
            return Some((1.0, 1.0));
        }
        // `depth` is the `<svg>`'s place in the stack of viewports (0 the root); its parent's is
        // the one below.
        let parent = depth.checked_sub(1).and_then(|below| self.viewports.get(below).copied()).unwrap_or((300.0, 150.0));
        let parent_guessed = depth.checked_sub(1).and_then(|below| self.viewport_guessed.get(below).copied()).unwrap_or(false);
        let ((ew, eh), guessed) = self.viewport_extent(data, Some(style), depth == 0, parent, parent_guessed);
        if guessed {
            VIEWPORT_DEPENDENT.with(|d| d.set(true));
        }
        let (sx, sy) = (ew / w, eh / h);
        if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) {
            return None;
        }
        let aspect = data
            .attr(markup5ever::LocalName::from("preserveAspectRatio"))
            .and_then(|v| v.trim().parse::<svgtypes::AspectRatio>().ok())
            .unwrap_or_default();
        Some(match (aspect.align, aspect.slice) {
            (svgtypes::Align::None, _) => (sx, sy),
            (_, true) => (sx.max(sy), sx.max(sy)),
            (_, false) => (sx.min(sy), sx.min(sy)),
        })
    }

    /// pyro: resolve `stroke-dasharray` / `stroke-dashoffset` lengths, percentages, and `calc()`
    /// against the current SVG viewport's normalized diagonal (`sqrt((w^2 + h^2) / 2)`, SVG 2 § 7.10),
    /// applying `dash_scale` (`pathLength`) when present. usvg cannot parse `calc(...)` in dash
    /// properties and needs user-unit numbers when `viewBox` updates dynamically.
    fn resolved_dash(
        &mut self,
        id: LonghandId,
        style: &ComputedValues,
        dash_scale: Option<f64>,
    ) -> Option<String> {
        use style::values::computed::CSSPixelLength;
        use style::values::generics::svg::{GenericSVGLength, GenericSVGStrokeDashArray};

        let factor = dash_scale.unwrap_or(1.0);
        if !factor.is_finite() {
            return Some(if id == LonghandId::StrokeDashoffset { "0".to_string() } else { "none".to_string() });
        }
        let (vw, vh) = self.viewports.last().copied().unwrap_or((300.0, 150.0));
        let diag = ((vw * vw + vh * vh) / 2.0).sqrt();
        let zoom = f64::from(style.effective_zoom.value());
        let basis = CSSPixelLength::new((diag * zoom) as f32);
        let svg = style.get_inherited_svg();
        let resolve_len = |len: &style::values::computed::SVGLength, guessed: &mut bool| -> Option<f64> {
            match len {
                GenericSVGLength::LengthPercentage(lp) => {
                    if lp.has_percentage() {
                        *guessed = true;
                    }
                    Some(f64::from(lp.resolve(basis).px()) / zoom * factor)
                }
                GenericSVGLength::ContextValue => None,
            }
        };
        let mut used_pct = false;
        let out = match id {
            LonghandId::StrokeDashoffset => {
                let v = resolve_len(&svg.stroke_dashoffset, &mut used_pct)?;
                Some(num(v))
            }
            LonghandId::StrokeDasharray => match &svg.stroke_dasharray {
                GenericSVGStrokeDashArray::Values(values) => {
                    if values.is_empty() {
                        Some("none".to_string())
                    } else {
                        let mut parts = Vec::with_capacity(values.len());
                        for item in values.iter() {
                            if item.0.has_percentage() {
                                used_pct = true;
                            }
                            let v = f64::from(item.0.resolve(basis).px()) / zoom * factor;
                            parts.push(num(v));
                        }
                        Some(parts.join(","))
                    }
                }
                GenericSVGStrokeDashArray::ContextValue => None,
            },
            _ => None,
        };
        if used_pct && self.viewport_guessed.last().copied().unwrap_or(false) {
            VIEWPORT_DEPENDENT.with(|d| d.set(true));
        }
        out
    }

    /// The size, and whether it is the root's CSS box guessed before layout (see `viewport_guessed`).
    fn viewport_size(&self, data: &ElementData, style: Option<&ComputedValues>, is_root: bool) -> ((f64, f64), bool) {
        if let Some(view_box) = data.attr(local_name!("viewBox")) {
            let numbers: Vec<f64> = view_box
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse().ok())
                .collect();
            if let [_, _, w, h] = numbers[..] {
                if w > 0.0 && h > 0.0 {
                    return ((w, h), false);
                }
            }
        }
        let parent = self.viewports.last().copied().unwrap_or((300.0, 150.0));
        let parent_guessed = self.viewport_guessed.last().copied().unwrap_or(false);
        self.viewport_extent(data, style, is_root, parent, parent_guessed)
    }

    /// The size of the `<svg>`'s viewport in its parent's user units (its `viewBox`, which maps to
    /// it, aside), and whether it is the root's CSS box guessed before layout.
    fn viewport_extent(
        &self,
        data: &ElementData,
        style: Option<&ComputedValues>,
        is_root: bool,
        parent: (f64, f64),
        parent_guessed: bool,
    ) -> ((f64, f64), bool) {
        let length = |name: markup5ever::LocalName, basis: f64, css: Option<f64>, fallback: f64| {
            if let Some(px) = css {
                return px;
            }
            match data.attr(name).and_then(|v| v.trim().parse::<svgtypes::Length>().ok()) {
                Some(len) if len.unit == svgtypes::LengthUnit::Percent => basis * len.number / 100.0,
                Some(len) => len.number,
                None => fallback,
            }
        };
        // The root's CSS size, when it is a plain length.
        let css = |width: bool| -> Option<f64> {
            if !is_root {
                return None;
            }
            let style = style?;
            let size = if width { style.get_position().width.clone() } else { style.get_position().height.clone() };
            match size {
                style::values::generics::length::GenericSize::LengthPercentage(lp) => {
                    lp.0.to_length().map(|l| l.px() as f64)
                }
                _ => None,
            }
        };
        let (fallback_w, fallback_h) = if is_root { (300.0, 150.0) } else { parent };
        // A size that is not a plain length: the root's CSS box, which layout gives (`ROOT_VIEWPORT`, when the
        // painter serializes again at the laid-out size), or one in percentages of such a box
        let plain = |name: markup5ever::LocalName, css: Option<f64>| {
            css.is_some()
                || data
                    .attr(name)
                    .and_then(|v| v.trim().parse::<svgtypes::Length>().ok())
                    .is_some_and(|len| len.unit != svgtypes::LengthUnit::Percent)
        };
        let guessed_axis = |name: markup5ever::LocalName, css: Option<f64>| {
            !plain(name, css) && (is_root || parent_guessed)
        };
        let guessed = guessed_axis(local_name!("width"), css(true)) || guessed_axis(local_name!("height"), css(false));
        if is_root && guessed {
            if let Some(size) = ROOT_VIEWPORT.with(|v| v.get()) {
                return (size, true);
            }
        }
        (
            (
                length(local_name!("width"), parent.0, css(true), fallback_w),
                length(local_name!("height"), parent.1, css(false), fallback_h),
            ),
            guessed,
        )
    }

    /// The element's fill and stroke boxes, from the first pass; in the first
    /// pass, an id for it to be found by.
    fn boxes(&mut self, node: &Node, data: &ElementData, temp_id: &mut Option<String>) -> Boxes {
        // pyro: an image's and a `<foreignObject>`'s boxes are their geometry ([`attribute_boxes`]).
        if data.name.ns == ns!(svg) && matches!(data.name.local.as_ref(), "image" | "foreignObject") {
            if let Some(boxes) = attribute_boxes(data) {
                // What uses them is written in the final pass.
                self.needs_boxes |= self.pass == Pass::Boxes;
                return boxes;
            }
        }
        match self.pass {
            Pass::Boxes => {
                self.needs_boxes = true;
                let id = match (data.attr(local_name!("id")), temp_id.as_ref()) {
                    (_, Some(id)) => id.clone(),
                    (Some(id), None) if !id.is_empty() && !self.box_ids.contains_key(id) => id.to_string(),
                    _ => {
                        let id = self.new_id("box");
                        *temp_id = Some(id.clone());
                        id
                    }
                };
                self.box_ids.insert(id, node.id);
                Boxes::default()
            }
            // An element usvg's tree does not hold (the content of a `<mask>` or `<clipPath>`
            // that nothing in this document uses, which a box of the page may reference) has
            // the box of its geometry attributes, when it is a basic shape.
            Pass::Final => self.boxes.get(&node.id).copied().or_else(|| attribute_boxes(data)).unwrap_or_default(),
        }
    }

    /// Resolves CSS/SVG `baseline-shift` (including `top`/`center`/`bottom` and `line-height`
    /// percentages) into a value `usvg` understands.
    fn baseline_shift_value(&self, node: &Node, style: &ComputedValues) -> Option<String> {
        use style::values::computed::LineHeight;
        use style::values::generics::box_::{BaselineShift, BaselineShiftKeyword};
        let font_styles = style.get_font();
        let fs = font_styles.font_size.used_size.0.px();
        match style.get_box().slow_clone_baseline_shift() {
            BaselineShift::Keyword(BaselineShiftKeyword::Sub) => Some("sub".to_string()),
            BaselineShift::Keyword(BaselineShiftKeyword::Super) => Some("super".to_string()),
            BaselineShift::Keyword(kw @ (BaselineShiftKeyword::Top | BaselineShiftKeyword::Center | BaselineShiftKeyword::Bottom)) => {
                let nodes = node.tree();
                let mut text_id = node.id;
                while text_id != self.root.id {
                    let cur = &nodes[text_id];
                    if cur.element_data().is_some_and(|e| e.name.local == local_name!("text")) {
                        break;
                    }
                    let Some(parent) = cur.parent else { break };
                    text_id = parent;
                }
                let mut max_ascent = 0.8f32 * fs;
                let mut max_descent = 0.2f32 * fs;
                let mut stack = vec![text_id];
                while let Some(id) = stack.pop() {
                    let n = &nodes[id];
                    if let Some(el) = n.element_data()
                        && matches!(el.name.local.as_ref(), "text" | "tspan" | "a" | "textPath")
                        && let Some(s) = n.primary_styles()
                    {
                        let s_fs = s.get_font().font_size.used_size.0.px();
                        max_ascent = max_ascent.max(0.8 * s_fs);
                        max_descent = max_descent.max(0.2 * s_fs);
                    }
                    stack.extend(n.children.iter().copied());
                }
                let my_ascent = 0.8 * fs;
                let my_descent = 0.2 * fs;
                let shift = match kw {
                    BaselineShiftKeyword::Top => max_ascent - my_ascent,
                    BaselineShiftKeyword::Bottom => -(max_descent - my_descent),
                    BaselineShiftKeyword::Center => (max_ascent - max_descent) * 0.5 - (my_ascent - my_descent) * 0.5,
                    _ => unreachable!(),
                };
                Some(format!("{}px", num(f64::from(shift))))
            }
            BaselineShift::Length(lp) => {
                let px = if lp.has_percentage() {
                    let line_height = match font_styles.line_height {
                        LineHeight::Normal => fs * 1.2,
                        LineHeight::Number(n) => fs * n.0,
                        LineHeight::Length(l) => l.0.px(),
                    };
                    lp.resolve(style::values::computed::Length::new(line_height)).px()
                } else {
                    lp.resolve(style::values::computed::Length::new(0.0)).px()
                };
                Some(format!("{}px", num(f64::from(px))))
            }
        }
    }

    /// CSS geometry properties (`x`, `cx`, `r`, `width`, `d`, ...) as the
    /// attributes of the elements they apply to.
    fn geometry_rewrites(
        &self,
        tag: &str,
        data: &ElementData,
        style: &ComputedValues,
        author: &[LonghandId],
        quirks_mode: bool,
        rewrites: &mut Vec<Rewrite>,
    ) {
        let applies: &[(LonghandId, &'static str)] = match tag {
            "rect" => &[
                (LonghandId::X, "x"),
                (LonghandId::Y, "y"),
                (LonghandId::Width, "width"),
                (LonghandId::Height, "height"),
                (LonghandId::Rx, "rx"),
                (LonghandId::Ry, "ry"),
            ],
            "image" | "foreignObject" => &[
                (LonghandId::X, "x"),
                (LonghandId::Y, "y"),
                (LonghandId::Width, "width"),
                (LonghandId::Height, "height"),
            ],
            // SVG 2 (https://github.com/w3c/svgwg/pull/1059) and Chrome: the CSS `width` and
            // `height` of a nested `<svg>` or a `<use>` do not size it, only its attributes do
            // (the outermost `<svg>`'s CSS box is not written here). `x` and `y` stay.
            "svg" | "use" => &[(LonghandId::X, "x"), (LonghandId::Y, "y")],
            "circle" => &[(LonghandId::Cx, "cx"), (LonghandId::Cy, "cy"), (LonghandId::R, "r")],
            "ellipse" => {
                &[(LonghandId::Cx, "cx"), (LonghandId::Cy, "cy"), (LonghandId::Rx, "rx"), (LonghandId::Ry, "ry")]
            }
            "path" => &[(LonghandId::D, "d")],
            _ => &[],
        };
        for &(id, name) in applies {
            // An attribute with a function (`calc(...)`, `var(--l)`, `env()`) is no length to
            // usvg, which draws nothing for it: its computed value is written, where the hints
            // (stylo.rs) map the attribute to the property.
            let function = id != LonghandId::D
                && !matches!(tag, "svg" | "use")
                && data.attr(markup5ever::LocalName::from(name)).is_some_and(|v| v.contains('('));
            if !author.contains(&id) && !function {
                continue;
            }
            let mut value = computed_value(style, id);
            // pyro: SVG presentation attributes with `var(--prop)` whose custom property holds a
            // unitless number (valid in quirks mode, rejected by CSS property substitution in
            // standards mode): fall back to the custom property's unitless number when computed is 0px.
            if quirks_mode && function && (value == "0px" || value == "auto")
                && let Some(raw) = data.attr(markup5ever::LocalName::from(name))
                && let Some(inner) = raw.trim().strip_prefix("var(").and_then(|s| s.strip_suffix(')'))
                && let Some(prop_name) = inner.split(',').next().map(str::trim).and_then(|s| s.strip_prefix("--"))
            {
                let atom = style::custom_properties::Name::from(prop_name);
                let cv = style.computed_value_to_string(PropertyDeclarationId::Custom(&atom));
                if let Ok(n) = cv.trim().parse::<f64>()
                    && n.is_finite()
                {
                    value = num(n);
                }
            }
            // A `calc()` that mixes a percentage with a length is the viewport's share and the
            // length, which usvg cannot add (SVG 2: percentages are of the nearest viewport).
            let value = match self.resolve_calc(id, &value) {
                Some(px) => format!("{}px", num(px)),
                None => value,
            };
            let value = match id {
                LonghandId::D => match value.strip_prefix("path(") {
                    Some(inner) => {
                        inner.trim_end_matches(')').trim().trim_matches(|c| c == '"' || c == '\'').to_string()
                    }
                    None => String::new(),
                },
                // `auto` and CSS intrinsic sizing keywords keep the presentation attribute.
                _ if matches!(value.as_str(), "auto" | "min-content" | "max-content" | "fit-content" | "stretch") => continue,
                _ => value,
            };
            rewrites.push(Rewrite { name, value: Some(value), in_style: false });
        }
    }

    /// A computed `calc()` of a geometry property (`calc(25% + 25px)`) in user units: the
    /// percentage is of the nearest viewport's width (`x`, `width`, `cx`, `rx`), height (`y`,
    /// `height`, `cy`, `ry`) or normalized diagonal (`r`).
    fn resolve_calc(&self, id: LonghandId, value: &str) -> Option<f64> {
        let inner = value.trim().strip_prefix("calc(")?.strip_suffix(')')?;
        let (w, h) = self.view_box_size();
        let basis = match id {
            LonghandId::X | LonghandId::Width | LonghandId::Cx | LonghandId::Rx => w,
            LonghandId::Y | LonghandId::Height | LonghandId::Cy | LonghandId::Ry => h,
            LonghandId::R => ((w * w + h * h) / 2.0).sqrt(),
            _ => return None,
        };
        let mut total = 0.0;
        let mut sign = 1.0;
        for token in inner.split_whitespace() {
            match token {
                "+" => sign = 1.0,
                "-" => sign = -1.0,
                _ => {
                    let term = match token.strip_suffix('%') {
                        Some(percent) => percent.parse::<f64>().ok()? * basis / 100.0,
                        None => token.strip_suffix("px")?.parse::<f64>().ok()?,
                    };
                    total += sign * term;
                    sign = 1.0;
                }
            }
        }
        total.is_finite().then_some(total)
    }

    /// Returns true if any descendant element has `vector-effect: non-scaling-stroke`.
    fn subtree_has_non_scaling_stroke(&self, root: &Node) -> bool {
        use style::values::specified::svg::VectorEffect;
        let tree = root.tree();
        for &child_id in &root.children {
            let Some(child) = tree.get(child_id) else {
                continue;
            };
            if child
                .primary_styles()
                .is_some_and(|s| s.get_svg().vector_effect.contains(VectorEffect::NON_SCALING_STROKE))
            {
                return true;
            }
            if self.subtree_has_non_scaling_stroke(child) {
                return true;
            }
        }
        false
    }

    /// The element's transform (CSS `transform`, `translate`, `rotate` and
    /// `scale`, or its `transform` attribute) about its `transform-origin` in
    /// the `transform-box` reference box, as a matrix.
    #[allow(clippy::too_many_arguments)]
    /// Resolves the element's combined CSS and attribute 2D transform matrix about its origin.
    fn compute_transform_matrix(
        &mut self,
        node: &Node,
        data: &ElementData,
        tag: &str,
        attribute_name: &'static str,
        style: &ComputedValues,
        author: &[LonghandId],
        temp_id: &mut Option<String>,
        under_root: bool,
    ) -> Option<Affine> {
        let css_transform = author.iter().any(|id| {
            matches!(
                id,
                LonghandId::Transform | LonghandId::Translate | LonghandId::Rotate | LonghandId::Scale | LonghandId::OffsetPath
            )
        });
        let attr_transform = data
            .attr(markup5ever::LocalName::from(attribute_name))
            .filter(|v| if attribute_name == "transform" { is_transform_list(v) } else { is_specified_transform(v) })
            .and_then(|v| v.parse::<svgtypes::Transform>().ok())
            .map(|t| Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]));
        if !css_transform && attr_transform.is_none() {
            return None;
        }

        // The reference box.
        let reference = match style.get_box().transform_box {
            TransformBox::ViewBox => {
                let (w, h) = self.view_box_size();
                Rect::new(0.0, 0.0, w, h)
            }
            TransformBox::FillBox | TransformBox::ContentBox => self.boxes(node, data, temp_id).fill,
            // pyro: a non-scaling stroke's width is the `<svg>`'s, which the transform this box
            // places would change: as in Chromium/Firefox, its stroke box is its fill box (WPT
            // css-transforms `svgbox-stroke-box-003`, `-004`, `-005`). If this element is a
            // container (e.g. `<a>` or `<g>`), check its descendants too.
            TransformBox::StrokeBox | TransformBox::BorderBox
                if style
                    .get_svg()
                    .vector_effect
                    .contains(style::values::specified::svg::VectorEffect::NON_SCALING_STROKE)
                    || (!matches!(tag, "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon")
                        && self.subtree_has_non_scaling_stroke(node)) =>
            {
                self.boxes(node, data, temp_id).fill
            }
            TransformBox::StrokeBox | TransformBox::BorderBox => self.boxes(node, data, temp_id).stroke,
        };

        // The transform functions, about the box's origin.
        let mut box_styles = style.get_box().clone();
        let zero = || LengthPercentage::new_length(style::values::computed::Length::new(0.0));
        box_styles.transform_origin =
            style::values::computed::TransformOrigin::new(zero(), zero(), style::values::computed::Length::new(0.0));
        let size = euclid::default::Rect::new(
            euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
            euclid::default::Size2D::new(
                CSSPixelLength::new(reference.width() as f32),
                CSSPixelLength::new(reference.height() as f32),
            ),
        );
        // The origin: CSS `transform-origin` (the attribute too, as a presentational
        // hint), else `0 0`, SVG's initial origin.
        let (ox, oy) = if author.contains(&LonghandId::TransformOrigin) {
            let origin = &style.get_box().transform_origin;
            (
                origin.horizontal.resolve(CSSPixelLength::new(reference.width() as f32)).px() as f64,
                origin.vertical.resolve(CSSPixelLength::new(reference.height() as f32)).px() as f64,
            )
        } else {
            (0.0, 0.0)
        };
        let (ox, oy) = (reference.x0 + ox, reference.y0 + oy);

        use crate::stylo_to_kurbo::{Flattened, ResolvedTransform, flatten_transform, resolve_transform};
        let resolved = if css_transform { resolve_transform(&box_styles, size) } else { ResolvedTransform::Flat(None) };
        // pyro: with an `offset-path` the offset transform is laid out in user space (CSS Motion
        // Path 1 § 4; Chrome, measured: the element's anchor point, `offset-anchor` or else the
        // transform origin, both in its `transform-box`, goes to the path's point, whatever the
        // element's own position), so the whole transform is resolved with the box where it is
        // and its real transform origin, not about a zero origin as a plain transform list is.
        let motion = !matches!(style.get_box().offset_path, style::values::generics::motion::GenericOffsetPath::None);
        let include_attr_transform = !author.contains(&LonghandId::Transform)
            && (!css_transform || box_styles.transform.0.is_empty());
        let resolved = match resolved {
            ResolvedTransform::Flat(_) if motion => {
                let url_path = match &style.get_box().offset_path {
                    style::values::generics::motion::GenericOffsetPath::OffsetPath { path, .. } => match &**path {
                        style::values::generics::motion::GenericOffsetPathFunction::Url(url) => url
                            .url()
                            .and_then(|u| u.fragment())
                            .map(str::to_owned)
                            .and_then(|frag| self.element_node(&frag))
                            .and_then(|n| n.element_data())
                            .and_then(crate::resolve::svg_shape_to_bezpath),
                        _ => None,
                    },
                    _ => None,
                };
                let _url_path = url_path.map(|p| crate::resolve::MotionUrlPath::set(Some(p)));
                let mut real = style.get_box().clone();
                if !author.contains(&LonghandId::TransformOrigin) {
                    real.transform_origin = box_styles.transform_origin.clone();
                }
                let placed = euclid::default::Rect::new(
                    euclid::default::Point2D::new(CSSPixelLength::new(reference.x0 as f32), CSSPixelLength::new(reference.y0 as f32)),
                    size.size,
                );
                match resolve_transform(&real, placed) {
                    ResolvedTransform::Flat(transform) => {
                        // (Already about the origin: the attribute's transform goes first.)
                        let origin = Affine::translate((ox, oy));
                        let attr = attr_transform.filter(|_| include_attr_transform);
                        let transform = transform.unwrap_or(Affine::IDENTITY) * attr.map_or(Affine::IDENTITY, |attr| origin * attr * origin.inverse());
                        return Some(transform);
                    }
                    other => other,
                }
            }
            other => other,
        };
        let matrix = match resolved {
            ResolvedTransform::Flat(transform) => {
                let mut transform = transform.unwrap_or(Affine::IDENTITY);
                if include_attr_transform {
                    if let Some(attr) = attr_transform {
                        transform *= attr;
                    }
                }
                let origin = Affine::translate((ox, oy));
                origin * transform * origin.inverse()
            }
            // A 3D transform (and the root's `perspective`, for its children), flattened into
            // the plane: exactly when the element stays parallel to it (a depth under a
            // perspective is a scale about the perspective origin).
            ResolvedTransform::Spatial(m) => {
                // The attribute's transform first, as above, when CSS sets no `transform`.
                let attr = match attr_transform {
                    Some(attr) if include_attr_transform => {
                        let [a, b, c, d, e, f] = attr.as_coeffs();
                        euclid::default::Transform3D::new_2d(a, b, c, d, e, f)
                    }
                    _ => euclid::default::Transform3D::identity(),
                };
                let mut m = euclid::default::Transform3D::translation(-ox, -oy, 0.0)
                    .then(&attr)
                    .then(&m)
                    .then(&euclid::default::Transform3D::translation(ox, oy, 0.0));
                if let (true, Some(perspective)) = (under_root, self.root_perspective) {
                    m = m.then(&perspective);
                }
                let in_box = euclid::default::Transform3D::translation(reference.x0, reference.y0, 0.0).then(&m);
                match flatten_transform(&in_box, (reference.width(), reference.height())) {
                    Flattened::Affine(affine) => affine * Affine::translate((-reference.x0, -reference.y0)),
                    // Behind the viewer: nothing is drawn (usvg leaves out an element of a
                    // transform it cannot invert). Crossing the viewer's plane too (lane H2): usvg
                    // cannot draw the part in front through the 4x4 matrix and no 2D affine stands
                    // in for it, so it is left out, as print leaves out such a box.
                    Flattened::Hidden | Flattened::Crossing => Affine::new([0.0; 6]),
                }
            }
        };
        Some(matrix)
    }

    fn transform_rewrite(
        &mut self,
        node: &Node,
        data: &ElementData,
        tag: &str,
        style: &ComputedValues,
        author: &[LonghandId],
        rewrites: &mut Vec<Rewrite>,
        temp_id: &mut Option<String>,
        under_root: bool,
    ) {
        let attribute_name = match tag {
            "pattern" => "patternTransform",
            "linearGradient" | "radialGradient" => "gradientTransform",
            _ => "transform",
        };
        if let Some(matrix) = self.compute_transform_matrix(
            node,
            data,
            tag,
            attribute_name,
            style,
            author,
            temp_id,
            under_root,
        ) {
            self.push_matrix_rewrite(attribute_name, matrix, rewrites);
        }
    }

    /// The rewrite that gives the element `matrix` (its transform, origin folded in).
    fn push_matrix_rewrite(&mut self, attribute_name: &'static str, matrix: Affine, rewrites: &mut Vec<Rewrite>) {
        let [a, b, c, d, e, f] = matrix.as_coeffs();
        let value = format!("matrix({} {} {} {} {} {})", num(a), num(b), num(c), num(d), num(e), num(f));
        if attribute_name == "transform" {
            // A `transform` declaration in the element's `style` attribute (CSS
            // syntax, which usvg rejects) is overridden, and the origin is folded
            // into the matrix.
            rewrites.push(Rewrite { name: "transform", value: Some(value), in_style: true });
            rewrites.push(Rewrite { name: "transform-origin", value: Some("0 0".into()), in_style: true });
        } else {
            rewrites.push(Rewrite { name: attribute_name, value: Some(value), in_style: false });
        }
    }

    /// CSS `clip-path` on an SVG element: a reference as the attribute, a
    /// basic shape or a box as a `<clipPath>` made for it.
    ///
    /// pyro: returns the id of the clip path to put on a group around the element instead, when
    /// the element has markers (a clip path clips the element with its markers, SVG 2 §11.6;
    /// usvg puts the markers beside the clipped shape): an `objectBoundingBox` `<clipPath>` is
    /// copied into user space in the shape's fill box (markers do not count in the bounding box).
    fn clip_path_rewrite(
        &mut self,
        node: &Node,
        data: &ElementData,
        tag: &str,
        style: &ComputedValues,
        rewrites: &mut Vec<Rewrite>,
        temp_id: &mut Option<String>,
    ) -> Option<String> {
        let (shape, geometry_box) = match style.get_svg().clip_path.clone() {
            ClipPath::None => {
                rewrites.push(Rewrite { name: "clip-path", value: None, in_style: true });
                return None;
            }
            ClipPath::Url(_) => {
                let value = computed_value(style, LonghandId::ClipPath);
                let has_markers = matches!(tag, "path" | "line" | "polyline" | "polygon")
                    && (data.attrs().iter().any(|attr| attr.name.local.starts_with("marker"))
                        || data.attr(local_name!("style")).is_some_and(|s| s.contains("marker")));
                let id = value.strip_prefix("url(#").and_then(|v| v.strip_suffix(')')).map(str::to_owned);
                if has_markers && let Some(id) = id {
                    let fill = self.boxes(node, data, temp_id).fill;
                    if self.pass == Pass::Final
                        && let Some(group_clip) = self.clip_in_user_space(&id, fill)
                    {
                        rewrites.push(Rewrite { name: "clip-path", value: None, in_style: true });
                        return Some(group_clip);
                    }
                }
                rewrites.push(Rewrite { name: "clip-path", value: Some(value), in_style: true });
                return None;
            }
            ClipPath::Shape(shape, geometry_box) => (Some(shape), geometry_box),
            ClipPath::Box(geometry_box) => (None, geometry_box),
        };
        let reference = match geometry_box {
            ShapeGeometryBox::FillBox
            | ShapeGeometryBox::ShapeBox(ShapeBox::ContentBox)
            | ShapeGeometryBox::ShapeBox(ShapeBox::PaddingBox) => Some(self.boxes(node, data, temp_id).fill),
            ShapeGeometryBox::ViewBox => {
                let (w, h) = self.view_box_size();
                Some(Rect::new(0.0, 0.0, w, h))
            }
            // `border-box` (the default), `margin-box` and `stroke-box`.
            _ => Some(self.boxes(node, data, temp_id).stroke),
        };
        // A fill or stroke box is not known in the first pass: a clip in it
        // could leave the element out of usvg's tree, and so without the box
        // this pass is for.
        let from_boxes = !matches!(geometry_box, ShapeGeometryBox::ViewBox);
        let (Some(reference), false) = (reference, from_boxes && self.pass == Pass::Boxes) else {
            return None;
        };
        let element = match &shape {
            Some(shape) => match shape_element(shape, reference) {
                Some(element) => element,
                // An unsupported shape keeps the element unclipped.
                None => return None,
            },
            None => rect_element(reference, 0.0, 0.0),
        };
        let id = self.new_id("clip");
        let _ = write!(self.defs, "<clipPath id=\"{id}\" clipPathUnits=\"userSpaceOnUse\">{element}</clipPath>");
        rewrites.push(Rewrite { name: "clip-path", value: Some(format!("url(#{id})")), in_style: true });
        None
    }

    /// pyro: the `<clipPath>` of id `id` for a group around an element whose fill box is `fill`:
    /// itself in user space, else a copy of it in user space mapping the bounding box units onto
    /// `fill`. `None` without such an element.
    fn clip_in_user_space(&mut self, id: &str, fill: Rect) -> Option<String> {
        let mut stack = vec![self.root];
        let mut found = None;
        while let Some(node) = stack.pop() {
            if node.element_data().is_some_and(|data| data.attr(local_name!("id")) == Some(id)) {
                found = Some(node);
                break;
            }
            stack.extend(node.children.iter().rev().map(|&child| &node.tree()[child]));
        }
        let node = found?;
        let data = node.element_data()?;
        if data.name.ns != ns!(svg) || &*data.name.local != "clipPath" {
            return None;
        }
        if data.attr(markup5ever::LocalName::from("clipPathUnits")).map(str::trim) != Some("objectBoundingBox") {
            return Some(id.to_string());
        }
        if fill.width() <= 0.0 || fill.height() <= 0.0 {
            return None;
        }
        let saved = std::mem::take(&mut self.out);
        self.write_node(node, 1);
        let written = std::mem::replace(&mut self.out, saved);
        let mut quote = None;
        let end = written.char_indices().find_map(|(i, c)| {
            match (quote, c) {
                (None, '"') => quote = Some(c),
                (Some(_), '"') => quote = None,
                (None, '>') => return Some(i),
                _ => {}
            }
            None
        })?;
        let (start_tag, rest) = written.split_at(end);
        let mut start_tag = start_tag.trim_end_matches('/').trim_end().to_string();
        let take_attr = |tag: &mut String, name: &str| -> Option<String> {
            let key = format!(" {name}=\"");
            let start = tag.find(&key)?;
            let value_start = start + key.len();
            let value_end = value_start + tag[value_start..].find('"')?;
            let value = tag[value_start..value_end].to_string();
            tag.replace_range(start..value_end + 1, "");
            Some(value)
        };
        take_attr(&mut start_tag, "id");
        take_attr(&mut start_tag, "clipPathUnits");
        let own = take_attr(&mut start_tag, "transform").unwrap_or_default();
        let copy = self.new_id("clip");
        let _ = write!(
            start_tag,
            " id=\"{copy}\" clipPathUnits=\"userSpaceOnUse\" transform=\"matrix({} 0 0 {} {} {}) {own}\"",
            fill.width(),
            fill.height(),
            fill.x0,
            fill.y0
        );
        let rest = if rest.starts_with("/>") || rest == ">" { "></clipPath>".to_string() } else { rest.to_string() };
        self.defs.push_str(&start_tag);
        self.defs.push_str(&rest);
        Some(copy)
    }

    /// The fill and stroke `node` inherits as usvg reads them ([`own_paint`] of the nearest SVG
    /// ancestor that has one; else black and `none`).
    fn inherited_paints(&self, node: &Node) -> [Option<f64>; 2] {
        let mut out: [Option<Option<f64>>; 2] = [None, None];
        let mut next = node.parent;
        while let Some(id) = next {
            let ancestor = &node.tree()[id];
            let Some(data) = ancestor.element_data().filter(|data| data.name.ns == ns!(svg)) else {
                break;
            };
            if let (Some(style), Some(guard)) = (ancestor.primary_styles(), &self.guard) {
                let author = author_longhands(&style, guard);
                for (i, slot) in out.iter_mut().enumerate() {
                    if slot.is_none() {
                        *slot = own_paint(data, &style, &author, i == 0);
                    }
                }
            }
            next = ancestor.parent;
        }
        [out[0].unwrap_or(Some(1.0)), out[1].unwrap_or(None)]
    }

    fn gradient_has_effective_stops(&mut self, node: &Node) -> bool {
        let mut visited = Vec::new();
        let mut cur_id = node.id;
        loop {
            if visited.contains(&cur_id) {
                return false;
            }
            visited.push(cur_id);
            let cur = &self.root.tree()[cur_id];
            let has_own_stop = cur.children.iter().any(|&cid| {
                cur.tree()[cid]
                    .element_data()
                    .is_some_and(|e| e.name.ns == ns!(svg) && &*e.name.local == "stop")
            });
            if has_own_stop {
                return true;
            }
            let Some(data) = cur.element_data() else {
                return false;
            };
            let href = data
                .attr(local_name!("href"))
                .or_else(|| data.attrs().iter().find(|a| &*a.name.local == "href").map(|a| a.value.as_str()));
            let Some(frag) = href.and_then(|h| h.trim().strip_prefix('#')) else {
                return false;
            };
            let Some(target) = self.element_node(frag).or_else(|| self.document_element_node(frag)) else {
                return false;
            };
            let Some(tdata) = target.element_data() else {
                return false;
            };
            if tdata.name.ns != ns!(svg)
                || !matches!(&*tdata.name.local, "linearGradient" | "radialGradient")
                || !in_svg_resource_container(target)
            {
                return false;
            }
            cur_id = target.id;
        }
    }

    /// The local name of the element of the `<svg>` being written whose id is `id` (the first
    /// one, as usvg takes it).
    fn element_named(&mut self, id: &str) -> Option<&str> {
        let ids = self.ids.get_or_insert_with(|| {
            let mut ids = HashMap::new();
            let mut stack = vec![self.root];
            while let Some(node) = stack.pop() {
                if let Some(data) = node.element_data() {
                    if let Some(id) = data.attr(local_name!("id")).filter(|id| !id.is_empty()) {
                        ids.entry(id.to_string()).or_insert_with(|| data.name.local.to_string());
                    }
                    // Do not index cloned IDs inside `<use>` shadow trees.
                    if node.is_shadow_host() && data.name.ns == ns!(svg) && &*data.name.local == "use" {
                        continue;
                    }
                }
                // In tree order: the first of an id wins.
                stack.extend(node.children.iter().rev().map(|&child| &node.tree()[child]));
            }
            ids
        });
        ids.get(id).map(String::as_str)
    }

    /// The first element of the `<svg>` being written whose id is `id`.
    fn element_node(&mut self, id: &str) -> Option<&'a Node> {
        let root: &'a Node = self.root;
        let ids = self.node_ids.get_or_insert_with(|| {
            let mut ids = HashMap::new();
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if let Some(data) = node.element_data() {
                    if let Some(id) = data.attr(local_name!("id")).filter(|id| !id.is_empty()) {
                        ids.entry(id.to_string()).or_insert(node.id);
                    }
                    // Do not index cloned IDs inside `<use>` shadow trees.
                    if node.is_shadow_host() && data.name.ns == ns!(svg) && &*data.name.local == "use" {
                        continue;
                    }
                }
                // In tree order: the first of an id wins.
                stack.extend(node.children.iter().rev().map(|&child| &node.tree()[child]));
            }
            ids
        });
        ids.get(id).map(|&found| &root.tree()[found])
    }

    /// Searches the owning document when serializing a cross-SVG fragment (`with_cross_svg_references`).
    fn document_element_node(&self, id: &str) -> Option<&'a Node> {
        let tree = self.root.tree();
        let mut doc_root = self.root;
        while let Some(parent) = doc_root.parent {
            doc_root = &tree[parent];
        }
        if doc_root.id == self.root.id {
            return None;
        }
        let mut stack = vec![doc_root];
        while let Some(node) = stack.pop() {
            if let Some(data) = node.element_data() {
                if data.attr(local_name!("id")) == Some(id) {
                    return Some(node);
                }
                if node.is_shadow_host() && data.name.ns == ns!(svg) && &*data.name.local == "use" {
                    continue;
                }
            }
            stack.extend(node.children.iter().rev().map(|&child| &tree[child]));
        }
        None
    }

    /// The `gradientTransform` (`patternTransform`) a `<linearGradient>`/`<radialGradient>`
    /// (`<pattern>`) takes from the template its `href` chain names, when it specifies none:
    /// usvg reads the attribute of the element itself only. The first template that specifies
    /// one supplies it; a chain ends at an element that is no paint server of the kind.
    fn inherited_server_transform(&mut self, data: &ElementData, tag: &str, name: &'static str) -> Option<String> {
        let mut href = data.attr(local_name!("href")).map(str::to_string);
        // A bounded walk: a cycle of templates ends it.
        for _ in 0..32 {
            let fragment = href.as_deref()?.trim().strip_prefix('#')?;
            let linked = self.element_node(fragment)?.element_data()?;
            let same_kind = linked.name.ns == ns!(svg)
                && match tag {
                    "pattern" => &*linked.name.local == "pattern",
                    _ => matches!(&*linked.name.local, "linearGradient" | "radialGradient"),
                };
            if !same_kind {
                return None;
            }
            if let Some(value) = linked.attr(markup5ever::LocalName::from(name)).filter(|v| is_specified_transform(v)) {
                return Some(value.to_string());
            }
            href = linked.attr(local_name!("href")).map(str::to_string);
        }
        None
    }

    /// `clip-path` and `mask` references (attributes, or as CSS wrote them) to an element of
    /// this `<svg>` that is no `<clipPath>` or `<mask>`, as `none`: such a reference is ignored
    /// (CSS Masking; usvg leaves the element out instead).
    fn invalid_reference_rewrites(&mut self, data: &ElementData, rewrites: &mut Vec<Rewrite>) {
        for (name, element) in [("clip-path", "clipPath"), ("mask", "mask")] {
            let value = match rewrites.iter().find(|r| r.name == name) {
                Some(rewrite) => rewrite.value.clone(),
                None => data.attr(markup5ever::LocalName::from(name)).map(str::to_string),
            };
            let Some(fragment) = value.as_deref().and_then(url_fragment) else {
                continue;
            };
            if self.element_named(&fragment).is_none_or(|found| found == element) {
                continue;
            }
            rewrites.retain(|r| r.name != name);
            rewrites.push(Rewrite { name, value: None, in_style: true });
        }
    }

    /// An SVG document another one's elements are referenced from (`url(shapes.svg#clip)`),
    /// written into `defs` once, so that `url(#clip)` finds the element. Returns whether it is
    /// there.
    fn import_document(&mut self, url: &str, source: &[u8]) -> bool {
        let key = url.split('#').next().unwrap_or(url);
        if self.imported.iter().any(|imported| imported == key) {
            return true;
        }
        let Some(markup) = crate::node::embeddable_svg(source) else {
            return false;
        };
        self.defs.push_str(&markup);
        self.imported.push(key.to_string());
        true
    }

    /// `clip-path`, `filter` and `mask` references to elements of other SVG documents
    /// (`clip-path="url(shapes.svg#clip)"`, a `data:` URL too), which usvg does not load: the
    /// documents the element has loaded (`ElementData::reference_images`) are written into
    /// `defs`, and the references name their elements by fragment.
    fn external_reference_rewrites(
        &mut self,
        data: &ElementData,
        declarations: &mut String,
        rewrites: &mut Vec<Rewrite>,
    ) {
        use crate::node::{ImageData, Status};
        let mut any = false;
        for reference in data.reference_images().iter().flatten() {
            if reference.status != Status::Ok {
                continue;
            }
            let ImageData::Svg(svg) = &reference.image else {
                continue;
            };
            if let Some(source) = &svg.source {
                any |= self.import_document(reference.url.as_str(), source);
            }
        }
        if any && declarations.contains("url(") {
            *declarations = local_urls(declarations);
        }
        for name in [
            "clip-path",
            "filter",
            "mask",
            "fill",
            "stroke",
            "marker-start",
            "marker-mid",
            "marker-end",
            "marker",
        ] {
            let existing = rewrites.iter().find(|r| r.name == name).map(|r| (r.value.clone(), r.in_style));
            let (value, in_style) = match existing {
                Some((value, in_style)) => (value, in_style),
                None => (data.attr(markup5ever::LocalName::from(name)).map(str::to_string), false),
            };
            let Some(value) = value.filter(|value| value.trim_start().starts_with("url(")) else {
                continue;
            };
            let rewritten = if any {
                local_urls(&value)
            } else {
                value.clone()
            };
            // SVG 2 § 13.2: if a `<paint>` external `url(...)` failed to load (e.g. blocked by
            // CORS), fall back to the trailing paint color instead of passing an external URL to
            // usvg (which cannot resolve it and would paint black).
            let final_val = if matches!(name, "fill" | "stroke") && !any {
                paint_fallback_after_external_url(&value).unwrap_or(rewritten)
            } else {
                rewritten
            };
            if final_val == value {
                continue;
            }
            rewrites.retain(|r| r.name != name);
            rewrites.push(Rewrite { name, value: Some(final_val), in_style });
        }
    }

    /// The id of a copy of the `<mask>` of this `<svg>` whose id is `id`, with `mask-type:
    /// mask_type` (written into `defs` once): what `mask-mode: alpha` or `luminance` on the
    /// masked element makes of the mask. `None` when the id names no `<mask>`.
    fn mask_of_type(&mut self, id: &str, mask_type: &'static str) -> Option<String> {
        if let Some((_, _, copy)) = self.typed_masks.iter().find(|(of, ty, _)| of == id && *ty == mask_type) {
            return Some(copy.clone());
        }
        // The first element of that id, in tree order, as usvg takes it.
        let root = self.root;
        let mut stack = vec![root];
        let mut found = None;
        while let Some(node) = stack.pop() {
            if node.element_data().is_some_and(|data| data.attr(local_name!("id")) == Some(id)) {
                found = Some(node);
                break;
            }
            stack.extend(node.children.iter().rev().map(|&child| &node.tree()[child]));
        }
        let node = found?;
        let data = node.element_data()?;
        if data.name.ns != ns!(svg) || &*data.name.local != "mask" {
            return None;
        }
        let saved = std::mem::take(&mut self.out);
        self.write_node(node, 1);
        let written = std::mem::replace(&mut self.out, saved);
        // Its start tag ends at the first `>` outside an attribute value.
        let mut quote = None;
        let end = written.char_indices().find_map(|(i, c)| {
            match (quote, c) {
                (None, '"') => quote = Some(c),
                (Some(_), '"') => quote = None,
                (None, '>') => return Some(i),
                _ => {}
            }
            None
        })?;
        let (tag, rest) = written.split_at(end);
        let copy = self.new_id("mask");
        let mut tag = tag.trim_end_matches('/').trim_end().to_string();
        // The copy's own id, and the type last in its `style` (which ranks above the attribute).
        if let Some(start) = tag.find(" id=\"") {
            let value_end = tag[start + 5..].find('"').map(|e| start + 5 + e + 1)?;
            tag.replace_range(start..value_end, "");
        }
        match tag.find(" style=\"") {
            Some(start) => {
                let value_end = tag[start + 8..].find('"').map(|e| start + 8 + e)?;
                let separator = if tag[..value_end].trim_end().ends_with([';', '"']) { "" } else { ";" };
                tag.insert_str(value_end, &format!("{separator}mask-type:{mask_type}"));
            }
            None => tag.push_str(&format!(" style=\"mask-type:{mask_type}\"")),
        }
        tag.push_str(&format!(" id=\"{copy}\""));
        let rest = if rest.starts_with("/>") || rest == ">" { "></mask>".to_string() } else { rest.to_string() };
        self.defs.push_str(&tag);
        self.defs.push_str(&rest);
        self.typed_masks.push((id.to_string(), mask_type, copy.clone()));
        Some(copy)
    }

    /// CSS `mask-image: url(#mask)` on an SVG element as its `mask` attribute.
    fn mask_rewrite(&mut self, style: &ComputedValues, rewrites: &mut Vec<Rewrite>) {
        let images = &style.get_svg().mask_image.0;
        match images.first() {
            Some(GenericImage::Url(_)) if images.len() == 1 => {
                let mut value = computed_value(style, LonghandId::MaskImage);
                // `mask-mode: alpha` or `luminance` is used in place of the `<mask>`'s
                // `mask-type` (CSS Masking 1 §6.2: `match-source` takes the `mask-type`).
                use style::values::specified::svg::MaskMode;
                let mask_type = match style.get_svg().mask_mode.0.first() {
                    Some(MaskMode::Alpha) => Some("alpha"),
                    Some(MaskMode::Luminance) => Some("luminance"),
                    _ => None,
                };
                if let (Some(mask_type), Some(id)) = (mask_type, url_fragment(&value)) {
                    if let Some(copy) = self.mask_of_type(&id, mask_type) {
                        value = format!("url(#{copy})");
                    }
                }
                rewrites.push(Rewrite { name: "mask", value: Some(value), in_style: true });
            }
            Some(GenericImage::None) if images.len() == 1 => {
                rewrites.push(Rewrite { name: "mask", value: None, in_style: true });
            }
            _ => {}
        }
    }

    /// The SVG box a `mask-clip` or `mask-origin` value names on an SVG element (CSS Masking:
    /// `content-box` and `padding-box` are its fill box, `border-box` its stroke box), in its
    /// user space; `None` for `no-clip`, `Err` for a box this does not do.
    fn mask_box(&self, kind: MaskBox, boxes: Boxes) -> Result<Option<Rect>, ()> {
        Ok(Some(match kind {
            MaskBox::Fill => boxes.fill,
            MaskBox::Stroke => boxes.stroke,
            MaskBox::View => {
                let (w, h) = self.view_box_size();
                Rect::new(0.0, 0.0, w, h)
            }
            MaskBox::NoClip => return Ok(None),
            MaskBox::Unsupported => return Err(()),
        }))
    }

    /// CSS mask layers on an SVG element (`mask-image` SVG images, linear gradients and
    /// references to a `<mask>`, placed by `mask-size`, `mask-position`, `mask-repeat` and
    /// `mask-origin`, cut to `mask-clip`, with `mask-mode` and `mask-composite`) as a `<mask>`
    /// made for it, which usvg applies as it applies its own: each layer is its tiles in a group
    /// clipped to its clip box, a luminance layer the alpha of a white rectangle under a luminance
    /// `<mask>` of them, and each layer after the bottom one is composited onto those below it
    /// with its operator by anyrender_svg (a group whose id names the operator,
    /// `__pyro_compose_*`). An image that failed to load is a transparent layer. Returns `false`
    /// when the mask is left to [`Self::mask_rewrite`]: one reference to a `<mask>` of this
    /// `<svg>` (usvg's own `mask`), `none`, or a layer this does not draw (a raster image, a
    /// gradient other than a linear one), which leaves the element unmasked, as before.
    fn css_mask_rewrite(
        &mut self,
        node: &Node,
        data: &ElementData,
        style: &ComputedValues,
        rewrites: &mut Vec<Rewrite>,
        temp_id: &mut Option<String>,
    ) -> bool {
        use crate::node::{ImageData, Status};
        use style::values::specified::svg::MaskMode;

        let svg = style.get_svg();
        let images = &svg.mask_image.0;
        if images.iter().all(|image| matches!(image, GenericImage::None)) {
            return false;
        }
        let mode = |i: usize| *cyclic(&svg.mask_mode.0, i);
        // A reference to one `<mask>` of this `<svg>`: usvg's `mask`, returning `Some((id, display_none))`.
        let local_mask = |this: &mut Self, image: &GenericImage<_, _, _, _, _, _>| -> Option<(String, bool)> {
            let GenericImage::Url(_) = image else {
                return None;
            };
            let fragment = url_fragment(&local_urls(&image.to_css_string()))?;
            let target = this.element_node(&fragment)?;
            let is_mask = target
                .element_data()
                .is_some_and(|e| e.name.ns == ns!(svg) && &*e.name.local == "mask");
            is_mask.then(|| (fragment, is_display_none_svg_mask(target)))
        };
        // One such reference is usvg's own `mask`, whose region keeps a stroke past the fill box
        // (a `mask-mode` other than `match-source` is not applied to a `<mask>` either way).
        if let [image] = &images[..] {
            if local_mask(self, image).is_some_and(|(_, display_none)| !display_none) {
                return false;
            }
        }

        // What each layer draws.
        let zoom = style.effective_zoom.value() as f64;
        let current_color = style.clone_color();
        let mut sources = Vec::with_capacity(images.len());
        for (i, image) in images.iter().enumerate() {
            let source = match image {
                GenericImage::None => LayerSource::None,
                GenericImage::Url(_) => match local_mask(self, image).or_else(|| {
                    // pyro: a `<mask>` of another `<svg>` of the page (no document of its own was
                    // loaded for it), which `BaseDocument::with_cross_svg_references` copies into
                    // this one's source.
                    let loaded = data.mask_images().get(i).and_then(Option::as_ref).is_some_and(|resource| {
                        resource.status == Status::Ok && matches!(resource.image, ImageData::Svg(_))
                    });
                    // Only a `url()` of this document (`url(#m)`): another document's that failed to
                    // load (`missing.svg#m`) does not take a local `<mask>` of that id.
                    let css = image.to_css_string();
                    let url = css.trim().strip_prefix("url(").and_then(|u| u.strip_suffix(')')).unwrap_or("");
                    let url = url.trim().trim_matches(|c| c == '"' || c == '\'');
                    // (Since local URLs resolve against the document (3e799f754), a fragment-only
                    // `url(#m)` serializes as written, not against the base URL; WPT css-masking
                    // `mask-image-3i`, a `<mask>` of another `<svg>` beside an image layer.)
                    let this_document = url.starts_with('#')
                        || !self.root.tree().base_url.is_empty()
                            && crate::document::without_fragment(url) == self.root.tree().base_url;
                    url_fragment(&css)
                        .filter(|_| !loaded && this_document)
                        .and_then(|fragment| document_svg_mask_state(self.root, &fragment).map(|dn| (fragment, dn)))
                }) {
                    Some((_, true)) => {
                        // A `display: none` `<mask>` is disabled (not applied).
                        if images.len() == 1 {
                            rewrites.push(Rewrite {
                                name: "mask",
                                value: None,
                                in_style: false,
                            });
                            return true;
                        }
                        continue;
                    }
                    Some((fragment, false)) => LayerSource::Mask(fragment),
                    None => match data.mask_images().get(i).and_then(Option::as_ref) {
                        Some(resource) if resource.status == Status::Ok => match &resource.image {
                            ImageData::Svg(loaded) => match &loaded.source {
                                // A `<mask>` of another document (`url(sprite.svg#m)`): that
                                // document goes into `defs`, and one such layer is usvg's
                                // `mask` ([`Self::mask_rewrite`]). (As the layer's image, the
                                // document would mask by what it draws: nothing, for a sprite.)
                                Some(source)
                                    if url_fragment(&image.to_css_string())
                                        .is_some_and(|id| document_has_mask(source, &id)) =>
                                {
                                    let source = source.clone();
                                    self.import_document(resource.url.as_str(), &source);
                                    return false;
                                }
                                Some(source) => LayerSource::Svg {
                                    source: source.clone(),
                                    width: loaded.intrinsic_width().map(f64::from),
                                    height: loaded.intrinsic_height().map(f64::from),
                                    ratio: match (loaded.intrinsic_width(), loaded.intrinsic_height()) {
                                        (Some(w), Some(h)) if h > 0.0 => Some(f64::from(w / h)),
                                        _ => loaded.viewbox_aspect_ratio().map(f64::from),
                                    },
                                },
                                None => return false,
                            },
                            ImageData::None => LayerSource::None,
                            ImageData::Raster(_) => return false,
                        },
                        // A local fragment `#id` that does not exist in this document is equivalent
                        // to transparent black (nothing displayed), per CSS Masking 1 § 7.2.
                        _ if {
                            let css = image.to_css_string();
                            let url = css.trim().strip_prefix("url(").and_then(|u| u.strip_suffix(')')).unwrap_or("");
                            let url = url.trim().trim_matches(|c| c == '"' || c == '\'');
                            url.starts_with('#')
                                || (!self.root.tree().base_url.is_empty()
                                    && crate::document::without_fragment(url) == self.root.tree().base_url)
                        } => LayerSource::None,
                        // An image that failed to load (or has not loaded) is a transparent layer;
                        // as the only layer, it leaves the element unmasked, as in Chromium (WPT
                        // `bad-mask-image-svg-2` with one, `bad-mask-image-svg` with two).
                        _ if images.len() == 1 => return false,
                        _ => LayerSource::None,
                    },
                },
                GenericImage::Gradient(gradient) => match linear_gradient(gradient, &current_color, zoom) {
                    Some(gradient) => LayerSource::Gradient(gradient),
                    None => return false,
                },
                _ => return false,
            };
            sources.push(source);
        }

        // The boxes, from the first pass; nothing is masked in it (a mask could leave the element
        // out of usvg's tree, and so without the box this pass is for).
        let boxes = self.boxes(node, data, temp_id);
        if self.pass == Pass::Boxes {
            return true;
        }
        let mut layers = Vec::with_capacity(sources.len());
        for (i, source) in sources.into_iter().enumerate() {
            let (Ok(clip), Ok(Some(origin))) = (
                self.mask_box(MaskBox::from_clip(*cyclic(&svg.mask_clip.0, i)), boxes),
                self.mask_box(MaskBox::from_origin(*cyclic(&svg.mask_origin.0, i)), boxes),
            ) else {
                return false;
            };
            layers.push((source, clip, origin));
        }
        // The mask painting area: the clip boxes' union, or what can show for `no-clip`.
        let area = layers.iter().try_fold(Rect::ZERO, |area: Rect, (_, clip, _)| {
            clip.map(|clip| if area.is_zero_area() { clip } else { area.union(clip) })
        });
        let area = area.unwrap_or(Rect::new(-1e6, -1e6, 1e6, 1e6));
        if !(area.width() > 0.0 && area.height() > 0.0) {
            return false;
        }

        // The layers, bottom first.
        let mut content = String::new();
        let count = layers.len();
        for (i, (source, clip, origin)) in layers.iter().enumerate().rev() {
            let painted = clip.unwrap_or(area);
            let mut layer = String::new();
            match source {
                LayerSource::None => {}
                LayerSource::Mask(fragment) => {
                    // A white rectangle over the fill box (the box a `<mask>` in
                    // `objectBoundingBox` units is relative to) under the `<mask>`.
                    let rect = boxes.fill;
                    let _ = write!(
                        layer,
                        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fff\" mask=\"url(#{})\" />",
                        num(rect.x0),
                        num(rect.y0),
                        num(rect.width()),
                        num(rect.height()),
                        escape(fragment)
                    );
                }
                LayerSource::Svg { .. } | LayerSource::Gradient(_) => {
                    let (intrinsic_w, intrinsic_h, ratio) = match source {
                        LayerSource::Svg { width, height, ratio, .. } => (*width, *height, *ratio),
                        _ => (None, None, None),
                    };
                    let size = cyclic(&svg.mask_size.0, i);
                    let repeat = cyclic(&svg.mask_repeat.0, i);
                    let Some((tile_w, tile_h)) =
                        tile_size(size, repeat, origin, (intrinsic_w, intrinsic_h, ratio), zoom)
                    else {
                        // An image of no size draws nothing.
                        layers_push(&mut content, i, count, &layer, svg);
                        continue;
                    };
                    let position = (cyclic(&svg.mask_position_x.0, i), cyclic(&svg.mask_position_y.0, i));
                    let resolve = |lp: &LengthPercentage, basis: f64| {
                        lp.resolve(CSSPixelLength::new((basis * zoom) as f32)).px() as f64 / zoom
                    };
                    let xs = axis_tiles(
                        origin.x0,
                        origin.width(),
                        painted.x0,
                        painted.x1,
                        tile_w,
                        resolve(position.0, origin.width() - tile_w),
                        repeat.0,
                    );
                    let ys = axis_tiles(
                        origin.y0,
                        origin.height(),
                        painted.y0,
                        painted.y1,
                        tile_h,
                        resolve(position.1, origin.height() - tile_h),
                        repeat.1,
                    );
                    let (Some(xs), Some(ys)) = (xs, ys) else {
                        return false;
                    };
                    if xs.len() * ys.len() > MAX_AXIS_TILES {
                        return false;
                    }
                    // The tile, defined once.
                    let tile_id = self.new_id("mask_tile");
                    match source {
                        LayerSource::Svg { source, .. } => {
                            let _ = write!(
                                self.defs,
                                "<image id=\"{tile_id}\" width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\" \
                                 href=\"data:image/svg+xml;base64,{}\" />",
                                num(tile_w),
                                num(tile_h),
                                base64(source)
                            );
                        }
                        LayerSource::Gradient(gradient) => {
                            let gradient_id = self.new_id("mask_gradient");
                            let _ = write!(self.defs, "{}", gradient.element(&gradient_id, tile_w, tile_h));
                            let _ = write!(
                                self.defs,
                                "<rect id=\"{tile_id}\" width=\"{}\" height=\"{}\" fill=\"url(#{gradient_id})\" />",
                                num(tile_w),
                                num(tile_h)
                            );
                        }
                        _ => unreachable!(),
                    }
                    let mut tiles = String::new();
                    let mut inside = true;
                    for &y in &ys {
                        for &x in &xs {
                            let _ = write!(tiles, "<use href=\"#{tile_id}\" x=\"{}\" y=\"{}\" />", num(x), num(y));
                            inside &= x >= painted.x0 - 1e-6
                                && y >= painted.y0 - 1e-6
                                && x + tile_w <= painted.x1 + 1e-6
                                && y + tile_h <= painted.y1 + 1e-6;
                        }
                    }
                    if inside || clip.is_none() {
                        layer = tiles;
                    } else {
                        let clip_id = self.new_id("mask_clip");
                        let _ = write!(
                            self.defs,
                            "<clipPath id=\"{clip_id}\" clipPathUnits=\"userSpaceOnUse\">{}</clipPath>",
                            rect_element(painted, 0.0, 0.0)
                        );
                        layer = format!("<g clip-path=\"url(#{clip_id})\">{tiles}</g>");
                    }
                    if mode(i) == MaskMode::Luminance && !layer.is_empty() {
                        // The layer's luminance as the alpha of a white rectangle.
                        let mask_id = self.new_id("mask_luminance");
                        let _ = write!(
                            self.defs,
                            "<mask id=\"{mask_id}\" maskUnits=\"userSpaceOnUse\" maskContentUnits=\"userSpaceOnUse\" \
                             x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" style=\"mask-type:luminance\">{layer}</mask>",
                            num(painted.x0),
                            num(painted.y0),
                            num(painted.width()),
                            num(painted.height())
                        );
                        layer = format!(
                            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fff\" mask=\"url(#{mask_id})\" />",
                            num(painted.x0),
                            num(painted.y0),
                            num(painted.width()),
                            num(painted.height())
                        );
                    }
                }
            }
            layers_push(&mut content, i, count, &layer, svg);
        }

        let mask_id = self.new_id("css_mask");
        let _ = write!(
            self.defs,
            "<mask id=\"{mask_id}\" maskUnits=\"userSpaceOnUse\" maskContentUnits=\"userSpaceOnUse\" x=\"{}\" \
             y=\"{}\" width=\"{}\" height=\"{}\" style=\"mask-type:alpha\">{content}</mask>",
            num(area.x0),
            num(area.y0),
            num(area.width()),
            num(area.height())
        );
        rewrites.retain(|r| r.name != "mask");
        rewrites.push(Rewrite { name: "mask", value: Some(format!("url(#{mask_id})")), in_style: true });
        true
    }
}

/// The fill and stroke boxes of a `<rect>`, `<circle>` or `<ellipse>` from its geometry
/// attributes in user units (no percentages or units), in its own user space; the stroke box is
/// the fill box grown by half the `stroke-width` attribute of a stroked shape.
fn attribute_boxes(data: &ElementData) -> Option<Boxes> {
    let number = |name: &str| -> Option<f64> {
        data.attr(markup5ever::LocalName::from(name)).and_then(|value| value.trim().parse::<f64>().ok())
    };
    let fill = match data.name.local.as_ref() {
        // pyro: also an `<image>`'s or `<foreignObject>`'s viewport (its fill box, SVG 2), which
        // usvg's group for the image holds in the image's pixels.
        "rect" | "image" | "foreignObject" => {
            let (x, y) = (number("x").unwrap_or(0.0), number("y").unwrap_or(0.0));
            Rect::new(x, y, x + number("width")?, y + number("height")?)
        }
        "circle" => {
            let (cx, cy, r) = (number("cx").unwrap_or(0.0), number("cy").unwrap_or(0.0), number("r")?);
            Rect::new(cx - r, cy - r, cx + r, cy + r)
        }
        "ellipse" => {
            let (cx, cy) = (number("cx").unwrap_or(0.0), number("cy").unwrap_or(0.0));
            let (rx, ry) = (number("rx")?, number("ry")?);
            Rect::new(cx - rx, cy - ry, cx + rx, cy + ry)
        }
        _ => return None,
    };
    let stroked = data.attr(local_name!("stroke")).is_some_and(|stroke| stroke.trim() != "none");
    let half = if stroked { number("stroke-width").unwrap_or(1.0) / 2.0 } else { 0.0 };
    Some(Boxes { fill, stroke: fill.inflate(half, half) })
}

/// Whether the SVG document `source` has a `<mask>` of id `id`.
fn document_has_mask(source: &[u8], id: &str) -> bool {
    use usvg::roxmltree;
    let Ok(text) = std::str::from_utf8(source) else {
        return false;
    };
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    roxmltree::Document::parse_with_options(text, options).is_ok_and(|doc| {
        doc.descendants().any(|node| node.tag_name().name() == "mask" && node.attribute("id") == Some(id))
    })
}

/// A CSS mask layer's image (see [`Writer::css_mask_rewrite`]).
enum LayerSource {
    None,
    /// A `<mask>` of the `<svg>`, by id.
    Mask(String),
    /// An SVG image: its document, natural size and ratio.
    Svg {
        source: std::sync::Arc<crate::util::SvgSource<[u8]>>,
        width: Option<f64>,
        height: Option<f64>,
        ratio: Option<f64>,
    },
    Gradient(LinearGradient),
}

/// `layer` (CSS mask layer `i` of `count`) added to the layers below it in `content`: the bottom
/// one as it is, the others in a group anyrender_svg composites with their `mask-composite`.
fn layers_push(content: &mut String, i: usize, count: usize, layer: &str, svg: &style::properties::style_structs::SVG) {
    use style::values::specified::svg::MaskComposite;
    if i + 1 == count {
        content.push_str(layer);
        return;
    }
    let operator = match *cyclic(&svg.mask_composite.0, i) {
        MaskComposite::Add => "srcover",
        MaskComposite::Subtract => "srcout",
        MaskComposite::Intersect => "srcin",
        MaskComposite::Exclude => "xor",
    };
    let _ = write!(content, "<g id=\"__pyro_compose_{operator}_{i}\">{layer}</g>");
}

/// The SVG boxes of `mask-clip` and `mask-origin` (see [`Writer::mask_box`]).
#[derive(Clone, Copy)]
enum MaskBox {
    Fill,
    Stroke,
    View,
    NoClip,
    Unsupported,
}

impl MaskBox {
    fn from_clip(clip: style::values::specified::background::BackgroundClip) -> Self {
        use style::values::specified::background::BackgroundClip as C;
        match clip {
            C::ContentBox | C::PaddingBox | C::FillBox => Self::Fill,
            C::BorderBox | C::StrokeBox => Self::Stroke,
            C::ViewBox => Self::View,
            C::NoClip => Self::NoClip,
            #[allow(unreachable_patterns)]
            _ => Self::Unsupported,
        }
    }

    fn from_origin(origin: style::values::specified::background::BackgroundOrigin) -> Self {
        use style::values::specified::background::BackgroundOrigin as O;
        match origin {
            O::ContentBox | O::PaddingBox | O::FillBox => Self::Fill,
            O::BorderBox | O::StrokeBox => Self::Stroke,
            O::ViewBox => Self::View,
        }
    }
}

/// The item of a CSS list for layer `i` (lists repeat to the number of layers).
fn cyclic<T>(list: &[T], i: usize) -> &T {
    &list[i % list.len()]
}

/// The size of a mask layer's tile (`mask-size`, then `round` repeats fitting a whole number
/// of tiles), from the positioning area `origin` and the image's natural width, height and
/// ratio; `None` when it is empty.
fn tile_size(
    size: &style::values::computed::background::BackgroundSize,
    repeat: &style::values::specified::background::BackgroundRepeat,
    origin: &Rect,
    (natural_w, natural_h, ratio): (Option<f64>, Option<f64>, Option<f64>),
    zoom: f64,
) -> Option<(f64, f64)> {
    use style::values::generics::background::GenericBackgroundSize as Size;
    use style::values::generics::length::GenericLengthPercentageOrAuto as Auto;
    use style::values::specified::background::BackgroundRepeatKeyword as Repeat;
    let (area_w, area_h) = (origin.width(), origin.height());
    let contain = |cover: bool| match ratio {
        Some(r) if r > 0.0 => {
            let wider = area_w / area_h > r;
            if wider != cover { (area_h * r, area_h) } else { (area_w, area_w / r) }
        }
        _ => (area_w, area_h),
    };
    let resolve = |value: &Auto<style::values::computed::NonNegativeLengthPercentage>, basis: f64| match value {
        Auto::Auto => None,
        Auto::LengthPercentage(lp) => Some(lp.0.resolve(CSSPixelLength::new((basis * zoom) as f32)).px() as f64 / zoom),
    };
    let (mut w, mut h, w_auto, h_auto) = match size {
        Size::Cover => {
            let (w, h) = contain(true);
            (w, h, false, false)
        }
        Size::Contain => {
            let (w, h) = contain(false);
            (w, h, false, false)
        }
        Size::ExplicitSize { width, height } => {
            let (w, h) = (resolve(width, area_w), resolve(height, area_h));
            let (w, h) = match (w, h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ratio.map_or(natural_h.unwrap_or(area_h), |r| w / r)),
                (None, Some(h)) => (ratio.map_or(natural_w.unwrap_or(area_w), |r| h * r), h),
                (None, None) => match (natural_w, natural_h, ratio) {
                    (Some(w), Some(h), _) => (w, h),
                    (Some(w), None, Some(r)) => (w, w / r),
                    (None, Some(h), Some(r)) => (h * r, h),
                    (_, _, Some(_)) => contain(false),
                    _ => (natural_w.unwrap_or(area_w), natural_h.unwrap_or(area_h)),
                },
            };
            (w, h, width.is_auto(), height.is_auto())
        }
    };
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    // `round`: a whole number of tiles in the positioning area; an `auto` other side keeps the
    // ratio.
    let rounded = |tile: f64, area: f64| area / (area / tile).round().max(1.0);
    match (repeat.0 == Repeat::Round, repeat.1 == Repeat::Round) {
        (true, true) => (w, h) = (rounded(w, area_w), rounded(h, area_h)),
        (true, false) => {
            let new_w = rounded(w, area_w);
            if h_auto {
                h *= new_w / w;
            }
            w = new_w;
        }
        (false, true) => {
            let new_h = rounded(h, area_h);
            if w_auto {
                w *= new_h / h;
            }
            h = new_h;
        }
        (false, false) => {}
    }
    Some((w, h))
}

/// The most tiles a mask layer has along one axis ([`axis_tiles`]); more leave the element to
/// [`Writer::mask_rewrite`].
const MAX_AXIS_TILES: usize = 4096;

/// Where a mask layer's tiles start along one axis: the positioning area starts at `start` and
/// is `length` long, the painted area runs from `from` to `to`, a tile is `tile` long, the
/// position (resolved against the area less a tile) is `offset`. `None` for more than
/// [`MAX_AXIS_TILES`] tiles.
fn axis_tiles(
    start: f64,
    length: f64,
    from: f64,
    to: f64,
    tile: f64,
    offset: f64,
    repeat: style::values::specified::background::BackgroundRepeatKeyword,
) -> Option<Vec<f64>> {
    use style::values::specified::background::BackgroundRepeatKeyword as Repeat;
    // Counted before any is placed: a period below the float spacing at `from` would not move
    // a tile on (`1000 + 1e-14 == 1000`).
    let repeated = |first: f64, period: f64| -> Option<Vec<f64>> {
        if !(period > 0.0 && period.is_finite()) {
            return None;
        }
        let x0 = first - ((first - from) / period).ceil() * period;
        let count = ((to - x0) / period).ceil();
        if !(count.is_finite() && count <= (MAX_AXIS_TILES + 1) as f64) {
            return None;
        }
        let tiles: Vec<f64> = (0..count.max(0.0) as usize)
            .map(|k| x0 + k as f64 * period)
            .filter(|&x| x < to && x + tile > from)
            .collect();
        (tiles.len() <= MAX_AXIS_TILES).then_some(tiles)
    };
    match repeat {
        Repeat::NoRepeat => Some(vec![start + offset]),
        Repeat::Repeat | Repeat::Round => repeated(start + offset, tile),
        Repeat::Space => {
            let n = (length / tile + 1e-9).floor();
            if n >= 2.0 {
                repeated(start, tile + (length - n * tile) / (n - 1.0))
            } else if n >= 1.0 {
                Some(vec![start + offset])
            } else {
                Some(Vec::new())
            }
        }
    }
}

/// A CSS `linear-gradient()` (not repeating) for a tile: its angle and its stops, with positions
/// as fractions of the gradient line or lengths on it.
struct LinearGradient {
    /// Clockwise from "to top", in radians; `None` for a corner (`to top right`), which depends
    /// on the tile's shape: (rightwards, downwards).
    angle: Result<f64, (bool, bool)>,
    stops: Vec<(Option<StopPosition>, [u8; 4])>,
}

enum StopPosition {
    Fraction(f64),
    /// A length in user units.
    Length(f64),
}

impl LinearGradient {
    /// The gradient for a `w` x `h` tile at the origin, as a `<linearGradient>` in user units.
    fn element(&self, id: &str, w: f64, h: f64) -> String {
        let angle = match self.angle {
            Ok(angle) => angle,
            // Perpendicular to the diagonal between the neighbouring corners.
            Err((right, down)) => {
                let a = h.atan2(w);
                match (right, down) {
                    (true, false) => a,
                    (true, true) => std::f64::consts::PI - a,
                    (false, true) => std::f64::consts::PI + a,
                    (false, false) => -a,
                }
            }
        };
        let (dx, dy) = (angle.sin(), -angle.cos());
        let length = (w * dx).abs() + (h * dy).abs();
        let (cx, cy) = (w / 2.0, h / 2.0);
        let (x1, y1) = (cx - dx * length / 2.0, cy - dy * length / 2.0);
        let (x2, y2) = (cx + dx * length / 2.0, cy + dy * length / 2.0);
        // Positions: a missing first is 0, a missing last 1, others between their neighbours;
        // none before the one before it.
        let n = self.stops.len();
        let mut offsets: Vec<Option<f64>> = self
            .stops
            .iter()
            .map(|(position, _)| {
                position.as_ref().map(|p| match p {
                    StopPosition::Fraction(f) => *f,
                    StopPosition::Length(l) if length > 0.0 => l / length,
                    StopPosition::Length(_) => 0.0,
                })
            })
            .collect();
        if offsets.first().is_some_and(Option::is_none) {
            offsets[0] = Some(0.0);
        }
        if offsets.last().is_some_and(Option::is_none) {
            offsets[n - 1] = Some(1.0);
        }
        let mut max = f64::NEG_INFINITY;
        for offset in offsets.iter_mut().flatten() {
            max = max.max(*offset);
            *offset = max;
        }
        let mut i = 0;
        while i < n {
            if offsets[i].is_some() {
                i += 1;
                continue;
            }
            let start = i - 1;
            let end = (i..n).find(|&j| offsets[j].is_some()).unwrap_or(n - 1);
            let (a, b) = (offsets[start].unwrap_or(0.0), offsets[end].unwrap_or(1.0));
            for j in i..end {
                offsets[j] = Some(a + (b - a) * (j - start) as f64 / (end - start) as f64);
            }
            i = end;
        }
        let mut out = format!(
            "<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">",
            num(x1),
            num(y1),
            num(x2),
            num(y2)
        );
        for ((_, [r, g, b, a]), offset) in self.stops.iter().zip(offsets) {
            let _ = write!(
                out,
                "<stop offset=\"{}\" stop-color=\"rgb({r},{g},{b})\" stop-opacity=\"{}\" />",
                num(offset.unwrap_or(0.0)),
                num(f64::from(*a) / 255.0)
            );
        }
        out.push_str("</linearGradient>");
        out
    }
}

/// A computed `linear-gradient()` as a [`LinearGradient`]; `None` for any other gradient (radial,
/// conic, repeating) or one with interpolation hints.
fn linear_gradient(
    gradient: &style::values::computed::image::Gradient,
    current_color: &style::color::AbsoluteColor,
    zoom: f64,
) -> Option<LinearGradient> {
    use crate::util::ToColorColor as _;
    use style::values::computed::image::LineDirection;
    use style::values::generics::image::{GenericGradient, GradientFlags, GradientItem};
    use style::values::specified::position::{HorizontalPositionKeyword as H, VerticalPositionKeyword as V};
    let GenericGradient::Linear { direction, items, flags, .. } = gradient else {
        return None;
    };
    if flags.contains(GradientFlags::REPEATING) {
        return None;
    }
    let angle = match direction {
        LineDirection::Angle(angle) => Ok(f64::from(angle.radians())),
        LineDirection::Horizontal(H::Right) => Ok(std::f64::consts::FRAC_PI_2),
        LineDirection::Horizontal(H::Left) => Ok(-std::f64::consts::FRAC_PI_2),
        LineDirection::Vertical(V::Top) => Ok(0.0),
        LineDirection::Vertical(V::Bottom) => Ok(std::f64::consts::PI),
        LineDirection::Corner(h, v) => Err((*h == H::Right, *v == V::Bottom)),
    };
    let rgba = |color: &style::values::computed::Color| {
        let c = color.resolve_to_absolute(current_color).as_color_color().to_rgba8();
        [c.r, c.g, c.b, c.a]
    };
    let mut stops = Vec::with_capacity(items.len());
    for item in items.iter() {
        match item {
            GradientItem::SimpleColorStop(color) => stops.push((None, rgba(color))),
            GradientItem::ComplexColorStop { color, position } => {
                let position = match position.to_percentage() {
                    Some(p) => StopPosition::Fraction(f64::from(p.0)),
                    None => StopPosition::Length(f64::from(position.to_length()?.px()) / zoom),
                };
                stops.push((Some(position), rgba(color)));
            }
            GradientItem::InterpolationHint(_) => return None,
        }
    }
    (stops.len() >= 2).then_some(LinearGradient { angle, stops })
}

/// `text` escaped for an attribute value.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    encode_quoted_attribute_to_string(text, &mut out);
    out
}

/// `bytes` in base64 (for a `data:` URL).
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `rect` as a `<rect>` with corner radii `rx`, `ry`; an empty one clips
/// everything away (an empty `<clipPath>` would be invalid, which usvg drops).
/// Whether a shape element has no geometry and renders nothing (SVG 2): a `rect` without a positive
/// `width` and `height`, an `image` of a zero one, a `circle` without a positive `r`, an `ellipse`
/// of a zero `rx` or `ry` or neither, a `path` or `polygon` without `d` or `points`. Read from its
/// attributes after the CSS geometry `rewrites`.
fn empty_shape(tag: &str, data: &ElementData, rewrites: &[Rewrite]) -> bool {
    let value = |name: &str| -> Option<String> {
        match rewrites.iter().find(|r| r.name == name && !r.in_style) {
            Some(rewrite) => rewrite.value.clone(),
            None => data
                .attrs()
                .iter()
                .find(|attr| attr.name.ns == ns!() && &*attr.name.local == name)
                .map(|attr| attr.value.to_string()),
        }
    };
    // A length's number: `None` for none (or `auto`), 1 for one that is not a plain number
    // (`calc()`), taken to be something.
    let number = |name: &str| -> Option<f64> {
        let value = value(name)?;
        let value = value.trim();
        if value.is_empty() || value == "auto" {
            return None;
        }
        let end = value
            .char_indices()
            .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0)))
            .map_or(value.len(), |(i, _)| i);
        Some(value[..end].parse().unwrap_or(1.0))
    };
    let positive = |name: &str| number(name).is_some_and(|v| v > 0.0);
    let zero = |name: &str| number(name).is_some_and(|v| v <= 0.0);
    let blank = |name: &str| value(name).is_none_or(|v| v.trim().is_empty() || v.trim() == "none");
    match tag {
        "rect" => !positive("width") || !positive("height"),
        "image" => zero("width") || zero("height"),
        "circle" => !positive("r"),
        "ellipse" => zero("rx") || zero("ry") || (number("rx").is_none() && number("ry").is_none()),
        "path" => blank("d"),
        "polygon" | "polyline" => blank("points"),
        _ => false,
    }
}

fn rect_element(rect: Rect, rx: f64, ry: f64) -> String {
    let (w, h) = (rect.width().max(0.0), rect.height().max(0.0));
    let radii = if rx > 0.0 && ry > 0.0 { format!(" rx=\"{}\" ry=\"{}\"", num(rx), num(ry)) } else { String::new() };
    format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"{radii} />", num(rect.x0), num(rect.y0), num(w), num(h))
}

/// A CSS basic shape in `reference` (user units) as the SVG shape element usvg
/// builds the same geometry from as for its own elements (a `<circle>` for
/// `circle()`, ...), with its fill rule as the `clip-rule`.
fn shape_element(shape: &BasicShape, reference: Rect) -> Option<String> {
    let (w, h) = (reference.width(), reference.height());
    let (ox, oy) = (reference.x0, reference.y0);
    let lp = |v: &LengthPercentage, basis: f64| v.resolve(CSSPixelLength::new(basis as f32)).px() as f64;
    let center = |position: &GenericPositionOrAuto<style::values::computed::Position>| match position {
        GenericPositionOrAuto::Auto => (w / 2.0, h / 2.0),
        GenericPositionOrAuto::Position(pos) => (lp(&pos.horizontal, w), lp(&pos.vertical, h)),
    };
    // A radius along one axis (an ellipse's): `size` is the box along it, `c`
    // the centre's offset along it.
    let axis_radius = |r: &GenericShapeRadius<LengthPercentage>, size: f64, c: f64| match r {
        GenericShapeRadius::Length(length) => lp(&length.0, size),
        GenericShapeRadius::ClosestSide => c.min(size - c).max(0.0),
        GenericShapeRadius::FarthestSide => c.max(size - c).max(0.0),
        // Not in the grammar of `ellipse()`.
        GenericShapeRadius::ClosestCorner | GenericShapeRadius::FarthestCorner => c.max(size - c).max(0.0),
    };
    let element = match shape {
        GenericBasicShape::Circle(circle) => {
            let (cx, cy) = center(&circle.position);
            let r = match &circle.radius {
                // A percentage of the box's normalized diagonal.
                GenericShapeRadius::Length(length) => lp(&length.0, (w * w + h * h).sqrt() / std::f64::consts::SQRT_2),
                GenericShapeRadius::ClosestSide => cx.min(w - cx).min(cy).min(h - cy).max(0.0),
                GenericShapeRadius::FarthestSide => cx.max(w - cx).max(cy).max(h - cy).max(0.0),
                GenericShapeRadius::ClosestCorner => cx.min(w - cx).max(0.0).hypot(cy.min(h - cy).max(0.0)),
                GenericShapeRadius::FarthestCorner => cx.max(w - cx).hypot(cy.max(h - cy)),
            };
            format!("<circle cx=\"{}\" cy=\"{}\" r=\"{}\" />", num(ox + cx), num(oy + cy), num(r))
        }
        GenericBasicShape::Ellipse(ellipse) => {
            let (cx, cy) = center(&ellipse.position);
            let rx = axis_radius(&ellipse.semiaxis_x, w, cx);
            let ry = axis_radius(&ellipse.semiaxis_y, h, cy);
            format!("<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" />", num(ox + cx), num(oy + cy), num(rx), num(ry))
        }
        GenericBasicShape::Polygon(polygon) => {
            if polygon.coordinates.is_empty() {
                return None;
            }
            let path = crate::shape_path::polygon_path(polygon.coordinates.iter().map(|coord|
                kurbo::Point::new(ox + lp(&coord.0, w), oy + lp(&coord.1, h))), lp(&polygon.round.0, 0.0));
            let evenodd = matches!(polygon.fill, style::values::generics::basic_shape::FillRule::Evenodd);
            format!(
                "<path d=\"{}\"{} />",
                path.to_svg(),
                if evenodd { " clip-rule=\"evenodd\"" } else { "" }
            )
        }
        GenericBasicShape::Rect(inset) => {
            let top = lp(&inset.rect.0, h);
            let right = lp(&inset.rect.1, w);
            let bottom = lp(&inset.rect.2, h);
            let left = lp(&inset.rect.3, w);
            let rect = Rect::new(ox + left, oy + top, ox + w - right, oy + h - bottom);
            let radius = |r: &style::values::computed::BorderCornerRadius| (lp(&r.0.width.0, w), lp(&r.0.height.0, h));
            let round = &inset.round;
            let radii = [
                radius(&round.top_left),
                radius(&round.top_right),
                radius(&round.bottom_right),
                radius(&round.bottom_left),
            ];
            if radii.iter().all(|r| *r == radii[0]) {
                rect_element(rect, radii[0].0, radii[0].1)
            } else {
                // Corner radii of their own: circular (their average), as kurbo's
                // rounded rectangles are.
                let r = |(x, y): (f64, f64)| (x + y) / 2.0;
                let path = kurbo::RoundedRect::from_rect(
                    rect,
                    kurbo::RoundedRectRadii::new(r(radii[0]), r(radii[1]), r(radii[2]), r(radii[3])),
                )
                .to_path(0.01);
                format!("<path d=\"{}\" />", path.to_svg())
            }
        }
        GenericBasicShape::PathOrShape(GenericPathOrShapeFunction::Path(path)) => {
            // The path data, which serializes as a CSS string, from the box's origin.
            let data = path.path.to_css_string();
            let evenodd = matches!(path.fill, style::values::generics::basic_shape::FillRule::Evenodd);
            let mut d = String::new();
            encode_quoted_attribute_to_string(data.trim_matches(|c| c == '"' || c == '\''), &mut d);
            format!(
                "<path d=\"{d}\" transform=\"translate({} {})\"{} />",
                num(ox),
                num(oy),
                if evenodd { " clip-rule=\"evenodd\"" } else { "" }
            )
        }
        _ => return None,
    };
    Some(element)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkerKind {
    Start,
    Mid,
    End,
}

struct MarkerVertex {
    x: f64,
    y: f64,
    angle_deg: f64,
    kind: MarkerKind,
}

struct MarkerExpansion {
    vertices: Vec<MarkerVertex>,
    start_id: Option<String>,
    mid_id: Option<String>,
    end_id: Option<String>,
    stroke_width: f64,
    shape_transform: Option<String>,
    shape_opacity: Option<f64>,
    context_fill: Option<String>,
    context_stroke: Option<String>,
    context_bbox: Rect,
}

fn parse_local_marker_url(val: &str) -> Option<String> {
    let trimmed = val.trim();
    let inner = trimmed.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let unquoted = inner.trim_matches(|c| c == '"' || c == '\'').trim();
    let frag = unquoted.strip_prefix('#')?;
    (!frag.is_empty()).then(|| frag.to_string())
}

fn marker_unit_dir(dx: f64, dy: f64) -> Option<(f64, f64)> {
    let len = dx.hypot(dy);
    (len > 1e-12 && len.is_finite()).then(|| (dx / len, dy / len))
}

fn marker_arc_tangents(
    from: (f64, f64),
    rx: f64,
    ry: f64,
    x_axis_rotation: f64,
    large_arc: bool,
    sweep: bool,
    to: (f64, f64),
) -> Option<((f64, f64), (f64, f64))> {
    if (from.0 - to.0).abs() <= 1e-12 && (from.1 - to.1).abs() <= 1e-12 {
        return None;
    }
    if rx.abs() <= 1e-12 || ry.abs() <= 1e-12 {
        let dir = marker_unit_dir(to.0 - from.0, to.1 - from.1)?;
        return Some((dir, dir));
    }
    let svg_arc = kurbo::SvgArc {
        from: kurbo::Point::new(from.0, from.1),
        to: kurbo::Point::new(to.0, to.1),
        radii: kurbo::Vec2::new(rx.abs(), ry.abs()),
        x_rotation: x_axis_rotation.to_radians(),
        large_arc,
        sweep,
    };
    let Some(arc) = kurbo::Arc::from_svg_arc(&svg_arc) else {
        let dir = marker_unit_dir(to.0 - from.0, to.1 - from.1)?;
        return Some((dir, dir));
    };
    let sign = if arc.sweep_angle >= 0.0 { 1.0 } else { -1.0 };
    let (sin_phi, cos_phi) = arc.x_rotation.sin_cos();
    let deriv_at = |theta: f64| -> Option<(f64, f64)> {
        let (st, ct) = theta.sin_cos();
        let vx = -arc.radii.x * st * sign;
        let vy = arc.radii.y * ct * sign;
        let rx_v = cos_phi * vx - sin_phi * vy;
        let ry_v = sin_phi * vx + cos_phi * vy;
        marker_unit_dir(rx_v, ry_v)
    };
    let d0 = deriv_at(arc.start_angle)?;
    let d1 = deriv_at(arc.start_angle + arc.sweep_angle)?;
    Some((d0, d1))
}

fn collect_marker_vertices(
    tag: &str,
    data: &ElementData,
    d_override: Option<&str>,
    vp: (f64, f64),
) -> (Vec<MarkerVertex>, Rect) {
    struct Seg {
        end: (f64, f64),
        in_dir: Option<(f64, f64)>,
        out_dir: Option<(f64, f64)>,
    }
    struct Subpath {
        start: (f64, f64),
        closed: bool,
        segs: Vec<Seg>,
    }

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut expand_bbox = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };

    let mut subpaths: Vec<Subpath> = Vec::new();

    match tag {
        "line" => {
            let coord = |name: &str, basis: f64| -> f64 {
                data.attr(markup5ever::LocalName::from(name))
                    .and_then(|v| v.trim().parse::<svgtypes::Length>().ok())
                    .map(|l| match l.unit {
                        svgtypes::LengthUnit::Percent => basis * l.number / 100.0,
                        _ => l.number,
                    })
                    .unwrap_or(0.0)
            };
            let (x1, y1, x2, y2) = (coord("x1", vp.0), coord("y1", vp.1), coord("x2", vp.0), coord("y2", vp.1));
            expand_bbox(x1, y1);
            expand_bbox(x2, y2);
            let dir = marker_unit_dir(x2 - x1, y2 - y1);
            subpaths.push(Subpath {
                start: (x1, y1),
                closed: false,
                segs: vec![Seg { end: (x2, y2), in_dir: dir, out_dir: dir }],
            });
        }
        "polyline" | "polygon" => {
            let Some(pts_str) = data.attr(local_name!("points")) else {
                return (Vec::new(), Rect::ZERO);
            };
            let pts: Vec<(f64, f64)> = svgtypes::PointsParser::from(pts_str).collect();
            if pts.is_empty() {
                return (Vec::new(), Rect::ZERO);
            }
            for &(x, y) in &pts {
                expand_bbox(x, y);
            }
            let mut segs = Vec::with_capacity(pts.len());
            for w in pts.windows(2) {
                let dir = marker_unit_dir(w[1].0 - w[0].0, w[1].1 - w[0].1);
                segs.push(Seg { end: w[1], in_dir: dir, out_dir: dir });
            }
            let closed = tag == "polygon";
            if closed {
                let last = *pts.last().unwrap();
                let first = pts[0];
                let dir = marker_unit_dir(first.0 - last.0, first.1 - last.1);
                segs.push(Seg { end: first, in_dir: dir, out_dir: dir });
            }
            subpaths.push(Subpath { start: pts[0], closed, segs });
        }
        "path" => {
            let Some(d) = d_override.or_else(|| data.attr(local_name!("d"))) else {
                return (Vec::new(), Rect::ZERO);
            };
            let mut cur = (0.0_f64, 0.0_f64);
            let mut last_cubic_ctrl: Option<(f64, f64)> = None;
            let mut last_quad_ctrl: Option<(f64, f64)> = None;
            for seg in svgtypes::PathParser::from(d).flatten() {
                match seg {
                    svgtypes::PathSegment::MoveTo { abs, x, y } => {
                        let nx = if abs { x } else { cur.0 + x };
                        let ny = if abs { y } else { cur.1 + y };
                        cur = (nx, ny);
                        expand_bbox(nx, ny);
                        subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::LineTo { abs, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let nx = if abs { x } else { cur.0 + x };
                        let ny = if abs { y } else { cur.1 + y };
                        expand_bbox(nx, ny);
                        let dir = marker_unit_dir(nx - cur.0, ny - cur.1);
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir: dir, out_dir: dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::HorizontalLineTo { abs, x } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let nx = if abs { x } else { cur.0 + x };
                        let ny = cur.1;
                        expand_bbox(nx, ny);
                        let dir = marker_unit_dir(nx - cur.0, 0.0);
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir: dir, out_dir: dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::VerticalLineTo { abs, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let nx = cur.0;
                        let ny = if abs { y } else { cur.1 + y };
                        expand_bbox(nx, ny);
                        let dir = marker_unit_dir(0.0, ny - cur.1);
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir: dir, out_dir: dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::CurveTo { abs, x1, y1, x2, y2, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let (c1x, c1y) = if abs { (x1, y1) } else { (cur.0 + x1, cur.1 + y1) };
                        let (c2x, c2y) = if abs { (x2, y2) } else { (cur.0 + x2, cur.1 + y2) };
                        let (nx, ny) = if abs { (x, y) } else { (cur.0 + x, cur.1 + y) };
                        expand_bbox(nx, ny);
                        let in_dir = marker_unit_dir(c1x - cur.0, c1y - cur.1)
                            .or_else(|| marker_unit_dir(c2x - cur.0, c2y - cur.1))
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        let out_dir = marker_unit_dir(nx - c2x, ny - c2y)
                            .or_else(|| marker_unit_dir(nx - c1x, ny - c1y))
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir, out_dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = Some((c2x, c2y));
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let (c1x, c1y) = match last_cubic_ctrl {
                            Some((lx, ly)) => (2.0 * cur.0 - lx, 2.0 * cur.1 - ly),
                            None => cur,
                        };
                        let (c2x, c2y) = if abs { (x2, y2) } else { (cur.0 + x2, cur.1 + y2) };
                        let (nx, ny) = if abs { (x, y) } else { (cur.0 + x, cur.1 + y) };
                        expand_bbox(nx, ny);
                        let in_dir = marker_unit_dir(c1x - cur.0, c1y - cur.1)
                            .or_else(|| marker_unit_dir(c2x - cur.0, c2y - cur.1))
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        let out_dir = marker_unit_dir(nx - c2x, ny - c2y)
                            .or_else(|| marker_unit_dir(nx - c1x, ny - c1y))
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir, out_dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = Some((c2x, c2y));
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::Quadratic { abs, x1, y1, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let (c1x, c1y) = if abs { (x1, y1) } else { (cur.0 + x1, cur.1 + y1) };
                        let (nx, ny) = if abs { (x, y) } else { (cur.0 + x, cur.1 + y) };
                        expand_bbox(nx, ny);
                        let in_dir = marker_unit_dir(c1x - cur.0, c1y - cur.1)
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        let out_dir = marker_unit_dir(nx - c1x, ny - c1y)
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir, out_dir });
                        cur = (nx, ny);
                        last_quad_ctrl = Some((c1x, c1y));
                        last_cubic_ctrl = None;
                    }
                    svgtypes::PathSegment::SmoothQuadratic { abs, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let (c1x, c1y) = match last_quad_ctrl {
                            Some((lx, ly)) => (2.0 * cur.0 - lx, 2.0 * cur.1 - ly),
                            None => cur,
                        };
                        let (nx, ny) = if abs { (x, y) } else { (cur.0 + x, cur.1 + y) };
                        expand_bbox(nx, ny);
                        let in_dir = marker_unit_dir(c1x - cur.0, c1y - cur.1)
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        let out_dir = marker_unit_dir(nx - c1x, ny - c1y)
                            .or_else(|| marker_unit_dir(nx - cur.0, ny - cur.1));
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir, out_dir });
                        cur = (nx, ny);
                        last_quad_ctrl = Some((c1x, c1y));
                        last_cubic_ctrl = None;
                    }
                    svgtypes::PathSegment::EllipticalArc { abs, rx, ry, x_axis_rotation, large_arc, sweep, x, y } => {
                        if subpaths.is_empty() {
                            subpaths.push(Subpath { start: cur, closed: false, segs: Vec::new() });
                        }
                        let (nx, ny) = if abs { (x, y) } else { (cur.0 + x, cur.1 + y) };
                        expand_bbox(nx, ny);
                        let (in_dir, out_dir) = match marker_arc_tangents(cur, rx, ry, x_axis_rotation, large_arc, sweep, (nx, ny)) {
                            Some((d0, d1)) => (Some(d0), Some(d1)),
                            None => (None, None),
                        };
                        subpaths.last_mut().unwrap().segs.push(Seg { end: (nx, ny), in_dir, out_dir });
                        cur = (nx, ny);
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                    svgtypes::PathSegment::ClosePath { .. } => {
                        if let Some(sp) = subpaths.last_mut() {
                            if sp.segs.is_empty() || (sp.start.0 - cur.0).abs() > 1e-9 || (sp.start.1 - cur.1).abs() > 1e-9 {
                                let dir = marker_unit_dir(sp.start.0 - cur.0, sp.start.1 - cur.1);
                                sp.segs.push(Seg { end: sp.start, in_dir: dir, out_dir: dir });
                            }
                            sp.closed = true;
                            cur = sp.start;
                        }
                        last_cubic_ctrl = None;
                        last_quad_ctrl = None;
                    }
                }
            }
        }
        _ => return (Vec::new(), Rect::ZERO),
    }

    // Drop trailing bare `MoveTo`s with no segments unless closed.
    subpaths.retain(|sp| !sp.segs.is_empty());
    if subpaths.is_empty() {
        return (Vec::new(), Rect::ZERO);
    }

    // Propagate directions for zero-length segments within each subpath.
    for sp in &mut subpaths {
        let mut last_dir: Option<(f64, f64)> = None;
        for seg in &mut sp.segs {
            if let Some(d) = seg.out_dir {
                last_dir = Some(d);
            } else if let Some(d) = last_dir {
                seg.in_dir = Some(d);
                seg.out_dir = Some(d);
            }
        }
        let mut next_dir: Option<(f64, f64)> = None;
        for seg in sp.segs.iter_mut().rev() {
            if let Some(d) = seg.in_dir {
                next_dir = Some(d);
            } else if let Some(d) = next_dir {
                seg.in_dir = Some(d);
                seg.out_dir = Some(d);
            }
        }
    }

    let mut out = Vec::new();
    let num_sp = subpaths.len();
    for (si, sp) in subpaths.iter().enumerate() {
        let n = sp.segs.len();
        for vi in 0..=n {
            let (vx, vy) = if vi == 0 { sp.start } else { sp.segs[vi - 1].end };
            let kind = if si == 0 && vi == 0 {
                MarkerKind::Start
            } else if si == num_sp - 1 && vi == n {
                MarkerKind::End
            } else {
                MarkerKind::Mid
            };
            let in_vec = if vi > 0 {
                sp.segs[vi - 1].out_dir
            } else if sp.closed {
                sp.segs.last().and_then(|s| s.out_dir)
            } else {
                None
            };
            let out_vec = if vi < n {
                sp.segs[vi].in_dir
            } else if sp.closed {
                sp.segs.first().and_then(|s| s.in_dir)
            } else {
                None
            };
            let angle_deg = match (in_vec, out_vec) {
                (Some(iv), Some(ov)) => {
                    let sx = iv.0 + ov.0;
                    let sy = iv.1 + ov.1;
                    if sx * sx + sy * sy > 1e-24 {
                        sy.atan2(sx).to_degrees()
                    } else {
                        ov.1.atan2(ov.0).to_degrees() + 90.0
                    }
                }
                (None, Some(ov)) => ov.1.atan2(ov.0).to_degrees(),
                (Some(iv), None) => iv.1.atan2(iv.0).to_degrees(),
                (None, None) => 0.0,
            };
            out.push(MarkerVertex { x: vx, y: vy, angle_deg, kind });
        }
    }
    let bbox = if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
        Rect::new(min_x, min_y, max_x, max_y)
    } else {
        Rect::ZERO
    };
    (out, bbox)
}

fn marker_view_box_transform(
    vb: svgtypes::ViewBox,
    aspect: svgtypes::AspectRatio,
    width: f64,
    height: f64,
) -> (f64, f64, f64, f64) {
    use svgtypes::Align;
    let sx = width / vb.w;
    let sy = height / vb.h;
    let (sx, sy) = if aspect.align == Align::None {
        (sx, sy)
    } else if aspect.slice {
        let s = sx.max(sy);
        (s, s)
    } else {
        let s = sx.min(sy);
        (s, s)
    };
    let (align_x, align_y) = match aspect.align {
        Align::None | Align::XMinYMin => (0.0, 0.0),
        Align::XMidYMin => (0.5, 0.0),
        Align::XMaxYMin => (1.0, 0.0),
        Align::XMinYMid => (0.0, 0.5),
        Align::XMidYMid => (0.5, 0.5),
        Align::XMaxYMid => (1.0, 0.5),
        Align::XMinYMax => (0.0, 1.0),
        Align::XMidYMax => (0.5, 1.0),
        Align::XMaxYMax => (1.0, 1.0),
    };
    let tx = (width - vb.w * sx) * align_x - vb.x * sx;
    let ty = (height - vb.h * sy) * align_y - vb.y * sy;
    (sx, sy, tx, ty)
}

impl<'a> Writer<'a> {
    fn prepare_marker_expansion(
        &mut self,
        node: &Node,
        tag: &str,
        data: &ElementData,
        style: &ComputedValues,
        rewrites: &mut Vec<Rewrite>,
        declarations: &mut String,
    ) -> Option<MarkerExpansion> {
        let start_val = computed_value(style, LonghandId::MarkerStart);
        let mid_val = computed_value(style, LonghandId::MarkerMid);
        let end_val = computed_value(style, LonghandId::MarkerEnd);

        let local_if_marker = |val: &str, writer: &mut Writer<'a>| -> Option<String> {
            let id = parse_local_marker_url(val)?;
            let target = writer.element_node(&id)?;
            let el = target.element_data()?;
            (el.name.ns == ns!(svg) && &*el.name.local == "marker").then_some(id)
        };

        let start_id = local_if_marker(&start_val, self);
        let mid_id = local_if_marker(&mid_val, self);
        let end_id = local_if_marker(&end_val, self);
        if start_id.is_none() && mid_id.is_none() && end_id.is_none() {
            return None;
        }
        // If any active marker is an external/data URL, keep usvg handling.
        let is_non_local = |val: &str, local: &Option<String>| {
            let t = val.trim();
            t != "none" && !t.is_empty() && local.is_none()
        };
        if is_non_local(&start_val, &start_id)
            || is_non_local(&mid_val, &mid_id)
            || is_non_local(&end_val, &end_id)
        {
            return None;
        }

        // Strip marker-* from the shape so usvg does not run its own marker expander.
        for name in ["marker", "marker-start", "marker-mid", "marker-end"] {
            rewrites.retain(|r| r.name != name);
            rewrites.push(Rewrite { name, value: None, in_style: false });
        }
        for name in ["marker", "marker-start", "marker-mid", "marker-end"] {
            let _ = write!(declarations, "{name}:none;");
        }

        if style.clone_visibility() != style::values::specified::box_::Visibility::Visible {
            return None;
        }

        let d_override = rewrites.iter().find(|r| r.name == "d").and_then(|r| r.value.as_deref());
        let vp = self.view_box_size();
        let (vertices, context_bbox) = collect_marker_vertices(tag, data, d_override, vp);
        if vertices.is_empty() {
            return None;
        }

        let stroke_width = self.non_scaling_stroke_width(node, tag, style).unwrap_or_else(|| {
            use style::values::generics::svg::SVGLength;
            let zoom = f64::from(style.effective_zoom.value());
            match &style.get_inherited_svg().stroke_width {
                SVGLength::LengthPercentage(lp) => {
                    let basis = ((vp.0 * vp.0 + vp.1 * vp.1) / 2.0).sqrt();
                    f64::from(lp.0.resolve(CSSPixelLength::new(basis as f32)).px()) / zoom
                }
                _ => 1.0,
            }
        });

        let shape_transform = rewrites
            .iter()
            .find(|r| r.name == "transform")
            .and_then(|r| r.value.clone())
            .or_else(|| data.attr(local_name!("transform")).map(str::to_owned));
        let op = f64::from(style.get_effects().opacity);
        let shape_opacity = (op < 1.0).then_some(op);

        let resolve_shape_paint = |id: LonghandId| -> Option<String> {
            let v = computed_value(style, id);
            let t = v.trim();
            if t == "none" || t.is_empty() {
                return Some("none".to_string());
            }
            if let Some(frag) = parse_local_marker_url(t) {
                return Some(format!("url(#{frag})"));
            }
            let cc = style.clone_color().to_css_string();
            Some(replace_current_color(t, &cc).unwrap_or_else(|| t.to_string()))
        };

        let context_fill = resolve_shape_paint(LonghandId::Fill);
        let context_stroke = resolve_shape_paint(LonghandId::Stroke);

        Some(MarkerExpansion {
            vertices,
            start_id,
            mid_id,
            end_id,
            stroke_width,
            shape_transform,
            shape_opacity,
            context_fill,
            context_stroke,
            context_bbox,
        })
    }

    fn emit_expanded_markers(&mut self, exp: MarkerExpansion) {
        let has_outer = exp.shape_transform.is_some() || exp.shape_opacity.is_some();
        if has_outer {
            self.out.push_str("<g");
            if let Some(ref tr) = exp.shape_transform {
                self.out.push_str(" transform=\"");
                encode_quoted_attribute_to_string(tr, &mut self.out);
                self.out.push('"');
            }
            if let Some(op) = exp.shape_opacity {
                let _ = write!(self.out, " opacity=\"{}\"", num(op));
            }
            self.out.push('>');
        }

        for v in &exp.vertices {
            let marker_id = match v.kind {
                MarkerKind::Start => exp.start_id.as_deref(),
                MarkerKind::Mid => exp.mid_id.as_deref(),
                MarkerKind::End => exp.end_id.as_deref(),
            };
            let Some(marker_id) = marker_id else { continue };
            let Some(marker_node) = self.element_node(marker_id) else { continue };
            let Some(mdata) = marker_node.element_data() else { continue };

            let units = mdata
                .attr(markup5ever::LocalName::from("markerUnits"))
                .map(str::trim)
                .unwrap_or("strokeWidth");
            let unit_scale = if units == "userSpaceOnUse" {
                1.0
            } else {
                exp.stroke_width
            };
            if unit_scale <= 0.0 || !unit_scale.is_finite() {
                continue;
            }

            let parse_num_attr = |name: &str, default: f64| -> f64 {
                mdata
                    .attr(markup5ever::LocalName::from(name))
                    .and_then(|s| s.trim().parse::<svgtypes::Length>().ok())
                    .map(|l| l.number)
                    .unwrap_or(default)
            };
            let mw = parse_num_attr("markerWidth", 3.0);
            let mh = parse_num_attr("markerHeight", 3.0);
            if mw <= 0.0 || mh <= 0.0 {
                continue;
            }

            if mdata
                .attr(markup5ever::LocalName::from("viewBox"))
                .is_some_and(is_degenerate_view_box)
            {
                continue;
            }
            let vb_opt = mdata
                .attr(markup5ever::LocalName::from("viewBox"))
                .and_then(|s| s.parse::<svgtypes::ViewBox>().ok())
                .filter(|vb| vb.w > 0.0 && vb.h > 0.0);
            let par = mdata
                .attr(markup5ever::LocalName::from("preserveAspectRatio"))
                .and_then(|s| s.parse::<svgtypes::AspectRatio>().ok())
                .unwrap_or(svgtypes::AspectRatio { defer: false, align: svgtypes::Align::XMidYMid, slice: false });

            let (sx, sy, tx, ty) = match vb_opt {
                Some(vb) => marker_view_box_transform(vb, par, mw, mh),
                None => (1.0, 1.0, 0.0, 0.0),
            };

            let parse_ref = |name: &str, extent: f64, is_x: bool| -> f64 {
                let Some(raw) = mdata.attr(markup5ever::LocalName::from(name)).map(str::trim) else {
                    return 0.0;
                };
                match raw {
                    "left" if is_x => 0.0,
                    "top" if !is_x => 0.0,
                    "center" => extent * 0.5,
                    "right" if is_x => extent,
                    "bottom" if !is_x => extent,
                    _ => raw.parse::<svgtypes::Length>().ok().map(|l| l.number).unwrap_or(0.0),
                }
            };
            let ref_extent_x = vb_opt.map_or(mw, |vb| vb.x + vb.w);
            let ref_extent_y = vb_opt.map_or(mh, |vb| vb.y + vb.h);
            let ref_x = parse_ref("refX", ref_extent_x, true);
            let ref_y = parse_ref("refY", ref_extent_y, false);
            let ref_mx = tx + sx * ref_x;
            let ref_my = ty + sy * ref_y;

            let orient_raw = mdata.attr(local_name!("orient")).map(str::trim).unwrap_or("0");
            let rot_deg = match orient_raw {
                "auto" => v.angle_deg,
                "auto-start-reverse" => {
                    if v.kind == MarkerKind::Start {
                        v.angle_deg + 180.0
                    } else {
                        v.angle_deg
                    }
                }
                other => other
                    .parse::<svgtypes::Angle>()
                    .map(|a| match a.unit {
                        svgtypes::AngleUnit::Radians => a.number.to_degrees(),
                        svgtypes::AngleUnit::Gradians => a.number * 0.9,
                        svgtypes::AngleUnit::Turns => a.number * 360.0,
                        _ => a.number,
                    })
                    .unwrap_or(0.0),
            };

            let author_overflow_unclipped = marker_node.primary_styles().is_some_and(|s| {
                self.guard.as_ref().is_some_and(|g| {
                    let a = author_longhands(&s, g);
                    a.contains(&LonghandId::OverflowX) || a.contains(&LonghandId::OverflowY)
                }) && matches!(
                    s.get_box().overflow_x,
                    style::values::computed::Overflow::Visible | style::values::computed::Overflow::Auto
                )
            });
            let overflow_attr = mdata.attr(markup5ever::LocalName::from("overflow")).map(str::trim);
            let clips = !author_overflow_unclipped && !matches!(overflow_attr, Some("visible" | "auto"));
            let clip_attr = if clips {
                let clip_id = self.new_id("mc");
                let _ = write!(
                    self.defs,
                    "<clipPath id=\"{clip_id}\" clipPathUnits=\"userSpaceOnUse\"><rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\"/></clipPath>",
                    num(mw),
                    num(mh)
                );
                Some(clip_id)
            } else {
                None
            };

            let _ = write!(
                self.out,
                "<g style=\"marker-start:none;marker-mid:none;marker-end:none;paint-order:normal;\" transform=\"translate({} {})\"><g transform=\"rotate({}) scale({}) translate({} {})\">",
                num(v.x),
                num(v.y),
                num(rot_deg),
                num(unit_scale),
                num(-ref_mx),
                num(-ref_my)
            );
            if let Some(ref cid) = clip_attr {
                let _ = write!(self.out, "<g clip-path=\"url(#{cid})\">");
            }

            // Inner group applies viewBox mapping and inheritable presentation attributes from `<marker>`.
            let _ = write!(
                self.out,
                "<g transform=\"translate({} {}) scale({} {})\"",
                num(tx),
                num(ty),
                num(sx),
                num(sy)
            );

            let m_to_ctx = Affine::translate((v.x, v.y))
                * Affine::rotate(rot_deg.to_radians())
                * Affine::scale(unit_scale)
                * Affine::translate((-ref_mx, -ref_my))
                * Affine::translate((tx, ty))
                * Affine::scale_non_uniform(sx, sy);

            let prev_ctx = self.context_paint.take();
            let (ctx_fill, ctx_stroke, ctx_bbox, total_to_ctx) = match &prev_ctx {
                Some(parent) => (
                    parent.fill.clone(),
                    parent.stroke.clone(),
                    parent.bbox,
                    parent.to_context * m_to_ctx,
                ),
                None => (
                    exp.context_fill.clone(),
                    exp.context_stroke.clone(),
                    exp.context_bbox,
                    m_to_ctx,
                ),
            };
            let new_ctx = ContextPaint {
                fill: ctx_fill,
                stroke: ctx_stroke,
                bbox: ctx_bbox,
                to_context: total_to_ctx,
            };

            // Forward inheritable presentation properties from `<marker>`'s computed style (so
            // ancestor styles on `<marker>`'s container apply and marked-path ancestor styles do not leak).
            if let Some(mstyle) = marker_node.primary_styles() {
                let mut m_decls = String::new();
                for &(id, name) in &[
                    (LonghandId::Fill, "fill"),
                    (LonghandId::FillOpacity, "fill-opacity"),
                    (LonghandId::FillRule, "fill-rule"),
                    (LonghandId::Stroke, "stroke"),
                    (LonghandId::StrokeWidth, "stroke-width"),
                    (LonghandId::StrokeOpacity, "stroke-opacity"),
                    (LonghandId::StrokeLinecap, "stroke-linecap"),
                    (LonghandId::StrokeLinejoin, "stroke-linejoin"),
                    (LonghandId::StrokeMiterlimit, "stroke-miterlimit"),
                    (LonghandId::Color, "color"),
                    (LonghandId::PaintOrder, "paint-order"),
                    (LonghandId::Visibility, "visibility"),
                ] {
                    let mut val = computed_value(&mstyle, id);
                    if matches!(id, LonghandId::Fill | LonghandId::Stroke) {
                        let t = val.trim();
                        if t.eq_ignore_ascii_case("context-fill") {
                            val = self.resolve_context_paint(true, &new_ctx);
                        } else if t.eq_ignore_ascii_case("context-stroke") {
                            val = self.resolve_context_paint(false, &new_ctx);
                        }
                    }
                    let _ = write!(m_decls, "{name}:{val};");
                }
                if !m_decls.is_empty() {
                    self.out.push_str(" style=\"");
                    encode_quoted_attribute_to_string(&m_decls, &mut self.out);
                    self.out.push('"');
                }
            } else {
                const INHERIT_ATTRS: &[&str] = &[
                    "fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-opacity",
                    "stroke-linecap", "stroke-linejoin", "stroke-miterlimit", "stroke-dasharray",
                    "stroke-dashoffset", "color", "font-size", "font-family", "font-weight",
                    "font-style", "opacity", "visibility", "paint-order", "color-interpolation",
                ];
                for attr in mdata.attrs() {
                    let name = attr.name.local.as_ref();
                    if attr.name.ns == ns!() && INHERIT_ATTRS.contains(&name) {
                        let val = if matches!(name, "fill" | "stroke") {
                            let t = attr.value.trim();
                            if t.eq_ignore_ascii_case("context-fill") {
                                self.resolve_context_paint(true, &new_ctx)
                            } else if t.eq_ignore_ascii_case("context-stroke") {
                                self.resolve_context_paint(false, &new_ctx)
                            } else {
                                attr.value.clone()
                            }
                        } else {
                            attr.value.clone()
                        };
                        let _ = write!(self.out, " {name}=\"");
                        encode_quoted_attribute_to_string(&val, &mut self.out);
                        self.out.push('"');
                    }
                }
            }
            self.out.push('>');

            self.context_paint = Some(new_ctx);
            self.in_use_shadow += 1;
            for &child_id in &marker_node.children {
                self.write_node(&marker_node.tree()[child_id], 1);
            }
            self.in_use_shadow -= 1;
            self.context_paint = prev_ctx;

            if clip_attr.is_some() {
                self.out.push_str("</g>");
            }
            self.out.push_str("</g></g></g>");
        }

        if has_outer {
            self.out.push_str("</g>");
        }
    }

    fn resolve_active_context_paint(&mut self, is_fill: bool) -> String {
        let Some(ctx) = self.context_paint.clone() else {
            return "none".to_string();
        };
        self.resolve_context_paint(is_fill, &ctx)
    }

    fn resolve_context_paint(&mut self, is_fill: bool, ctx: &ContextPaint) -> String {
        let raw = if is_fill { ctx.fill.as_deref() } else { ctx.stroke.as_deref() };
        let Some(raw) = raw else {
            return "none".to_string();
        };
        if let Some(grad_id) = parse_local_marker_url(raw)
            && let Some(cloned_id) = self.clone_context_gradient(&grad_id, ctx.bbox, ctx.to_context)
        {
            return format!("url(#{cloned_id})");
        }
        raw.to_string()
    }

    fn clone_context_gradient(&mut self, grad_id: &str, bbox: Rect, to_context: Affine) -> Option<String> {
        let grad_node = self.element_node(grad_id)?;
        let gdata = grad_node.element_data()?;
        if gdata.name.ns != ns!(svg) {
            return None;
        }
        let gtag = gdata.name.local.as_ref();
        if !matches!(gtag, "linearGradient" | "radialGradient") {
            return None;
        }
        if to_context.determinant().abs() <= 1e-12 {
            return None;
        }
        let inv = to_context.inverse();
        let orig_tr = gdata
            .attr(local_name!("gradientTransform"))
            .and_then(|v| v.parse::<svgtypes::Transform>().ok())
            .map_or(Affine::IDENTITY, |t| Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]));
        let combined = inv * orig_tr;
        let [a, b, c, d, e, f] = combined.as_coeffs();

        let obb = gdata
            .attr(markup5ever::LocalName::from("gradientUnits"))
            .is_none_or(|v| v.trim() != "userSpaceOnUse");

        let new_id = format!("__pyro_ctx_g_{}", self.next_id);
        self.next_id += 1;

        let parse_coord = |name: &str, default: f64, origin: f64, span: f64| -> f64 {
            let v = gdata
                .attr(markup5ever::LocalName::from(name))
                .and_then(|s| s.trim().parse::<svgtypes::Length>().ok())
                .map(|l| match l.unit {
                    svgtypes::LengthUnit::Percent => l.number / 100.0,
                    _ => l.number,
                })
                .unwrap_or(default);
            if obb { origin + v * span } else { v }
        };

        let _ = write!(
            self.defs,
            "<{gtag} id=\"{new_id}\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"matrix({} {} {} {} {} {})\"",
            num(a), num(b), num(c), num(d), num(e), num(f)
        );
        if gtag == "linearGradient" {
            let x1 = parse_coord("x1", 0.0, bbox.x0, bbox.width());
            let y1 = parse_coord("y1", 0.0, bbox.y0, bbox.height());
            let x2 = parse_coord("x2", 1.0, bbox.x0, bbox.width());
            let y2 = parse_coord("y2", 0.0, bbox.y0, bbox.height());
            let _ = write!(self.defs, " x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"", num(x1), num(y1), num(x2), num(y2));
        } else {
            let cx = parse_coord("cx", 0.5, bbox.x0, bbox.width());
            let cy = parse_coord("cy", 0.5, bbox.y0, bbox.height());
            let diag = ((bbox.width() * bbox.width() + bbox.height() * bbox.height()) / 2.0).sqrt();
            let r = parse_coord("r", 0.5, 0.0, diag);
            let _ = write!(self.defs, " cx=\"{}\" cy=\"{}\" r=\"{}\"", num(cx), num(cy), num(r));
        }
        if let Some(sm) = gdata.attr(local_name!("spreadMethod")) {
            let _ = write!(self.defs, " spreadMethod=\"{sm}\"");
        }
        self.defs.push('>');
        for &cid in &grad_node.children {
            let child = &grad_node.tree()[cid];
            if let Some(cdata) = child.element_data()
                && cdata.name.ns == ns!(svg)
                && &*cdata.name.local == "stop"
            {
                self.defs.push_str("<stop");
                for attr in cdata.attrs() {
                    if attr.name.ns == ns!() {
                        let _ = write!(self.defs, " {}=\"", attr.name.local);
                        encode_quoted_attribute_to_string(&attr.value, &mut self.defs);
                        self.defs.push('"');
                    }
                }
                self.defs.push_str("/>");
            }
        }
        let _ = write!(self.defs, "</{gtag}>");
        Some(new_id)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_AXIS_TILES, axis_tiles, is_degenerate_view_box, is_invertible_transform, is_specified_transform,
        local_urls, num, scale_dash, transform_attribute_as_css,
    };
    use style::properties::LonghandId;
    use style::values::specified::background::BackgroundRepeatKeyword as Repeat;

    #[test]
    fn outer_svg_transform_attribute_becomes_a_matrix() {
        assert_eq!(transform_attribute_as_css("translate(10 20)").as_deref(), Some("translate(10px, 20px)"));
        assert_eq!(
            transform_attribute_as_css("rotate(90 0 10) scale(2)").as_deref(),
            Some("translate(0px, 10px) rotate(90deg) translate(-0px, -10px) scale(2, 2)")
        );
        assert!(transform_attribute_as_css("").is_none());
        assert!(transform_attribute_as_css("bogus").is_none());
    }

    #[test]
    fn zero_view_boxes_and_paint_server_transforms() {
        assert!(is_degenerate_view_box("0 0 0 100"));
        assert!(is_degenerate_view_box("0,0,100,0"));
        assert!(!is_degenerate_view_box("0 0 10 10"));
        assert!(!is_degenerate_view_box("0 0 -1 0"));
        assert!(!is_degenerate_view_box("0 0 0"));
        assert!(!is_specified_transform(" "));
        assert!(is_specified_transform("scale(2)"));
        assert!(!is_invertible_transform("scale(0)"));
        assert!(!is_invertible_transform("matrix(0, 0, 0, 0, 0, 0)"));
        assert!(is_invertible_transform("rotate(90)"));
    }

    #[test]
    fn path_length_scales_dashes() {
        assert_eq!(scale_dash(LonghandId::StrokeDasharray, "1px, 1px".to_string(), 25.0), "25,25");
        assert_eq!(scale_dash(LonghandId::StrokeDashoffset, "2px".to_string(), 0.5), "1");
        assert_eq!(scale_dash(LonghandId::StrokeDasharray, "none".to_string(), 3.0), "none");
        assert_eq!(scale_dash(LonghandId::StrokeDasharray, "1px, 1px".to_string(), f64::INFINITY), "none");
        assert_eq!(scale_dash(LonghandId::StrokeDasharray, "10%".to_string(), 2.0), "10%");
    }

    #[test]
    fn urls_keep_their_fragment() {
        assert_eq!(local_urls(r##"url("#grad")"##), "url(#grad)");
        assert_eq!(local_urls(r##"url("http://a.test/p.html#m") rgb(0, 0, 0)"##), "url(#m) rgb(0, 0, 0)");
        assert_eq!(local_urls("url(img.png)"), "url(img.png)");
        assert_eq!(local_urls("none"), "none");
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(-0.0000001), "0");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(123.4567891), "123.456789");
    }

    /// A mask tile shorter than the float spacing at its position (`1000 + 1e-14 == 1000`) is
    /// too many tiles, not a loop that never moves on.
    #[test]
    fn tiles_below_the_float_spacing_are_too_many() {
        for repeat in [Repeat::Repeat, Repeat::Round, Repeat::Space] {
            assert_eq!(axis_tiles(1000.0, 10.0, 1000.0, 1010.0, 1e-14, 0.0, repeat), None);
            assert_eq!(axis_tiles(10.0, 10.0, 10.0, 20.0, 1e-16, 0.0, repeat), None);
        }
        let tiles = axis_tiles(0.0, 100.0, -5.0, 100.0, 10.0, 0.0, Repeat::Repeat).unwrap();
        assert_eq!(tiles, (-1..10).map(|k| f64::from(k) * 10.0).collect::<Vec<_>>());
        let many = axis_tiles(0.0, 1.0, 0.0, MAX_AXIS_TILES as f64 + 1.0, 1.0, 0.0, Repeat::Repeat);
        assert_eq!(many, None);
    }
}
