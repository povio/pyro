use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use parley::{
    FontContext, IndentOptions, InlineBox, InlineBoxKind, LayoutContext, TreeBuilder, WhiteSpaceCollapse,
};
use style::{
    computed_values::position::T as PositionProperty,
    values::{
        computed::{Display, Float},
        specified::box_::{DisplayInside, DisplayOutside},
    },
};
use stylo_taffy::CopyStyleGetters;

use style::values::computed::WhiteSpaceTrim;
use crate::{
    NodeData,
    layout::list::BULLET_FONT_FAMILY,
    layout::replaced::is_inline_box,
    layout::text_transform::{CaseTransform, TextTransformer},
    node::{
        FirstLetterSplit, ListItemLayout, ListItemLayoutPosition, Marker, TextAnnotation, TextAnnotationKind, TextBrush,
        TextLayout,
    },
    stylo_to_parley,
};

/// pyro: the text style a `display: contents` element gives its text: its own, but the box
/// properties it has none for (`vertical-align` applies to inline boxes: a `display: contents`
/// table cell's inherited `middle` must not shift its text, WPT css-display
/// `display-contents-td-001`; `line-height` applies to its parent box, not to a `display: contents`
/// element, WPT css-display `display-contents-text-line-height`).
fn contents_style(
    nodes: &crate::NodeTree,
    id: NodeId,
    style: &style::properties::ComputedValues,
) -> parley::TextStyle<'static, 'static, TextBrush> {
    let mut text_style = stylo_to_parley::style(id, style);
    text_style.vertical_align = Default::default();
    text_style.is_contents = true;
    let mut parent = nodes[id].parent;
    while let Some(pid) = parent {
        if let Some(pstyle) = nodes[pid].primary_styles()
            && !pstyle.clone_display().is_contents()
        {
            text_style.line_height = match pstyle.get_font().line_height {
                style::values::computed::font::LineHeight::Normal => parley::LineHeight::NORMAL,
                _ => parley::LineHeight::Absolute(0.0),
            };
            break;
        }
        parent = nodes[pid].parent;
    }
    text_style
}

/// pyro: the `display: contents` elements between `child_id`, a node an anonymous inline root
/// holds, and the root's `container`, outermost first: their content was hoisted into the root
/// (`collect_layout_children_with_wrap`), and their text styles apply to it.
fn contents_ancestors(nodes: &crate::NodeTree, child_id: NodeId, container: Option<NodeId>) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut current = nodes[child_id].parent;
    while let Some(id) = current {
        if Some(id) == container {
            break;
        }
        let node = &nodes[id];
        if !node.primary_styles().is_some_and(|style| style.clone_display().is_contents()) {
            break;
        }
        chain.push(id);
        current = node.parent;
    }
    chain.reverse();
    chain
}

/// pyro: the inline-axis space the start and the end side of an inline (non-atomic) box take:
/// margin, border and padding, in CSS pixels; `None` for a side with none of them. A side whose
/// margin, border and padding add up to nothing (a border and a negative margin as wide) still
/// is an edge: it paints, and its line is no empty line (CSS 2.1 § 9.4.2). Percentages resolve
/// against zero and `auto` margins are zero. In a vertical writing mode only the margins are
/// edges (top and bottom, by the inline direction): borders and padding stay out, as their sides
/// are not painted there.
pub(crate) fn span_edge_widths(style: &style::properties::ComputedValues) -> (Option<f32>, Option<f32>) {
    let (start, end, _) = span_edge_widths_in(style, 0.0);
    (start, end)
}

/// pyro: [`span_edge_widths`] with percentages resolved against `basis` (the width of the
/// span's containing block, CSS px; zero while it is not known and for intrinsic sizes), and
/// whether a side has a percentage: such a side is an edge whatever it resolves to, and each
/// layout gives it its width.
pub(crate) fn span_edge_widths_in(
    style: &style::properties::ComputedValues,
    basis: f32,
) -> (Option<f32>, Option<f32>, bool) {
    span_edge_widths_with_wm(style, basis, style.writing_mode)
}

fn span_edge_widths_with_wm(
    style: &style::properties::ComputedValues,
    basis: f32,
    wm: style::logical_geometry::WritingMode,
) -> (Option<f32>, Option<f32>, bool) {
    use style::values::computed::{Length, LengthPercentage, Margin};
    use style::values::generics::length::GenericMargin;
    let length = |v: &LengthPercentage| v.resolve(Length::new(basis)).px();
    let margin = |v: &Margin| match v {
        GenericMargin::LengthPercentage(v) => length(v),
        _ => 0.0,
    };
    let margin_percent = |v: &Margin| match v {
        GenericMargin::LengthPercentage(v) => v.has_percentage(),
        _ => false,
    };
    let (b, p, m) = (style.get_border(), style.get_padding(), style.get_margin());
    // The used width: none where the side has no border style.
    let border = |width: &style::values::computed::BorderSideWidth, style: style::values::computed::BorderStyle| {
        if style.none_or_hidden() { 0.0 } else { width.0.to_f32_px() }
    };
    let side = |margin: f32, border: f32, padding: f32, percent: bool| {
        (margin != 0.0 || border != 0.0 || padding != 0.0 || percent).then_some(margin + border + padding)
    };
    if wm.is_vertical() {
        let top_percent = margin_percent(&m.margin_top) || p.padding_top.0.has_percentage();
        let bottom_percent = margin_percent(&m.margin_bottom) || p.padding_bottom.0.has_percentage();
        let top = side(
            margin(&m.margin_top),
            border(&b.border_top_width, b.border_top_style),
            length(&p.padding_top.0),
            top_percent,
        );
        let bottom = side(
            margin(&m.margin_bottom),
            border(&b.border_bottom_width, b.border_bottom_style),
            length(&p.padding_bottom.0),
            bottom_percent,
        );
        let percent = top_percent || bottom_percent;
        return if wm.is_inline_tb() { (top, bottom, percent) } else { (bottom, top, percent) };
    }
    let left_percent = margin_percent(&m.margin_left) || p.padding_left.0.has_percentage();
    let right_percent = margin_percent(&m.margin_right) || p.padding_right.0.has_percentage();
    let left = side(
        margin(&m.margin_left),
        border(&b.border_left_width, b.border_left_style),
        length(&p.padding_left.0),
        left_percent,
    );
    let right = side(
        margin(&m.margin_right),
        border(&b.border_right_width, b.border_right_style),
        length(&p.padding_right.0),
        right_percent,
    );
    let percent = left_percent || right_percent;
    if style.clone_direction() == style::computed_values::direction::T::Rtl {
        (right, left, percent)
    } else {
        (left, right, percent)
    }
}

/// pyro: whether an inline box has non-zero inline-axis border or padding (Quirks Mode §3.3:
/// such an empty inline box counts as content and contributes its strut to the line).
fn span_has_inline_border_or_padding(style: &style::properties::ComputedValues) -> bool {
    use style::values::computed::Length;
    let (b, p) = (style.get_border(), style.get_padding());
    let has_border = |w: &style::values::computed::BorderSideWidth, s: style::values::computed::BorderStyle| {
        !s.none_or_hidden() && w.0.to_f32_px() > 0.0
    };
    let has_padding = |v: &style::values::computed::LengthPercentage| {
        v.resolve(Length::new(0.0)).px() > 0.0 || v.has_percentage()
    };
    if style.writing_mode.is_vertical() {
        has_border(&b.border_top_width, b.border_top_style)
            || has_border(&b.border_bottom_width, b.border_bottom_style)
            || has_padding(&p.padding_top.0)
            || has_padding(&p.padding_bottom.0)
    } else {
        has_border(&b.border_left_width, b.border_left_style)
            || has_border(&b.border_right_width, b.border_right_style)
            || has_padding(&p.padding_left.0)
            || has_padding(&p.padding_right.0)
    }
}

/// pyro: the margins of an inline box on its inline-start and inline-end sides (CSS px,
/// percentages against `basis`, `auto` 0): left and right (right and left when right-to-left), or
/// in a vertical writing mode top and bottom (bottom and top when the inline direction is reversed).
/// The part of a span edge ([`span_edge_widths`]) outside its box.
pub fn span_edge_margins(style: &style::properties::ComputedValues, basis: f32) -> (f32, f32) {
    use style::values::computed::{Length, Margin};
    use style::values::generics::length::GenericMargin;
    let margin = |v: &Margin| match v {
        GenericMargin::LengthPercentage(v) => v.resolve(Length::new(basis)).px(),
        _ => 0.0,
    };
    let m = style.get_margin();
    let wm = style.writing_mode;
    if wm.is_vertical() {
        let (top, bottom) = (margin(&m.margin_top), margin(&m.margin_bottom));
        if wm.is_inline_tb() { (top, bottom) } else { (bottom, top) }
    } else {
        let (left, right) = (margin(&m.margin_left), margin(&m.margin_right));
        if style.clone_direction() == style::computed_values::direction::T::Rtl { (right, left) } else { (left, right) }
    }
}

/// pyro: the bidi formatting characters that the start and the end of an inline box stand for,
/// by its `unicode-bidi` and `direction` (CSS Writing Modes 3 § 2.4.2), as Blink inserts them.
fn bidi_controls(style: &style::properties::ComputedValues, upright: bool) -> Option<(&'static [char], &'static [char])> {
    use style::computed_values::direction::T as Direction;
    use style::computed_values::unicode_bidi::T as UnicodeBidi;
    if upright {
        return Some(match style.clone_unicode_bidi() {
            UnicodeBidi::Isolate | UnicodeBidi::IsolateOverride | UnicodeBidi::Plaintext => {
                (&['\u{2066}', '\u{202D}'], &['\u{202C}', '\u{2069}'])
            }
            _ => (&['\u{202D}'], &['\u{202C}']),
        });
    }
    let rtl = style.clone_direction() == Direction::Rtl;
    Some(match style.clone_unicode_bidi() {
        UnicodeBidi::Normal => return None,
        UnicodeBidi::Embed if rtl => (&['\u{202B}'], &['\u{202C}']),
        UnicodeBidi::Embed => (&['\u{202A}'], &['\u{202C}']),
        UnicodeBidi::Isolate if rtl => (&['\u{2067}'], &['\u{2069}']),
        UnicodeBidi::Isolate => (&['\u{2066}'], &['\u{2069}']),
        UnicodeBidi::BidiOverride if rtl => (&['\u{202E}'], &['\u{202C}']),
        UnicodeBidi::BidiOverride => (&['\u{202D}'], &['\u{202C}']),
        UnicodeBidi::IsolateOverride if rtl => (&['\u{2067}', '\u{202E}'], &['\u{202C}', '\u{2069}']),
        UnicodeBidi::IsolateOverride => (&['\u{2066}', '\u{202D}'], &['\u{202C}', '\u{2069}']),
        UnicodeBidi::Plaintext => (&['\u{2068}'], &['\u{2069}']),
    })
}

/// pyro: whether `c` is one of the bidi formatting characters `bidi_controls` gives, or the
/// strut of an empty inline box (U+2061, `TreeBuilder::push_empty_box_strut`): no content.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2061}')
}

/// pyro: whether `c` makes a paragraph's bidi resolution give right-to-left levels: a strong
/// right-to-left or Arabic character, an Arabic number, or a right-to-left mark or formatting
/// character (by block, the Arabic letter mark among them; a superset of bidi classes R, AL and
/// AN).
fn is_rtl_char(c: char) -> bool {
    matches!(c as u32,
        0x0590..=0x08FF
        | 0xFB1D..=0xFDFF
        | 0xFE70..=0xFEFF
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EFFF
        | 0x200F
        | 0x202B
        | 0x202E
        | 0x2067)
}

/// pyro: what a build saw of the `unicode-bidi` of the root and its inline boxes.
#[derive(Default)]
struct BidiScan {
    /// Some box stands for bidi formatting characters (`bidi_controls`).
    controls: bool,
    /// Such a box, or the root, is right-to-left.
    rtl: bool,
    /// Some inline box (not atomic, not split) is relatively positioned (or sticky).
    relative: bool,
    /// Some inline box's margin or padding at an edge is a percentage (`span_edge_widths_in`).
    percent_edges: bool,
    /// Some inline box has a border or padding on a block-axis side: its box reaches out of its
    /// line (`TextLayout::span_block_edges`).
    block_edges: bool,
    /// The `<br>`s with `clear`, each with the offset of its newline (`TextLayout::br_clears`).
    br_clears: Vec<(usize, NodeId)>,
    /// Every `<br>` with the offset of its newline (`TextLayout::br_offsets`).
    br_offsets: Vec<(usize, NodeId)>,
    /// pyro: whether the Quirks Mode §3.3 line-height calculation quirk applies to this inline
    /// formatting context (`false` for list items, which force strict line height).
    line_height_quirk: bool,
    /// How many in-flow atomic inline boxes were pushed.
    atomic_boxes: usize,
    /// Some inline box held nothing and pushed an empty-box strut.
    empty_box_struts: bool,
    /// The split inlines the layout holds pieces of, with whether it holds their start and end
    /// (`TextLayout::split_pieces`).
    split_pieces: Vec<(NodeId, bool, bool)>,
    /// The bidi formatting characters pushed (with `bidi`) whose embedding, override or isolate
    /// is open, outermost first: a forced line break (a paragraph separator to the bidi
    /// algorithm, which closes them) opens them again (`reopen_bidi_controls`).
    open_controls: Vec<&'static [char]>,
    /// pyro: when building the root element's (or its anonymous block's) inline layout, the
    /// principal writing mode propagated from `<body>` (css-writing-modes-4 §8).
    principal_wm: Option<(NodeId, style::logical_geometry::WritingMode)>,
    /// pyro: the inline context root node ID (for `word-space-transform` forced-break lookahead).
    root_id: Option<NodeId>,
    /// pyro: `builder.text().len()` at the last forced break (or 0 at start).
    last_break_len: usize,
    /// pyro: `builder.text().len()` when the last in-flow atomic inline box was pushed.
    last_atomic_len: Option<usize>,
}

impl BidiScan {
    fn record_atomic(&mut self, text_len: usize) {
        self.atomic_boxes += 1;
        self.last_atomic_len = Some(text_len);
    }

    fn at_line_start(&self, text: &str, collapses_spaces: bool) -> bool {
        if self.last_atomic_len.is_some_and(|len| len >= self.last_break_len) {
            return false;
        }
        text.get(self.last_break_len..).is_some_and(|s| {
            s.chars().all(|c| {
                is_bidi_control(c)
                    || c == '\u{200B}'
                    || (collapses_spaces && matches!(c, ' ' | '\t' | '\n'))
            })
        })
    }
}

/// pyro: after a forced line break (`<br>`), the bidi formatting characters still open before it,
/// again: the break ends the bidi algorithm's paragraph, which closes every embedding, override
/// and isolate, and Blink re-opens them after it (`InlineItemsBuilder::AppendForcedBreak`), so a
/// `unicode-bidi: bidi-override` holds on the lines after a `<br>` too.
fn reopen_bidi_controls(builder: &mut TreeBuilder<TextBrush>, bidi_scan: &BidiScan) {
    for controls in &bidi_scan.open_controls {
        controls.iter().for_each(|&c| builder.push_bidi_control(c));
    }
}

/// pyro: the split inlines (`NodeFlags::IS_SPLIT_INLINE`) whose box holds the anonymous block
/// `root_id` (inline content between two of their block-level boxes), innermost first: its
/// content is inside their spans, with neither their start nor their end.
/// pyro: the `unicode-bidi` an inline root's lines take: an anonymous block's is its parent's
/// (the block's immediate inline content, which a block's `bidi-override` or `plaintext` governs;
/// `unicode-bidi` is not inherited), not that of its `::before` or `::after`.
fn root_unicode_bidi(
    nodes: &crate::NodeTree,
    node_id: NodeId,
    style: &style::properties::ComputedValues,
) -> style::computed_values::unicode_bidi::T {
    let node = &nodes[node_id];
    if node.is_anonymous()
        && let Some(parent_id) = node.layout_parent.get().or(node.parent)
        && nodes[parent_id].before() != Some(node_id)
        && nodes[parent_id].after() != Some(node_id)
        && let Some(parent_style) = nodes[parent_id].primary_styles()
        && parent_style.clone_display().outside() != style::values::specified::box_::DisplayOutside::Inline
    {
        return parent_style.clone_unicode_bidi();
    }
    style.clone_unicode_bidi()
}

/// pyro: the direction of an anonymous box of the root element (its own text, a run of its
/// inline children): the root's used direction, that of its `<body>` child (css-writing-modes-3 §8,
/// unless either has containment). `None` for other boxes.
pub(crate) fn principal_direction(
    nodes: &crate::NodeTree,
    node_id: NodeId,
) -> Option<style::computed_values::direction::T> {
    let node = &nodes[node_id];
    if !node.is_anonymous() {
        return None;
    }
    let root_id = node.layout_parent.get().or(node.parent)?;
    let root = &nodes[root_id];
    // (Not its `::before` or `::after`, which have computed values of their own.)
    if root.before() == Some(node_id) || root.after() == Some(node_id) {
        return None;
    }
    let is_root = root.data.downcast_element().is_some_and(|el| *el.name.local == *"html")
        && root.parent.is_some_and(|parent| matches!(nodes[parent].data, crate::node::NodeData::Document(_)));
    if !is_root || root.primary_styles().is_none_or(|style| !style.clone_contain().is_empty()) {
        return None;
    }
    let body = root
        .children
        .iter()
        .map(|&child| &nodes[child])
        .find(|child| child.data.downcast_element().is_some_and(|el| *el.name.local == *"body"))?;
    let style = body.primary_styles()?;
    style.clone_contain().is_empty().then(|| style.clone_direction())
}

fn split_pieces(nodes: &crate::NodeTree, root_id: NodeId) -> Vec<(NodeId, bool, bool)> {
    let mut pieces = Vec::new();
    let root = &nodes[root_id];
    // A pseudo-element is an anonymous box of its own, not a piece.
    let is_pseudo = root.parent.is_some_and(|parent| {
        nodes[parent].before() == Some(root_id) || nodes[parent].after() == Some(root_id)
    });
    if !root.is_anonymous() || is_pseudo {
        return pieces;
    }
    let mut child = root;
    while let Some(parent) = child.parent.map(|id| &nodes[id]).filter(|node| node.is_split_inline()) {
        pieces.push((parent.id, false, false));
        child = parent;
    }
    pieces
}

/// pyro: what the start of an inline box's span pushed that its end pushes too: its end edge and
/// the bidi formatting characters closing its `unicode-bidi`.
struct SpanEnd {
    edge: Option<InlineBox>,
    controls: Option<&'static [char]>,
}

/// pyro: pushes the span of the inline box `node_id` (style `style`): the bidi formatting
/// characters of its `unicode-bidi` (with `bidi`), its start edge with `start`, and the strut
/// when it has an edge. With `end`, its end edge goes in the returned [`SpanEnd`].
#[allow(clippy::too_many_arguments)]
/// pyro: whether an inline box with `style` has a border or padding over or under it (left or
/// right of it in a vertical writing mode).
fn has_block_edges(style: &style::properties::ComputedValues) -> bool {
    use style::values::computed::Length;
    let (b, p) = (style.get_border(), style.get_padding());
    let border = |width: &style::values::computed::BorderSideWidth, style: style::values::computed::BorderStyle| {
        !style.none_or_hidden() && width.0.to_f32_px() != 0.0
    };
    let padding = |v: &style::values::computed::NonNegativeLengthPercentage| {
        v.0.resolve(Length::new(0.0)).px() != 0.0 || v.0.has_percentage()
    };
    if style.writing_mode.is_vertical() {
        return border(&b.border_left_width, b.border_left_style)
            || border(&b.border_right_width, b.border_right_style)
            || padding(&p.padding_left)
            || padding(&p.padding_right);
    }
    border(&b.border_top_width, b.border_top_style)
        || border(&b.border_bottom_width, b.border_bottom_style)
        || padding(&p.padding_top)
        || padding(&p.padding_bottom)
}

/// pyro: whether `node_id`'s inline subtree contains any strong RTL character or bidi mark,
/// so a span edge whose visual side may swap under bidi gets a paired 0-width edge (`boundary-shaping-009`).
fn span_contains_rtl_char(nodes: &crate::NodeTree, node_id: NodeId) -> bool {
    let mut stack = vec![node_id];
    while let Some(id) = stack.pop() {
        let Some(node) = nodes.get(id) else { continue };
        match &node.data {
            NodeData::Text(data) => {
                if data.content.chars().any(|c| {
                    matches!(
                        c,
                        '\u{0590}'..='\u{08FF}'
                            | '\u{200F}'
                            | '\u{202B}'
                            | '\u{202E}'
                            | '\u{2067}'
                            | '\u{FB1D}'..='\u{FEFF}'
                            | '\u{10800}'..='\u{10FFF}'
                            | '\u{1E800}'..='\u{1EFFF}'
                    )
                }) {
                    return true;
                }
            }
            _ => {
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
    false
}

fn open_span(
    builder: &mut TreeBuilder<TextBrush>,
    nodes: &crate::NodeTree,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    style: &style::properties::ComputedValues,
    start: bool,
    end: bool,
    bidi: bool,
    bidi_scan: &mut BidiScan,
    strut: &mut bool,
) -> SpanEnd {
    let mut parley_style = stylo_to_parley::style(node_id, style);
    if let Some((html_id, wm)) = bidi_scan.principal_wm
        && parent_id == Some(html_id)
    {
        parley_style.vertical = wm.is_vertical() && !wm.is_sideways();
        parley_style.upright = parley_style.vertical
            && style.get_inherited_box().text_orientation
                == style::properties::longhands::text_orientation::computed_value::T::Upright;
    }
    parley_style.text_box_trim = crate::layout::text_box::span_trim(style);
    let upright = parley_style.upright;
    builder.push_style_span(parley_style);
    // (A sticky one is painted moved too: `BaseDocument::inline_span_relative_offset`.)
    bidi_scan.relative |= matches!(style.clone_position(), PositionProperty::Relative | PositionProperty::Sticky)
        || crate::layout::inline::relative::effect_entry(style);
    let rtl = !upright && style.clone_direction() == style::computed_values::direction::T::Rtl;
    let controls = bidi_controls(style, upright);
    if let Some((start_controls, _)) = controls {
        bidi_scan.controls = true;
        bidi_scan.rtl |= rtl;
        if bidi {
            start_controls.iter().for_each(|&c| builder.push_bidi_control(c));
            bidi_scan.open_controls.push(start_controls);
        }
    }
    let wm = match bidi_scan.principal_wm {
        Some((html_id, wm)) if parent_id == Some(html_id) => wm,
        _ => style.writing_mode,
    };
    let (start_edge, end_edge, percent) = span_edge_widths_with_wm(style, 0.0, wm);
    bidi_scan.percent_edges |= percent;
    bidi_scan.block_edges |= has_block_edges(style);
    let clone = style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone;
    let (start_edge, end_edge) = (start_edge.filter(|_| start || clone), end_edge.filter(|_| end || clone));
    let scale = builder.scale();
    let edge = |kind, width: f32| InlineBox {
        id: node_id.as_u64(),
        kind,
        index: 0,
        width: width * scale,
        height: 0.0,
        baseline: None,
        vertical_align: Default::default(),
        rtl,
        central: false,
        glue: false,
        clone,
    };
    let both = (start_edge.is_some() || end_edge.is_some())
        && (rtl || clone || bidi || span_contains_rtl_char(nodes, node_id));
    if start_edge.is_some() || (both && (start || clone)) {
        builder.push_inline_box(edge(InlineBoxKind::SpanStart, start_edge.unwrap_or(0.0)));
    }
    if (start_edge.is_some() || end_edge.is_some()) && std::mem::take(strut) {
        builder.push_text("\u{2060}");
    }
    SpanEnd {
        edge: (end_edge.is_some() || (both && (end || clone))).then(|| edge(InlineBoxKind::SpanEnd, end_edge.unwrap_or(0.0))),
        controls: controls.map(|(_, end_controls)| end_controls),
    }
}

/// pyro: pushes the end of a span `open_span` started.
fn close_span(builder: &mut TreeBuilder<TextBrush>, end: SpanEnd, bidi: bool, bidi_scan: &mut BidiScan) {
    if let Some(edge) = end.edge {
        builder.push_inline_box(edge);
    }
    if let (true, Some(controls)) = (bidi, end.controls) {
        controls.iter().for_each(|&c| builder.push_bidi_control(c));
        bidi_scan.open_controls.pop();
    }
    builder.pop_style_span();
}

pub(crate) fn build_inline_layout_into(
    nodes: &crate::NodeTree,
    layout_ctx: &mut LayoutContext<TextBrush>,
    font_ctx: &mut FontContext,
    text_layout: &mut TextLayout,
    scale: f32,
    inline_context_root_node_id: NodeId,
) {
    // pyro: built with the bidi formatting characters of `unicode-bidi` when they matter.
    let built = build_inline_layout_with(nodes, layout_ctx, font_ctx, text_layout, scale, inline_context_root_node_id, false, &[], &[], &[], false);
    let bidi = !built;
    if bidi {
        build_inline_layout_with(nodes, layout_ctx, font_ctx, text_layout, scale, inline_context_root_node_id, false, &[], &[], &[], true);
    }
    // A line holding atomic inlines but no text still has its strut (CSS 2.1
    // 10.8.1): the root's font and line height. Parley makes no line height
    // without text, so a line of empty inline-blocks was 0px tall. A
    // word joiner (zero-width, no break opportunity) provides the strut.
    // pyro: so has the line of a list item's outside marker in an item without in-flow content.
    // pyro: not in quirks and limited-quirks mode, where a line without text has no strut (Quirks
    // Mode §3.3, "The line height calculation quirk"): an image alone in a block leaves no gap
    // under it (WPT css-sizing `intrinsic-percent-replaced-006`).
    let marker = outside_marker(&nodes[inline_context_root_node_id]);
    let line_height_quirk = nodes.line_height_quirk
        && !nodes[inline_context_root_node_id]
            .primary_styles()
            .is_some_and(|s| s.get_box().display.is_list_item());
    if (marker || (text_layout.layout.inline_boxes().len() > 0 && !line_height_quirk))
        // (The zero-width span an outside image marker adds to the first line is no text;
        // non-breaking space U+00A0 is preserved text that already gives its line the strut.)
        && text_layout.text.chars().all(|c| (c.is_whitespace() && !matches!(c, '\n' | '\u{00A0}')) || is_bidi_control(c) || c == '\u{2060}')
    {
        build_inline_layout_with(nodes, layout_ctx, font_ctx, text_layout, scale, inline_context_root_node_id, true, &[], &[], &[], bidi);
    }
}

/// pyro: the word separator CSS Text 4 `word-space-transform` turns zero width spaces and
/// `<wbr>` into in `style`, if any.
fn word_space_char(style: &style::properties::ComputedValues) -> Option<char> {
    use style::values::computed::WordSpaceTransform as W;
    let value = style.get_inherited_text().word_space_transform;
    if value.contains(W::SPACE) {
        Some(' ')
    } else if value.contains(W::IDEOGRAPHIC_SPACE) {
        Some('\u{3000}')
    } else {
        None
    }
}

/// pyro: the virtual word separator CSS Text 4 `word-space-transform: auto-phrase` inserts at
/// detected word/phrase boundaries, if `auto-phrase` is enabled.
fn phrase_space_char(style: &style::properties::ComputedValues) -> Option<char> {
    use style::values::computed::WordSpaceTransform as W;
    let value = style.get_inherited_text().word_space_transform;
    if !value.contains(W::AUTO_PHRASE) {
        return None;
    }
    let lang = style.get_font()._x_lang.0.as_str();
    let primary = lang.split(['-', '_']).next().unwrap_or("");
    if !matches!(
        primary.to_ascii_lowercase().as_str(),
        "ja" | "th" | "zh" | "lo" | "km" | "my" | "yue" | "wuu" | "nan" | "hak" | "cmn"
    ) {
        return None;
    }
    Some(word_space_char(style).unwrap_or('\u{200B}'))
}

fn is_phrase_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x0E00..=0x0E7F   // Thai
        | 0x0E80..=0x0EFF // Lao
        | 0x1000..=0x109F // Myanmar
        | 0x1780..=0x17FF // Khmer
        | 0x3041..=0x309F // Hiragana
        | 0x30A1..=0x30FF // Katakana
        | 0x3400..=0x4DBF // CJK Ext A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x3FFFD // CJK Ext B+
    )
}

fn is_hiragana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x309F)
}

/// pyro: whether a `WordSegmenter` boundary between `prev` and `next` should receive a virtual
/// word separator under `word-space-transform: auto-phrase`.
fn is_phrase_boundary(prev: char, next: char) -> bool {
    if !is_phrase_char(prev) || !is_phrase_char(next) {
        return false;
    }
    // In Japanese, avoid breaking between a stem and trailing hiragana inflections/particles
    // when both sides are kana, or before hiragana particles when kanji precedes.
    let prev_jp = is_hiragana(prev) || matches!(prev as u32, 0x30A1..=0x30FF);
    let next_jp = is_hiragana(next);
    if next_jp && (prev_jp || matches!(prev as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFD)) {
        return false;
    }
    true
}

/// pyro: byte offsets in `text` (in `1..=text.len()`) where `auto-phrase` inserts a separator,
/// given `before` and `after` context from adjacent inline nodes.
fn phrase_boundaries(before: &str, text: &str, after: &str) -> Vec<usize> {
    if !text.chars().any(is_phrase_char) && !(before.chars().any(is_phrase_char) && after.chars().any(is_phrase_char)) {
        return Vec::new();
    }
    let context = format!("{before}{text}{after}");
    let segmenter = icu_segmenter::WordSegmenter::new_auto(Default::default());
    let start = before.len();
    let end = start + text.len();
    let mut out = Vec::new();
    for pos in segmenter.segment_str(&context) {
        if pos <= start || pos > end || pos == context.len() {
            continue;
        }
        let Some(prev) = context[..pos].chars().next_back() else { continue };
        let Some(next) = context[pos..].chars().next() else { continue };
        if is_phrase_boundary(prev, next) {
            out.push(pos - start);
        }
    }
    out
}

fn insert_phrase_spaces<'a>(
    before: &str,
    text: &'a str,
    after: &str,
    space: char,
    insert_at_end: bool,
) -> std::borrow::Cow<'a, str> {
    let mut points = phrase_boundaries(before, text, after);
    if !insert_at_end {
        points.retain(|&p| p < text.len());
    }
    if points.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + points.len() * space.len_utf8());
    let mut last = 0;
    for at in points {
        out.push_str(&text[last..at]);
        out.push(space);
        last = at;
    }
    out.push_str(&text[last..]);
    std::borrow::Cow::Owned(out)
}

/// pyro: next node in tree order within `root_id`.
fn next_in_inline_root(
    nodes: &crate::NodeTree,
    mut id: NodeId,
    root_id: NodeId,
    descend: bool,
) -> Option<NodeId> {
    if descend {
        if let Some(&first) = nodes[id].children.first() {
            return Some(first);
        }
    }
    while id != root_id {
        if nodes[id].layout_parent.get() == Some(root_id) {
            let select_id = nodes[id].parent?;
            let invoker = crate::layout::construct::base_select_invoker_button_node(&nodes[select_id]);
            let siblings = &nodes[select_id].children;
            if let Some(pos) = siblings.iter().position(|&c| c == id) {
                if let Some(&next) = siblings[pos + 1..].iter().find(|&&c| Some(c) != invoker) {
                    return Some(next);
                }
            }
            return None;
        }
        let parent = nodes[id].parent?;
        let siblings = &nodes[parent].children;
        if let Some(pos) = siblings.iter().position(|&c| c == id) {
            if let Some(&next) = siblings.get(pos + 1) {
                return Some(next);
            }
        }
        id = parent;
    }
    None
}

/// pyro: whether `from_id` is followed (in the inline formatting context `root_id`, ignoring
/// intervening inline box boundaries, empty inline boxes, and collapsible white space) by a
/// forced line break (`<br>`, preserved newline, or the end of `root_id`).
fn precedes_forced_break(nodes: &crate::NodeTree, from_id: NodeId, root_id: NodeId) -> bool {
    let mut cur = next_in_inline_root(nodes, from_id, root_id, false);
    while let Some(id) = cur {
        let node = &nodes[id];
        match &node.data {
            NodeData::Comment { .. } => {
                cur = next_in_inline_root(nodes, id, root_id, false);
            }
            NodeData::Text(data) => {
                let style = node.parent.and_then(|p| nodes[p].primary_styles());
                let preserves_newlines = style.as_ref().is_some_and(|s| {
                    use style::computed_values::white_space_collapse::T as Collapse;
                    !matches!(
                        s.get_inherited_text().white_space_collapse,
                        Collapse::Collapse | Collapse::PreserveSpaces
                    )
                });
                let collapses_spaces = style.as_ref().is_some_and(|s| {
                    use style::computed_values::white_space_collapse::T as Collapse;
                    matches!(
                        s.get_inherited_text().white_space_collapse,
                        Collapse::Collapse | Collapse::PreserveBreaks
                    )
                });
                for c in data.content.chars() {
                    if is_bidi_control(c) || c == '\u{200B}' {
                        continue;
                    }
                    if c == '\n' {
                        if preserves_newlines {
                            return true;
                        }
                        continue;
                    }
                    if collapses_spaces && matches!(c, ' ' | '\t') {
                        continue;
                    }
                    return false;
                }
                cur = next_in_inline_root(nodes, id, root_id, false);
            }
            NodeData::Element(el) | NodeData::AnonymousBlock(el) => {
                if node.is_line_break() {
                    return !node.primary_styles().is_some_and(|s| {
                        s.flags.contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
                    });
                }
                let display = node.display_style().unwrap_or(Display::inline());
                if matches!(display.outside(), DisplayOutside::None)
                    || matches!(display.inside(), DisplayInside::None)
                {
                    cur = next_in_inline_root(nodes, id, root_id, false);
                    continue;
                }
                if el.name.local.eq_str_ignore_ascii_case("wbr")
                    && el.name.ns == markup5ever::ns!(html)
                {
                    cur = next_in_inline_root(nodes, id, root_id, false);
                    continue;
                }
                let position = node
                    .primary_styles()
                    .map(|s| s.clone_position())
                    .unwrap_or(PositionProperty::Static);
                let float = node
                    .primary_styles()
                    .map(|s| s.clone_float())
                    .unwrap_or(Float::None);
                if position.is_absolutely_positioned() || float.is_floating() {
                    cur = next_in_inline_root(nodes, id, root_id, false);
                    continue;
                }
                if display.outside() == DisplayOutside::Inline
                    && display.inside() == DisplayInside::Flow
                    && !crate::layout::replaced::is_replaced(el)
                    && !crate::layout::replaced::is_inline_box(el)
                {
                    cur = next_in_inline_root(nodes, id, root_id, true);
                    continue;
                }
                return false;
            }
            NodeData::Document(_) => return true,
        }
    }
    true
}

/// pyro: pushes `piece` while updating `bidi_scan.last_break_len` on preserved newlines and
/// reopening bidi controls when `reopen_bidi`.
fn push_piece_with_breaks(
    builder: &mut TreeBuilder<TextBrush>,
    piece: &str,
    newlines: bool,
    reopen_bidi: bool,
    bidi_scan: &mut BidiScan,
) {
    if newlines && piece.contains('\n') {
        for sub in piece.split_inclusive('\n') {
            builder.push_text(sub);
            if sub.ends_with('\n') {
                bidi_scan.last_break_len = builder.text().len();
                if reopen_bidi {
                    reopen_bidi_controls(builder, bidi_scan);
                }
            }
        }
    } else {
        builder.push_text(piece);
    }
}

/// pyro: pushes `text` with each U+200B ZERO WIDTH SPACE as `word_space` (`word-space-transform`);
/// a space collapses with the spaces next to it (WPT css-text `word-space-transform-007`). One next
/// to a forced line break stays (a preserved newline when `newlines`, a `<br>` or block end after
/// the text when `before_break`, or one before it).
#[allow(clippy::too_many_arguments)]
fn push_word_spaces(
    builder: &mut TreeBuilder<TextBrush>,
    text: &str,
    word_space: Option<char>,
    newlines: bool,
    collapses_spaces: bool,
    before_break: bool,
    reopen_bidi: bool,
    bidi_scan: &mut BidiScan,
) {
    let Some(word_space) = word_space else {
        push_piece_with_breaks(builder, text, newlines, reopen_bidi, bidi_scan);
        return;
    };
    let mut rest = text;
    while let Some(at) = rest.find('\u{200B}') {
        let (head, tail) = rest.split_at(at);
        push_piece_with_breaks(builder, head, newlines, reopen_bidi, bidi_scan);
        let after = &tail['\u{200B}'.len_utf8()..];
        let at_start = bidi_scan.at_line_start(builder.text(), collapses_spaces);
        let at_end = (newlines
            && after
                .trim_start_matches(|c| c == '\u{200B}' || is_bidi_control(c))
                .starts_with('\n'))
            || (before_break
                && after.chars().all(|c| {
                    c == '\u{200B}'
                        || is_bidi_control(c)
                        || (collapses_spaces && matches!(c, ' ' | '\t' | '\n'))
                }));
        if at_start || at_end {
            builder.push_text("\u{200B}");
        } else {
            let mut buf = [0u8; 4];
            builder.push_text(word_space.encode_utf8(&mut buf));
        }
        rest = after;
    }
    push_piece_with_breaks(builder, rest, newlines, reopen_bidi, bidi_scan);
}

/// pyro: whether the inline root is a list item with an outside marker (`layout::list`).
fn outside_marker(root: &crate::Node) -> bool {
    root.element_data()
        .and_then(|element| element.list_item_data())
        .is_some_and(|item| matches!(item.position, ListItemLayoutPosition::Outside(_)))
}

/// pyro: pushes the `ListItemLayoutPosition::Inside` marker of `node` (either the inline root or
/// an inline list item span) into `builder`, returning whether a marker was pushed.
#[allow(clippy::too_many_arguments)]
fn push_inside_marker(
    builder: &mut TreeBuilder<TextBrush>,
    text_transformer: &mut TextTransformer,
    nodes: &crate::NodeTree,
    node: &crate::Node,
    parley_style: &parley::TextStyle<'static, 'static, TextBrush>,
    rtl: bool,
    annotations: &mut FoundAnnotations,
    bidi: bool,
    bidi_scan: &mut BidiScan,
) -> bool {
    let Some(ListItemLayout {
        marker,
        style_node,
        position: ListItemLayoutPosition::Inside,
        tabular_nums,
        isolate,
        image_gap,
        ..
    }) = node
        .element_data()
        .and_then(|el| el.list_item_data())
    else {
        return false;
    };
    // pyro: in the item's `::marker` style, when a rule styles the marker, and kept separate
    // from item text for aligned line snapping.
    let marker_span = style_node
        .and_then(|id| nodes.get(id).and_then(|node| node.primary_styles().map(|style| (id, style))))
        .map(|(id, style)| {
            annotations.enter(id, &style);
            let mut parley_style = stylo_to_parley::style(id, &style);
            // (With the room its emphasis marks take, `FoundAnnotations`.)
            parley_style.annotation_space = space_of(&annotations.space, id);
            parley_style.separate_snap = *isolate;
            parley_style
        })
        .unwrap_or_else(|| {
            let mut s = parley_style.clone();
            s.separate_snap = *isolate;
            s
        });
    builder.push_style_span(marker_span.clone());
    let root_line_height = parley_style.line_height;
    let parley_style = &marker_span;
    // pyro: a string marker is bidi-isolated in the item's direction (the UA's `::marker {
    // unicode-bidi: isolate }`; WPT css-lists `list-style-type-string-006`).
    // (`unicode-bidi: normal` in a `::marker` rule leaves it in the item's paragraph; WPT
    // css-pseudo `marker-unicode-bidi-normal`.)
    // (A symbol too: WPT css-lists `list-marker-symbol-bidi`.)
    let isolate = *isolate && matches!(marker, Marker::String(_) | Marker::Char(_));
    if isolate {
        if bidi {
            builder.push_bidi_control(if rtl { '\u{2067}' } else { '\u{2066}' });
        } else {
            bidi_scan.controls = true;
            bidi_scan.rtl |= rtl;
        }
    }
    // pyro: combined in a vertical line: its box (`layout::combined_text`), placed as one
    // letter.
    let combined = node
        .element_data()
        .and_then(|element| element.marker_combined_box)
        .filter(|&id| nodes.get(id).is_some());
    if let Some(box_id) = combined {
        bidi_scan.record_atomic(builder.text().len());
        builder.push_inline_box(InlineBox {
            id: box_id.as_u64(),
            kind: InlineBoxKind::InFlow,
            index: 0,
            width: 0.0,
            height: 0.0,
            baseline: None,
            vertical_align: Default::default(),
            rtl: false,
            central: false,
            glue: true,
            clone: false,
        });
    }
    let empty_after_marker = node.before().is_none()
        && node.after().is_none()
        && node.children.iter().all(|&id| match &nodes[id].data {
            crate::node::NodeData::Comment { .. } => true,
            crate::node::NodeData::Text(t) => t.content.bytes().all(|b| b.is_ascii_whitespace()),
            _ => nodes[id].primary_styles().is_some_and(|s| s.get_box().display.is_none()),
        });
    let inline_item = node
        .primary_styles()
        .is_some_and(|s| s.get_box().display.outside() == style::values::specified::box_::DisplayOutside::Inline)
        || (empty_after_marker
            && parley_style.line_break != parley::LineBreak::Anywhere
            && parley_style.overflow_wrap != parley::OverflowWrap::Anywhere);
    let space = if inline_item { '\u{a0}' } else { ' ' };
    match marker {
        _ if combined.is_some() => {}
        // Bullet glyphs live in the bundled bullet font. The position-outside
        // path already asks for it; without the same span here a marker like
        // disclosure-closed (U+25B8) falls back to the element's own font and
        // renders as a missing glyph.
        Marker::Char(char) => {
            // pyro: a symbol and its space are not spaced by `letter-spacing` or
            // `word-spacing`, and share one zero-spacing LCA so spacing between them is 0 too
            // (Blink; WPT css-pseudo `marker-word-spacing`, `marker-letter-spacing`).
            builder.push_style_modification_span(&[
                parley::StyleProperty::LetterSpacing(0.0),
                parley::StyleProperty::WordSpacing(0.0),
            ]);
            let mut marker_style = parley_style.clone();
            marker_style.font_family = BULLET_FONT_FAMILY.into();
            // pyro: without a `::marker` line-height override, keep the item's own font strut
            // in charge of line height so the bundled bullet font's ascent/descent split
            // doesn't add 1px to the first line (WPT quirks `line-height-in-list-item.html`).
            if marker_style.line_height == root_line_height {
                marker_style.line_height = parley::LineHeight::Absolute(0.0);
            }
            marker_style.letter_spacing = 0.0;
            marker_style.word_spacing = 0.0;
            builder.push_style_span(marker_style);
            let mut buf = [0u8; 4];
            builder.push_text(char.encode_utf8(&mut buf));
            builder.pop_style_span();
            // pyro: keep the trailing space in the marker's own font rather than `BULLET_FONT_FAMILY`
            // so `' '` and `'\u{a0}'` (used for inline list items) have identical advance
            // (WPT css-lists `inline-list`).
            let mut space_style = parley_style.clone();
            space_style.letter_spacing = 0.0;
            space_style.word_spacing = 0.0;
            builder.push_style_span(space_style);
            builder.push_text(space.encode_utf8(&mut buf));
            builder.pop_style_span();
            builder.pop_style_span();
        }
        // pyro: with or without UA tabular digits (`ListItemLayout::tabular_nums`).
        Marker::String(str) if tabular_nums.is_some() => {
            let features = if *tabular_nums == Some(true) {
                stylo_to_parley::with_tabular_nums(&parley_style.font_features)
            } else {
                stylo_to_parley::without_tabular_nums(&parley_style.font_features)
            };
            builder.push_style_modification_span(&[parley::StyleProperty::FontFeatures(
                parley::FontFeatures::List(std::borrow::Cow::Owned(features)),
            )]);
            if inline_item && let Some(prefix) = str.strip_suffix(' ') {
                builder.push_text(&format!("{prefix}\u{a0}"));
            } else {
                builder.push_text(str);
            }
            builder.pop_style_span();
        }
        Marker::String(str) => {
            if inline_item && let Some(prefix) = str.strip_suffix(' ') {
                builder.push_text(&format!("{prefix}\u{a0}"));
            } else {
                builder.push_text(str);
            }
        }
        // pyro: an image marker inside the item: room for it at the start of the first
        // line, as a run of no size of its own that is as tall as the image above the
        // baseline and as wide as it plus Blink's 7px after a marker (blitz-paint draws
        // the image there, `draw_inside_marker_image`).
        Marker::Image { width, height } => {
            let mut marker_style = parley_style.clone();
            marker_style.font_size = 0.0;
            marker_style.line_height = parley::LineHeight::Absolute(*height);
            marker_style.letter_spacing = *width + *image_gap;
            marker_style.vertical_align = parley::VerticalAlign {
                alignment: parley::AlignmentBaseline::Baseline,
                shift: parley::BaselineShift::Length(*height / 2.0),
            };
            builder.push_style_span(marker_style);
            builder.push_text("\u{a0}\u{a0}");
            builder.pop_style_span();
        }
    }
    if isolate && bidi {
        builder.push_bidi_control('\u{2069}');
    }
    builder.pop_style_span();
    // pyro: marker boundary — keeps inside ::marker a separate box from item text for
    // letter-spacing (WPT css-pseudo `marker-letter-spacing`).
    builder.push_inline_box(InlineBox {
        id: u64::MAX,
        kind: InlineBoxKind::SpanEnd,
        index: 0,
        width: 0.0,
        height: 0.0,
        baseline: None,
        vertical_align: Default::default(),
        rtl: false,
        central: false,
        glue: true,
        clone: false,
    });
    // The marker is a separate box, so words in the content don't continue from it.
    text_transformer.word_break(builder);
    true
}

/// Builds the inline layout of `inline_context_root_node_id`. pyro: without `bidi`, returns
/// false without building when the content needs the bidi formatting characters of its inline
/// boxes' `unicode-bidi` (some box has one, and the paragraph has right-to-left content: a
/// left-to-right paragraph without any resolves every level to 0 with or without them).
#[allow(clippy::too_many_arguments)]
fn build_inline_layout_with(
    nodes: &crate::NodeTree,
    layout_ctx: &mut LayoutContext<TextBrush>,
    font_ctx: &mut FontContext,
    text_layout: &mut TextLayout,
    scale: f32,
    inline_context_root_node_id: NodeId,
    strut: bool,
    // pyro: the room annotations take beyond the content area of the spans that hold them (see
    // `TextAnnotation`), measured by a first build.
    annotation_space: &[(NodeId, parley::AnnotationSpace)],
    // pyro: inline-axis extra space `(start, end, word_spacing)` in CSS px for ruby bases whose
    // annotation is wider than their base, keyed by `base_idx`, measured by a first build.
    ruby_extra: &[(usize, f32, f32, f32)],
    // pyro: remaining trailing ruby overhang space `(tab_byte_offset, width_px)` placed right
    // after a tab stop so `SpanEnd` does not push the tab onto the following stop.
    post_tab_trail: &[(usize, f32)],
    bidi: bool,
) -> bool {
    // Get the inline context's root node's text styles
    let root_node = &nodes[inline_context_root_node_id];
    let root_node_style = root_node.primary_styles().or_else(|| {
        root_node
            .parent
            .and_then(|parent_id| nodes[parent_id].primary_styles())
    });
    // pyro: when this inline root is the root `<html>` (or its anonymous block), its used writing
    // mode is the principal one propagated from `<body>` (css-writing-modes-4 §8).
    let principal_wm = {
        let html_id = if root_node.is_anonymous() {
            root_node.layout_parent.get().or(root_node.parent)
        } else {
            Some(inline_context_root_node_id)
        };
        html_id.and_then(|id| {
            let html = &nodes[id];
            if !html.data.is_element_with_tag_name(&local_name!("html")) || html.has_containment() {
                return None;
            }
            if html.before() == Some(inline_context_root_node_id) || html.after() == Some(inline_context_root_node_id) {
                return None;
            }
            html.children
                .iter()
                .map(|&c| &nodes[c])
                .find(|c| c.data.is_element_with_tag_name(&local_name!("body")))
                .filter(|body| !body.has_containment())
                .map(|body| (id, body.writing_mode()))
        })
    };
    // pyro: vertical lines of text that is not sideways align on the central baseline.
    let central_baseline = principal_wm
        .map(|(_, wm)| wm.is_vertical() && !wm.is_sideways())
        .unwrap_or_else(|| {
            root_node_style
                .as_deref()
                .is_some_and(|s| s.writing_mode.is_vertical() && !s.writing_mode.is_sideways())
        });

    let mut parley_style = root_node_style
        .as_ref()
        .map(|s| stylo_to_parley::style(inline_context_root_node_id, s))
        .unwrap_or_else(|| parley::TextStyle {
            white_space_collapse: WhiteSpaceCollapse::Collapse,
            ..Default::default()
        });
    if let Some((_, wm)) = principal_wm {
        parley_style.vertical = wm.is_vertical() && !wm.is_sideways();
        parley_style.upright = parley_style.vertical
            && root_node_style
                .as_deref()
                .is_some_and(|s| s.writing_mode.contains(style::logical_geometry::WritingMode::UPRIGHT));
    }

    // pyro: combined text (`text-combine-upright: all`, a horizontal box in a vertical line) of
    // two, three or four characters takes the font's half-, third- or quarter-width forms
    // (`hwid`, `twid`, `qwid`), as Blink does before it compresses it (css-writing-modes-4 §9.1.1).
    if let Some(style) = root_node_style.as_deref()
        && style.flags.contains(style::computed_value_flags::ComputedValueFlags::IS_TEXT_COMBINED)
    {
        let count = root_node.text_content().trim().chars().count();
        let tag: Option<&[u8; 4]> = match count {
            2 => Some(b"hwid"),
            3 => Some(b"twid"),
            4 => Some(b"qwid"),
            _ => None,
        };
        if let Some(tag) = tag {
            let mut features = match &parley_style.font_features {
                parley::FontFeatures::List(list) => list.to_vec(),
                _ => Vec::new(),
            };
            if !features.iter().any(|f| f.tag == crate::stylo_to_parley::parley::Tag::from_bytes(*tag)) {
                features.push(parley::FontFeature { tag: crate::stylo_to_parley::parley::Tag::from_bytes(*tag), value: 1 });
            }
            parley_style.font_features = parley::FontFeatures::List(std::borrow::Cow::Owned(features));
        }
    }

    // The formatting-context root's vertical alignment positions its box in
    // its parent's context (for example a middle-aligned table cell). It does
    // not shift that box's own line strut or inherited direct text. Descendant
    // spans and atomic inline boxes retain their separately collected styles.
    parley_style.vertical_align = parley::VerticalAlign::BASELINE;
    parley_style.annotation_space = space_of(annotation_space, inline_context_root_node_id);

    // Create a parley tree builder
    let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &parley_style);
    if let Some(style) = root_node_style.as_deref() {
        let direction = if parley_style.upright {
            style::computed_values::direction::T::Ltr
        } else {
            principal_direction(nodes, inline_context_root_node_id).unwrap_or_else(|| style.clone_direction())
        };
        let root_bidi = root_unicode_bidi(nodes, inline_context_root_node_id, style);
        builder.set_base_direction(stylo_to_parley::base_direction(
            direction,
            root_bidi,
        ));
    }

    let text_transform = root_node_style
        .as_deref()
        .map(|s| CaseTransform::from_style(s))
        .unwrap_or(CaseTransform::NONE);

    // pyro: a root's `bidi-override` overrides the levels of its whole inline content.
    let mut bidi_scan = BidiScan {
        principal_wm,
        root_id: Some(inline_context_root_node_id),
        ..Default::default()
    };
    bidi_scan.line_height_quirk = nodes.line_height_quirk
        && !root_node_style
            .as_deref()
            .is_some_and(|s| s.get_box().display.is_list_item());
    if let Some(style) = root_node_style.as_deref() {
        use style::computed_values::direction::T as Direction;
        use style::computed_values::unicode_bidi::T as UnicodeBidi;
        // (The root's anonymous text takes `<body>`'s direction, `principal_direction`.)
        let direction = if parley_style.upright {
            Direction::Ltr
        } else {
            principal_direction(nodes, inline_context_root_node_id).unwrap_or_else(|| style.clone_direction())
        };
        let rtl = direction == Direction::Rtl;
        bidi_scan.rtl = rtl;
        if parley_style.upright
            || matches!(
                root_unicode_bidi(nodes, inline_context_root_node_id, style),
                UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride
            )
        {
            bidi_scan.controls = true;
            if bidi {
                let control: &'static [char] = if rtl { &['\u{202E}'] } else { &['\u{202D}'] };
                builder.push_bidi_control(control[0]);
                bidi_scan.open_controls.push(control);
            }
        }
    }

    // Render position-inside list items
    let mut text_transformer = TextTransformer::default();
    let text_nodes = &mut Vec::new();
    // pyro: ruby annotations and emphasis marks found on the way (see `TextAnnotation`).
    let annotations = &mut FoundAnnotations {
        space: annotation_space.to_vec(),
        ruby_extra: ruby_extra.to_vec(),
        post_tab_trail: post_tab_trail.to_vec(),
        first_line: (text_layout.first_line_styles.clone(), text_layout.first_line_end.unwrap_or(usize::MAX)),
        ..Default::default()
    };
    if let Some(style) = root_node.primary_styles() {
        annotations.enter(inline_context_root_node_id, &style);
    }
    push_inside_marker(
        &mut builder,
        &mut text_transformer,
        nodes,
        root_node,
        &parley_style,
        root_node_style
            .as_deref()
            .is_some_and(|style| style.clone_direction() == style::computed_values::direction::T::Rtl),
        annotations,
        bidi,
        &mut bidi_scan,
    );
    let root_is_ruby = root_node.data.is_element_with_tag_name(&local_name!("ruby"))
        || root_node_style.as_deref().is_some_and(|s| {
            matches!(s.clone_display(), Display::PyroRuby | Display::PyroBlockRuby)
        });
    if root_is_ruby {
        annotations.enter_ruby(inline_context_root_node_id);
    }
    // The strut goes before the first in-flow inline box: trailing white
    // space after it still hangs, leading white space before it still
    // collapses.
    let strut_build = strut;
    // pyro: without one, it starts the line of the list item's outside marker.
    let marker_line = strut
        && outside_marker(root_node)
        && text_layout.layout.inline_boxes().all(|inline_box| inline_box.kind != InlineBoxKind::InFlow);
    if marker_line {
        builder.push_text("\u{2060}");
    }
    // pyro: an outside image marker is an inline replaced box on the item's first line, its
    // bottom on the baseline: the line is as tall as it above the baseline (WPT css-lists
    // `outside-marker-taller-than-content`), also where the line has text (WPT css-pseudo
    // `marker-content-012`).
    if (marker_line || (outside_marker(root_node) && !strut_build))
        && let Some(Marker::Image { height, .. }) =
            root_node.element_data().and_then(|el| el.list_item_data()).map(|item| &item.marker)
    {
        {
            let mut marker_style = parley_style.clone();
            marker_style.font_size = 0.01;
            marker_style.line_height = parley::LineHeight::Absolute(*height);
            marker_style.vertical_align = parley::VerticalAlign {
                alignment: parley::AlignmentBaseline::Baseline,
                shift: parley::BaselineShift::Length(*height / 2.0),
            };
            builder.push_style_span(marker_style);
            builder.push_text("\u{2060}");
            builder.pop_style_span();
        }
    }
    let strut = &mut { strut && !marker_line };
    // pyro: the first letter the root's `::first-letter` styles (`layout::first_letter`).
    let first_letter_split = text_layout.first_letter.clone();
    let first_letter = first_letter_split.as_ref();

    // pyro: a piece of the split inlines whose box holds it is wrapped in their spans,
    // except an empty split fragment (e.g. an empty `<span>` between two blocks) has no box
    // fragment to wrap with `box-decoration-break: clone` (CSS Break 3 §3.4, WPT
    // `box-decoration-break-clone-block-in-inline-001`).
    fn inline_fragment_has_content(nodes: &crate::NodeTree, id: NodeId) -> bool {
        let node = &nodes[id];
        if node.before().is_some() || node.after().is_some() {
            return true;
        }
        node.children.iter().any(|&child_id| {
            let child = &nodes[child_id];
            match &child.data {
                NodeData::Text(data) => !data.content.is_empty(),
                NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
                    let Some(style) = child.primary_styles() else { return false };
                    let d = style.clone_display();
                    if d == style::values::computed::Display::None {
                        return false;
                    }
                    if !matches!((d.outside(), d.inside()), (DisplayOutside::Inline, DisplayInside::Flow) | (DisplayOutside::None, DisplayInside::Contents)) {
                        return true;
                    }
                    let (start_edge, end_edge, _) = span_edge_widths_with_wm(&style, 0.0, style.writing_mode);
                    start_edge.is_some() || end_edge.is_some() || inline_fragment_has_content(nodes, child_id)
                }
                _ => false,
            }
        })
    }
    let pieces = if inline_fragment_has_content(nodes, inline_context_root_node_id) {
        split_pieces(nodes, inline_context_root_node_id)
    } else {
        Vec::new()
    };
    let mut piece_ends = Vec::with_capacity(pieces.len());
    for &(id, _, _) in pieces.iter().rev() {
        let end = nodes[id]
            .primary_styles()
            .map(|style| open_span(&mut builder, nodes, id, nodes[id].parent, &style, false, false, bidi, &mut bidi_scan, strut));
        piece_ends.push(end);
    }
    bidi_scan.split_pieces.extend(pieces.iter().copied());

    if let Some(before_id) = root_node.before() {
        build_inline_layout_recursive(
            &mut builder,
            &mut text_transformer,
            nodes, inline_context_root_node_id,
            before_id,
            &text_transform,
            text_nodes,
            strut,
            first_letter,
            annotations,
            bidi,
            &mut bidi_scan,
        );
    }
    // pyro: an `<option>` inside a `<select>` with a non-empty null-namespace `label` attribute
    // displays that label instead of its descendant text (HTML § 4.10.10).
    let has_select_ancestor = {
        let mut cur = root_node.parent;
        let mut found = false;
        while let Some(pid) = cur {
            let p = &nodes[pid];
            if p.element_data().is_some_and(|el| el.name.ns == markup5ever::ns!(html) && el.name.local == local_name!("select")) {
                found = true;
                break;
            }
            cur = p.parent;
        }
        found
    };
    let option_label_text = root_node.element_data().and_then(|el| {
        if has_select_ancestor && el.name.ns == markup5ever::ns!(html) && el.name.local == local_name!("option") {
            el.attrs()
                .iter()
                .find(|a| a.name.ns == markup5ever::ns!() && a.name.local == local_name!("label"))
                .map(|a| a.value.as_str())
                .filter(|v| !v.is_empty())
        } else {
            None
        }
    });
    let root_children: Vec<NodeId> = if crate::layout::construct::is_base_select_picker(root_node) {
        let select_id = root_node.parent.unwrap();
        let invoker = crate::layout::construct::base_select_invoker_button_node(&nodes[select_id]);
        nodes[select_id]
            .children
            .iter()
            .copied()
            .filter(|&c| Some(c) != invoker)
            .collect()
    } else {
        root_node.children.iter().copied().collect()
    };
    let child_count = root_children.len();
    // pyro: the `display: contents` elements whose content an anonymous root holds, open as spans
    // (outermost first): their text takes their styles (`contents_ancestors`).
    let container = root_node.is_anonymous().then_some(root_node.parent).flatten();
    let mut open_contents: Vec<NodeId> = Vec::new();
    if let Some(label) = option_label_text {
        builder.push_text(label);
    } else {
    for (index, child_id) in root_children.into_iter().enumerate() {
        if container.is_some() {
            let chain = contents_ancestors(nodes, child_id, container);
            let common = open_contents.iter().zip(&chain).take_while(|(a, b)| a == b).count();
            for _ in common..open_contents.len() {
                builder.pop_style_span();
            }
            open_contents.truncate(common);
            for &id in &chain[common..] {
                match nodes[id].primary_styles() {
                    Some(style) => builder.push_style_span(contents_style(nodes, id, &style)),
                    None => builder.push_style_modification_span(&[]),
                }
                open_contents.push(id);
            }
        }
        // pyro: the head or the tail of a split inline.
        if let Some(tail) = root_node.split_ref_at(index, child_count) {
            build_split_part(
                &mut builder,
                &mut text_transformer,
                nodes,
                child_id,
                tail,
                text_nodes,
                strut,
                first_letter,
                annotations,
                bidi,
                &mut bidi_scan,
            );
            continue;
        }
        build_inline_layout_recursive(
            &mut builder,
            &mut text_transformer,
            nodes, inline_context_root_node_id,
            child_id,
            &text_transform,
            text_nodes,
            strut,
            first_letter,
            annotations,
            bidi,
            &mut bidi_scan,
        );
    }
    }
    for _ in open_contents.drain(..) {
        builder.pop_style_span();
    }
    if let Some(after_id) = root_node.after() {
        build_inline_layout_recursive(
            &mut builder,
            &mut text_transformer,
            nodes, inline_context_root_node_id,
            after_id,
            &text_transform,
            text_nodes,
            strut,
            first_letter,
            annotations,
            bidi,
            &mut bidi_scan,
        );
    }

    for end in piece_ends.into_iter().rev().flatten() {
        close_span(&mut builder, end, bidi, &mut bidi_scan);
    }
    text_layout.split_pieces = std::mem::take(&mut bidi_scan.split_pieces);
    text_layout.br_clears = std::mem::take(&mut bidi_scan.br_clears);
    text_layout.br_offsets = std::mem::take(&mut bidi_scan.br_offsets);

    // pyro: the bidi formatting characters change the levels only when some are needed and the
    // paragraph has right-to-left content (see `build_inline_layout_with`).
    if !bidi
        && bidi_scan.controls
        && (bidi_scan.rtl || (!builder.text().is_ascii() && builder.text().chars().any(is_rtl_char)))
    {
        return false;
    }

    // pyro: `::first-line` styles that change layout apply to the first line's text (CSS Pseudo 4
    // § 2.1): its font size, line height, font family, weight and style, letter and word spacing.
    text_layout.first_line_layout = false;
    if let (Some(first_line), Some(root_style)) = (text_layout.first_line, root_node_style.as_ref())
        && let Some(line_style) = nodes.get(first_line).and_then(|node| node.primary_styles())
    {
        let line = stylo_to_parley::style(first_line, &line_style);
        let root = stylo_to_parley::style(inline_context_root_node_id, root_style);
        let mut changes = Vec::new();
        if line.font_size != root.font_size {
            changes.push(parley::StyleProperty::FontSize(line.font_size));
        }
        if line.line_height != root.line_height {
            changes.push(parley::StyleProperty::LineHeight(line.line_height));
        }
        if line.font_family != root.font_family {
            changes.push(parley::StyleProperty::FontFamily(line.font_family.clone()));
        }
        if line.font_weight != root.font_weight {
            changes.push(parley::StyleProperty::FontWeight(line.font_weight));
        }
        if line.font_style != root.font_style {
            changes.push(parley::StyleProperty::FontStyle(line.font_style));
        }
        if line.letter_spacing != root.letter_spacing {
            changes.push(parley::StyleProperty::LetterSpacing(line.letter_spacing));
        }
        if line.word_spacing != root.word_spacing {
            changes.push(parley::StyleProperty::WordSpacing(line.word_spacing));
        }
        if line.vertical_align != root.vertical_align {
            changes.push(parley::StyleProperty::VerticalAlign(line.vertical_align));
        }
        if !changes.is_empty() {
            builder.set_first_line(text_layout.first_line_end.unwrap_or(usize::MAX), &changes);
            text_layout.first_line_layout = true;
        } else if !text_layout.first_line_styles.is_empty() {
            text_layout.first_line_layout = true;
        }
    }

    // The first build keeps the lines of the layout's last break over the text that did not
    // change, for `BreakLines::resume`. The strut build follows a build of the same content.
    text_layout.text = if strut_build {
        builder.build_into(&mut text_layout.layout)
    } else {
        builder.build_into_keeping_lines(&mut text_layout.layout)
    };
    text_layout.text_nodes = std::mem::take(text_nodes);
    // pyro: the tab stops of preserved tabs (CSS Text 3 § 4.2). The tab's own style has the
    // `tab-size`; a number counts in the advance of a space in the root's first available font
    // (the block container's, not the tab's inline box) plus the root's letter and word spacing.
    // A tab closer than 0.5ch to its stop goes on to the next. Set before ruby inline room and
    // content widths are measured, as each layout of this text has the same stops.
    if text_layout.text.contains('\t') {
        let mut space_style = parley_style.clone();
        space_style.letter_spacing = 0.0;
        space_style.word_spacing = 0.0;
        let mut advance_of = |text: &str| {
            let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &space_style);
            builder.push_text(text);
            let mut layout = builder.build().0;
            layout.break_all_lines(None);
            layout.full_width()
        };
        // The space (U+0020) of the first font that has one: measured between two digits, as a
        // font without spaces may still map U+00A0 (WPT css-text `tab-size-integer-005`).
        let ch = advance_of("0");
        let space = (advance_of("0 0") - 2.0 * ch).max(0.0)
            + (parley_style.letter_spacing + parley_style.word_spacing) * scale;
        text_layout.layout.set_tab_stops(space, ch / 2.0);
    }
    // pyro: the annotations' own layouts, now that the builder has let go of the contexts. They
    // take room in their lines: the spans that hold them are built again with it.
    let mut ruby_levels: std::collections::HashMap<NodeId, (Option<NodeId>, std::ops::Range<usize>, bool)> =
        std::collections::HashMap::new();
    let built: Vec<(TextAnnotation, NodeId, Option<usize>, Option<NodeId>)> = std::mem::take(&mut annotations.found)
        .into_iter()
        .filter_map(|(node_id, kind, holder, base_idx, base_node)| {
            let fl_holder = match &kind {
                TextAnnotationKind::Ruby { base } => annotations.first_line_style(holder, base.start),
                _ => None,
            };
            let (base_text, ruby_base_range) = match &kind {
                TextAnnotationKind::Ruby { base } => (text_layout.text.get(base.clone()), Some(base.clone())),
                _ => (None, None),
            };
            let ruby_container = if matches!(kind, TextAnnotationKind::Ruby { .. }) {
                let is_rtc = |id: NodeId| {
                    nodes[id].data.is_element_with_tag_name(&local_name!("rtc"))
                        || nodes[id].display_style().is_some_and(|d| d == Display::PyroRubyTextContainer)
                };
                if is_rtc(node_id) {
                    Some(node_id)
                } else {
                    Some(nodes[node_id].parent.filter(|&p| is_rtc(p)).unwrap_or(holder))
                }
            } else {
                None
            };
            let prev_ruby_under = ruby_container.and_then(|container| {
                let base_range = ruby_base_range.as_ref()?;
                ruby_levels.get(&holder).and_then(|(last_container, last_base, last_under)| {
                    let same_container = *last_container == Some(container);
                    let overlaps = (base_range.start == last_base.start && base_range.end == last_base.end)
                        || (base_range.start < last_base.end && last_base.start < base_range.end);
                    (same_container || overlaps).then_some((same_container, *last_under))
                })
            });
            let annotation = build_annotation(
                nodes,
                layout_ctx,
                font_ctx,
                scale,
                node_id,
                kind,
                fl_holder.as_deref(),
                base_text,
                prev_ruby_under,
            )?;
            if let (Some(container), Some(base_range)) = (ruby_container, ruby_base_range) {
                let merged_range = match ruby_levels.get(&holder) {
                    Some((last_c, last_b, _)) if *last_c == Some(container) => {
                        last_b.start.min(base_range.start)..last_b.end.max(base_range.end)
                    }
                    _ => base_range,
                };
                ruby_levels.insert(holder, (Some(container), merged_range, annotation.under));
            }
            Some((
                annotation,
                holder,
                base_idx,
                base_node,
            ))
        })
        .collect();
    let space = annotation_room(nodes, &built, scale);
    let (extra, post_tab) = if ruby_extra.is_empty() && post_tab_trail.is_empty() {
        ruby_inline_room(nodes, &mut text_layout.layout, &text_layout.text, &built, scale)
    } else {
        (Vec::new(), Vec::new())
    };
    text_layout.annotations = built.into_iter().map(|(annotation, _, _, _)| annotation).collect();
    if annotation_space.is_empty()
        && ruby_extra.is_empty()
        && post_tab_trail.is_empty()
        && (!space.is_empty() || !extra.is_empty() || !post_tab.is_empty())
    {
        return build_inline_layout_with(
            nodes,
            layout_ctx,
            font_ctx,
            text_layout,
            scale,
            inline_context_root_node_id,
            strut_build,
            &space,
            &extra,
            &post_tab,
            bidi,
        );
    }
    // pyro: the "…" (or the string of `text-overflow: "<string>"`) that `text-overflow` ends an
    // overflowing line with, in the root's own style (its first available font, as in Chromium).
    // (An anonymous block holds lines of its parent: `overflow` and `text-overflow` are the
    // parent's, which the anonymous box's own style does not inherit. A pseudo-element's box
    // is anonymous too and has its own.)
    let ellipsis = root_node_style.as_deref().and_then(|style| line_end_ellipsis(style, false)).or_else(|| {
        let parent = root_node.parent.filter(|_| root_node.is_anonymous())?;
        line_end_ellipsis(&*nodes[parent].primary_styles()?, false)
    });
    let rtl_lines = text_layout.layout.is_rtl();
    text_layout.ellipsis = ellipsis.as_deref().map(|text| {
        let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &parley_style);
        // Its base direction is that of the root's lines (under `unicode-bidi: plaintext`, the
        // one the root's text resolved to).
        builder.set_base_direction(if rtl_lines {
            parley::BaseDirection::Rtl
        } else {
            parley::BaseDirection::Ltr
        });
        builder.push_text(text);
        let mut layout = builder.build().0;
        layout.break_all_lines(None);
        Box::new(layout)
    });
    text_layout.ellipsis_text = ellipsis.unwrap_or_default();
    let line_height_quirk = nodes.line_height_quirk
        && !nodes[inline_context_root_node_id]
            .primary_styles()
            .is_some_and(|s| s.get_box().display.is_list_item());
    text_layout.layout.set_line_height_quirk(line_height_quirk);
    text_layout.layout.set_central_baseline(central_baseline);
    // pyro: the shaped text's content widths, for every layout of it (`TextLayout::
    // content_widths`): a function of the shaped clusters alone while no in-flow inline box, whose
    // size each layout sets, takes part in them. Measured with no text indent; the layout sets its
    // own before it reads them.
    let text_only = text_layout.layout.inline_boxes().all(|inline_box| inline_box.kind != InlineBoxKind::InFlow);
    // (Nor an edge whose width each layout sets: a percentage margin or padding.)
    let text_only = text_only && !bidi_scan.percent_edges;
    text_layout.text_content_widths = text_only.then(|| {
        text_layout.layout.set_text_indent(0.0, IndentOptions::default());
        text_layout.layout.calculate_content_widths()
    });
    text_layout.bidi_controls = bidi || bidi_scan.empty_box_struts;
    // (Not in a multi-column container of a vertical writing mode, which is laid out as one
    // column (`layout::multicol`): what the offset moves out of its column would show there,
    // where the next column covers it.)
    text_layout.relative_spans = bidi_scan.relative;
    text_layout.percent_span_edges = bidi_scan.percent_edges;
    text_layout.span_block_edges = bidi_scan.block_edges;
    return true;

    /// pyro: lays out on one line what an annotation draws: a ruby annotation's content in its
    /// style, or the emphasis mark of an element in its font at half its size (as an `<rt>` has it).
    fn build_annotation(
        nodes: &crate::NodeTree,
        layout_ctx: &mut LayoutContext<TextBrush>,
        font_ctx: &mut FontContext,
        scale: f32,
        node_id: NodeId,
        kind: TextAnnotationKind,
        first_line_holder: Option<&style::properties::ComputedValues>,
        base_text: Option<&str>,
        prev_ruby_under: Option<(bool, bool)>,
    ) -> Option<TextAnnotation> {
        use style::values::specified::text::RubyPosition;
        let node = &nodes[node_id];
        let style = node.primary_styles().or_else(|| {
            // Anonymous `<rt>` for intra-level white space: use a sibling `<rt>`'s style if present.
            let parent = &nodes[node.parent?];
            parent.children.iter().find_map(|&c| {
                let child = &nodes[c];
                (child.data.is_element_with_tag_name(&local_name!("rt"))
                    || child.display_style().is_some_and(|d| d == Display::PyroRubyText))
                    .then(|| child.primary_styles())
                    .flatten()
            })
        }).or_else(|| node.parent.and_then(|p| nodes[p].primary_styles()))?;
        let is_collapsed = matches!(style.clone_visibility(), style::computed_values::visibility::T::Collapse);
        let itext = style.get_inherited_text();
        let mut parley_style = stylo_to_parley::style(node_id, &style);
        // pyro: an annotation is centred over its base by its layout's width and its glyphs are
        // drawn em-wide (`draw_annotation`): no tall upright advances (parley `shape::upright`),
        // as emphasis marks have none (WPT css-text-decor `text-emphasis-style-property-005`).
        parley_style.upright = false;
        let (mut layout, under) = match kind {
            TextAnnotationKind::Ruby { .. } => {
                let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &parley_style);
                if !is_collapsed {
                    let is_rtl = style.clone_direction() == style::computed_values::direction::T::Rtl;
                    builder.set_base_direction(if is_rtl {
                        parley::BaseDirection::Rtl
                    } else {
                        parley::BaseDirection::Ltr
                    });
                    let text_transform = CaseTransform::from_style(&style);
                    let mut text_transformer = TextTransformer::default();
                    let mut nested = FoundAnnotations {
                        in_annotation: true,
                        ..Default::default()
                    };
                    let children = node.before().into_iter().chain(node.children.iter().copied()).chain(node.after());
                    if matches!(node.data, NodeData::Text(_)) {
                        if let NodeData::Text(data) = &node.data {
                            let text = text_transformer.transform(&data.content, &text_transform, &mut builder);
                            let text = text.replace(['\n', '\r'], " ");
                            builder.push_text(&text);
                        }
                    } else {
                        for child_id in children {
                            build_inline_layout_recursive(
                                &mut builder,
                                &mut text_transformer,
                                nodes, node_id,
                                child_id,
                                &text_transform,
                                &mut Vec::new(),
                                &mut false,
                                None,
                                &mut nested,
                                true,
                                &mut BidiScan::default(),
                            );
                        }
                    }
                    // CSS Ruby 1 § 4.4: autohide annotations whose text is identical to their base.
                    if let Some(bt) = base_text {
                        let bt = bt.trim();
                        let rt = builder.text().trim();
                        if !bt.is_empty() && rt == bt {
                            return None;
                        }
                    }
                }
                // pyro: `ruby-position` applies to the annotation container, which inherits it from
                // the `<ruby>` (or is the `<rtc>`): an `<rt>`'s own value does not move it, as in
                // Chromium (WPT css-inline `text-box-trim-ruby-start-001`).
                let position = first_line_holder
                    .map(|s| s.get_inherited_text().ruby_position)
                    .or_else(|| {
                        node.parent
                            .and_then(|parent| nodes[parent].primary_styles())
                            .map(|parent| parent.get_inherited_text().ruby_position)
                    })
                    .unwrap_or(itext.ruby_position);
                let under = match (position, prev_ruby_under) {
                    (_, Some((true, same_level_under))) => same_level_under,
                    (RubyPosition::AlternateOver | RubyPosition::AlternateUnder, Some((false, prev_under))) => !prev_under,
                    (RubyPosition::Under | RubyPosition::AlternateUnder, _) => true,
                    _ => false,
                };
                let (mut layout, _) = builder.build();
                // Resolve definite sizes on InFlow inline boxes inside `<rt>` (e.g. `<rt><div style="width: 160px; height: 20px"></div></rt>`).
                if !node.data.is_element_with_tag_name(&local_name!("rtc")) {
                    let vertical = style.writing_mode.is_vertical();
                    for ibox in layout.inline_boxes_mut() {
                        if ibox.kind != InlineBoxKind::InFlow {
                            continue;
                        }
                        let Some(child_style) = nodes[NodeId::from_u64(ibox.id)].primary_styles() else {
                            continue;
                        };
                        use style::values::computed::{Margin, Size};
                        use style::values::generics::length::GenericMargin;
                        let pos = child_style.get_position();
                        let b = child_style.get_border();
                        let p = child_style.get_padding();
                        let m = child_style.get_margin();
                        let border_w = |w: &style::values::computed::BorderSideWidth, s: style::values::computed::BorderStyle| {
                            if s.none_or_hidden() { 0.0 } else { w.0.to_f32_px() }
                        };
                        let pad_w = |lp: &style::values::computed::LengthPercentage| lp.to_length().map_or(0.0, |l| l.px());
                        let margin_w = |mg: &Margin| match mg {
                            GenericMargin::LengthPercentage(lp) => lp.to_length().map_or(0.0, |l| l.px()),
                            _ => 0.0,
                        };
                        let bp_h = border_w(&b.border_left_width, b.border_left_style)
                            + border_w(&b.border_right_width, b.border_right_style)
                            + pad_w(&p.padding_left.0)
                            + pad_w(&p.padding_right.0);
                        let bp_v = border_w(&b.border_top_width, b.border_top_style)
                            + border_w(&b.border_bottom_width, b.border_bottom_style)
                            + pad_w(&p.padding_top.0)
                            + pad_w(&p.padding_bottom.0);
                        let m_h = margin_w(&m.margin_left) + margin_w(&m.margin_right);
                        let m_v = margin_w(&m.margin_top) + margin_w(&m.margin_bottom);
                        let content_box = pos.box_sizing == style::computed_values::box_sizing::T::ContentBox;
                        let phys_w = match pos.width {
                            Size::LengthPercentage(ref lp) => lp.0.to_length().map(|l| l.px() + if content_box { bp_h } else { 0.0 } + m_h),
                            _ => None,
                        };
                        let phys_h = match pos.height {
                            Size::LengthPercentage(ref lp) => lp.0.to_length().map(|l| l.px() + if content_box { bp_v } else { 0.0 } + m_v),
                            _ => None,
                        };
                        let (inline_len, block_len) = if vertical { (phys_h, phys_w) } else { (phys_w, phys_h) };
                        if ibox.width == 0.0 && let Some(w) = inline_len {
                            ibox.width = (w.max(0.0)) * scale;
                        }
                        if ibox.height == 0.0 && let Some(h) = block_len {
                            ibox.height = (h.max(0.0)) * scale;
                        }
                    }
                }
                (layout, under)
            }
            TextAnnotationKind::Emphasis => emphasis_layout(layout_ctx, font_ctx, scale, &style, parley_style)?,
        };
        layout.break_all_lines(None);
        Some(TextAnnotation { node_id, kind, under, layout: Box::new(layout) })
    }

    /// pyro: the head (`tail: false`) or the tail of the split inline `node_id`, in its span:
    /// a head has its start, a tail its end (`construct::split_inline_part`).
    #[allow(clippy::too_many_arguments)]
    fn build_split_part(
        builder: &mut TreeBuilder<TextBrush>,
        text_transformer: &mut TextTransformer,
        nodes: &crate::NodeTree,
        node_id: NodeId,
        tail: bool,
        text_nodes: &mut Vec<(NodeId, std::ops::Range<usize>)>,
        strut: &mut bool,
        first_letter: Option<&FirstLetterSplit>,
        annotations: &mut FoundAnnotations,
        bidi: bool,
        bidi_scan: &mut BidiScan,
    ) {
        let node = &nodes[node_id];
        let Some(style) = node.primary_styles() else {
            return;
        };
        let text_transform = CaseTransform::from_style(&style);
        let parley_style = stylo_to_parley::style(node_id, &style);
        let rtl = style.clone_direction() == style::computed_values::direction::T::Rtl;
        let trim = style.get_text().white_space_trim;
        if !tail && trim.contains(WhiteSpaceTrim::DISCARD_BEFORE) {
            builder.discard_pending_whitespace();
        }
        let end = open_span(builder, nodes, node_id, node.parent, &style, !tail, tail, bidi, bidi_scan, strut);
        drop(style);
        if !tail && trim.contains(WhiteSpaceTrim::DISCARD_INNER) {
            builder.discard_next_whitespace();
        }
        if !tail
            && push_inside_marker(
                builder,
                text_transformer,
                nodes,
                node,
                &parley_style,
                rtl,
                annotations,
                bidi,
                bidi_scan,
            )
        {
            *strut = false;
        }
        bidi_scan.split_pieces.push((node_id, !tail, tail));
        let (part, nested) = crate::layout::construct::split_inline_part(nodes, node_id, tail);
        if let (true, Some(nested)) = (tail, nested) {
            crate::util::ensure_stack(|| build_split_part(
                builder, text_transformer, nodes, nested, true, text_nodes, strut, first_letter, annotations, bidi,
                bidi_scan,
            ));
        }
        for child_id in part {
            crate::util::ensure_stack(|| build_inline_layout_recursive(
                builder, text_transformer, nodes, node_id, child_id, &text_transform, text_nodes, strut, first_letter, annotations,
                bidi, bidi_scan,
            ));
        }
        if let (false, Some(nested)) = (tail, nested) {
            crate::util::ensure_stack(|| build_split_part(
                builder, text_transformer, nodes, nested, false, text_nodes, strut, first_letter, annotations, bidi,
                bidi_scan,
            ));
        }
        if tail && trim.contains(WhiteSpaceTrim::DISCARD_INNER) {
            builder.discard_pending_whitespace();
        }
        close_span(builder, end, bidi, bidi_scan);
        if tail && trim.contains(WhiteSpaceTrim::DISCARD_AFTER) {
            builder.discard_next_whitespace();
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// pyro: builds `node_id`'s inline content, with the scroll pseudo-element boxes generated
    /// beside it (`scroll_markers`) before and after it, unless `container` (whose box list holds
    /// `node_id`'s box) placed them already (`scroll_markers::siblings_of`).
    #[allow(clippy::too_many_arguments)]
    fn build_inline_layout_recursive(
        builder: &mut TreeBuilder<TextBrush>,
        text_transformer: &mut TextTransformer,
        nodes: &crate::NodeTree,
        container: NodeId,
        node_id: NodeId,
        parent_text_transform: &CaseTransform,
        text_nodes: &mut Vec<(NodeId, std::ops::Range<usize>)>,
        strut: &mut bool,
        first_letter: Option<&FirstLetterSplit>,
        annotations: &mut FoundAnnotations,
        bidi: bool,
        bidi_scan: &mut BidiScan,
    ) {
        match crate::layout::scroll_markers::siblings_of(nodes, container, &nodes[node_id]) {
            None => build_inline_layout_node(
                builder, text_transformer, nodes, node_id, parent_text_transform, text_nodes, strut, first_letter,
                annotations, bidi, bidi_scan,
            ),
            Some((before, after)) => {
                for id in before.into_iter().chain(std::iter::once(node_id)).chain(after) {
                    build_inline_layout_node(
                        builder, text_transformer, nodes, id, parent_text_transform, text_nodes, strut, first_letter,
                        annotations, bidi, bidi_scan,
                    );
                }
            }
        }
        if let Some(ib) = nodes[node_id].interest_button() {
            build_inline_layout_node(
                builder, text_transformer, nodes, ib, parent_text_transform, text_nodes, strut, first_letter,
                annotations, bidi, bidi_scan,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_ruby_annotation(
        builder: &mut TreeBuilder<TextBrush>,
        text_transformer: &mut TextTransformer,
        nodes: &crate::NodeTree,
        node_id: NodeId,
        text_transform: &CaseTransform,
        text_nodes: &mut Vec<(NodeId, std::ops::Range<usize>)>,
        strut: &mut bool,
        first_letter: Option<&FirstLetterSplit>,
        annotations: &mut FoundAnnotations,
        bidi: bool,
        bidi_scan: &mut BidiScan,
    ) {
        let node = &nodes[node_id];
        let Some(element_data) = node.element_data() else {
            return;
        };
        let tag_name = &element_data.name.local;
        let style = node.primary_styles();
        bidi_scan.relative |= style
            .as_deref()
            .is_some_and(|s| matches!(s.clone_position(), PositionProperty::Relative | PositionProperty::Sticky));
        if annotations.ruby_state.ruby.is_none() {
            annotations.ruby_state.ruby = Some(node.parent.unwrap_or(node_id));
            annotations.ruby_state.anon_ruby = true;
        }
        annotations.flush_anon_base(builder);
        let is_rtc_container = (*tag_name == local_name!("rtc")
            || style.as_deref().is_some_and(|s| s.clone_display().is_pyro_ruby_text_container()))
            && node.children.iter().any(|&c| {
                let child = &nodes[c];
                child.data.is_element_with_tag_name(&local_name!("rt"))
                    || child
                        .primary_styles()
                        .is_some_and(|s| s.clone_display() == Display::PyroRubyText)
            });
        if is_rtc_container {
            annotations.ruby_state.in_annotations = true;
            annotations.ruby_state.rt_idx = 0;
            let prev_rtc = annotations.ruby_state.rtc_rt_idx.replace(0);
            let span_style = style
                .as_deref()
                .map(|s| stylo_to_parley::style(node.id, s))
                .unwrap_or_else(|| parley::TextStyle {
                    white_space_collapse: WhiteSpaceCollapse::Collapse,
                    ..Default::default()
                });
            builder.push_style_span(span_style);
            let children = node.before().into_iter().chain(node.children.iter().copied()).chain(node.after());
            for child_id in children {
                crate::util::ensure_stack(|| build_inline_layout_recursive(
                    builder,
                    text_transformer,
                    nodes, node_id,
                    child_id,
                    text_transform,
                    text_nodes,
                    strut,
                    first_letter,
                    annotations,
                    bidi,
                    bidi_scan,
                ));
            }
            builder.pop_style_span();
            annotations.ruby_state.rtc_rt_idx = prev_rtc;
        } else {
            // pyro: a ruby annotation of the text since its base started, drawn
            // over that text rather than in the line (`TextAnnotation`).
            let is_rtc = *tag_name == local_name!("rtc");
            if is_rtc {
                annotations.ruby_state.rt_idx = 0;
            }
            let improperly_in_rbc = node.parent.is_some_and(|pid| {
                let p = &nodes[pid];
                p.element_data().is_some_and(|el| &*el.name.local == "rbc")
                    || p.display_style().is_some_and(|d| d.is_pyro_ruby_base_container())
            });
            if improperly_in_rbc {
                let end = builder.text().len();
                let base_idx = annotations.alloc_base_idx();
                let (w, _, _) = ruby_extra_of(&annotations.ruby_extra, base_idx);
                if w > 0.0 {
                    let scale = builder.scale();
                    builder.push_inline_box(InlineBox {
                        id: node_id.as_u64(),
                        kind: InlineBoxKind::SpanStart,
                        index: 0,
                        width: w * scale,
                        height: 0.0,
                        baseline: None,
                        vertical_align: Default::default(),
                        rtl: false,
                        central: false,
                        glue: false,
                        clone: false,
                    });
                    builder.push_inline_box(InlineBox {
                        id: node_id.as_u64(),
                        kind: InlineBoxKind::SpanEnd,
                        index: 0,
                        width: 0.0,
                        height: 0.0,
                        baseline: None,
                        vertical_align: Default::default(),
                        rtl: false,
                        central: false,
                        glue: false,
                        clone: false,
                    });
                    builder.push_empty_box_strut();
                    bidi_scan.empty_box_struts = true;
                }
                let holder = annotations.ruby_state.ruby.unwrap_or(node_id);
                annotations.found.push((node_id, TextAnnotationKind::Ruby { base: end..end }, holder, Some(base_idx), None));
            } else {
                let pushed_strut = annotations.annotate_ruby_base(node_id, builder, is_rtc);
                bidi_scan.empty_box_struts |= pushed_strut;
            }
            // pyro: its absolutely positioned and floating descendants (its `::before` and
            // `::after` too) are no annotation text: they are positioned as out of flow boxes of
            // this line, at the annotation's place (CSS Ruby 1 § 2.4; WPT css-contain
            // `contain-layout-004`, `-005`).
            let mut stack: Vec<NodeId> =
                node.before().into_iter().chain(node.children.iter().copied()).chain(node.after()).collect();
            stack.reverse();
            while let Some(id) = stack.pop() {
                let child = &nodes[id];
                let Some(cs) = child.primary_styles() else { continue };
                if cs.clone_display().is_none() {
                    continue;
                }
                let box_kind = if cs.clone_position().is_absolutely_positioned() {
                    Some(InlineBoxKind::OutOfFlow)
                } else if cs.clone_float().is_floating() {
                    Some(InlineBoxKind::CustomOutOfFlow)
                } else {
                    None
                };
                if let Some(kind) = box_kind {
                    builder.push_inline_box(InlineBox {
                        id: id.as_u64(),
                        kind,
                        index: 0,
                        width: 0.0,
                        height: 0.0,
                        baseline: None,
                        vertical_align: Default::default(),
                        rtl: false,
                        central: false,
                        glue: false,
                        clone: false,
                    });
                    continue;
                }
                let mut kids: Vec<NodeId> =
                    child.before().into_iter().chain(child.children.iter().copied()).chain(child.after()).collect();
                kids.reverse();
                stack.extend(kids);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_inline_layout_node(
        builder: &mut TreeBuilder<TextBrush>,
        text_transformer: &mut TextTransformer,
        nodes: &crate::NodeTree,
        node_id: NodeId,
        parent_text_transform: &CaseTransform,
        text_nodes: &mut Vec<(NodeId, std::ops::Range<usize>)>,
        strut: &mut bool,
        first_letter: Option<&FirstLetterSplit>,
        annotations: &mut FoundAnnotations,
        bidi: bool,
        bidi_scan: &mut BidiScan,
    ) {
        let node = &nodes[node_id];

        let style = node.primary_styles();
        let style = style.as_ref();

        let text_transform = style
            .map(|s| CaseTransform::from_style(s))
            .unwrap_or(CaseTransform::NONE);

        match &node.data {
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // if the input type is hidden, hide it
                if *element_data.name.local == *"input" {
                    if let Some("hidden") = element_data.attr(local_name!("type")) {
                        return;
                    }
                }

                // pyro: `<wbr>` is a soft wrap opportunity (HTML § 15.3.3: as U+200B ZERO WIDTH
                // SPACE), also under `word-break: keep-all` and in CJK text.
                if element_data.name.local.eq_str_ignore_ascii_case("wbr")
                    && element_data.name.ns == markup5ever::ns!(html)
                    && !node
                        .display_style()
                        .is_some_and(|d| matches!(d.inside(), DisplayInside::None))
                {
                    let wst = node.primary_styles().and_then(|style| word_space_char(&style));
                    let before_break = bidi_scan
                        .root_id
                        .is_some_and(|root_id| precedes_forced_break(nodes, node_id, root_id));
                    push_word_spaces(builder, "\u{200B}", wst, false, true, before_break, false, bidi_scan);
                    return;
                }

                if node.is_line_break() {
                    if style.is_some_and(|s| {
                        s.flags.contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
                    }) {
                        return;
                    }
                    // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                    // TODO: update span id for br spans
                    // pyro: in quirks mode a `<br>` alone on its line sets the line's height with its
                    // own line height (Quirks Mode §3.3; Blink's `LayoutBR`).
                    let br_line_height = style
                        .filter(|_| bidi_scan.line_height_quirk)
                        .map(|s| crate::stylo_to_parley::style(node_id, s).line_height);
                    match br_line_height {
                        Some(line_height) => builder.push_style_modification_span(&[
                            parley::StyleProperty::WhiteSpaceCollapse(WhiteSpaceCollapse::Preserve),
                            parley::StyleProperty::LineHeight(line_height),
                        ]),
                        None => builder.push_style_modification_span(&[
                            parley::StyleProperty::WhiteSpaceCollapse(WhiteSpaceCollapse::Preserve),
                        ]),
                    }
                    if node.primary_styles().is_some_and(|style| {
                        style.clone_clear() != style::computed_values::clear::T::None
                    }) {
                        bidi_scan.br_clears.push((builder.text().len(), node_id));
                    }
                    bidi_scan.br_offsets.push((builder.text().len(), node_id));
                    builder.push_text("\n");
                    bidi_scan.last_break_len = builder.text().len();
                    builder.pop_style_span();
                    if bidi {
                        reopen_bidi_controls(builder, bidi_scan);
                    }
                    text_transformer.word_break(builder);
                    return;
                }

                let display = node.display_style().unwrap_or(Display::inline());
                let position = style
                    .map(|s| s.clone_position())
                    .unwrap_or(PositionProperty::Static);
                let float = style.map(|s| s.clone_float()).unwrap_or(Float::None);
                if annotations.in_annotation && (position.is_absolutely_positioned() || float.is_floating()) {
                    return;
                }
                let box_kind = if position.is_absolutely_positioned() {
                    InlineBoxKind::OutOfFlow
                } else if float.is_floating() {
                    InlineBoxKind::CustomOutOfFlow
                } else {
                    InlineBoxKind::InFlow
                };

                match (display.outside(), display.inside()) {
                    (DisplayOutside::None, DisplayInside::None) => {
                        // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                    }
                    (DisplayOutside::None, DisplayInside::Contents) => {
                        // pyro: the element has no box, but its text takes its styles (font, spacing,
                        // white space, and through the brush its colour), as in Blink (WPT css-display
                        // `display-contents-text-inherit`, `-line-height`, a slot's text,
                        // css-shadow `reslot-text-inheritance`). Upstream took only its white space.
                        match style {
                            Some(s) => builder.push_style_span(contents_style(nodes, node.id, s)),
                            None => builder.push_style_modification_span(&[]),
                        }
                        // pyro: with its `::before` and `::after`.
                        let children = node.before().into_iter().chain(node.children.iter().copied()).chain(node.after());
                        for child_id in children {
                            // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                            crate::util::ensure_stack(|| build_inline_layout_recursive(
                                builder,
                                text_transformer,
                                nodes, node_id,
                                child_id,
                                &text_transform,
                                text_nodes,
                                strut,
                                first_letter,
                                annotations,
                                bidi,
                                bidi_scan,
                            ));
                        }
                        builder.pop_style_span();
                    }
                    (DisplayOutside::Inline, DisplayInside::Flow) => {
                        let tag_name = &element_data.name.local;

                        if is_inline_box(element_data) {
                            if box_kind == InlineBoxKind::InFlow {
                                bidi_scan.record_atomic(builder.text().len());
                                text_transformer.word_break(builder);
                                if std::mem::take(strut) {
                                    builder.push_text("\u{2060}");
                                }
                            }
                            builder.push_inline_box(InlineBox {
                                id: node_id.as_u64(),
                                kind: box_kind,
                                // Overridden by push_inline_box method
                                index: 0,
                                // Width and height are set during layout
                                width: 0.0,
                                height: 0.0,
                                baseline: None,
                                vertical_align: node
                                    .primary_styles()
                                    .map(|s| stylo_to_parley::vertical_align(&s))
                                    .unwrap_or_default(),
                                rtl: false,
                                central: false,
                                glue: false,
                                clone: false,
                            });
                        } else if annotations.is_ruby_annotation_element(nodes, node.parent, node_id, tag_name, style.map(|v| &***v)) {
                            push_ruby_annotation(
                                builder,
                                text_transformer,
                                nodes,
                                node_id,
                                &text_transform,
                                text_nodes,
                                strut,
                                first_letter,
                                annotations,
                                bidi,
                                bidi_scan,
                            );
                            if annotations.ruby_state.anon_ruby
                                && node.parent == annotations.ruby_state.ruby
                                && !has_following_internal_ruby_sibling(nodes, node.parent, node_id)
                            {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state = RubySegmentState::default();
                            }
                        } else {
                            // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                            let mut style = node
                                .primary_styles()
                                .map(|s| stylo_to_parley::style(node.id, &s))
                                .unwrap_or_else(|| parley::TextStyle {
                                    white_space_collapse: WhiteSpaceCollapse::Collapse,
                                    ..Default::default()
                                });
                            style.annotation_space = space_of(&annotations.space, node_id);
                            if let Some((html_id, wm)) = bidi_scan.principal_wm
                                && node.parent == Some(html_id)
                                && let Some(computed) = node.primary_styles()
                            {
                                style.vertical = wm.is_vertical() && !wm.is_sideways();
                                style.upright = style.vertical
                                    && computed.get_inherited_box().text_orientation
                                        == style::properties::longhands::text_orientation::computed_value::T::Upright;
                            }
                            if let Some(computed) = node.primary_styles() {
                                style.text_box_trim = crate::layout::text_box::span_trim(&computed);
                                // pyro: an inline bidi isolate breaks shaping at its edges (CSS
                                // Text 3 § 7.3). A `<ruby>` (an inline box here; an author may
                                // isolate it, as the UA sheet's `rb` and `rtc` are) lays its bases out
                                // as one text.
                                use style::computed_values::unicode_bidi::T as UnicodeBidi;
                                // pyro: CSS Text 4 `wrap-inside: avoid` on it and the inline boxes around
                                // it in this inline formatting context.
                                style.wrap_avoid_depth = {
                                    let mut depth = 0u8;
                                    let mut id = Some(node_id);
                                    while let Some(ancestor) = id.map(|id| &nodes[id]) {
                                        let Some(s) = ancestor.primary_styles() else { break };
                                        if s.clone_display().without_ruby() != style::values::computed::Display::Inline {
                                            break;
                                        }
                                        if s.get_text().wrap_inside == style::values::computed::WrapInside::Avoid {
                                            depth = depth.saturating_add(1);
                                        }
                                        id = ancestor.parent;
                                    }
                                    depth
                                };
                                style.isolates = !matches!(*tag_name, local_name!("ruby") | local_name!("rb") | local_name!("rtc"))
                                    && matches!(
                                        computed.clone_unicode_bidi(),
                                        UnicodeBidi::Isolate | UnicodeBidi::IsolateOverride | UnicodeBidi::Plaintext
                                    );
                            }

                            // pyro: CSS Text 4 `white-space-trim`.
                            let trim = node.primary_styles().map_or(WhiteSpaceTrim::NONE, |s| s.get_text().white_space_trim);
                            if trim.contains(WhiteSpaceTrim::DISCARD_BEFORE) {
                                builder.discard_pending_whitespace();
                            }
                            let span_upright = style.upright;
                            let marker_style = style.clone();
                            builder.push_style_span(style);
                            if trim.contains(WhiteSpaceTrim::DISCARD_INNER) {
                                builder.discard_next_whitespace();
                            }
                            // pyro: emphasis marks over the span's own text; a `<ruby>`'s first
                            // base starts here.
                            if let Some(style) = node.primary_styles() {
                                annotations.enter(node_id, &style);
                            }
                            let is_ruby = *tag_name == local_name!("ruby")
                                || node.primary_styles().is_some_and(|s| {
                                    matches!(s.clone_display(), Display::PyroRuby | Display::PyroBlockRuby)
                                });
                            let is_rbc = !is_ruby
                                && (&**tag_name == "rbc"
                                    || node.display_style().is_some_and(|d| d.is_pyro_ruby_base_container()));
                            let is_explicit_rb = !is_ruby
                                && !is_rbc
                                && (*tag_name == local_name!("rb")
                                    || node.display_style().is_some_and(|d| d.is_pyro_ruby_base()));
                            if !is_ruby
                                && !is_rbc
                                && !is_explicit_rb
                                && annotations.ruby_state.anon_ruby
                                && node.parent == annotations.ruby_state.ruby
                            {
                                // Non-ruby inline content breaks out of an anonymous `<ruby>`.
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state = RubySegmentState::default();
                            } else if (is_rbc || is_explicit_rb) && annotations.ruby_state.ruby.is_none() {
                                annotations.ruby_state.ruby = Some(node.parent.unwrap_or(node_id));
                                annotations.ruby_state.anon_ruby = true;
                            }
                            let is_direct_base_child = annotations.is_direct_ruby_base_child(node.parent, nodes);
                            let explicit_rb_start = if is_direct_base_child && is_explicit_rb {
                                annotations.flush_anon_base(builder);
                                if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                                    annotations.ruby_state.reset_segment();
                                }
                                let base_idx = annotations.alloc_base_idx();
                                Some((base_idx, builder.text().len(), builder.has_pending_whitespace()))
                            } else if is_direct_base_child && is_rbc {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state.reset_segment();
                                None
                            } else if is_direct_base_child {
                                if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                                    annotations.flush_anon_base(builder);
                                    annotations.ruby_state.reset_segment();
                                }
                                annotations.open_anon_base_if_needed(builder, false);
                                None
                            } else {
                                None
                            };
                            let outer_ruby = is_ruby.then(|| annotations.enter_ruby(node_id));

                            bidi_scan.relative |= node.primary_styles().is_some_and(|style| {
                                matches!(style.clone_position(), PositionProperty::Relative | PositionProperty::Sticky)
                                    || crate::layout::inline::relative::effect_entry(&style)
                            });
                            bidi_scan.block_edges |= node.primary_styles().is_some_and(|style| has_block_edges(&style));
                            // pyro: the bidi formatting characters its `unicode-bidi` stands for,
                            // around its edges, as Blink places them.
                            let controls = node.primary_styles().and_then(|style| {
                                let controls = bidi_controls(&style, span_upright)?;
                                bidi_scan.controls = true;
                                bidi_scan.rtl |= !span_upright && style.clone_direction() == style::computed_values::direction::T::Rtl;
                                Some(controls)
                            });
                            if let (true, Some((start, _))) = (bidi, controls) {
                                start.iter().for_each(|&c| builder.push_bidi_control(c));
                                bidi_scan.open_controls.push(start);
                            }
                            let held = (builder.text().len(), bidi_scan.atomic_boxes);

                            // pyro: the span's inline-axis margin, border and padding take space
                            // at its start and its end (CSS 2.1 9.4.2): an edge box at each, inside
                            // the span's style, when there is any.
                            let wm_override = bidi_scan
                                .principal_wm
                                .filter(|&(html_id, _)| node.parent == Some(html_id))
                                .map(|(_, wm)| wm);
                            let is_ruby_level_container = node
                                .display_style()
                                .is_some_and(|d| d.is_ruby_level_container());
                            let (start_edge, end_edge, percent, has_inline_bp) = if is_ruby_level_container {
                                (None, None, false, false)
                            } else {
                                // pyro: on the first line, with its `::first-line` style there.
                                match annotations.first_line_style(node_id, builder.text().len()) {
                                    Some(s) => {
                                        let (st, en, pct) = span_edge_widths_with_wm(&s, 0.0, wm_override.unwrap_or(s.writing_mode));
                                        (st, en, pct, span_has_inline_border_or_padding(&s))
                                    }
                                    None => node
                                        .primary_styles()
                                        .map(|s| {
                                            let (st, en, pct) = span_edge_widths_with_wm(&s, 0.0, wm_override.unwrap_or(s.writing_mode));
                                            (st, en, pct, span_has_inline_border_or_padding(&s))
                                        })
                                        .unwrap_or((None, None, false, false)),
                                }
                            };
                            let (ruby_lead, ruby_trail, ruby_ws) = if let Some((base_idx, _, _)) = explicit_rb_start {
                                ruby_extra_of(&annotations.ruby_extra, base_idx)
                            } else {
                                (0.0, 0.0, 0.0)
                            };
                            if ruby_ws > 0.0 {
                                builder.push_style_modification_span(&[parley::StyleProperty::WordSpacing(
                                    marker_style.word_spacing + ruby_ws,
                                )]);
                            }
                            let start_edge = if ruby_lead > 0.0 {
                                Some(start_edge.unwrap_or(0.0) + ruby_lead)
                            } else {
                                start_edge
                            };
                            let end_edge = if ruby_trail > 0.0 {
                                Some(end_edge.unwrap_or(0.0) + ruby_trail)
                            } else {
                                end_edge
                            };
                            bidi_scan.percent_edges |= percent;
                            let scale = builder.scale();
                            let rtl = node.primary_styles().is_some_and(|style| {
                                style.clone_direction() == style::computed_values::direction::T::Rtl
                            });
                            let clone = node.primary_styles().is_some_and(|style| {
                                style.get_border().box_decoration_break
                                    == style::values::computed::BoxDecorationBreak::Clone
                            });
                            let edge = |kind, width: f32| InlineBox {
                                id: node_id.as_u64(),
                                kind,
                                index: 0,
                                width: width * scale,
                                height: 0.0,
                                baseline: None,
                                vertical_align: Default::default(),
                                rtl,
                                central: false,
                                glue: false,
                                clone,
                            };
                            let both = (start_edge.is_some() || end_edge.is_some())
                                && (rtl || clone || bidi || span_contains_rtl_char(nodes, node_id));
                            if start_edge.is_some() || both {
                                builder.push_inline_box(edge(InlineBoxKind::SpanStart, start_edge.unwrap_or(0.0)));
                            }
                            // A span with such an edge is not empty: its line has the strut.
                            // In quirks mode (Quirks Mode §3.3), non-zero inline border or padding
                            // makes an inline box count as content (even if empty), while margin alone does not.
                            if bidi_scan.line_height_quirk {
                                if has_inline_bp {
                                    *strut = false;
                                    builder.push_text("\u{2060}");
                                }
                            } else if (start_edge.is_some() || end_edge.is_some()) && std::mem::take(strut) {
                                builder.push_text("\u{2060}");
                            }
                            if push_inside_marker(
                                builder,
                                text_transformer,
                                nodes,
                                node,
                                &marker_style,
                                rtl,
                                annotations,
                                bidi,
                                bidi_scan,
                            ) {
                                *strut = false;
                            }

                            if let Some(before_id) = node.before() {
                                crate::util::ensure_stack(|| build_inline_layout_recursive(
                                    builder,
                                    text_transformer,
                                    nodes, node_id,
                                    before_id,
                                    &text_transform,
                                    text_nodes,
                                    strut,
                                    first_letter,
                                    annotations,
                                    bidi,
                                    bidi_scan,
                                ));
                            }

                            for child_id in node.children.iter().copied() {
                                crate::util::ensure_stack(|| build_inline_layout_recursive(
                                    builder,
                                    text_transformer,
                                    nodes, node_id,
                                    child_id,
                                    &text_transform,
                                    text_nodes,
                                    strut,
                                    first_letter,
                                    annotations,
                                    bidi,
                                    bidi_scan,
                                ));
                            }
                            if let Some(after_id) = node.after() {
                                crate::util::ensure_stack(|| build_inline_layout_recursive(
                                    builder,
                                    text_transformer,
                                    nodes, node_id,
                                    after_id,
                                    &text_transform,
                                    text_nodes,
                                    strut,
                                    first_letter,
                                    annotations,
                                    bidi,
                                    bidi_scan,
                                ));
                            }

                            if let Some(outer_ruby) = outer_ruby {
                                annotations.flush_anon_base(builder);
                                annotations.exit_ruby(outer_ruby);
                            } else if is_rbc {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state.after_rbc = true;
                            } else if annotations.ruby_state.anon_ruby && annotations.ruby_state.ruby == Some(node_id) {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state = RubySegmentState::default();
                            }
                            if let Some((base_idx, start, pending)) = explicit_rb_start {
                                let direct_text_tail = node.children.last().is_some_and(|&c| nodes[c].text_data().is_some());
                                annotations.push_explicit_base(
                                    base_idx,
                                    node_id,
                                    start,
                                    builder.text(),
                                    pending,
                                    builder.has_pending_whitespace() && direct_text_tail,
                                );
                            }
                            if !is_ruby
                                && annotations.ruby_state.anon_ruby
                                && node.parent == annotations.ruby_state.ruby
                                && !has_following_internal_ruby_sibling(nodes, node.parent, node_id)
                            {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state = RubySegmentState::default();
                            }
                            if ruby_ws > 0.0 {
                                builder.pop_style_span();
                            }
                            // pyro: a span that holds nothing still has its strut in the line (CSS
                            // 2.1 § 10.8: its font and line height count in the line's height).
                            if trim.contains(WhiteSpaceTrim::DISCARD_INNER) {
                                builder.discard_pending_whitespace();
                            }
                            if held == (builder.text().len(), bidi_scan.atomic_boxes) && !bidi_scan.line_height_quirk {
                                builder.push_empty_box_strut();
                                bidi_scan.empty_box_struts = true;
                            }
                            if end_edge.is_some() || both {
                                builder.push_inline_box(edge(InlineBoxKind::SpanEnd, end_edge.unwrap_or(0.0)));
                            }
                            if let (true, Some((_, end))) = (bidi, controls) {
                                end.iter().for_each(|&c| builder.push_bidi_control(c));
                                bidi_scan.open_controls.pop();
                            }
                            builder.pop_style_span();
                            if has_next_inline_sibling(nodes, node_id)
                                && let Some(parent_style) = node.parent.and_then(|p| nodes.get(p)?.primary_styles())
                                && let Some(space) = phrase_space_char(&parent_style)
                            {
                                let before = text_before(builder.text(), is_phrase_char);
                                let after = text_after(nodes, node_id, is_phrase_char);
                                if !before.is_empty()
                                    && !after.is_empty()
                                    && phrase_boundaries("", &before, &after).contains(&before.len())
                                {
                                    let mut buf = [0u8; 4];
                                    builder.push_text(space.encode_utf8(&mut buf));
                                }
                            }
                            if trim.contains(WhiteSpaceTrim::DISCARD_AFTER) {
                                builder.discard_next_whitespace();
                            }
                        }
                    }
                    // Inline box
                    (_, _) => {
                        // Inside a ruby annotation layout (e.g. `<rt><span style="writing-mode: horizontal-tb">X</span></rt>`),
                        // orthogonal inline spans have no separate Taffy inline-block layout; recurse
                        // inline so their text paints as part of the annotation.
                        if annotations.in_annotation
                            && display.outside() == DisplayOutside::Inline
                            && matches!(display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
                            && (!node.children.is_empty() || node.before().is_some() || node.after().is_some())
                            && !node.element_data().is_some_and(|el| {
                                crate::layout::replaced::is_replaced(el)
                                    || crate::layout::replaced::is_inline_box(el)
                            })
                        {
                            if let Some(style) = node.primary_styles() {
                                builder.push_style_span(stylo_to_parley::style(node.id, &style));
                                let children = node.before().into_iter().chain(node.children.iter().copied()).chain(node.after());
                                for child_id in children {
                                    crate::util::ensure_stack(|| build_inline_layout_recursive(
                                        builder,
                                        text_transformer,
                                        nodes,
                                        node_id,
                                        child_id,
                                        &text_transform,
                                        text_nodes,
                                        strut,
                                        first_letter,
                                        annotations,
                                        bidi,
                                        bidi_scan,
                                    ));
                                }
                                builder.pop_style_span();
                            }
                            return;
                        }
                        // Stylo forces `display: inline-block` on `text-combine-upright: all` elements
                        // (`IS_TEXT_COMBINED`), including `<rt>`/`<rb>`. Keep `<rt>` as a ruby annotation
                        // and `<rb>` as an explicit ruby base wrapped around its combined box.
                        let is_combined = box_kind == InlineBoxKind::InFlow
                            && node.primary_styles().is_some_and(|s| {
                                s.flags.contains(style::computed_value_flags::ComputedValueFlags::IS_TEXT_COMBINED)
                            });
                        if (is_combined
                            && annotations.is_ruby_annotation_element(
                                nodes,
                                node.parent,
                                node_id,
                                &element_data.name.local,
                                None,
                            ))
                            || annotations.is_ruby_annotation(&element_data.name.local, style.map(|v| &***v))
                        {
                            push_ruby_annotation(
                                builder,
                                text_transformer,
                                nodes,
                                node_id,
                                &text_transform,
                                text_nodes,
                                strut,
                                first_letter,
                                annotations,
                                bidi,
                                bidi_scan,
                            );
                            return;
                        }
                        let is_combined_rb = is_combined && element_data.name.local == local_name!("rb");
                        let combined_rb_start = if is_combined_rb {
                            if annotations.ruby_state.ruby.is_none() {
                                annotations.ruby_state.ruby = Some(node.parent.unwrap_or(node_id));
                                annotations.ruby_state.anon_ruby = true;
                            }
                            if annotations.is_direct_ruby_base_child(node.parent, nodes) {
                                annotations.flush_anon_base(builder);
                                if annotations.ruby_state.in_annotations {
                                    annotations.ruby_state.reset_segment();
                                }
                                let base_idx = annotations.alloc_base_idx();
                                let (lead, trail, _) = ruby_extra_of(&annotations.ruby_extra, base_idx);
                                let scale = builder.scale();
                                if lead > 0.0 {
                                    builder.push_inline_box(InlineBox {
                                        id: node_id.as_u64(),
                                        kind: InlineBoxKind::SpanStart,
                                        index: 0,
                                        width: lead * scale,
                                        height: 0.0,
                                        baseline: None,
                                        vertical_align: Default::default(),
                                        rtl: false,
                                        central: false,
                                        glue: false,
                                        clone: false,
                                    });
                                }
                                Some((base_idx, builder.text().len(), builder.has_pending_whitespace(), trail))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let is_ruby_base_box_tag_or_display = *element_data.name.local == local_name!("rb")
                            || display.is_pyro_ruby_base()
                            || is_combined;
                        if !is_combined_rb
                            && !is_ruby_base_box_tag_or_display
                            && box_kind == InlineBoxKind::InFlow
                            && annotations.ruby_state.anon_ruby
                            && node.parent == annotations.ruby_state.ruby
                        {
                            annotations.flush_anon_base(builder);
                            annotations.ruby_state = RubySegmentState::default();
                        }
                        let is_direct_base_child = annotations.is_direct_ruby_base_child(node.parent, nodes);
                        let is_ruby_base_box = !is_combined_rb
                            && is_direct_base_child
                            && is_ruby_base_box_tag_or_display;
                        let ruby_base_box = if is_ruby_base_box {
                            annotations.flush_anon_base(builder);
                            if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                                annotations.ruby_state.reset_segment();
                            }
                            let base_idx = annotations.alloc_base_idx();
                            Some((base_idx, builder.text().len()))
                        } else {
                            None
                        };
                        let (ruby_lead, ruby_trail, _) = if let Some((base_idx, _)) = ruby_base_box {
                            ruby_extra_of(&annotations.ruby_extra, base_idx)
                        } else {
                            (0.0, 0.0, 0.0)
                        };
                        let scale = builder.scale();
                        // pyro: a table part in an inline box is in an anonymous inline table: the
                        // table is the box, at its first part (`table_fixup::wrap_inline_table_parts`).
                        let is_table_part = display.outside() == style::values::specified::box_::DisplayOutside::InternalTable
                            && !node.element_data().is_some_and(crate::layout::replaced::is_replaced_for_display_fixup);
                        let (node_id, node) = match is_table_part
                            .then(|| crate::layout::table_fixup::inline_table_of(nodes, node_id))
                            .flatten()
                        {
                            Some((table, true)) => (table, &nodes[table]),
                            Some((_, false)) => return,
                            None => (node_id, node),
                        };
                        // pyro: CSS Text 4 `white-space-trim` around an atomic inline (applies only
                        // to block containers, not inline-flex/grid/table or replaced elements).
                        let trim_block = (box_kind == InlineBoxKind::InFlow
                            && !node.element_data().is_some_and(|el| {
                                crate::layout::replaced::is_replaced(el)
                                    || crate::layout::replaced::is_inline_box(el)
                            })
                            && node.display_style().is_some_and(|d| {
                                matches!(d.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
                            }))
                        .then(|| {
                            node.primary_styles()
                                .map_or(WhiteSpaceTrim::NONE, |s| s.get_text().white_space_trim)
                        })
                        .unwrap_or(WhiteSpaceTrim::NONE);
                        if trim_block.contains(WhiteSpaceTrim::DISCARD_BEFORE) {
                            builder.discard_pending_whitespace();
                        }
                        if box_kind == InlineBoxKind::InFlow {
                            bidi_scan.record_atomic(builder.text().len());
                            text_transformer.word_break(builder);
                            if std::mem::take(strut) {
                                builder.push_text("\u{2060}");
                            }
                            if !is_combined_rb
                                && !is_ruby_base_box
                                && is_direct_base_child
                            {
                                if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                                    annotations.flush_anon_base(builder);
                                    annotations.ruby_state.reset_segment();
                                }
                                annotations.open_anon_base_if_needed(builder, false);
                                annotations.ruby_state.anon_base_node.get_or_insert(node_id);
                            }
                        }
                        if ruby_lead > 0.0 {
                            builder.push_inline_box(InlineBox {
                                id: node_id.as_u64(),
                                kind: InlineBoxKind::SpanStart,
                                index: 0,
                                width: ruby_lead * scale,
                                height: 0.0,
                                baseline: None,
                                vertical_align: Default::default(),
                                rtl: false,
                                central: false,
                                glue: false,
                                clone: false,
                            });
                        }
                        let in_explicit_rb = box_kind == InlineBoxKind::InFlow
                            && (combined_rb_start.is_some()
                                || node.parent.is_some_and(|p| {
                                    let pn = &nodes[p];
                                    let is_rb = pn.element_data().is_some_and(|el| el.name.local == local_name!("rb"))
                                        || pn.display_style().is_some_and(|d| d.is_pyro_ruby_base());
                                    is_rb
                                        && node.primary_styles().is_some_and(|cs| {
                                            pn.primary_styles().is_some_and(|ps| {
                                                cs.writing_mode.is_vertical() != ps.writing_mode.is_vertical()
                                            })
                                        })
                                }));
                        if in_explicit_rb {
                            builder.push_text("\u{2060}");
                        }
                        builder.push_inline_box(InlineBox {
                            id: node_id.as_u64(),
                            kind: box_kind,
                            // Overridden by push_inline_box method
                            index: 0,
                            // Width and height are set during layout
                            width: 0.0,
                            height: 0.0,
                            baseline: None,
                            vertical_align: node
                                .primary_styles()
                                .map(|s| stylo_to_parley::vertical_align(&s))
                                .unwrap_or_default(),
                            rtl: false,
                            central: false,
                            // pyro: `text-combine-upright` text (Stylo makes it a horizontal inline-block in
                            // the vertical line) and blocks inlined inside ruby break lines as glued content.
                            glue: is_combined || style.is_some_and(|s| {
                                s.flags.contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
                            }),
                            clone: false,
                        });
                        if ruby_trail > 0.0 {
                            builder.push_inline_box(InlineBox {
                                id: node_id.as_u64(),
                                kind: InlineBoxKind::SpanEnd,
                                index: 0,
                                width: ruby_trail * scale,
                                height: 0.0,
                                baseline: None,
                                vertical_align: Default::default(),
                                rtl: false,
                                central: false,
                                glue: false,
                                clone: false,
                            });
                        }
                        if let Some((base_idx, start)) = ruby_base_box {
                            annotations.ruby_state.bases.push((base_idx, start..start, Some(node_id), false, false));
                        }
                        if in_explicit_rb {
                            builder.push_text("\u{2060}");
                        }
                        if let Some((base_idx, start, pending, trail)) = combined_rb_start {
                            annotations.push_explicit_base(
                                base_idx,
                                node_id,
                                start,
                                builder.text(),
                                pending,
                                builder.has_pending_whitespace(),
                            );
                            if trail > 0.0 {
                                builder.push_inline_box(InlineBox {
                                    id: node_id.as_u64(),
                                    kind: InlineBoxKind::SpanEnd,
                                    index: 0,
                                    width: trail * scale,
                                    height: 0.0,
                                    baseline: None,
                                    vertical_align: Default::default(),
                                    rtl: false,
                                    central: false,
                                    glue: false,
                                    clone: false,
                                });
                            }
                        }
                        if trim_block.contains(WhiteSpaceTrim::DISCARD_AFTER) {
                            builder.discard_next_whitespace();
                        }
                    }
                };
            }
            NodeData::Text(data) => {
                // pyro: combined text no inline element holds is a box of its own, placed as one
                // letter (`layout::combined_text`, `InlineBox::glue`).
                if let Some(box_id) = data.combined_box.filter(|&id| nodes.get(id).is_some()) {
                    bidi_scan.record_atomic(builder.text().len());
                    text_transformer.word_break(builder);
                    builder.push_inline_box(InlineBox {
                        id: box_id.as_u64(),
                        kind: InlineBoxKind::InFlow,
                        index: 0,
                        width: 0.0,
                        height: 0.0,
                        baseline: None,
                        vertical_align: Default::default(),
                        rtl: false,
                        central: false,
                        glue: true,
                        clone: false,
                    });
                    return;
                }
                // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                // dbg!(&data.content);
                // pyro: white space between two table parts generates no box (`table_fixup`).
                if node.flags.contains(crate::node::NodeFlags::IS_SPACE_BETWEEN_TABLE_PARTS) {
                    return;
                }

                let start = builder.text().len();
                // pyro: `hyphens: auto` adds soft hyphens (`layout::hyphenate`), by the style of
                // the text's parent, to words that may go on in the text before and after.
                let parent_style = node
                    .layout_parent
                    .get()
                    .or(node.parent)
                    .and_then(|parent| nodes.get(parent)?.primary_styles());
                let hyphenates = parent_style.as_ref().is_some_and(|style| {
                    style.get_inherited_text().hyphens == style::values::computed::text::Hyphens::Auto
                });
                let after = if hyphenates { word_after(nodes, node_id) } else { String::new() };
                let hyphenate = |before: &str, text: &str| match &parent_style {
                    Some(style) if hyphenates => {
                        crate::layout::hyphenate::hyphenate(before, text, &after, style).into_owned()
                    }
                    _ => text.to_owned(),
                };
                // pyro: the first letter in a span of the `::first-letter` style.
                let letter = first_letter.and_then(|split| {
                    let range = split.range_for(node_id)?;
                    data.content.get(range.clone())?;
                    let style = nodes.get(split.style_node)?.primary_styles()?.clone();
                    Some((split, range, style))
                });
                let is_ws_only = data.content.chars().all(|c| c != '\u{00A0}' && c.is_whitespace());
                if annotations.ruby_state.anon_ruby
                    && node.parent == annotations.ruby_state.ruby
                    && (!is_ws_only || !has_following_internal_ruby_sibling(nodes, node.parent, node_id))
                {
                    annotations.flush_anon_base(builder);
                    annotations.ruby_state = RubySegmentState::default();
                }
                let is_direct_text_base = annotations.is_direct_ruby_base_child(node.parent, nodes);
                if is_direct_text_base {
                    if is_ws_only && letter.is_none() {
                        let prev_kind = prev_ruby_sibling_kind(nodes, node.parent, node_id);
                        let next_kind = next_ruby_sibling_kind(nodes, node.parent, node_id);
                        if annotations.ruby_state.anon_base.is_some() {
                            match next_kind {
                                None => {
                                    annotations.flush_anon_base(builder);
                                    return;
                                }
                                Some(RubySiblingKind::DirectAnnotation | RubySiblingKind::TextContainer) => {
                                    let text = text_transformer.transform(&data.content, parent_text_transform, builder);
                                    let text = text.replace(['\n', '\r'], " ");
                                    push_text_with_small_caps(builder, &text, parent_style.as_deref().map(|s| &**s), &annotations.post_tab_trail);
                                    annotations.flush_anon_base(builder);
                                    return;
                                }
                                Some(RubySiblingKind::InlineBase) => {
                                    let text = text_transformer.transform(&data.content, parent_text_transform, builder);
                                    let text = text.replace(['\n', '\r'], " ");
                                    push_text_with_small_caps(builder, &text, parent_style.as_deref().map(|s| &**s), &annotations.post_tab_trail);
                                    return;
                                }
                                Some(RubySiblingKind::ExplicitBase | RubySiblingKind::BaseContainer) => {
                                    annotations.flush_anon_base(builder);
                                    if annotations.ruby_state.in_annotations
                                        || annotations.ruby_state.after_rbc
                                        || prev_kind == Some(RubySiblingKind::BaseContainer)
                                        || next_kind == Some(RubySiblingKind::BaseContainer)
                                    {
                                        annotations.ruby_state.reset_segment();
                                    }
                                    annotations.open_anon_base_if_needed(builder, true);
                                    let text = text_transformer.transform(&data.content, parent_text_transform, builder);
                                    let text = text.replace(['\n', '\r'], " ");
                                    push_text_with_small_caps(builder, &text, parent_style.as_deref().map(|s| &**s), &annotations.post_tab_trail);
                                    annotations.flush_anon_base(builder);
                                    return;
                                }
                            }
                        } else if prev_kind.is_none() || next_kind.is_none() {
                            return;
                        } else {
                            match (prev_kind, next_kind) {
                                (
                                    Some(RubySiblingKind::DirectAnnotation),
                                    Some(RubySiblingKind::DirectAnnotation),
                                ) => {
                                    let next_is_ws = annotations
                                        .ruby_state
                                        .bases
                                        .get(annotations.ruby_state.rt_idx)
                                        .and_then(|(_, r, base_node, _, bare_ws)| {
                                            (*bare_ws && base_node.is_none()).then(|| builder.text().get(r.clone())).flatten()
                                        })
                                        .is_some_and(|t| t.chars().all(|c| c != '\u{00A0}' && c.is_whitespace()));
                                    if next_is_ws {
                                        annotations.ruby_state.rt_idx += 1;
                                    } else {
                                        let pos = builder.text().len();
                                        let ws_base_idx = annotations.alloc_base_idx();
                                        let (w, _, _) = ruby_extra_of(&annotations.ruby_extra, ws_base_idx);
                                        if w > 0.0 {
                                            let scale = builder.scale();
                                            builder.push_inline_box(InlineBox {
                                                id: node_id.as_u64(),
                                                kind: InlineBoxKind::SpanStart,
                                                index: 0,
                                                width: w * scale,
                                                height: 0.0,
                                                baseline: None,
                                                vertical_align: Default::default(),
                                                rtl: false,
                                                central: false,
                                                glue: false,
                                                clone: false,
                                            });
                                            builder.push_inline_box(InlineBox {
                                                id: node_id.as_u64(),
                                                kind: InlineBoxKind::SpanEnd,
                                                index: 0,
                                                width: 0.0,
                                                height: 0.0,
                                                baseline: None,
                                                vertical_align: Default::default(),
                                                rtl: false,
                                                central: false,
                                                glue: false,
                                                clone: false,
                                            });
                                            builder.push_empty_box_strut();
                                            bidi_scan.empty_box_struts = true;
                                        }
                                        let holder = annotations.ruby_state.ruby.unwrap_or(node_id);
                                        annotations.found.push((
                                            node_id,
                                            TextAnnotationKind::Ruby { base: pos..pos },
                                            holder,
                                            Some(ws_base_idx),
                                            None,
                                        ));
                                    }
                                    return;
                                }
                                (_, Some(RubySiblingKind::DirectAnnotation | RubySiblingKind::TextContainer)) => {
                                    return;
                                }
                                (_, Some(RubySiblingKind::InlineBase)) => {
                                    if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                                        annotations.flush_anon_base(builder);
                                        annotations.ruby_state.reset_segment();
                                    }
                                    annotations.open_anon_base_if_needed(builder, true);
                                }
                                (
                                    _,
                                    Some(RubySiblingKind::ExplicitBase | RubySiblingKind::BaseContainer),
                                ) => {
                                    let new_seg = annotations.ruby_state.in_annotations
                                        || annotations.ruby_state.after_rbc
                                        || prev_kind == Some(RubySiblingKind::BaseContainer)
                                        || next_kind == Some(RubySiblingKind::BaseContainer);
                                    if new_seg {
                                        annotations.flush_anon_base(builder);
                                        annotations.ruby_state.reset_segment();
                                    }
                                    annotations.open_anon_base_if_needed(builder, true);
                                    let text = text_transformer.transform(&data.content, parent_text_transform, builder);
                                    let text = text.replace(['\n', '\r'], " ");
                                    push_text_with_small_caps(builder, &text, parent_style.as_deref().map(|s| &**s), &annotations.post_tab_trail);
                                    annotations.flush_anon_base(builder);
                                    return;
                                }
                                (_, None) => return,
                            }
                        }
                    } else {
                        if annotations.ruby_state.in_annotations || annotations.ruby_state.after_rbc {
                            annotations.flush_anon_base(builder);
                            annotations.ruby_state.reset_segment();
                        }
                        annotations.open_anon_base_if_needed(builder, false);
                    }
                } else if letter.is_none()
                    && annotations.ruby_state.rtc_rt_idx.is_some()
                    && is_ws_only
                    && node.parent.is_some_and(|p| {
                        let parent = &nodes[p];
                        parent.data.is_element_with_tag_name(&local_name!("rtc"))
                            || parent.display_style().is_some_and(|d| d.is_pyro_ruby_text_container())
                    })
                {
                    if let Some(ref mut rtc_idx) = annotations.ruby_state.rtc_rt_idx {
                        if *rtc_idx > 0
                            && prev_ruby_sibling_kind(nodes, node.parent, node_id) == Some(RubySiblingKind::DirectAnnotation)
                            && next_ruby_sibling_kind(nodes, node.parent, node_id) == Some(RubySiblingKind::DirectAnnotation)
                        {
                            *rtc_idx += 1;
                        }
                    }
                    return;
                }
                match letter {
                    // pyro: an initial letter is a box of its own (`layout::first_letter`): the
                    // root's text leaves the letter out and holds the box in its place.
                    Some((split, range, _)) if split.initial.is_some() || split.floated => {
                        let content = &data.content;
                        let head = &content[..range.start];
                        let text = text_transformer.transform(head, parent_text_transform, builder);
                        { let before = word_before(builder.text()); builder.push_text(&hyphenate(&before, text)); }
                        if split.text == node_id {
                            builder.push_inline_box(InlineBox {
                                id: split.style_node.as_u64(),
                                kind: InlineBoxKind::CustomOutOfFlow,
                                // Overridden by push_inline_box method
                                index: 0,
                                // Placed by the first line
                                width: 0.0,
                                height: 0.0,
                                baseline: None,
                                vertical_align: Default::default(),
                                rtl: false,
                                central: false,
                                glue: false,
                                clone: false,
                            });
                        }
                        let tail = &content[range.end..];
                        let text = text_transformer.transform(tail, parent_text_transform, builder);
                        { let before = word_before(builder.text()); builder.push_text(&hyphenate(&before, text)); }
                    }
                    Some((split, range, letter_style)) => {
                        if annotations.is_direct_ruby_base_child(node.parent, nodes) {
                            if annotations.ruby_state.in_annotations {
                                annotations.flush_anon_base(builder);
                                annotations.ruby_state.reset_segment();
                            }
                            annotations.open_anon_base_if_needed(builder, false);
                        }
                        let content = &data.content;
                        let head = &content[..range.start];
                        let text = text_transformer.transform(head, parent_text_transform, builder);
                        { let before = word_before(builder.text()); builder.push_text(&hyphenate(&before, text)); }
                        builder.push_style_span(stylo_to_parley::style(split.style_node, &letter_style));
                        let letter = &content[range.clone()];
                        let text = text_transformer.transform(letter, &CaseTransform::from_style(&letter_style), builder);
                        push_text_with_post_tab(builder, &text, &annotations.post_tab_trail);
                        builder.pop_style_span();
                        let tail = &content[range.end..];
                        let text = text_transformer.transform(tail, parent_text_transform, builder);
                        let before = word_before(builder.text());
                        let tail_text = hyphenate(&before, text);
                        push_text_with_post_tab(builder, &tail_text, &annotations.post_tab_trail);
                    }
                    None => {
                        let text =
                            text_transformer.transform(&data.content, parent_text_transform, builder);
                        let before = if hyphenates { word_before(builder.text()) } else { String::new() };
                        let text = hyphenate(&before, text);
                        let text: std::borrow::Cow<'_, str> = if let Some(space) = parent_style.as_ref().and_then(|s| phrase_space_char(s)) {
                            let p_before = text_before(builder.text(), is_phrase_char);
                            let p_after = text_after(nodes, node_id, is_phrase_char);
                            let insert_at_end = has_next_inline_sibling(nodes, node_id);
                            insert_phrase_spaces(&p_before, &text, &p_after, space, insert_at_end)
                                .into_owned()
                                .into()
                        } else {
                            text.into()
                        };
                        let discard = parent_style.as_ref().is_some_and(|s| {
                            s.get_inherited_text().white_space_collapse
                                == style::computed_values::white_space_collapse::T::Discard
                        });
                        let text: std::borrow::Cow<'_, str> = if discard {
                            text.chars().filter(|&c| !matches!(c, ' ' | '\t' | '\n' | '\r')).collect::<String>().into()
                        } else {
                            text.into()
                        };
                        // pyro: a preserved newline ends the bidi paragraph as a `<br>` does: the
                        // embeddings and overrides still open go on after it.
                        let suppress_lb = parent_style.as_ref().is_some_and(|s| {
                            s.flags.contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
                        });
                        let text = if suppress_lb && text.contains(['\n', '\r']) {
                            std::borrow::Cow::Owned(text.replace(['\n', '\r'], " "))
                        } else {
                            text
                        };
                        let preserves_newlines = !suppress_lb
                            && bidi
                            && !bidi_scan.open_controls.is_empty()
                            && parent_style.as_ref().is_some_and(|style| {
                                use style::computed_values::white_space_collapse::T as Collapse;
                                !matches!(style.get_inherited_text().white_space_collapse, Collapse::Collapse | Collapse::PreserveSpaces | Collapse::Discard)
                            });
                        // pyro: CSS Text 4 `word-space-transform`.
                        let wst = parent_style.as_ref().and_then(|style| word_space_char(style));
                        if wst.is_some() || text.contains('\n') {
                            let newlines = !suppress_lb
                                && parent_style.as_ref().is_some_and(|style| {
                                    use style::computed_values::white_space_collapse::T as Collapse;
                                    !matches!(style.get_inherited_text().white_space_collapse, Collapse::Collapse | Collapse::PreserveSpaces | Collapse::Discard)
                                });
                            let collapses_spaces = parent_style.as_ref().is_some_and(|style| {
                                use style::computed_values::white_space_collapse::T as Collapse;
                                matches!(style.get_inherited_text().white_space_collapse, Collapse::Collapse | Collapse::PreserveBreaks)
                            });
                            let before_break = wst.is_some()
                                && text.contains('\u{200B}')
                                && bidi_scan
                                    .root_id
                                    .is_some_and(|root_id| precedes_forced_break(nodes, node_id, root_id));
                            push_word_spaces(
                                builder,
                                &text,
                                wst,
                                newlines,
                                collapses_spaces,
                                before_break,
                                preserves_newlines,
                                bidi_scan,
                            );
                        } else if text.chars().any(|c| matches!(c, '\u{25B8}' | '\u{25C2}' | '\u{25BE}' | '\u{25B4}'))
                            && node.parent.and_then(|p| nodes.get(p)).is_some_and(|p| {
                                p.parent.and_then(|gp| nodes.get(gp)).is_some_and(|gp| {
                                    gp.before() == Some(p.id)
                                        || gp.after() == Some(p.id)
                                        || gp.picker_icon() == Some(p.id)
                                })
                            })
                        {
                            // pyro: disclosure triangle glyphs emitted by `counter(..., disclosure-*)`
                            // (or styles extending them) live in the bundled Bullet font; without it,
                            // test fonts like Ahem render all four triangles as identical `.notdef` boxes.
                            builder.push_style_modification_span(&[parley::StyleProperty::FontFamily(
                                BULLET_FONT_FAMILY.into(),
                            )]);
                            builder.push_text(&text);
                            builder.pop_style_span();
                        } else {
                            push_text_with_small_caps(builder, &text, parent_style.as_deref().map(|s| &**s), &annotations.post_tab_trail);
                        }
                    }
                }
                text_nodes.push((node_id, start..builder.text().len()));
            }
            NodeData::Comment { .. } => {
                // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            }
            NodeData::Document(_) => unreachable!(),
        }
    }
}

fn push_text_with_post_tab(
    builder: &mut TreeBuilder<TextBrush>,
    text: &str,
    post_tab_trail: &[(usize, f32)],
) {
    if post_tab_trail.is_empty() {
        builder.push_text(text);
        return;
    }
    let scale = builder.scale();
    let base_len = builder.text().len();
    // Fast path when no recorded offset can fall within this text slice (even accounting for a
    // pending collapsed space at `base_len`).
    let max_len = base_len + text.len() + 1;
    if !post_tab_trail.iter().any(|&(pos, _)| pos > base_len && pos <= max_len) {
        builder.push_text(text);
        return;
    }
    let mut buf = [0u8; 4];
    for ch in text.chars() {
        let was_pending = builder.has_pending_whitespace();
        let prev_len = builder.text().len();
        builder.push_text(ch.encode_utf8(&mut buf));
        let cur_len = builder.text().len();
        let is_pending = builder.has_pending_whitespace();
        let end_pos = if cur_len > prev_len {
            Some(cur_len)
        } else if !was_pending && is_pending {
            Some(cur_len + 1)
        } else {
            None
        };
        if let Some(pos) = end_pos
            && let Some(&(_, trail)) = post_tab_trail.iter().find(|(p, _)| *p == pos)
        {
            builder.push_inline_box(InlineBox {
                id: u64::MAX,
                kind: InlineBoxKind::SpanEnd,
                index: 0,
                width: trail * scale,
                height: 0.0,
                baseline: None,
                vertical_align: Default::default(),
                rtl: false,
                central: false,
                glue: false,
                clone: false,
            });
        }
    }
}

/// pyro: synthesizes `font-variant-caps: small-caps` when `font-synthesis-small-caps` is `auto`
/// and the first available font lacks `smcp`, uppercasing lowercase/ligature characters at 0.8x size.
fn push_text_with_small_caps(
    builder: &mut TreeBuilder<TextBrush>,
    text: &str,
    style: Option<&style::properties::ComputedValues>,
    post_tab_trail: &[(usize, f32)],
) {
    let Some(style) = style else {
        push_text_with_post_tab(builder, text, post_tab_trail);
        return;
    };
    let font = style.get_font();
    if font.font_variant_caps != style::computed_values::font_variant_caps::T::SmallCaps
        || font.font_synthesis_small_caps != style::values::computed::font::FontSynthesis::Auto
    {
        push_text_with_post_tab(builder, text, post_tab_trail);
        return;
    }
    let is_small_cap = |c: char| c.is_lowercase() || matches!(c, '\u{FB00}'..='\u{FB06}');
    let is_combining = |c: char| {
        matches!(
            c,
            '\u{0300}'..='\u{036F}'
                | '\u{1AB0}'..='\u{1AFF}'
                | '\u{1DC0}'..='\u{1DFF}'
                | '\u{20D0}'..='\u{20FF}'
                | '\u{FE20}'..='\u{FE2F}'
        )
    };
    if !text.chars().any(is_small_cap) {
        builder.push_text(text);
        return;
    }
    if crate::font_metrics::font_has_gsub_feature(
        builder.font_context_mut(),
        font,
        skrifa::Tag::new(b"smcp"),
    ) {
        builder.push_text(text);
        return;
    }
    let small_size = font.font_size.used_size.0.px() * 0.8;
    let mut start = 0;
    let mut in_small = false;
    for (idx, ch) in text.char_indices() {
        let sc = if idx > 0 && is_combining(ch) { in_small } else { is_small_cap(ch) };
        if idx == 0 {
            in_small = sc;
        } else if sc != in_small {
            let slice = &text[start..idx];
            if in_small {
                let upper: String = slice.chars().flat_map(|c| c.to_uppercase()).collect();
                builder.push_style_modification_span(&[parley::StyleProperty::FontSize(small_size)]);
                builder.push_text(&upper);
                builder.pop_style_span();
            } else {
                builder.push_text(slice);
            }
            start = idx;
            in_small = sc;
        }
    }
    let slice = &text[start..];
    if !slice.is_empty() {
        if in_small {
            let upper: String = slice.chars().flat_map(|c| c.to_uppercase()).collect();
            builder.push_style_modification_span(&[parley::StyleProperty::FontSize(small_size)]);
            builder.push_text(&upper);
            builder.pop_style_span();
        } else {
            builder.push_text(slice);
        }
    }
}

/// pyro: per-`<ruby>` segment state for base/annotation pairing (CSS Ruby 1 § 3.2).
#[derive(Clone, Default)]
struct RubySegmentState {
    /// The innermost `<ruby>` (or parent of an anonymous `<ruby>`) the build is in.
    ruby: Option<NodeId>,
    /// Whether `ruby` is an anonymous ruby container (for misparented `<rb>`/`<rt>`/`<rbc>`/`<rtc>`).
    anon_ruby: bool,
    /// Bases in the current ruby segment: `(base_idx, byte_range, base_node_id, trailing_pending, bare_ws)` into `builder.text()`.
    bases: Vec<(usize, std::ops::Range<usize>, Option<NodeId>, bool, bool)>,
    /// Open anonymous ruby base `(base_idx, start_byte_offset, had_pending_ws)` in `builder.text()`, if any.
    anon_base: Option<(usize, usize, bool)>,
    /// Whether the currently open anonymous ruby base has seen only bare whitespace text nodes.
    anon_base_bare_ws: bool,
    /// Atomic in-flow inline box inside an open anonymous ruby base (if any).
    anon_base_node: Option<NodeId>,
    /// Next base index to pair with a direct `<rt>` in this segment.
    rt_idx: usize,
    /// Whether an annotation (`<rt>` or `<rtc>`) has already been seen in this segment.
    in_annotations: bool,
    /// Whether an explicit `<rbc>` container finished in the current segment.
    after_rbc: bool,
    /// When inside an `<rtc>` containing `<rt>` children, the next base index within that `<rtc>`.
    rtc_rt_idx: Option<usize>,
}

impl RubySegmentState {
    fn reset_segment(&mut self) {
        self.bases.clear();
        self.anon_base = None;
        self.anon_base_bare_ws = false;
        self.anon_base_node = None;
        self.rt_idx = 0;
        self.in_annotations = false;
        self.after_rbc = false;
        self.rtc_rt_idx = None;
    }
}

/// pyro: the ruby annotations and emphasis marks an inline root's build finds (see
/// [`TextAnnotation`]), laid out once the root's own text is built.
#[derive(Default)]
struct FoundAnnotations {
    /// Current `<ruby>` segment state.
    ruby_state: RubySegmentState,
    /// `<rt>`s with the bases they annotate, and elements with `text-emphasis`, in tree order,
    /// each with the span whose box holds it: the `<ruby>`, or the emphasized element, plus
    /// `Some(base_idx)` and `Option<base_node_id>` for ruby annotations.
    found: Vec<(NodeId, TextAnnotationKind, NodeId, Option<usize>, Option<NodeId>)>,
    /// The room the annotations of each span take, from the build before.
    space: Vec<(NodeId, parley::AnnotationSpace)>,
    /// pyro: extra inline-axis space `(start, end, word_spacing)` in CSS px for ruby bases whose
    /// annotation is wider than their base, keyed by `base_idx`.
    ruby_extra: Vec<(usize, f32, f32, f32)>,
    /// pyro: remaining trailing ruby overhang space `(tab_byte_offset, width_px)` placed after a tab.
    post_tab_trail: Vec<(usize, f32)>,
    /// Monotonically increasing base index across this inline root.
    next_base_idx: usize,
    /// Whether we are building inside a ruby annotation layout (`build_annotation`).
    in_annotation: bool,
    /// pyro: `TextLayout::first_line_styles` and where the first line's text ends.
    first_line: (Vec<(NodeId, style::servo_arc::Arc<style::properties::ComputedValues>)>, usize),
}

impl FoundAnnotations {
    fn enter_ruby(&mut self, ruby_id: NodeId) -> RubySegmentState {
        std::mem::replace(
            &mut self.ruby_state,
            RubySegmentState { ruby: Some(ruby_id), ..Default::default() },
        )
    }

    fn exit_ruby(&mut self, outer: RubySegmentState) {
        self.ruby_state = outer;
    }

    fn alloc_base_idx(&mut self) -> usize {
        let id = self.next_base_idx;
        self.next_base_idx += 1;
        id
    }

    fn open_anon_base_if_needed(&mut self, builder: &mut TreeBuilder<TextBrush>, bare_ws: bool) {
        if !bare_ws {
            self.ruby_state.anon_base_bare_ws = false;
        }
        if self.ruby_state.anon_base.is_some() {
            return;
        }
        let base_idx = self.alloc_base_idx();
        let start = builder.text().len();
        let had_pending = builder.has_pending_whitespace();
        self.ruby_state.anon_base = Some((base_idx, start, had_pending));
        self.ruby_state.anon_base_bare_ws = bare_ws;
        let (lead, _, extra_ws) = ruby_extra_of(&self.ruby_extra, base_idx);
        if lead > 0.0 {
            let scale = builder.scale();
            builder.push_inline_box(InlineBox {
                id: u64::MAX,
                kind: InlineBoxKind::SpanStart,
                index: 0,
                width: lead * scale,
                height: 0.0,
                baseline: None,
                vertical_align: Default::default(),
                rtl: false,
                central: false,
                glue: false,
                clone: false,
            });
        }
        if extra_ws > 0.0 {
            builder.push_style_modification_span(&[parley::StyleProperty::WordSpacing(extra_ws)]);
        }
    }

    fn flush_anon_base(&mut self, builder: &mut TreeBuilder<TextBrush>) {
        let anon_node = self.ruby_state.anon_base_node.take();
        let bare_ws = std::mem::take(&mut self.ruby_state.anon_base_bare_ws);
        let Some((base_idx, mut start, had_pending)) = self.ruby_state.anon_base.take() else {
            return;
        };
        let mut end = builder.text().len();
        let text = builder.text();
        let trim_leading_ctrl = |s: &mut usize, e: usize| {
            while *s < e {
                let Some(c) = text[*s..e].chars().next() else { break };
                if is_bidi_control(c) {
                    *s += c.len_utf8();
                } else {
                    break;
                }
            }
        };
        trim_leading_ctrl(&mut start, end);
        if had_pending && start < end && text.as_bytes()[start] == b' ' {
            start += 1;
            trim_leading_ctrl(&mut start, end);
        }
        while end > start {
            let Some(c) = text[start..end].chars().next_back() else { break };
            if is_bidi_control(c) {
                end -= c.len_utf8();
            } else {
                break;
            }
        }
        self.ruby_state.bases.push((base_idx, start..end, anon_node, false, bare_ws));
        let (_, trail, extra_ws) = ruby_extra_of(&self.ruby_extra, base_idx);
        if extra_ws > 0.0 {
            builder.pop_style_span();
        }
        if trail > 0.0 {
            let scale = builder.scale();
            builder.push_inline_box(InlineBox {
                id: u64::MAX,
                kind: InlineBoxKind::SpanEnd,
                index: 0,
                width: trail * scale,
                height: 0.0,
                baseline: None,
                vertical_align: Default::default(),
                rtl: false,
                central: false,
                glue: false,
                clone: false,
            });
        }
    }

    fn is_direct_ruby_base_child(&self, parent_id: Option<NodeId>, nodes: &crate::NodeTree) -> bool {
        let Some(ruby_id) = self.ruby_state.ruby else {
            return false;
        };
        let Some(pid) = parent_id else {
            return false;
        };
        if pid == ruby_id {
            return true;
        }
        let parent = &nodes[pid];
        let is_rbc = parent.element_data().is_some_and(|el| &*el.name.local == "rbc")
            || parent.display_style().is_some_and(|d| d.is_pyro_ruby_base_container());
        is_rbc && parent.parent == Some(ruby_id)
    }

    fn push_explicit_base(
        &mut self,
        base_idx: usize,
        node_id: NodeId,
        mut start: usize,
        text: &str,
        had_pending: bool,
        trailing_pending: bool,
    ) {
        let mut end = text.len();
        let trim_leading_ctrl = |s: &mut usize, e: usize| {
            while *s < e {
                let Some(c) = text[*s..e].chars().next() else { break };
                if is_bidi_control(c) {
                    *s += c.len_utf8();
                } else {
                    break;
                }
            }
        };
        trim_leading_ctrl(&mut start, end);
        if had_pending && start < end && text.as_bytes()[start] == b' ' {
            start += 1;
            trim_leading_ctrl(&mut start, end);
        }
        while end > start {
            let Some(c) = text[start..end].chars().next_back() else { break };
            if is_bidi_control(c) {
                end -= c.len_utf8();
            } else {
                break;
            }
        }
        let own_trailing = trailing_pending && (end > start || !had_pending);
        self.ruby_state.bases.push((base_idx, start..end, Some(node_id), own_trailing, false));
    }

    /// pyro: the style of element `node_id` on the first line, when its content starting at text
    /// offset `at` is on it and `::first-line` changes layout there.
    fn first_line_style(&self, node_id: NodeId, at: usize) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        if at >= self.first_line.1 {
            return None;
        }
        self.first_line.0.iter().find(|(id, _)| *id == node_id).map(|(_, style)| style.clone())
    }

    /// An element whose text is in the root: it has emphasis marks over its own text when its
    /// `text-emphasis-style` (inherited) is not `none`.
    fn enter(&mut self, node_id: NodeId, style: &style::properties::ComputedValues) {
        use style::values::computed::text::TextEmphasisStyle;
        if !matches!(style.get_inherited_text().text_emphasis_style, TextEmphasisStyle::None) {
            self.found.push((node_id, TextAnnotationKind::Emphasis, node_id, None, None));
        }
    }

    /// Whether an element of this name or display is a ruby annotation here: an `<rt>` (or an
    /// `<rtc>` of them, or `display: ruby-text` / `ruby-text-container`) inside a `<ruby>`, or
    /// starting an anonymous ruby before a following internal ruby sibling.
    fn is_ruby_annotation_element(
        &self,
        _nodes: &crate::NodeTree,
        _parent_id: Option<NodeId>,
        _node_id: NodeId,
        tag_name: &markup5ever::LocalName,
        style: Option<&style::properties::ComputedValues>,
    ) -> bool {
        self.is_ruby_annotation(tag_name, style)
            || (self.ruby_state.ruby.is_none() && is_ruby_annotation_style(tag_name, style))
    }

    /// Whether an element of this name or display is a ruby annotation here: an `<rt>` (or an
    /// `<rtc>` of them, or `display: ruby-text` / `ruby-text-container`) inside a `<ruby>`.
    fn is_ruby_annotation(
        &self,
        tag_name: &markup5ever::LocalName,
        style: Option<&style::properties::ComputedValues>,
    ) -> bool {
        self.ruby_state.ruby.is_some() && is_ruby_annotation_style(tag_name, style)
    }

    /// The annotation `node_id` paired with its corresponding base in the current segment.
    /// Returns whether an empty-box strut was pushed into `builder`.
    fn annotate_ruby_base(&mut self, node_id: NodeId, builder: &mut TreeBuilder<TextBrush>, is_rtc: bool) -> bool {
        self.ruby_state.in_annotations = true;
        let resolve_range = |text: &str, r: &std::ops::Range<usize>, trailing: bool| {
            if trailing {
                let mut ws = r.end;
                while let Some(c) = text[ws..].chars().next() {
                    if c == '\u{2061}' || is_bidi_control(c) {
                        ws += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if text.as_bytes().get(ws) == Some(&b' ') {
                    return r.start..(ws + 1);
                }
            }
            r.clone()
        };
        let mut pushed_strut = false;
        let mut push_empty_base = |this: &mut Self, builder: &mut TreeBuilder<TextBrush>| {
            let end = builder.text().len();
            let base_idx = this.alloc_base_idx();
            let (w, _, _) = ruby_extra_of(&this.ruby_extra, base_idx);
            if w > 0.0 && (!builder.text().is_empty() || this.ruby_state.anon_ruby) {
                let scale = builder.scale();
                builder.push_inline_box(InlineBox {
                    id: node_id.as_u64(),
                    kind: InlineBoxKind::SpanStart,
                    index: 0,
                    width: w * scale,
                    height: 0.0,
                    baseline: None,
                    vertical_align: Default::default(),
                    rtl: false,
                    central: false,
                    glue: false,
                    clone: false,
                });
                builder.push_inline_box(InlineBox {
                    id: node_id.as_u64(),
                    kind: InlineBoxKind::SpanEnd,
                    index: 0,
                    width: 0.0,
                    height: 0.0,
                    baseline: None,
                    vertical_align: Default::default(),
                    rtl: false,
                    central: false,
                    glue: false,
                    clone: false,
                });
                if builder.text().is_empty() {
                    builder.push_empty_box_strut();
                    pushed_strut = true;
                }
            }
            (end..end, Some(base_idx), None)
        };
        let (base, base_idx, base_node) = if is_rtc {
            if let (Some((first_idx, first, first_node, _, _)), Some((_, last, _, last_trail, _))) =
                (self.ruby_state.bases.first(), self.ruby_state.bases.last())
            {
                let last = resolve_range(builder.text(), last, *last_trail);
                (first.start..last.end, Some(*first_idx), *first_node)
            } else if self.ruby_state.anon_ruby {
                push_empty_base(self, builder)
            } else {
                let end = builder.text().len();
                (end..end, None, None)
            }
        } else {
            let text = builder.text();
            let is_anon_ws = |range: &std::ops::Range<usize>, base_node: Option<NodeId>, bare_ws: bool| {
                bare_ws
                    && base_node.is_none()
                    && text
                        .get(range.clone())
                        .is_some_and(|t| t.chars().all(|c| c != '\u{00A0}' && c.is_whitespace()))
            };
            let idx = if let Some(ref mut rtc_idx) = self.ruby_state.rtc_rt_idx {
                while let Some((_, range, base_node, _, bare_ws)) = self.ruby_state.bases.get(*rtc_idx) {
                    if is_anon_ws(range, *base_node, *bare_ws) {
                        *rtc_idx += 1;
                    } else {
                        break;
                    }
                }
                let i = *rtc_idx;
                *rtc_idx += 1;
                i
            } else {
                while let Some((_, range, base_node, _, bare_ws)) = self.ruby_state.bases.get(self.ruby_state.rt_idx) {
                    if is_anon_ws(range, *base_node, *bare_ws) {
                        self.ruby_state.rt_idx += 1;
                    } else {
                        break;
                    }
                }
                let i = self.ruby_state.rt_idx;
                self.ruby_state.rt_idx += 1;
                i
            };
            if let Some((base_idx, range, base_node, trailing, _)) = self.ruby_state.bases.get(idx) {
                (resolve_range(text, range, *trailing), Some(*base_idx), *base_node)
            } else {
                push_empty_base(self, builder)
            }
        };
        let holder = self.ruby_state.ruby.unwrap_or(node_id);
        self.found.push((node_id, TextAnnotationKind::Ruby { base }, holder, base_idx, base_node));
        pushed_strut
    }
}

/// pyro: the mark `text-emphasis-style` draws (CSS Text Decoration 3, 3.1.1), if any.
fn emphasis_mark(style: &style::values::computed::text::TextEmphasisStyle) -> Option<&str> {
    use style::values::computed::text::TextEmphasisStyle;
    use style::values::specified::text::TextEmphasisShapeKeyword as Shape;
    match style {
        TextEmphasisStyle::None => None,
        TextEmphasisStyle::String(mark) => Some(mark.as_ref()).filter(|mark: &&str| !mark.is_empty()),
        TextEmphasisStyle::Keyword { fill, shape } => Some(match (shape, fill.is_filled()) {
            (Shape::Dot, true) => "\u{2022}",
            (Shape::Dot, false) => "\u{25E6}",
            (Shape::Circle, true) => "\u{25CF}",
            (Shape::Circle, false) => "\u{25CB}",
            (Shape::DoubleCircle, true) => "\u{25C9}",
            (Shape::DoubleCircle, false) => "\u{25CE}",
            (Shape::Triangle, true) => "\u{25B2}",
            (Shape::Triangle, false) => "\u{25B3}",
            (Shape::Sesame, true) => "\u{FE45}",
            (Shape::Sesame, false) => "\u{FE46}",
        }),
    }
}

/// pyro: the room the annotations a span holds take beyond its content area (none without any).
fn space_of(space: &[(NodeId, parley::AnnotationSpace)], node_id: NodeId) -> parley::AnnotationSpace {
    space.iter().find(|(id, _)| *id == node_id).map(|(_, space)| *space).unwrap_or_default()
}

/// pyro: extra inline-axis space `(start, end, word_spacing)` in CSS px for a ruby base.
fn ruby_extra_of(extra: &[(usize, f32, f32, f32)], base_idx: usize) -> (f32, f32, f32) {
    extra.iter().find(|(id, _, _, _)| *id == base_idx).map(|&(_, s, e, ws)| (s, e, ws)).unwrap_or((0.0, 0.0, 0.0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RubySiblingKind {
    ExplicitBase,
    BaseContainer,
    InlineBase,
    DirectAnnotation,
    TextContainer,
}

fn is_ruby_annotation_style(
    tag_name: &markup5ever::LocalName,
    style: Option<&style::properties::ComputedValues>,
) -> bool {
    match style {
        Some(s) => {
            let d = s.clone_display();
            d == Display::PyroRubyText || d.is_pyro_ruby_text_container()
        }
        None => *tag_name == local_name!("rt") || *tag_name == local_name!("rtc"),
    }
}

fn ruby_sibling_kind(sib: &crate::Node) -> Option<RubySiblingKind> {
    if let Some(el) = sib.element_data() {
        if let Some(d) = sib.display_style() {
            if d.is_none() {
                return None;
            }
            if d == Display::PyroRubyText {
                return Some(RubySiblingKind::DirectAnnotation);
            }
            if d.is_pyro_ruby_text_container() {
                return Some(RubySiblingKind::TextContainer);
            }
            if d.is_pyro_ruby_base() {
                return Some(RubySiblingKind::ExplicitBase);
            }
        } else {
            if *el.name.local == local_name!("rt") {
                return Some(RubySiblingKind::DirectAnnotation);
            }
            if *el.name.local == local_name!("rtc") {
                return Some(RubySiblingKind::TextContainer);
            }
            if *el.name.local == local_name!("rb") {
                return Some(RubySiblingKind::ExplicitBase);
            }
        }
        if &*el.name.local == "rbc"
            || sib.display_style().is_some_and(|d| d.is_pyro_ruby_base_container())
        {
            return Some(RubySiblingKind::BaseContainer);
        }
        return Some(RubySiblingKind::InlineBase);
    }
    if let Some(text) = sib.text_data() {
        if !text.content.chars().all(|c| c != '\u{00A0}' && c.is_whitespace()) {
            return Some(RubySiblingKind::InlineBase);
        }
    }
    None
}

fn prev_ruby_sibling_kind(
    nodes: &crate::NodeTree,
    parent_id: Option<NodeId>,
    before_id: NodeId,
) -> Option<RubySiblingKind> {
    let pid = parent_id?;
    let children = &nodes[pid].children;
    let pos = children.iter().position(|&id| id == before_id)?;
    for &sib_id in children[..pos].iter().rev() {
        if let Some(kind) = ruby_sibling_kind(&nodes[sib_id]) {
            return Some(kind);
        }
    }
    None
}

fn next_ruby_sibling_kind(
    nodes: &crate::NodeTree,
    parent_id: Option<NodeId>,
    after_id: NodeId,
) -> Option<RubySiblingKind> {
    let pid = parent_id?;
    let children = &nodes[pid].children;
    let pos = children.iter().position(|&id| id == after_id)?;
    for &sib_id in &children[pos + 1..] {
        if let Some(kind) = ruby_sibling_kind(&nodes[sib_id]) {
            return Some(kind);
        }
    }
    None
}

fn has_following_internal_ruby_sibling(
    nodes: &crate::NodeTree,
    parent_id: Option<NodeId>,
    after_id: NodeId,
) -> bool {
    matches!(
        next_ruby_sibling_kind(nodes, parent_id, after_id),
        Some(
            RubySiblingKind::ExplicitBase
                | RubySiblingKind::BaseContainer
                | RubySiblingKind::DirectAnnotation
                | RubySiblingKind::TextContainer
        )
    )
}

fn is_ruby_overhang_space(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\n' | '\r' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Fullwidth closing punctuation whose trailing half is blank (a ruby AFTER it can overhang 0.5em).
fn is_fullwidth_closing_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3001}' // 、
            | '\u{3002}' // 。
            | '\u{3009}' // 〉
            | '\u{300B}' // 》
            | '\u{300D}' // 」
            | '\u{300F}' // 』
            | '\u{3011}' // 】
            | '\u{3015}' // 〕
            | '\u{3017}' // 〗
            | '\u{3019}' // 〙
            | '\u{301B}' // 〛
            | '\u{301E}' // 〞
            | '\u{301F}' // 〟
            | '\u{FF09}' // ）
            | '\u{FF0C}' // ，
            | '\u{FF0E}' // ．
            | '\u{FF3D}' // ］
            | '\u{FF5D}' // ｝
            | '\u{FF60}' // ｠
    )
}

/// Fullwidth opening punctuation whose leading half is blank (a ruby BEFORE it can overhang 0.5em).
fn is_fullwidth_opening_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3008}' // 〈
            | '\u{300A}' // 《
            | '\u{300C}' // 「
            | '\u{300E}' // 『
            | '\u{3010}' // 【
            | '\u{3014}' // 〔
            | '\u{3016}' // 〖
            | '\u{3018}' // 〘
            | '\u{301A}' // 〚
            | '\u{301D}' // 〝
            | '\u{FF08}' // （
            | '\u{FF3B}' // ［
            | '\u{FF5B}' // ｛
            | '\u{FF5F}' // ｟
    )
}

/// Fullwidth middle dot / colon / semicolon with 0.25em blank space on each side.
fn is_fullwidth_middle_dot(ch: char) -> bool {
    matches!(ch, '\u{00B7}' | '\u{30FB}' | '\u{FF1A}' | '\u{FF1B}')
}

/// pyro: computes extra inline-axis start/end space (CSS px) needed for `<ruby>` spans whose
/// annotation is wider than their base, accounting for `ruby-overhang` and `ruby-align`
/// (CSS Ruby 1 § 4.1, § 4.2).
fn ruby_inline_room(
    nodes: &crate::NodeTree,
    layout: &mut parley::Layout<TextBrush>,
    text: &str,
    built: &[(TextAnnotation, NodeId, Option<usize>, Option<NodeId>)],
    scale: f32,
) -> (Vec<(usize, f32, f32, f32)>, Vec<(usize, f32)>) {
    use style::values::specified::text::{RubyAlign, RubyOverhang};
    if !built.iter().any(|(a, _, _, _)| matches!(a.kind, TextAnnotationKind::Ruby { .. })) {
        return (Vec::new(), Vec::new());
    }
    layout.break_all_lines(None);
    let mut atoms: Vec<(std::ops::Range<usize>, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            let advances: Vec<f32> = glyph_run.glyphs().map(|g| g.advance).collect();
            let mut idx = 0usize;
            for (range, count) in glyph_run.atom_texts() {
                let adv: f32 = advances.get(idx..idx + count).map_or(0.0, |a| a.iter().sum());
                idx += count;
                atoms.push((range, adv / scale));
            }
        }
    }
    // Track all ruby base ranges so `ruby-overhang: auto` does not overhang onto another ruby.
    let ruby_ranges: Vec<std::ops::Range<usize>> = built
        .iter()
        .filter_map(|(a, _, _, _)| match &a.kind {
            TextAnnotationKind::Ruby { base } => Some(base.clone()),
            _ => None,
        })
        .collect();
    let in_any_ruby = |pos: usize| ruby_ranges.iter().any(|r| r.contains(&pos));

    let mut out: Vec<(usize, f32, f32, f32)> = Vec::new();
    let mut empty_lead: Vec<(usize, f32)> = Vec::new();
    let mut post_tab_trail: Vec<(usize, f32)> = Vec::new();
    let mut atom_used: Vec<f32> = vec![0.0; atoms.len()];
    for (annotation, holder, base_idx, base_node) in built {
        let TextAnnotationKind::Ruby { base } = &annotation.kind else {
            continue;
        };
        let Some(base_idx) = *base_idx else {
            continue;
        };
        if base.is_empty() && base_node.is_none() {
            let (_, _, rt_inline_start, rt_inline_end) = nodes[annotation.node_id]
                .primary_styles()
                .map_or((0.0, 0.0, 0.0, 0.0), |s| ruby_box_edges(&s));
            let rt_width = annotation.layout.width() / scale + rt_inline_start + rt_inline_end;
            if rt_width > 0.01 {
                empty_lead.push((base_idx, rt_width));
            }
            continue;
        }
        let (_, _, rt_inline_start, rt_inline_end) = nodes[annotation.node_id]
            .primary_styles()
            .map_or((0.0, 0.0, 0.0, 0.0), |s| ruby_box_edges(&s));
        let rt_width = annotation.layout.width() / scale + rt_inline_start + rt_inline_end;
        if rt_width <= 0.0 {
            continue;
        }
        let mut base_width = 0.0f32;
        let mut first_atom_idx: Option<usize> = None;
        let mut last_atom_idx: Option<usize> = None;
        let mut base_atoms: Vec<usize> = Vec::new();
        if base.is_empty()
            && let Some(rb_id) = *base_node
        {
            for line in layout.lines() {
                for item in line.items() {
                    if let parley::PositionedLayoutItem::InlineBox(ibox) = item
                        && ibox.id == rb_id.as_u64()
                        && ibox.kind == InlineBoxKind::InFlow
                    {
                        let w = if ibox.width > 0.0 {
                            ibox.width / scale
                        } else {
                            nodes[rb_id]
                                .primary_styles()
                                .filter(|s| {
                                    s.flags.contains(style::computed_value_flags::ComputedValueFlags::IS_TEXT_COMBINED)
                                })
                                .map_or(0.0, |s| s.get_font().font_size.computed_size().px())
                        };
                        base_width += w;
                    }
                }
            }
        } else {
            for (i, (range, adv)) in atoms.iter().enumerate() {
                if range.start >= base.start && range.start < base.end {
                    base_width += *adv;
                    if first_atom_idx.is_none() {
                        first_atom_idx = Some(i);
                    }
                    last_atom_idx = Some(i);
                    if !text.get(range.clone()).is_some_and(|s| {
                        s.chars().all(|c| matches!(c, '\u{2060}' | '\u{2061}'))
                    }) {
                        base_atoms.push(i);
                    }
                }
            }
        }
        let base_style = base_node.and_then(|id| nodes[id].primary_styles());
        if base_width == 0.0
            && let Some(rb_id) = *base_node
            && let Some(bs) = base_style.as_deref()
        {
            if bs.flags.contains(style::computed_value_flags::ComputedValueFlags::IS_TEXT_COMBINED) {
                base_width = bs.get_font().font_size.computed_size().px();
            } else if let style::values::computed::Size::LengthPercentage(ref lp) = bs.get_position().width
                && let Some(w) = lp.0.to_length().map(|l| l.px())
            {
                base_width = w;
            } else {
                for &child_id in &nodes[rb_id].children {
                    if let Some(cs) = nodes[child_id].primary_styles()
                        && cs.writing_mode.is_vertical() != bs.writing_mode.is_vertical()
                    {
                        base_width += cs.get_font().font_size.computed_size().px();
                    }
                }
                // An in-flow atomic inline base with own content has not been laid out by Taffy
                // yet at build time; do not synthesize empty-base spacing over it.
                if base_width == 0.0
                    && (!nodes[rb_id].children.is_empty()
                        || nodes[rb_id]
                            .element_data()
                            .is_some_and(crate::layout::replaced::is_replaced))
                {
                    continue;
                }
            }
        }
        let excess = rt_width - base_width;
        if excess <= 0.01 {
            continue;
        }
        let ruby_style = nodes[*holder].primary_styles();
        let ruby_align = base_style
            .as_deref()
            .or(ruby_style.as_deref())
            .map_or(RubyAlign::SpaceAround, |s| s.get_inherited_text().ruby_align);
        let ruby_overhang = ruby_style.as_deref().map_or(RubyOverhang::Auto, |s| s.get_inherited_text().ruby_overhang);
        let base_font_size = ruby_style
            .as_deref()
            .map_or(0.0, |s| s.get_font().font_size.computed_size().px());
        let rt_font_size = nodes[annotation.node_id]
            .primary_styles()
            .map_or(0.0, |s| s.get_font().font_size.computed_size().px());

        let opp = base_atoms.len().saturating_sub(1) as f32;
        let (mut lead, mut trail, extra_gap) = match ruby_align {
            RubyAlign::Start => (0.0, excess, 0.0),
            RubyAlign::SpaceBetween if opp > 0.0 => (0.0, 0.0, excess / opp),
            RubyAlign::SpaceAround if opp > 0.0 => {
                let pad = excess / (1.0 + opp) / 2.0;
                (pad, pad, (excess - 2.0 * pad) / opp)
            }
            _ => (excess / 2.0, excess / 2.0, 0.0),
        };
        if extra_gap > 0.0 {
            for &i in &base_atoms[..base_atoms.len() - 1] {
                let pos = atoms[i].0.end;
                if let Some(entry) = post_tab_trail.iter_mut().find(|(p, _)| *p == pos) {
                    entry.1 = entry.1.max(extra_gap);
                } else {
                    post_tab_trail.push((pos, extra_gap));
                }
            }
        }
        let extra_ws = 0.0;

        // Measure overhang before the ruby base (unless this is an empty-base placeholder).
        let is_empty_base = text.get(base.clone()) == Some("\u{200B}");
        if !is_empty_base && lead > 0.0 && let Some(first_idx) = first_atom_idx {
            let mut overhang = 0.0f32;
            let mut i = first_idx;
            while i > 0 {
                i -= 1;
                let (range, adv) = &atoms[i];
                let Some(ch) = text.get(range.clone()).and_then(|s| s.chars().next()) else {
                    break;
                };
                if matches!(ch, '\u{2060}' | '\u{2061}') {
                    continue;
                }
                let avail = (*adv - atom_used[i]).max(0.0);
                if is_ruby_overhang_space(ch) {
                    overhang += avail;
                    continue;
                }
                if is_fullwidth_closing_punct(ch) {
                    let step = if base_font_size > 0.0 {
                        if *adv <= 0.55 * base_font_size { 0.0 } else { (0.5 * base_font_size).min(*adv) }
                    } else {
                        *adv * 0.5
                    };
                    overhang += step.min(avail);
                } else if is_fullwidth_middle_dot(ch) {
                    let step = if base_font_size > 0.0 { (0.25 * base_font_size).min(*adv) } else { *adv * 0.25 };
                    overhang += step.min(avail);
                } else if ruby_overhang == RubyOverhang::Auto && !in_any_ruby(range.start) {
                    overhang += (0.5 * rt_font_size).min(*adv).min(avail);
                }
                break;
            }
            lead = (lead - overhang).max(0.0);
        }

        // Measure overhang after the ruby base.
        let mut tab_trail_target: Option<(usize, f32)> = None;
        if !is_empty_base && trail > 0.0 && let Some(last_idx) = last_atom_idx {
            let tab_interval = ruby_style.as_deref().and_then(|s| {
                match s.get_inherited_text().tab_size {
                    style::values::generics::length::LengthOrNumber::Length(l) if l.0.px() > 0.0 => Some(l.0.px()),
                    _ => None,
                }
            });
            let mut x_pos = atoms[..=last_idx].iter().map(|(_, a)| *a).sum::<f32>() + lead;
            let mut overhang = 0.0f32;
            let mut last_tab: Option<(usize, f32)> = None;
            let mut i = last_idx + 1;
            while i < atoms.len() {
                let (range, adv) = &atoms[i];
                let Some(ch) = text.get(range.clone()).and_then(|s| s.chars().next()) else {
                    break;
                };
                if matches!(ch, '\u{2060}' | '\u{2061}') {
                    i += 1;
                    continue;
                }
                if is_ruby_overhang_space(ch) {
                    let eff_adv = if ch == '\t' && lead > 0.0 && let Some(interval) = tab_interval {
                        let dist = interval - x_pos.rem_euclid(interval);
                        if dist < 0.01 { interval } else { dist }
                    } else {
                        *adv
                    };
                    let used = eff_adv.min((trail - overhang).max(0.0));
                    atom_used[i] += used;
                    overhang += eff_adv;
                    x_pos += eff_adv;
                    if ch == '\t' {
                        last_tab = Some((range.end, overhang));
                    }
                    i += 1;
                    continue;
                }
                let step = if is_fullwidth_opening_punct(ch) {
                    if base_font_size > 0.0 {
                        if *adv <= 0.55 * base_font_size { 0.0 } else { (0.5 * base_font_size).min(*adv) }
                    } else {
                        *adv * 0.5
                    }
                } else if is_fullwidth_middle_dot(ch) {
                    if base_font_size > 0.0 { (0.25 * base_font_size).min(*adv) } else { *adv * 0.25 }
                } else if ruby_overhang == RubyOverhang::Auto && !in_any_ruby(range.start) {
                    (0.5 * rt_font_size).min(*adv)
                } else {
                    0.0
                };
                atom_used[i] += step.min((trail - overhang).max(0.0));
                overhang += step;
                break;
            }
            if overhang < trail && let Some((tab_byte, _)) = last_tab {
                tab_trail_target = Some((tab_byte, trail - overhang));
                trail = 0.0;
            } else {
                trail = (trail - overhang).max(0.0);
            }
        }

        if let Some((tab_byte, rem)) = tab_trail_target
            && rem > 0.01
        {
            if let Some(entry) = post_tab_trail.iter_mut().find(|(pos, _)| *pos == tab_byte) {
                entry.1 = entry.1.max(rem);
            } else {
                post_tab_trail.push((tab_byte, rem));
            }
        }
        if lead > 0.0 || trail > 0.0 || extra_ws > 0.0 {
            if let Some(entry) = out.iter_mut().find(|(id, _, _, _)| *id == base_idx) {
                entry.1 = entry.1.max(lead);
                entry.2 = entry.2.max(trail);
                entry.3 = entry.3.max(extra_ws);
            } else {
                out.push((base_idx, lead, trail, extra_ws));
            }
        }
    }
    for (base_idx, rt_width) in empty_lead {
        if let Some(entry) = out.iter_mut().find(|(id, _, _, _)| *id == base_idx) {
            entry.1 += rt_width;
        } else {
            out.push((base_idx, rt_width, 0.0, 0.0));
        }
    }
    (out, post_tab_trail)
}

/// pyro: returns `(over, under, inline_start, inline_end)` margin+padding+border (CSS px) for a
/// ruby annotation box, respecting its writing mode.
fn ruby_box_edges(style: &style::properties::ComputedValues) -> (f32, f32, f32, f32) {
    let m = style.get_margin();
    let p = style.get_padding();
    let b = style.get_border();
    let margin = |v: &style::values::generics::length::GenericMargin<style::values::computed::LengthPercentage>| match v {
        style::values::generics::length::GenericMargin::LengthPercentage(lp) => lp.to_length().map_or(0.0, |l| l.px()),
        _ => 0.0,
    };
    let border = |s: style::values::specified::BorderStyle, w: f32| {
        if matches!(s, style::values::specified::BorderStyle::None | style::values::specified::BorderStyle::Hidden) {
            0.0
        } else {
            w
        }
    };
    let top = margin(&m.margin_top) + p.padding_top.0.to_length().map_or(0.0, |l| l.px()) + border(b.border_top_style, b.border_top_width.0.to_f32_px());
    let bottom = margin(&m.margin_bottom) + p.padding_bottom.0.to_length().map_or(0.0, |l| l.px()) + border(b.border_bottom_style, b.border_bottom_width.0.to_f32_px());
    let left = margin(&m.margin_left) + p.padding_left.0.to_length().map_or(0.0, |l| l.px()) + border(b.border_left_style, b.border_left_width.0.to_f32_px());
    let right = margin(&m.margin_right) + p.padding_right.0.to_length().map_or(0.0, |l| l.px()) + border(b.border_right_style, b.border_right_width.0.to_f32_px());
    let wm = style.writing_mode;
    if !wm.is_vertical() {
        if wm.is_bidi_ltr() { (top, bottom, left, right) } else { (top, bottom, right, left) }
    } else if wm.is_sideways() && wm.is_vertical_lr() {
        if wm.is_bidi_ltr() { (left, right, bottom, top) } else { (left, right, top, bottom) }
    } else if wm.is_bidi_ltr() {
        (right, left, top, bottom)
    } else {
        (right, left, bottom, top)
    }
}

/// pyro: the room the annotations each span holds take beyond its content area (CSS px): the
/// content area of each annotation (laid out at `scale`), over or under the text as it is drawn, on
/// top of those of the annotations before it whose bases overlap its own on the same side (nested
/// ruby: an annotation of a base that has one goes outside it).
fn annotation_room(nodes: &crate::NodeTree, built: &[(TextAnnotation, NodeId, Option<usize>, Option<NodeId>)], scale: f32) -> Vec<(NodeId, parley::AnnotationSpace)> {
    let mut space: Vec<(NodeId, parley::AnnotationSpace)> = Vec::new();
    let mut stacked: Vec<f32> = Vec::with_capacity(built.len());
    for (index, (annotation, holder, _, base_node)) in built.iter().enumerate() {
        let mut height = annotation.layout.lines().next().map_or(0.0, |line| {
            use parley::layout::PositionedLayoutItem;
            let has_glyphs = line.items().any(|item| matches!(item, PositionedLayoutItem::GlyphRun(_)));
            if !has_glyphs {
                let mut bounds: Option<(f32, f32)> = None;
                for item in line.items() {
                    if let PositionedLayoutItem::InlineBox(ib) = item
                        && ib.kind == InlineBoxKind::InFlow
                    {
                        let (y0, y1) = (ib.y, ib.y + ib.height);
                        bounds = Some(match bounds {
                            Some((a, b)) => (a.min(y0), b.max(y1)),
                            None => (y0, y1),
                        });
                    }
                }
                if let Some((min_y, max_y)) = bounds {
                    return (max_y - min_y).max(0.0) / scale;
                }
            }
            let metrics = line.metrics();
            (metrics.content_block_max_coord - metrics.content_block_min_coord) / scale
        });
        if matches!(annotation.kind, TextAnnotationKind::Ruby { .. }) {
            if let Some(style) = nodes[annotation.node_id].primary_styles() {
                let (over, under, _, _) = ruby_box_edges(&style);
                height += over + under;
            }
        }
        let inside = built[..index]
            .iter()
            .zip(&stacked)
            .filter(|((other, _, _, _), _)| other.under == annotation.under && bases_overlap(&other.kind, &annotation.kind))
            .map(|(_, height)| *height)
            .fold(0.0, f32::max);
        let height = height.max(0.0) + inside;
        stacked.push(height);
        if height <= 0.0 {
            continue;
        }
        let target = base_node
            .filter(|&id| {
                nodes[id].display_style().is_some_and(|d| {
                    matches!((d.outside(), d.inside()), (DisplayOutside::Inline, DisplayInside::Flow))
                })
            })
            .unwrap_or(*holder);
        let index = match space.iter().position(|(id, _)| *id == target) {
            Some(index) => index,
            None => {
                space.push((target, parley::AnnotationSpace::default()));
                space.len() - 1
            }
        };
        let room = &mut space[index].1;
        if annotation.under {
            room.under = room.under.max(height);
        } else {
            room.over = room.over.max(height);
        }
    }
    space
}

/// pyro: whether two ruby annotations annotate overlapping text.
fn bases_overlap(a: &TextAnnotationKind, b: &TextAnnotationKind) -> bool {
    match (a, b) {
        (TextAnnotationKind::Ruby { base: a }, TextAnnotationKind::Ruby { base: b }) => {
            if a.is_empty() || b.is_empty() {
                a == b
            } else {
                a.start < b.end && b.start < a.end
            }
        }
        _ => false,
    }
}

/// pyro: what `text-overflow` puts at the end of the overflowing lines of a box with this
/// style: "…" for `ellipsis`, the string of a `<string>` value (one line: its white space
/// collapsed, with every line-breaking control character (U+000A to U+000D, U+0085, U+2028,
/// U+2029) as a space, as Chromium draws it), `None` when the box does not clip its inline overflow
/// or the end side's value is `clip`. Stylo keeps a single value as `second` (the end
/// side); of two, `first` is the line-left side's, where right-to-left lines end.
pub(crate) fn line_end_ellipsis(style: &style::properties::ComputedValues, clips: bool) -> Option<String> {
    use style::computed_values::direction::T as Direction;
    use style::values::computed::Overflow;
    use style::values::specified::text::TextOverflowSide;
    if !clips && style.get_box().overflow_x == Overflow::Visible {
        return None;
    }
    let overflow = &style.get_text().text_overflow;
    let end = if !overflow.sides_are_logical && style.clone_direction() == Direction::Rtl {
        &overflow.first
    } else {
        &overflow.second
    };
    match end {
        TextOverflowSide::Clip => None,
        TextOverflowSide::Ellipsis => Some("\u{2026}".to_string()),
        TextOverflowSide::String(string) => {
            let is_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}');
            let is_seg = |c: char| matches!(c, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}');
            let mut text = String::new();
            let mut chars = AsRef::<str>::as_ref(string).chars().peekable();
            while let Some(c) = chars.next() {
                if !is_space(c) {
                    text.push(c);
                    continue;
                }
                let mut seg = is_seg(c);
                while let Some(&next) = chars.peek() {
                    if !is_space(next) {
                        break;
                    }
                    seg |= is_seg(next);
                    chars.next();
                }
                let remove = seg
                    && text.chars().next_back().is_some_and(|before| {
                        chars.peek().is_some_and(|&after| parley::removes_segment_break(before, after))
                    });
                if !remove && !text.ends_with(' ') {
                    text.push(' ');
                }
            }
            Some(text)
        }
    }
}

/// pyro: the end of the word that the built text ends in (its letters, marks and soft hyphens,
/// across invisible formatting), for `hyphens: auto`.
fn word_before(text: &str) -> String {
    text_before(text, crate::layout::hyphenate::is_word_char)
}

fn text_before(text: &str, keep: fn(char) -> bool) -> String {
    use crate::layout::hyphenate::is_invisible;
    let mut chars: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        if is_invisible(c) {
            continue;
        }
        if !keep(c) || chars.len() >= 64 {
            break;
        }
        chars.push(c);
    }
    chars.iter().rev().collect()
}

fn inline_continues(nodes: &crate::NodeTree, id: NodeId) -> bool {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    nodes.get(id).and_then(|node| node.primary_styles()).is_some_and(|style| {
        let display = style.get_box().display;
        matches!(
            (display.outside(), display.inside()),
            (DisplayOutside::Inline, DisplayInside::Flow) | (DisplayOutside::None, DisplayInside::Contents)
        ) && !style.clone_position().is_absolutely_positioned()
            && !style.clone_float().is_floating()
    })
}

/// Whether `node_id` has a following sibling in an inline parent (so the parent does not close
/// immediately after `node_id`).
fn has_next_inline_sibling(nodes: &crate::NodeTree, node_id: NodeId) -> bool {
    let Some(node) = nodes.get(node_id) else { return false };
    let Some(parent_id) = node.parent else { return false };
    let Some(parent) = nodes.get(parent_id) else { return false };
    if !inline_continues(nodes, parent_id) {
        return true;
    }
    if let Some(pos) = parent.children.iter().position(|&c| c == node_id) {
        return pos + 1 < parent.children.len() || parent.after().is_some();
    }
    parent.before() == Some(node_id) && (!parent.children.is_empty() || parent.after().is_some())
}

/// pyro: the start of the word that goes on after the text node `node_id`, in the text of the
/// inline content that follows it (out-of-flow boxes and hidden elements passed over, atomic
/// inlines, `<br>` and blocks ending it), for `hyphens: auto`.
fn word_after(nodes: &crate::NodeTree, node_id: NodeId) -> String {
    text_after(nodes, node_id, crate::layout::hyphenate::is_word_char)
}

fn text_after(nodes: &crate::NodeTree, node_id: NodeId, keep: fn(char) -> bool) -> String {
    use crate::layout::hyphenate::is_invisible;
    let mut out = String::new();
    let passed_over = |id: NodeId| {
        nodes.get(id).and_then(|node| node.primary_styles()).is_some_and(|style| {
            let display = style.get_box().display;
            display.is_none()
                || style.clone_position().is_absolutely_positioned()
                || style.clone_float().is_floating()
        })
    };
    // The next node after `id` and its subtree, inside inline content.
    let next = |mut id: NodeId| -> Option<NodeId> {
        loop {
            let node = nodes.get(id)?;
            let parent = node.parent?;
            let siblings = &nodes.get(parent)?.children;
            let index = siblings.iter().position(|&child| child == id)?;
            if let Some(&sibling) = siblings.get(index + 1) {
                return Some(sibling);
            }
            if !inline_continues(nodes, parent) {
                return None;
            }
            id = parent;
        }
    };
    let mut current = next(node_id);
    while let Some(id) = current {
        let node = &nodes[id];
        match &node.data {
            crate::node::NodeData::Text(data) => {
                for c in data.content.chars() {
                    if is_invisible(c) {
                        continue;
                    }
                    if !keep(c) || out.len() >= 64 {
                        return out;
                    }
                    out.push(c);
                }
                current = next(id);
            }
            crate::node::NodeData::Element(element) => {
                if passed_over(id) {
                    current = next(id);
                } else if inline_continues(nodes, id) && !element.name.local.eq_str_ignore_ascii_case("br") {
                    current = match node.children.first() {
                        Some(&child) => Some(child),
                        None => next(id),
                    };
                } else {
                    return out;
                }
            }
            _ => current = next(id),
        }
    }
    out
}

/// pyro: the one-mark layout of an element's `text-emphasis` in `parley_style` (its style's) at
/// half its size, and whether the marks go under the line; `None` without marks.
fn emphasis_layout(
    layout_ctx: &mut LayoutContext<TextBrush>,
    font_ctx: &mut FontContext,
    scale: f32,
    style: &style::properties::ComputedValues,
    mut parley_style: parley::TextStyle<'_, '_, TextBrush>,
) -> Option<(parley::Layout<TextBrush>, bool)> {
    use style::values::computed::text::TextEmphasisPosition;
    let itext = style.get_inherited_text();

    let mark = emphasis_mark(&itext.text_emphasis_style)?;
    parley_style.font_size *= 0.5;
    parley_style.line_height = parley::LineHeight::FontSizeRelative(1.0);
    parley_style.letter_spacing = 0.0;
    parley_style.word_spacing = 0.0;
    let mut builder = layout_ctx.tree_builder(font_ctx, scale, true, &parley_style);
    builder.push_text(mark);
    // `auto` is `over right`, but `under right` for Chinese. In a vertical writing
    // mode the right side is over the line (pyro: under it in `sideways-lr`).
    let position = itext.text_emphasis_position;
    let under = if style.writing_mode.is_vertical() {
        let sideways_lr = style
            .writing_mode
            .contains(style::logical_geometry::WritingMode::WRITING_MODE_SIDEWAYS_LR);
        position.contains(TextEmphasisPosition::LEFT) != sideways_lr
    } else if position.contains(TextEmphasisPosition::AUTO) {
        let lang: &str = &style.get_font()._x_lang.0;
        let lang = lang.to_ascii_lowercase();
        lang == "zh" || lang.starts_with("zh-")
    } else {
        position.contains(TextEmphasisPosition::UNDER)
    };
    Some((builder.build().0, under))
}

/// pyro: the emphasis marks of an outside list marker whose text has `node_id`'s style
/// (`layout::list`), as [`build_annotation`] builds an element's.
pub(crate) fn marker_emphasis(
    nodes: &crate::NodeTree,
    layout_ctx: &mut LayoutContext<TextBrush>,
    font_ctx: &mut FontContext,
    scale: f32,
    node_id: NodeId,
) -> Option<TextAnnotation> {
    let style = nodes[node_id].primary_styles()?;
    emphasis_mark(&style.get_inherited_text().text_emphasis_style)?;
    let parley_style = stylo_to_parley::style(node_id, &style);
    let (mut layout, under) = emphasis_layout(layout_ctx, font_ctx, scale, &style, parley_style)?;
    layout.break_all_lines(None);
    Some(TextAnnotation { node_id, kind: TextAnnotationKind::Emphasis, under, layout: Box::new(layout) })
}
