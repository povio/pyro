//! pyro: the document selection painted as Chromium paints it (CSS Pseudo-Elements 4 § 3,
//! highlight painting).
//!
//! Behind the selected text goes the highlight's background over each selected stretch of a line,
//! from the line box's top to its bottom, or to the text's content area where that reaches
//! further (Blink's `ExpandSelectionRectToLineHeight`), its edges on whole CSS px as an inline
//! box's are. The selected glyphs are drawn in the highlight's colour, and so are the decorations
//! whose colour is the text's (`currentcolor`); decorations of another colour keep it, and the
//! line stays one line across the selection's edges. A `::selection` style's own text decoration
//! is drawn over the selected text, as a decoration of the element whose style it is. The highlight is the `::selection` style of
//! the nearest element that has one (the text's element, its parent, ...), else the system's:
//! `HighlightText` on `Highlight`, also for a `::selection` style that declares neither `color` nor
//! `background-color`. Text that `user-select: none` keeps from being selected is not
//! highlighted.
//!
//! Each line holding selected text is drawn twice, clipped: everything but the selected
//! stretches as usual, then the stretches in the highlight's colours (without text shadows).
//! Screenshots only: a recording paint (the PDF's) draws no selection, as Chromium prints none.

use anyrender::PaintScene;
use blitz_dom::CopyStyleGetters;
use blitz_dom::{BaseDocument, NodeId, node::TextBrush};
use kurbo::{Affine, BezPath, Rect, Shape};
use parley::{Layout, Line, PositionedLayoutItem};
use peniko::Fill;
use smallvec::SmallVec;
use style::selector_parser::PseudoElement;

use crate::color::{Color, ToColorColor as _};
use std::rc::Rc;

use crate::text::{DrawTextContext, LineTops, ResolvedDecoration, TextPaintOptions, own_decoration, stroke_text};

/// The system highlight colours, CSS Color 4 `Highlight` and `HighlightText` as Stylo's servo
/// device computes them (light colour scheme), so that text selected without a `::selection`
/// style looks like text styled with them (WPT `system-color-hightlights-vs-getSelection-*`).
const HIGHLIGHT: Color = Color::from_rgb8(0, 65, 198);
const HIGHLIGHT_TEXT: Color = Color::from_rgb8(0, 0, 0);
/// CSS Color 4 `Mark` and `MarkText`, the target text's UA colours.
const MARK: Color = Color::from_rgb8(255, 255, 0);
const MARK_TEXT: Color = Color::from_rgb8(0, 0, 0);

/// What highlighted text is drawn with.
#[derive(Clone)]
pub(crate) struct Highlight {
    /// `None`: the text keeps its own colour (a `::selection` style that declares a
    /// `background-color` but no `color`), or the colour of the highlight below.
    pub color: Option<Color>,
    /// The element whose highlight style this is (`None`: the system's highlight), and the
    /// text decorations of all active highlight layers (bottom to top), drawn over the
    /// highlighted text.
    pub owner: Option<NodeId>,
    pub decorations: SmallVec<[(NodeId, Rc<ResolvedDecoration>); 2]>,
    /// The top highlight's `text-shadow` (`None`: none).
    pub shadows: Option<Rc<Vec<crate::text::TextShadow>>>,
    /// pyro: `-webkit-text-stroke` override from author highlight styles (`Some(None)` resets
    /// the originating element's stroke to `0px`; `None` keeps the originating element's stroke).
    pub stroke: Option<Option<(f32, Color)>>,
}

/// pyro: a highlight overlay (CSS Pseudo-Elements 4 § 3.5): custom highlights and the target
/// text under the selection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Layer {
    Named(blitz_dom::HighlightName),
    Selection,
    /// pyro: a block caret over the character after it: its colour and the colour of the text
    /// under it (`None`: the text's own; `caret.rs`).
    Caret(Color, Option<Color>),
}

/// A highlight's background: none, a colour, or the highlight's own text colour.
#[derive(Clone, Copy, PartialEq)]
enum Background {
    Color(Color),
    Current,
}

/// One highlight's style for the text of one element.
#[derive(Clone)]
struct LayerStyle {
    /// `None`: the colour of the highlight below (or the text's own).
    color: Option<Color>,
    background: Background,
    owner: Option<NodeId>,
    decoration: Option<Rc<ResolvedDecoration>>,
    /// The nearest style of the highlight (for its `text-shadow`).
    style: Option<Style>,
    /// pyro: `-webkit-text-stroke` override when this layer has an author style (`Some(None)` = 0px).
    stroke: Option<Option<(f32, Color)>>,
}

/// The highlights an inline root is painted with, bottom first, the set drawn now (`mask`, bits
/// of `layers`), and the styles found so far.
#[derive(Default)]
pub(crate) struct HighlightCache {
    pub(crate) layers: Vec<Layer>,
    pub(crate) mask: u32,
    styles: Vec<((NodeId, usize), Option<LayerStyle>)>,
    effective: Vec<((NodeId, u32), Option<Highlight>)>,
}

impl HighlightCache {
    fn clear(&mut self) {
        self.styles.clear();
        self.effective.clear();
    }

    fn any_decoration(&self, mask: u32) -> bool {
        self.styles
            .iter()
            .any(|((_, layer), style)| (mask & (1 << layer)) != 0 && style.as_ref().is_some_and(|s| s.decoration.is_some()))
    }

    fn layer_style(&mut self, doc: &BaseDocument, node_id: NodeId, layer: usize) -> Option<LayerStyle> {
        if let Some((_, style)) = self.styles.iter().find(|(key, _)| *key == (node_id, layer)) {
            return style.clone();
        }
        let style = match &self.layers[layer] {
            Layer::Selection => selection_style(doc, node_id),
            Layer::Named(name) => named_style(doc, node_id, name),
            &Layer::Caret(color, text) => Some(LayerStyle {
                color: text,
                background: Background::Color(color),
                owner: None,
                decoration: None,
                style: None,
                stroke: None,
            }),
        };
        self.styles.push(((node_id, layer), style.clone()));
        style
    }

    /// The colours of the highlights of `mask` over the text of `node_id`, bottom first: each
    /// layer's background, and the text colour at the top (`None`: its own).
    fn stack(&mut self, doc: &BaseDocument, node_id: NodeId, mask: u32) -> (SmallVec<[Color; 2]>, Option<Highlight>) {
        let mut backgrounds = SmallVec::new();
        let mut color: Option<Color> = None;
        let mut top: Option<LayerStyle> = None;
        let mut decorations: SmallVec<[(NodeId, Rc<ResolvedDecoration>); 2]> = SmallVec::new();
        let mut stroke: Option<Option<(f32, Color)>> = None;
        // pyro: each layer's shadows, the bottom layer's first (on top, as Chromium stacks them:
        // the reference lists the target text's shadow before the selection's; WPT css-pseudo
        // `highlight-painting-shadows-horizontal`).
        let mut shadows: Vec<crate::text::TextShadow> = Vec::new();
        for layer in 0..self.layers.len() {
            if mask & (1 << layer) == 0 {
                continue;
            }
            let Some(style) = self.layer_style(doc, node_id, layer) else { continue };
            if let Some(c) = style.color {
                color = Some(c);
            }
            if let Some(layer_style) = &style.style {
                shadows.extend(crate::text::highlight_shadows(
                    layer_style,
                    color.unwrap_or_else(|| own_color(doc, node_id)),
                ));
            }
            backgrounds.push(match style.background {
                Background::Color(c) => c,
                Background::Current => color.unwrap_or_else(|| own_color(doc, node_id)),
            });
            if let (Some(owner), Some(deco)) = (style.owner, &style.decoration) {
                let effective_color = color.unwrap_or_else(|| own_color(doc, node_id));
                decorations.push((owner, Rc::new((**deco).clone().with_current_color(effective_color))));
            }
            if let Some(s) = style.stroke {
                stroke = Some(s);
            }
            if style.decoration.is_some() || top.as_ref().is_none_or(|t| t.decoration.is_none()) {
                top = Some(style);
            }
        }
        // A highlight's `currentcolor` decoration takes the colour its text is drawn in.
        let highlight = top.map(|top| Highlight {
            color,
            owner: top.owner,
            decorations,
            shadows: (!shadows.is_empty()).then(|| Rc::new(shadows)),
            stroke,
        });
        (backgrounds, highlight)
    }
}

/// If `node` is laid out inside a `<select>`'s `::picker(select)`, return the picker
/// pseudo-element before `<select>`.
fn parent_or_picker(doc: &BaseDocument, id: NodeId, node: &blitz_dom::Node) -> Option<NodeId> {
    if let Some(parent_id) = node.parent
        && let Some(parent_node) = doc.get_node(parent_id)
        && let Some(picker_id) = parent_node.picker()
        && id != picker_id
        && node.layout_parent.get() == Some(picker_id)
    {
        return Some(picker_id);
    }
    node.parent
}

/// The colour of the text of `node_id` (its element's).
fn own_color(doc: &BaseDocument, node_id: NodeId) -> Color {
    let mut current = Some(node_id);
    while let Some(id) = current {
        let Some(node) = doc.get_node(id) else { break };
        if let Some(style) = node.primary_styles() {
            return style.clone_color().as_srgb_color();
        }
        current = parent_or_picker(doc, id, node);
    }
    Color::BLACK
}

/// The highlight of text whose innermost element is `node_id` with the highlights `cache.mask`
/// (`None`: none applies), found once per paint of an inline root (`cache`).
pub(crate) fn highlight_of(doc: &BaseDocument, node_id: NodeId, cache: &mut HighlightCache) -> Option<Highlight> {
    let mask = cache.mask;
    if let Some((_, highlight)) = cache.effective.iter().find(|(key, _)| *key == (node_id, mask)) {
        return highlight.clone();
    }
    let (_, highlight) = cache.stack(doc, node_id, mask);
    cache.effective.push(((node_id, mask), highlight.clone()));
    highlight
}

type Style = style::servo_arc::Arc<style::properties::ComputedValues>;

/// A highlight's colours from the nearest styles (the element's, its parent's, ...) that declare
/// them, each property on its own (WPT `cascade-highlight-005`); `defaults` when none declares
/// either (a UA's colours).
fn resolve_layer(
    doc: &BaseDocument,
    node_id: NodeId,
    style_of: impl Fn(NodeId) -> Option<Style>,
    defaults: Option<(Color, Color)>,
) -> LayerStyle {
    use style::dom::TElement;
    use style::properties::LonghandId;
    let mut nearest: Option<(NodeId, Style)> = None;
    let mut color: Option<Style> = None;
    let mut background: Option<Style> = None;
    let mut current = Some(node_id);
    while let Some(id) = current {
        let Some(node) = doc.get_node(id) else { break };
        if (node.is_element() || node.implemented_pseudo_element().is_some())
            && let Some(style) = style_of(id)
        {
            if color.is_none()
                && doc.style_declares(&style, &[LonghandId::Color])
                && !doc.style_declares_inherit(&style, LonghandId::Color)
            {
                color = Some(style.clone());
            }
            if background.is_none() && doc.style_declares(&style, &[LonghandId::BackgroundColor]) {
                background = Some(style.clone());
            }
            nearest.get_or_insert((id, style));
        }
        if color.is_some() && background.is_some() {
            break;
        }
        current = parent_or_picker(doc, id, node);
    }
    let decoration = nearest.as_ref().and_then(|(_, style)| own_decoration(style));
    let owner = nearest.as_ref().map(|(id, _)| *id);
    // pyro: `-webkit-text-stroke-width` / `-webkit-text-stroke-color` on highlight pseudo-elements
    // do not inherit from the originating element (CSS Pseudo-Elements 4 § 3.2; WPT
    // `custom-highlight-painting-021`). When a highlight style exists, use its own declared stroke
    // (or `None` = 0px if undeclared).
    let stroke = nearest.as_ref().map(|(_, style)| {
        if doc.style_declares(style, &[LonghandId::WebkitTextStrokeWidth]) {
            let itext = style.get_inherited_text();
            let width = itext._webkit_text_stroke_width.to_f32_px();
            let color = itext._webkit_text_stroke_color.resolve_to_absolute(&style.clone_color()).as_srgb_color();
            (width > 0.0 && color.components[3] > 0.0).then_some((width, color))
        } else {
            None
        }
    });
    let nearest_style = nearest.map(|(_, style)| style);
    let device = doc.device();
    if device.forced_colors().is_active() {
        let originating_style = doc.get_node(node_id).and_then(|n| n.primary_styles());
        let originating_forced_auto = originating_style.as_ref().is_none_or(|s| {
            s.get_inherited_text().forced_color_adjust
                != style::values::computed::ForcedColorAdjust::None
        });
        if originating_forced_auto {
            let cs = originating_style.as_ref().map_or(
                style::values::specified::color::ColorSchemeFlags::empty(),
                |s| s.get_inherited_ui().color_scheme.bits,
            );
            let highlight_bg = device
                .system_color(style::values::specified::color::SystemColor::Highlight, cs)
                .as_srgb_color();
            let highlight_fg = device
                .system_color(style::values::specified::color::SystemColor::Highlighttext, cs)
                .as_srgb_color();
            return LayerStyle {
                color: Some(highlight_fg),
                background: Background::Color(highlight_bg),
                owner,
                decoration: decoration.map(|d| Rc::new(d.with_current_color(highlight_fg))),
                style: nearest_style,
                stroke,
            };
        }
    }
    match (color, background, defaults) {
        (None, None, Some((background, text))) => LayerStyle {
            color: Some(text),
            background: Background::Color(background),
            owner,
            decoration: decoration.map(|decoration| Rc::new(decoration.with_current_color(text))),
            style: nearest_style,
            stroke,
        },
        (color, background, _) => {
            let color = color.and_then(|style| {
                (!doc.style_declares_current_color(&style, LonghandId::Color)).then(|| style.clone_color().as_srgb_color())
            });
            let background = match background {
                Some(style) => {
                    let value = &style.get_background().background_color;
                    if value.is_currentcolor() {
                        Background::Current
                    } else {
                        Background::Color(value.resolve_to_absolute(&style.clone_color()).as_srgb_color())
                    }
                }
                None => Background::Color(Color::TRANSPARENT),
            };
            LayerStyle { color, background, owner, decoration: decoration.map(Rc::new), style: nearest_style, stroke }
        }
    }
}

/// The `::selection` highlight of text whose innermost element is `node_id` (`None`: the text is
/// not selectable). With no `::selection` style that declares `color` or `background-color`,
/// the system's colours (CSS Pseudo-Elements 4 § 3.4, as Chromium).
fn selection_style(doc: &BaseDocument, node_id: NodeId) -> Option<LayerStyle> {
    use blitz_dom::local_name;
    use style::values::computed::UserSelect;
    // pyro: inert nodes (with an `inert` ancestor or outside the topmost modal `<dialog>`)
    // are never painted as selected (WPT `inert-node-is-not-highlighted.html`).
    let modal_root = doc.top_layer_nodes().filter(|&id| {
        doc.get_node(id)
            .and_then(|n| n.element_data())
            .is_some_and(|el| {
                el.name.local == local_name!("dialog")
                    && el.attr(local_name!("open")).is_some()
                    && el.attr(local_name!("popover")).is_none()
            })
    }).last();
    let mut in_modal = modal_root.is_none();
    let mut current = Some(node_id);
    while let Some(id) = current {
        if modal_root == Some(id) {
            in_modal = true;
        }
        let Some(node) = doc.get_node(id) else { break };
        if node.element_data().is_some_and(|el| el.attr(local_name!("inert")).is_some()) {
            return None;
        }
        current = parent_or_picker(doc, id, node);
    }
    if !in_modal {
        return None;
    }
    let mut current = Some(node_id);
    while let Some(id) = current {
        let Some(node) = doc.get_node(id) else { break };
        // `auto` is what the parent's is (`none` stays `none` in the content of an element).
        match node.primary_styles().map(|style| style.clone_user_select()) {
            Some(UserSelect::None) => return None,
            Some(UserSelect::Auto) | None => {}
            Some(_) => break,
        }
        current = parent_or_picker(doc, id, node);
    }
    // pyro: for a canvas a page can read back (`UnvisitedPaint`) every link is unvisited, and the
    // eager style is read through its unvisited view (`UnvisitedPaint::view`): a link's visited
    // `::selection` styling is never painted, the style is as if its `:visited` rules did not apply.
    let privacy = blitz_dom::node::UnvisitedPaint::active();
    let style_of = |id: NodeId| {
        let node = doc.get_node(id)?;
        // pyro: a visited link's is computed with it taken as visited (`selection_pseudo_style`):
        // its eager style, matched as unvisited, is missing when only `:visited` rules apply.
        if !privacy && doc.is_visited_link(id) {
            return doc.selection_pseudo_style(id);
        }
        let eager = node.try_stylo_element_data().and_then(|data| {
            data.get().and_then(|data| data.styles.pseudos.get(&PseudoElement::Selection).cloned())
        })?;
        // pyro: container units (`cqh`, ...) in an eager style resolve before layout gives the
        // containers sizes: computed again now (WPT css-conditional
        // `container-units-selection-pseudo`).
        use style::computed_value_flags::ComputedValueFlags;
        if eager.flags.contains(ComputedValueFlags::USES_CONTAINER_UNITS) {
            if let Some(again) = doc.selection_pseudo_style(id) {
                return Some(again);
            }
        }
        blitz_dom::node::UnvisitedPaint::probe(Some(eager))
    };
    Some(resolve_layer(doc, node_id, style_of, Some((HIGHLIGHT, HIGHLIGHT_TEXT))))
}

/// pyro: the colours a text control's selection is painted in (its `::selection` style, as on
/// page text): the background, and the selected text's colour (`None`: its own). `text` is the
/// control's text colour, for a `currentcolor` background.
pub(crate) fn control_selection_colors(doc: &BaseDocument, node_id: NodeId, text: Color) -> (Color, Option<Color>) {
    let Some(layer) = selection_style(doc, node_id) else {
        return (Color::TRANSPARENT, None);
    };
    let background = match layer.background {
        Background::Color(color) => color,
        Background::Current => layer.color.unwrap_or(text),
    };
    (background, layer.color)
}

/// A custom highlight's or the target text's highlight of the text of `node_id`. The target text
/// has the UA's `Mark` on `MarkText` unless a style declares its colours; a custom highlight
/// draws nothing of its own then.
fn named_style(doc: &BaseDocument, node_id: NodeId, name: &blitz_dom::HighlightName) -> Option<LayerStyle> {
    let style_of = |id: NodeId| doc.highlight_pseudo_style(id, name);
    let defaults = match name {
        blitz_dom::HighlightName::TargetText => Some((MARK, MARK_TEXT)),
        blitz_dom::HighlightName::Custom(_) => None,
    };
    Some(resolve_layer(doc, node_id, style_of, defaults))
}

/// pyro: the background colour and resolved text colour (`Some` if declared) a custom/target
/// highlight paints over a replaced element (`<img>`, `<video>`, `<canvas>`), resolving
/// `currentColor` against `current_color` (the previous layer's resolved colour, or the host's).
pub(crate) fn named_highlight_colors(
    doc: &BaseDocument,
    node_id: NodeId,
    name: &blitz_dom::HighlightName,
    current_color: Color,
) -> (Color, Option<Color>) {
    let Some(layer) = named_style(doc, node_id, name) else {
        return (Color::TRANSPARENT, None);
    };
    let bg = match layer.background {
        Background::Color(color) => color,
        Background::Current => layer.color.unwrap_or(current_color),
    };
    (bg, layer.color)
}

/// A highlighted stretch of a line: from `x0` to `x1` (layout x), across `top..bottom` (layout
/// y: the line box, grown to the content areas of its runs), with the highlights over it
/// (`mask`) and their backgrounds, bottom first.
#[derive(Clone, Debug)]
struct Piece {
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
    mask: u32,
    backgrounds: SmallVec<[Color; 2]>,
}

/// The highlighted stretches of `line` (`ranges`: each a highlight's index and bytes of the
fn lca_node(doc: &BaseDocument, mut a: NodeId, mut b: NodeId) -> NodeId {
    if a == b {
        return a;
    }
    let depth = |mut id: NodeId| {
        let mut d = 0usize;
        while let Some(p) = doc.get_node(id).and_then(|n| n.parent) {
            id = p;
            d += 1;
        }
        d
    };
    let (mut da, mut db) = (depth(a), depth(b));
    while da > db {
        let Some(p) = doc.get_node(a).and_then(|n| n.parent) else { break };
        a = p;
        da -= 1;
    }
    while db > da {
        let Some(p) = doc.get_node(b).and_then(|n| n.parent) else { break };
        b = p;
        db -= 1;
    }
    while a != b {
        let (Some(pa), Some(pb)) = (
            doc.get_node(a).and_then(|n| n.parent),
            doc.get_node(b).and_then(|n| n.parent),
        ) else {
            break;
        };
        a = pa;
        b = pb;
    }
    a
}

/// layout's text), in visual order; atoms of one run next to each other with the same highlights
/// make one.
fn line_pieces(
    doc: &BaseDocument,
    line: &Line<'_, TextBrush>,
    source: &str,
    scale: f64,
    ranges: &[(usize, usize, usize)],
    cache: &mut HighlightCache,
    cut: Option<crate::text::TextCut>,
) -> SmallVec<[Piece; 4]> {
    let mut pieces: SmallVec<[Piece; 4]> = SmallVec::new();
    let metrics = line.metrics();
    let range = line.text_range();
    if !ranges.iter().any(|&(_, start, end)| range.end > start && range.start < end) {
        return pieces;
    }
    // pyro: trailing hanging whitespace at a wrapped line break is not painted by highlight
    // backgrounds (WPT `custom-highlight-painting-line-wrap-001`).
    let hang = metrics.hanging_advance;
    let (content_start, content_end) = match line.is_rtl() {
        true => (metrics.inline_min_coord + hang, metrics.inline_min_coord + metrics.advance),
        false => (metrics.inline_min_coord, metrics.inline_min_coord + metrics.advance - hang),
    };
    let mut prev_selected: Option<(NodeId, u32, f32, f32, f32)> = None;
    let push_piece = |pieces: &mut SmallVec<[Piece; 4]>, x0: f32, x1: f32, top: f32, bottom: f32, mask: u32, backgrounds: SmallVec<[Color; 2]>| {
        match pieces.last_mut() {
            Some(last) if (last.x1 - x0).abs() < 0.01 && last.mask == mask && last.backgrounds == backgrounds => {
                last.x1 = x1;
                last.top = last.top.min(top);
                last.bottom = last.bottom.max(bottom);
            }
            _ => pieces.push(Piece { x0, x1, top, bottom, mask, backgrounds }),
        }
    };
    for item in line.items() {
        let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
            if let PositionedLayoutItem::InlineBox(ib) = item
                && ib.width > 0.0
            {
                prev_selected = None;
            }
            continue;
        };
        let run_range = glyph_run.run().text_range();
        if !ranges.iter().any(|&(_, start, end)| run_range.end > start && run_range.start < end) {
            prev_selected = None;
            continue;
        }
        let node_id = glyph_run.style().brush.id;
        let (content_top, content_bottom) = line.span_content_area(glyph_run.style_index());
        let top = content_top.min(metrics.block_min_coord);
        let bottom = content_bottom.max(metrics.block_max_coord);
        let ls = doc
            .get_node(node_id)
            .and_then(|node| node.primary_styles())
            .map_or(0.0, |style| {
                let fs = glyph_run.run().font_size() / (scale as f32 * glyph_run.run().synthesis().size_adjust());
                style
                    .get_inherited_text()
                    .letter_spacing
                    .0
                    .resolve(style::values::computed::Length::new(fs))
                    .px()
                    * scale as f32
            })
            .max(0.0);
        let trim = glyph_run.trailing_letter_trim();
        let advances: SmallVec<[f32; 64]> = glyph_run.glyphs().map(|glyph| glyph.advance).collect();
        let mut atom_advs: SmallVec<[(std::ops::Range<usize>, usize, f32); 16]> = SmallVec::new();
        let mut index = 0usize;
        for (text_range, count) in glyph_run.atom_texts() {
            let Some(glyphs) = advances.get(index..index + count) else { break };
            let advance: f32 = glyphs.iter().sum();
            atom_advs.push((text_range, count, advance));
            index += count;
        }
        let is_spaced = |range: &std::ops::Range<usize>, count: usize, adv: f32| -> bool {
            ls > 0.0
                && count > 0
                && adv > 0.0
                && !matches!(source.get(range.clone()), Some("\n" | "\r" | "\r\n" | "\t"))
        };
        let last_spaced = (trim > 0.0)
            .then(|| atom_advs.iter().rposition(|(r, c, a)| is_spaced(r, *c, *a)))
            .flatten();
        let mut pen = glyph_run.offset();
        for (atom_idx, (text, count, advance)) in atom_advs.into_iter().enumerate() {
            let kept = cut.is_none_or(|cut| match cut.split {
                Some(split) => (text.start < split) == cut.keep_left,
                None if cut.keep_left => pen + advance <= cut.edge + 1.0 / 128.0,
                None => pen >= cut.edge - 1.0 / 128.0,
            });
            if !kept {
                prev_selected = None;
                pen += advance;
                continue;
            }
            let trailing_ls = if is_spaced(&text, count, advance) {
                if last_spaced == Some(atom_idx) {
                    (ls - trim).max(0.0)
                } else {
                    ls
                }
            } else {
                0.0
            };
            let mut mask = 0u32;
            for &(layer, start, end) in ranges {
                if text.start < end && text.end > start {
                    mask |= 1 << layer;
                }
            }
            // Highlights that do not apply to the text (`user-select: none`) leave it.
            if mask != 0 {
                for layer in 0..cache.layers.len() {
                    if mask & (1 << layer) != 0 && cache.layer_style(doc, node_id, layer).is_none() {
                        mask &= !(1 << layer);
                    }
                }
            }
            let box_end = (pen + advance - trailing_ls).max(pen);
            let (ax0, ax1) = if hang > 0.0 {
                (pen.max(content_start), box_end.min(content_end))
            } else {
                (pen, box_end)
            };
            if mask != 0 && ax1 > ax0 {
                // pyro: inter-item letter-spacing gap between two selected atoms belongs to their
                // lowest common ancestor element (CSS Pseudo 4 § 3.4; WPT selection-intercharacter-011/012).
                if let Some((prev_node, prev_mask, prev_x1, prev_top, prev_bottom)) = prev_selected
                    && ax0 > prev_x1 + 0.01
                {
                    let mut gap_mask = prev_mask & mask;
                    if gap_mask != 0 {
                        let lca = lca_node(doc, prev_node, node_id);
                        for layer in 0..cache.layers.len() {
                            if gap_mask & (1 << layer) != 0 && cache.layer_style(doc, lca, layer).is_none() {
                                gap_mask &= !(1 << layer);
                            }
                        }
                        if gap_mask != 0 {
                            let (gap_bg, _) = cache.stack(doc, lca, gap_mask);
                            push_piece(&mut pieces, prev_x1, ax0, prev_top.min(top), prev_bottom.max(bottom), gap_mask, gap_bg);
                        }
                    }
                }
                let (backgrounds, _) = cache.stack(doc, node_id, mask);
                push_piece(&mut pieces, ax0, ax1, top, bottom, mask, backgrounds);
                prev_selected = Some((node_id, mask, ax1, top, bottom));
            } else if advance > 0.0 {
                prev_selected = None;
            }
            pen += advance;
        }
    }
    pieces
}

/// The alpha of the empty layer that asks the renderer to clip what the clip layer pushed after
/// it holds as a clip path, each draw on its own, as Skia clips (anyrender_vello_cpu's
/// `CLIP_PATH_HINT_ALPHA`).
const CLIP_PATH_HINT_ALPHA: f32 = 1.0 - 2.0 * f32::EPSILON;

/// pyro: pushes a clip of the text of a line around or in its highlighted stretches, which are on
/// whole pixels where the text is only moved: a clip path, not a clip layer, so the text it
/// clips is composited once as text drawn without a highlight is (a layer rounds it twice; WPT
/// css-pseudo `highlight-painting-003`). Popped with `pop_layer`.
fn push_clip_path<S: PaintScene>(scene: &mut S, transform: Affine, clip: &BezPath) {
    scene.push_layer(
        Fill::NonZero,
        peniko::BlendMode::default(),
        CLIP_PATH_HINT_ALPHA,
        Affine::IDENTITY,
        &Rect::ZERO,
        None,
        None,
    );
    scene.pop_layer();
    scene.push_clip_layer(Fill::NonZero, transform, clip);
}

/// Strokes an inline root's text with its highlights (`ranges`: each a highlight's index in
/// `layers`, bottom first, and bytes of its text; see the module): line by line, the highlights'
/// backgrounds, then the text outside the highlighted stretches, then the text in them in the
/// colours of their highlights. `transform` is the root's text's, `tops` where its lines go;
/// `context` has the text's shift and line tops set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_highlighted_text<S: PaintScene>(
    scene: &mut S,
    doc: &BaseDocument,
    root: NodeId,
    layout: &Layout<TextBrush>,
    text: &str,
    line_transform: impl Fn(usize) -> Affine,
    tops: Option<LineTops>,
    options: TextPaintOptions,
    layers: &[Layer],
    ranges: &[(usize, usize, usize)],
    context: &mut DrawTextContext,
    // pyro: how the runs of a vertical line sit in it (lines turned by `line_transform`).
    vertical: impl Fn(&parley::Line<'_, TextBrush>) -> Option<crate::text::VerticalLine>,
    cut_of: impl Fn(usize, &parley::Line<'_, TextBrush>) -> Option<crate::text::TextCut>,
) {
    let scale = options.scale;
    let shift = context.text_shift;
    let mut cache = std::mem::take(&mut context.highlights);
    cache.clear();
    cache.layers.clear();
    cache.layers.extend_from_slice(layers);
    for (index, line) in layout.lines().enumerate() {
        let transform = line_transform(index);
        let turned = vertical(&line);
        let cut = cut_of(index, &line);
        let [a, b, c, d, tx, ty] = transform.as_coeffs();
        let translation_only = (a, b, c, d) == (1.0, 0.0, 0.0, 1.0);
        let axis_aligned = (a == 0.0 && d == 0.0) || (b == 0.0 && c == 0.0);
        let pieces = line_pieces(doc, &line, text, scale, ranges, &mut cache, cut);
        if pieces.is_empty() {
            context.highlights = std::mem::take(&mut cache);
            context.cut = cut;
            stroke_text(
                scene,
                std::iter::once(line),
                doc,
                transform,
                options,
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            context.cut = None;
            cache = std::mem::take(&mut context.highlights);
            continue;
        }
        let line_shift = tops.map_or(0.0, |tops| tops.shift(line.metrics()));
        // A piece's rectangle in the space of `transform`: on whole CSS px where the text is only
        // moved, as inline boxes are placed (`inline_box_fragments`).
        let rect = |piece: &Piece| {
            let rect = Rect::new(
                f64::from(piece.x0) + shift,
                f64::from(piece.top) + line_shift,
                f64::from(piece.x1) + shift,
                f64::from(piece.bottom) + line_shift,
            );
            if translation_only {
                let snap = |v: f64, t: f64| ((t + v) / scale).round() * scale - t;
                Rect::new(snap(rect.x0, tx), snap(rect.y0, ty), snap(rect.x1, tx), snap(rect.y1, ty))
            } else if axis_aligned {
                // pyro: a vertical line (turned a quarter): on whole CSS px where it lands, as
                // the inline boxes of vertical text are placed.
                let snap = |v: f64| (v / scale).round() * scale;
                let placed = transform.transform_rect_bbox(rect);
                let snapped = Rect::new(snap(placed.x0), snap(placed.y0), snap(placed.x1), snap(placed.y1));
                transform.inverse().transform_rect_bbox(snapped)
            } else {
                rect
            }
        };
        let rects: SmallVec<[Rect; 4]> = pieces.iter().map(rect).collect();
        const FAR: f64 = 1e6;
        // pyro: what the passes in and outside the stretches are clipped to: a stretch over the
        // line's whole content reaches past its ends, so what its text draws beyond the text
        // (a wavy line's ends) is drawn in the highlight's colours too, as Chromium does (WPT
        // css-text-decor `selection-pseudo-with-decoration-invalidation-001`).
        let metrics = line.metrics();
        // (Its content: without the white space hanging at its end, the left in a right-to-left
        // line.)
        let hang = metrics.hanging_advance;
        let (mut line_start, mut line_end) = match line.is_rtl() {
            true => (metrics.inline_min_coord + hang, metrics.inline_min_coord + metrics.advance),
            false => (metrics.inline_min_coord, metrics.inline_min_coord + metrics.advance - hang),
        };
        if let Some(cut) = cut {
            if cut.keep_left {
                line_end = line_end.min(cut.edge);
            } else {
                line_start = line_start.max(cut.edge);
            }
        }
        let clips: SmallVec<[Rect; 4]> = pieces
            .iter()
            .zip(&rects)
            .map(|(piece, rect)| {
                // (Only a stretch over the line's whole content: past a partly highlighted line's
                // ends a wavy line's tips stay the text's own, as Blink paints them; WPT css-pseudo
                // `highlight-painting-004`.)
                let whole = piece.x0 <= line_start + 0.5 && piece.x1 >= line_end - 0.5;
                let x0 = if whole { -FAR } else { rect.x0 };
                let x1 = if whole { FAR } else { rect.x1 };
                Rect::new(x0, rect.y0, x1, rect.y1)
            })
            .collect();
        // The shadows the text casts in the stretches, under their backgrounds (as Chromium:
        // the highlights paint over the originating text's shadows).
        if options.shadows {
            let mut inside = BezPath::new();
            for rect in &clips {
                inside.extend(Rect::new(rect.x0, -FAR, rect.x1, FAR).path_elements(0.1));
            }
            context.highlights = std::mem::take(&mut cache);
            context.shadows_only = true;
            push_clip_path(scene, transform, &inside);
            stroke_text(
                scene,
                std::iter::once(line),
                doc,
                transform,
                options,
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            scene.pop_layer();
            context.shadows_only = false;
            cache = std::mem::take(&mut context.highlights);
        }
        // pyro: the glyphs outside the stretches where they reach into one (an italic glyph's
        // overhang), under its background: Chromium paints the highlight over them (WPT css-pseudo
        // `selection-background-painting-order`). Not in vertical lines, whose turned runs place
        // glyphs off their layout positions (`glyph_spans` would take selected ones too).
        if turned.is_none() {
            let mut spans: SmallVec<[(f32, f32); 4]> = pieces.iter().map(|p| (p.x0, p.x1)).collect();
            spans.sort_by(|p, q| p.0.total_cmp(&q.0));
            let mut gaps: SmallVec<[(f32, f32); 4]> = SmallVec::new();
            let mut x = f32::NEG_INFINITY;
            for (x0, x1) in &spans {
                if *x0 > x {
                    gaps.push((x, *x0));
                }
                x = x.max(*x1);
            }
            gaps.push((x, f32::INFINITY));
            let mut inside = BezPath::new();
            for rect in &rects {
                inside.extend(Rect::new(rect.x0, -FAR, rect.x1, FAR).path_elements(0.1));
            }
            push_clip_path(scene, transform, &inside);
            context.highlights = std::mem::take(&mut cache);
            context.glyph_spans = Some(gaps);
            context.glyphs_only = true;
            stroke_text(
                scene,
                std::iter::once(line.clone()),
                doc,
                transform,
                TextPaintOptions { shadows: false, ..options },
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            context.glyph_spans = None;
            context.glyphs_only = false;
            cache = std::mem::take(&mut context.highlights);
            scene.pop_layer();
        }
        for (piece, rect) in pieces.iter().zip(&rects) {
            for background in &piece.backgrounds {
                if background.components[3] > 0.0 && rect.width() > 0.0 {
                    scene.fill(Fill::NonZero, transform, *background, None, rect);
                }
            }
        }
        // The text outside the stretches (across the whole height: glyphs and decorations reach
        // past the line box), then inside them, a pass per set of highlights.
        // pyro: the text before the first stretch (in the line's direction) and the rest: as in
        // Chromium, the highlights' shadows paint over the text after the first stretch and
        // under the text before it (WPT css-pseudo `highlight-painting-002`,
        // `highlight-painting-shadows-horizontal`).
        let mut outside = BezPath::new();
        let (mut before, mut after) = (BezPath::new(), BezPath::new());
        let rtl = line.is_rtl();
        let mut x = -FAR;
        let mut sorted: SmallVec<[(Rect, u32); 4]> = clips.iter().copied().zip(pieces.iter().map(|p| p.mask)).collect();
        sorted.sort_by(|p, q| p.0.x0.total_cmp(&q.0.x0));
        let mut gaps: SmallVec<[Rect; 4]> = SmallVec::new();
        for (rect, _) in &sorted {
            if rect.x0 > x {
                gaps.push(Rect::new(x, -FAR, rect.x0, FAR));
            }
            x = x.max(rect.x1);
        }
        gaps.push(Rect::new(x, -FAR, FAR, FAR));
        let first = if rtl { gaps.len() - 1 } else { 0 };
        for (index, gap) in gaps.iter().enumerate() {
            outside.extend(gap.path_elements(0.1));
            let leads = index == first && (if rtl { gap.x0 > -FAR } else { gap.x1 < FAR });
            if leads { &mut before } else { &mut after }.extend(gap.path_elements(0.1));
        }
        context.highlights = std::mem::take(&mut cache);
        context.cut = cut;
        let mut masks: SmallVec<[u32; 4]> = sorted.iter().map(|(_, mask)| *mask).collect();
        masks.sort_unstable();
        masks.dedup();
        // pyro: the shadows first, all text after them (as Chromium: unselected text paints over
        // the highlights' shadows; WPT css-pseudo `highlight-painting-shadows-horizontal`): the
        // shadows of the text outside the stretches, then each highlight's, cast by its glyphs
        // alone (unclipped).
        if options.shadows {
            context.shadows_only = true;
            push_clip_path(scene, transform, &outside);
            stroke_text(
                scene,
                std::iter::once(line),
                doc,
                transform,
                options,
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            scene.pop_layer();
            context.shadows_only = false;
        }
        let outside_text = |scene: &mut S, context: &mut DrawTextContext, clip: &BezPath| {
            push_clip_path(scene, transform, clip);
            stroke_text(
                scene,
                std::iter::once(line),
                doc,
                transform,
                TextPaintOptions { shadows: false, ..options },
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            scene.pop_layer();
        };
        outside_text(scene, context, &after);
        if options.shadows {
            context.shadows_only = true;
            for &mask in &masks {
                context.highlights.mask = mask;
                context.highlighting = true;
                context.glyph_spans = Some(
                    pieces.iter().filter(|piece| piece.mask == mask).map(|piece| (piece.x0, piece.x1)).collect(),
                );
                stroke_text(
                    scene,
                    std::iter::once(line),
                    doc,
                    transform,
                    options,
                    root,
                    Some(text),
                    context,
                    turned,
                    Some(layout),
                );
                context.glyph_spans = None;
                context.highlighting = false;
            }
            context.shadows_only = false;
        }
        if !before.is_empty() {
            outside_text(scene, context, &before);
        }
        for mask in masks {
            let mut inside = BezPath::new();
            for (rect, _) in sorted.iter().filter(|(_, m)| *m == mask) {
                inside.extend(Rect::new(rect.x0, -FAR, rect.x1, FAR).path_elements(0.1));
            }
            let spans: SmallVec<[(f32, f32); 4]> =
                pieces.iter().filter(|piece| piece.mask == mask).map(|piece| (piece.x0, piece.x1)).collect();
            let has_hl_deco = context.highlights.any_decoration(mask);
            let selected = TextPaintOptions { shadows: false, ..options };
            context.highlights.mask = mask;
            context.highlighting = true;
            // pyro: paint the highlight's own underline/overline unclipped BEFORE glyphs (their
            // segments are clamped to `highlight_spans`) so wavy/dotted stroke end-caps are not
            // clipped at the highlight rect boundary and glyphs draw over them
            // (WPT `css-target-text-decoration-001`).
            if has_hl_deco {
                context.highlight_spans = Some(spans.clone());
                context.highlight_decorations_only = Some(false);
                stroke_text(
                    scene,
                    std::iter::once(line),
                    doc,
                    transform,
                    selected,
                    root,
                    Some(text),
                    context,
                    turned,
                    Some(layout),
                );
                context.highlight_decorations_only = None;
                context.highlight_spans = None;
            }
            context.skip_highlight_decorations = has_hl_deco;
            push_clip_path(scene, transform, &inside);
            stroke_text(
                scene,
                std::iter::once(line),
                doc,
                transform,
                selected,
                root,
                Some(text),
                context,
                turned,
                Some(layout),
            );
            context.skip_highlight_decorations = false;
            scene.pop_layer();
            if has_hl_deco {
                context.highlight_spans = Some(spans);
                context.highlight_decorations_only = Some(true);
                stroke_text(
                    scene,
                    std::iter::once(line),
                    doc,
                    transform,
                    selected,
                    root,
                    Some(text),
                    context,
                    turned,
                    Some(layout),
                );
                context.highlight_decorations_only = None;
                context.highlight_spans = None;
            }
            context.highlighting = false;
        }
        context.cut = None;
        cache = std::mem::take(&mut context.highlights);
    }
    context.highlights = cache;
}
