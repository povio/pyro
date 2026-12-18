use blitz_traits::node_id::NodeId;
use parley::{AlignmentOptions, BreakReason, IndentOptions};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style::values::{
    computed::{BaselineSource, CSSPixelLength, Contain},
    generics::text::GenericTextIndent,
};
use stylo_taffy::CopyStyleGetters;
use taffy::{
    AvailableSpace, AxisStaticPosition, BlockContainerStyle, BlockContext, BlockFormattingContext,
    BoxSizing, CollapsibleMarginSet, CompactLength, CoreStyle as _, Direction, LayoutInput,
    LayoutOutput, LayoutPartialTree as _, MaybeMath as _, MaybeResolve as _, OofCandidate,
    OofCandidates, OofItemStyle, OofPositioningArea, Overflow, Point, RequestedAxis,
    ResolveOrZero as _, RunMode, Size, SizingMode,
};

#[cfg(feature = "floats")]
use parley::{BreakerState, LineBreakData, YieldData};
#[cfg(feature = "floats")]
use taffy::{
    BlockItemStyle as _, Clear, ContentSlot, Float, FloatInsets, prelude::TaffyMaxContent,
};

use stylo_taffy::StyleFlags;

use crate::layout::LayoutPassState;
use crate::node::NodeFlags;
use crate::layout::resolve_calc_value;
use crate::stylo_to_parley;

/// Subtract a child's margins from the definite axes of the available space it is laid out in.
/// Taffy's convention is that the parent subtracts a child's margins from the available space
/// before passing it to the child, and that the child does not subtract them again.
fn subtract_margins(mut child_inputs: LayoutInput, margin: taffy::Rect<f32>) -> LayoutInput {
    child_inputs.available_space = child_inputs
        .available_space
        .maybe_sub(margin.sum_axes())
        .maybe_max(Size::ZERO);
    child_inputs
}

/// Layout inputs for an atomic inline box, with any sizing keyword on its `width` style
/// (`min-content`, `max-content`, `fit-content`, `fit-content(...)`, `stretch`) resolved
/// into the available space or known width the box is measured with.
fn inline_box_inputs(
    width_style: taffy::Dimension,
    height_style: taffy::Dimension,
    stretch_height: Option<f32>,
    margin: taffy::Rect<f32>,
    child_inputs: LayoutInput,
) -> LayoutInput {
    let mut inputs = subtract_margins(child_inputs, margin);
    // pyro: `height: stretch` fills the definite height of the containing block (`stretch_height`,
    // its content box), less the box's margins (WPT css-sizing `stretch/*`; an `inline-block`,
    // a button, an input with `height: -webkit-fill-available`). Replaced boxes resolve it
    // themselves (`replaced.rs`).
    if let (true, Some(height)) = (height_style.is_stretch(), stretch_height) {
        inputs.known_dimensions.height = Some((height - margin.vertical_axis_sum()).max(0.0));
    }
    let stretch_width = inputs.available_space.width.into_option();
    let percent_basis = child_inputs.parent_size.width;

    match width_style.tag() {
        CompactLength::MIN_CONTENT_TAG => inputs.available_space.width = AvailableSpace::MinContent,
        CompactLength::MAX_CONTENT_TAG => inputs.available_space.width = AvailableSpace::MaxContent,
        CompactLength::FIT_CONTENT_PX_TAG => {
            inputs.available_space.width = AvailableSpace::Definite(width_style.value())
        }
        CompactLength::FIT_CONTENT_PERCENT_TAG => {
            if let Some(basis) = percent_basis {
                inputs.available_space.width =
                    AvailableSpace::Definite(basis * width_style.value());
            }
        }
        CompactLength::FIT_CONTENT_KEYWORD_TAG => {
            if let Some(width) = stretch_width {
                inputs.available_space.width = AvailableSpace::Definite(width);
            }
        }
        _ if width_style.is_fit_content_calc() => {
            if let Some(basis) = percent_basis {
                inputs.available_space.width =
                    AvailableSpace::Definite(resolve_calc_value(width_style.calc_value(), basis));
            }
        }
        CompactLength::STRETCH_TAG => {
            if let Some(width) = stretch_width {
                inputs.known_dimensions.width = Some(width);
                inputs.available_space.width = AvailableSpace::Definite(width);
            }
        }
        _ => {}
    }
    inputs
}

/// `v` (device px at `scale`) rounded up to a layout unit (1/64 CSS px);
/// float noise within 1/100 of a unit rounds down.
fn ceil_layout_unit(v: f32, scale: f32) -> f32 {
    ((v / scale * 64.0 - 0.01).ceil() / 64.0) * scale
}

/// pyro: the ink of the glyphs of `layout` from their outlines' bounding boxes, `[left, top,
/// right, bottom]` in the layout's units (device px) from its origin. `None` without ink.
fn glyph_ink_bounds(layout: &parley::Layout<crate::node::TextBrush>) -> Option<[f32; 4]> {
    use skrifa::instance::{LocationRef, NormalizedCoord, Size as FontSize};
    use skrifa::MetadataProvider as _;

    /// The bounds of the points of an outline (its control points: a little more than its ink
    /// where it curves), for fonts whose glyphs carry no bounding box (CFF).
    #[derive(Default)]
    struct BoundsPen(Option<[f32; 4]>);
    impl BoundsPen {
        fn add(&mut self, x: f32, y: f32) {
            self.0 = Some(match self.0 {
                None => [x, y, x, y],
                Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            });
        }
    }
    impl skrifa::outline::OutlinePen for BoundsPen {
        fn move_to(&mut self, x: f32, y: f32) {
            self.add(x, y);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.add(x, y);
        }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
            self.add(cx0, cy0);
            self.add(x, y);
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            self.add(cx0, cy0);
            self.add(cx1, cy1);
            self.add(x, y);
        }
        fn close(&mut self) {}
    }

    let mut ink: Option<[f32; 4]> = None;
    for line in layout.lines() {
        for item in line.items() {
            let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
            let run = glyph_run.run();
            let font = run.font();
            let Ok(font_ref) = skrifa::FontRef::from_index(font.data.as_ref(), font.index) else { continue };
            let coords: Vec<NormalizedCoord> =
                run.normalized_coords().iter().map(|coord| NormalizedCoord::from_bits(coord.to_bits())).collect();
            let size = FontSize::new(run.font_size());
            let location = LocationRef::new(&coords);
            let metrics = font_ref.glyph_metrics(size, location);
            let outlines = font_ref.outline_glyphs();
            for glyph in glyph_run.positioned_glyphs() {
                let glyph_id = skrifa::GlyphId::new(glyph.id);
                // Font units scaled, y up from the glyph's origin.
                let bounds = metrics.bounds(glyph_id).map(|b| [b.x_min, b.y_min, b.x_max, b.y_max]).or_else(|| {
                    let mut pen = BoundsPen::default();
                    outlines
                        .get(glyph_id)?
                        .draw(skrifa::outline::DrawSettings::unhinted(size, location), &mut pen)
                        .ok()?;
                    pen.0
                });
                let Some([x_min, y_min, x_max, y_max]) = bounds else { continue };
                if x_max <= x_min || y_max <= y_min {
                    continue;
                }
                let rect = [glyph.x + x_min, glyph.y - y_max, glyph.x + x_max, glyph.y - y_min];
                ink = Some(match ink {
                    None => rect,
                    Some(i) => [i[0].min(rect[0]), i[1].min(rect[1]), i[2].max(rect[2]), i[3].max(rect[3])],
                });
            }
        }
    }
    ink
}

/// pyro: where the border box of an initial letter box starts below the top of the first line
/// (with `ascent`, its first baseline, and `height`, its border box's), and how far the line's
/// text moves down (raised and sunken letters): Blink's legacy `ComputeInitialLetterBoxBlockOffset`
/// (the size rounded up for the lines, but not for the cap height), in the lines' axes.
fn initial_letter_offset(letter: &crate::node::InitialLetter, ascent: f32, height: f32) -> (f32, f32) {
    let shift = (letter.line_height * (letter.size - letter.sink as f32)).max(0.0);
    if letter.centered {
        // Vertical lines of glyphs that are not sideways: centred on the lines it spans.
        return ((letter.line_height * letter.size - height) / 2.0, shift);
    }
    (letter.line_height * letter.size - ascent - letter.descent, shift)
}

/// pyro: whether the lines of a root in writing mode `wm` align on a central baseline (vertical,
/// text not sideways), and whether they are inverted (`vertical-lr`: line-over at block-end).
fn vertical_line_kind(wm: stylo_taffy::WritingMode) -> (bool, bool) {
    let central = wm.is_vertical() && !wm.is_sideways();
    (central, central && wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED))
}

/// pyro: whether the lines of a root in writing mode `wm` are sideways and inverted (`vertical-lr`
/// with `text-orientation: sideways`): their glyphs' tops, the line-over side, face block-end, so
/// their alphabetic baseline and line-under side are toward block-start. Parley lays a line out
/// over-side first and paint turns it within its slot (`draw_vertical_inline_layout`); its inline
/// boxes and the baselines the root exports are turned the same way (WPT css-flexbox
/// `baseline-synthesis-003`, css-grid `grid-self-baseline-004`).
fn sideways_inverted_lines(wm: stylo_taffy::WritingMode) -> bool {
    wm.is_vertical() && wm.is_sideways() && wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED)
}

/// A float met mid-line, laid out but not yet placed in the block formatting context
#[cfg(feature = "floats")]
struct PendingFloat {
    node_id: NodeId,
    /// pyro: the index of its item in the layout (parley `BreakerState::item_index`)
    item: usize,
    output: LayoutOutput,
    margin: taffy::Rect<f32>,
    direction: taffy::FloatDirection,
    clear: Clear,
}

impl LayoutPassState<'_> {
    fn bounded_inline_inputs(
        &mut self,
        node_id: NodeId,
        mut outer: LayoutInput,
        margin: taffy::Rect<f32>,
        stretch_height: Option<f32>,
        quirks_percent_height: bool,
    ) -> LayoutInput {
        let style = self.child_layout_style(&self.nodes[node_id]);
        if quirks_percent_height {
            let raw = style.size().height.into_raw();
            if raw.tag() != taffy::CompactLength::PERCENT_TAG
                && raw.tag() != taffy::CompactLength::STRETCH_TAG
                && !raw.is_plain_calc()
            {
                outer.parent_size.height = None;
            }
        }
        let replaced = style.flags.contains(StyleFlags::IS_REPLACED);
        let mut inputs = inline_box_inputs(style.size().width, style.size().height, stretch_height.filter(|_| !replaced), margin, outer);
        if replaced { return inputs; }
        let min = taffy::BlockItemStyle::min_size_keyword(&style);
        let max = taffy::BlockItemStyle::max_size_keyword(&style);
        let mut cross_height = inputs.known_dimensions.height;
        if cross_height.is_none() && (!min.width.is_auto() || !max.width.is_auto()) {
            let padding = style.padding().resolve_or_zero(outer.parent_size.width, resolve_calc_value);
            let border = style.border().resolve_or_zero(outer.parent_size.width, resolve_calc_value);
            let inset = (padding + border).vertical_axis_sum();
            let height = style.size().height.maybe_resolve(outer.parent_size.height, resolve_calc_value);
            let lower = style.min_size().height.maybe_resolve(outer.parent_size.height, resolve_calc_value);
            let upper = style.max_size().height.maybe_resolve(outer.parent_size.height, resolve_calc_value);
            let adjustment = if style.box_sizing() == BoxSizing::ContentBox { inset } else { 0.0 };
            cross_height = height.maybe_min(upper).maybe_max(lower).map(|value| (value + adjustment).max(inset));
        }
        drop(style);
        let child = crate::taffy_node_id(node_id);
        if !min.width.is_auto() || !max.width.is_auto() {
            let measure = LayoutInput { run_mode: RunMode::ComputeSize, axis: RequestedAxis::Horizontal, ..inputs };
            let preferred = self.compute_child_layout(child, measure).size.width;
            let mut limit = |keyword: taffy::Dimension| {
                if keyword.is_auto() || (keyword.is_stretch() && outer.available_space.width.into_option().is_none()) { return None; }
                let constraint = LayoutInput { sizing_mode: SizingMode::ContentSize, available_space: outer.available_space, ..measure };
                let mut bound = inline_box_inputs(keyword, taffy::Dimension::auto(), None, margin, constraint);
                bound.known_dimensions.height = cross_height;
                if !keyword.is_stretch() { bound.known_dimensions.width = None; }
                Some(bound.known_dimensions.width.unwrap_or_else(|| self.compute_child_layout(child, bound).size.width))
            };
            inputs.known_dimensions.width = Some(preferred.maybe_min(limit(max.width)).maybe_max(limit(min.width)));
        }
        if let Some(height) = stretch_height && (min.height.is_stretch() || max.height.is_stretch()) {
            let stretch = (height - margin.vertical_axis_sum()).max(0.0);
            let measure = LayoutInput { run_mode: RunMode::ComputeSize, axis: RequestedAxis::Vertical, ..inputs };
            let preferred = self.compute_child_layout(child, measure).size.height;
            inputs.known_dimensions.height = Some(preferred.maybe_min(max.height.is_stretch().then_some(stretch)).maybe_max(min.height.is_stretch().then_some(stretch)));
        }
        inputs
    }

    /// pyro: how many lines the line clamp of an ancestor of `node_id` (in its block formatting
    /// context) leaves to it: the clamp's count less the lines laid out before it, the clamp root
    /// node ID, and whether non-empty in-flow content follows `node_id` inside that clamp root;
    /// `None` without one (or one without a count, `line-clamp: auto`).
    fn clamp_lines_left(&self, node_id: NodeId) -> Option<(usize, NodeId, bool)> {
        fn lines_in(nodes: &crate::NodeTree, id: NodeId, depth: u32) -> usize {
            let node = &nodes[id];
            if let Some(text) = node.data.downcast_element().and_then(|el| el.inline_layout_data.as_deref()) {
                return text.counted_lines as usize;
            }
            if depth > 32 {
                return 0;
            }
            node.layout_children.borrow().iter().flatten().map(|&c| lines_in(nodes, c, depth + 1)).sum()
        }
        fn has_content(nodes: &crate::NodeTree, id: NodeId, depth: u32) -> bool {
            let node = &nodes[id];
            if node.is_out_of_flow() {
                return false;
            }
            if let crate::node::NodeData::Text(data) = &node.data {
                return !data.content.trim().is_empty();
            }
            if let Some(el) = node.data.downcast_element() {
                if el.inline_layout_data.as_deref().is_some_and(|text| text.counted_lines > 0) {
                    return true;
                }
                if el.name.local == markup5ever::local_name!("br") || crate::layout::replaced::is_replaced(el) {
                    return true;
                }
            }
            if node.primary_styles().is_some_and(|s| s.get_box().display.is_none()) {
                return false;
            }
            if node.flags.is_inline_root() && !node.children.is_empty() {
                return true;
            }
            if depth > 32 {
                return false;
            }
            node.layout_children.borrow().iter().flatten().any(|&c| has_content(nodes, c, depth + 1))
                || node.children.iter().any(|&c| has_content(nodes, c, depth + 1))
        }
        let mut used = 0usize;
        let mut has_following = false;
        let mut child = node_id;
        for _ in 0..64 {
            let parent = self.nodes[child].layout_parent.get()?;
            let node = &self.nodes[parent];
            let clamp_spec = self.line_clamp_of(parent);
            if clamp_spec.is_none() && !node.is_anonymous() && node.taffy_display() != taffy::Display::Block {
                return None;
            }
            if let Some(children) = node.layout_children.borrow().as_ref() {
                let mut seen_child = false;
                for &sibling in children.iter() {
                    if sibling == child {
                        seen_child = true;
                        continue;
                    }
                    if self.nodes[sibling].is_out_of_flow() {
                        continue;
                    }
                    if !seen_child {
                        used += lines_in(&self.nodes, sibling, 0);
                    } else if !has_following && has_content(&self.nodes, sibling, 0) {
                        has_following = true;
                    }
                }
            }
            if let Some(spec) = clamp_spec {
                // (`line-clamp: auto` balances after clamping in `line_clamp.rs`: WPT
                // css-overflow `line-clamp-balance-003`..`-010`.)
                return (spec.lines != u32::MAX && !spec.auto)
                    .then(|| ((spec.lines as usize).saturating_sub(used), parent, has_following));
            }
            child = parent;
        }
        None
    }

    /// Whether `node_id` or a BFC ancestor has `line-clamp: auto` (`ClampSpec::auto`), which
    /// balances kept lines after initial clamping rather than before.
    fn has_auto_clamp_in_bfc(&self, node_id: NodeId) -> bool {
        let stays_in_bfc = |id: NodeId| {
            let node = &self.nodes[id];
            node.is_anonymous()
                || node.primary_styles().is_some_and(|s| {
                    use style::values::computed::Overflow;
                    use style::values::specified::box_::{DisplayInside, DisplayOutside};
                    let b = s.get_box();
                    b.display.outside() == DisplayOutside::Block
                        && b.display.inside() == DisplayInside::Flow
                        && matches!(b.overflow_x, Overflow::Visible | Overflow::Clip)
                        && matches!(b.overflow_y, Overflow::Visible | Overflow::Clip)
                        && !crate::node::style_is_out_of_flow(&s)
                        && !b.float.is_floating()
                })
        };
        let mut cur = node_id;
        for _ in 0..64 {
            if self.line_clamp_of(cur).is_some_and(|s| s.auto) {
                return true;
            }
            if !stays_in_bfc(cur) {
                return false;
            }
            let Some(parent) = self.nodes[cur].layout_parent.get() else { return false };
            cur = parent;
        }
        false
    }

    /// Re-balances `block` (width `block_width` CSS px) after `line-clamp: auto` clamped it to
    /// `kept_lines` (`None` if all lines fit so far), returning whether line break ranges changed.
    pub(crate) fn rebalance_for_auto_clamp(
        &mut self,
        clamp_root: NodeId,
        block: NodeId,
        block_width: f32,
        kept_lines: Option<usize>,
        has_following: bool,
        ellipsis_text: &str,
    ) -> bool {
        let scale = self.doc.viewport.scale();
        let max_advance = block_width * scale;
        let wants = self.nodes[block].primary_styles().is_some_and(|s| {
            let text = s.get_inherited_text();
            text.text_wrap_mode != style::computed_values::text_wrap_mode::T::Nowrap
                && s.slow_clone_text_wrap_style() == style::values::computed::TextWrapStyle::Balance
        });
        if !wants || !max_advance.is_finite() {
            return false;
        }
        let ellipsis = if ellipsis_text.is_empty() {
            Box::default()
        } else {
            self.shape_ellipsis(block, ellipsis_text)
        };
        let ellipsis_width = ellipsis
            .lines()
            .next()
            .map_or(0.0, |l| (ellipsis.full_width().max(0.0) - l.metrics().hanging_advance).max(0.0));
        let alignment_info = self.nodes[block]
            .primary_styles()
            .map(|s| {
                let text_align = s.clone_text_align();
                let alignment = stylo_to_parley::text_align(text_align);
                let last_line_alignment = stylo_to_parley::text_align_last(s.clone_text_align_last()).or(
                    (text_align == style::values::specified::TextAlignKeyword::JustifyAll)
                        .then_some(parley::Alignment::Justify),
                );
                (alignment, last_line_alignment)
            })
            .unwrap_or((parley::layout::Alignment::Start, None));
        let Some(inline_layout) = self.nodes[block]
            .data
            .downcast_element_mut()
            .and_then(|el| el.inline_layout_data.as_deref_mut())
        else {
            return false;
        };
        if inline_layout.first_line_layout
            || inline_layout.layout.inline_boxes().any(|b| b.kind != parley::InlineBoxKind::SpanStart && b.kind != parley::InlineBoxKind::SpanEnd)
        {
            return false;
        }
        if kept_lines.is_some_and(|target| !(2..=6).contains(&target)) {
            return false;
        }
        let old_height = inline_layout.layout.height() / scale;
        let old_ranges: Vec<std::ops::Range<usize>> =
            inline_layout.layout.lines().map(|l| l.text_range()).collect();
        inline_layout.layout.break_all_lines(Some(max_advance));
        let has_forced_break = inline_layout
            .layout
            .lines()
            .take(inline_layout.layout.len().saturating_sub(1))
            .any(|l| l.break_reason() == BreakReason::Explicit);
        if has_forced_break {
            inline_layout.layout.break_all_lines(Some(max_advance));
            return false;
        }
        let total_lines = inline_layout.layout.len();
        let limit = if let Some(target) = kept_lines {
            if total_lines < target || (total_lines == target && !has_following) {
                None
            } else {
                let cut_end = clamped_cut_end(&inline_layout.layout, target, ellipsis_width, max_advance, scale);
                balanced_wrap_limit_with_target(
                    |width| break_clamped_counts(&mut inline_layout.layout, width, scale, target, cut_end, ellipsis_width),
                    max_advance,
                    scale,
                    target,
                    Some(target),
                )
            }
        } else {
            balanced_wrap_limit(
                |width| break_counts(&mut inline_layout.layout, width, scale),
                max_advance,
                scale,
                6,
            )
        };
        let Some(limit) = limit else {
            return false;
        };
        inline_layout.layout.break_all_lines(Some(limit));
        // pyro: `text-wrap: balance` narrows the wrap limit to balance line breaks, not the
        // container width used for alignment or `line-clamp` ellipsis fitting (e.g. when balancing
        // moves a word onto a second line that is then clamped away: `line-clamp-balance-005`).
        inline_layout.layout.set_unwrapped_max_advance(max_advance);
        let new_ranges: Vec<std::ops::Range<usize>> =
            inline_layout.layout.lines().map(|l| l.text_range()).collect();
        let options = AlignmentOptions {
            align_when_overflowing: false,
            last_line_alignment: alignment_info.1,
        };
        inline_layout.layout.align(alignment_info.0, options);
        inline_layout.counted_lines = inline_layout.layout.len() as u32;
        let new_height = inline_layout.layout.height() / scale;
        let delta_h = new_height - old_height;
        if block != clamp_root && delta_h.abs() > 0.01 {
            self.nodes[block].update_unrounded_layout(|l| l.size.height = (l.size.height + delta_h).max(0.0));
        }
        old_ranges != new_ranges
    }
}

/// pyro: the advance at which the lines of a `text-wrap-style: balance` block wrap: the least
/// one that breaks `layout` into as many lines as `max_advance` does. `None` when there is
/// nothing to balance (one line) or too much (more than Blink's six lines).
/// pyro: the most widths a `text-wrap: balance` search tries (a bisection to a quarter pixel of
/// widths up to 2^30 px takes about 32).
const MAX_BALANCE_TRIALS: usize = 40;

fn balanced_wrap_limit(
    break_at: impl FnMut(f32) -> (usize, usize, usize),
    max_advance: f32,
    scale: f32,
    max_lines: usize,
) -> Option<f32> {
    balanced_wrap_limit_with_target(break_at, max_advance, scale, max_lines, None)
}

fn balanced_wrap_limit_with_target(
    mut break_at: impl FnMut(f32) -> (usize, usize, usize),
    max_advance: f32,
    scale: f32,
    max_lines: usize,
    target_lines: Option<usize>,
) -> Option<f32> {
    const MAX_LINES: usize = 6;
    if !max_advance.is_finite() || max_advance <= 0.0 {
        return None;
    }
    let (lines, emergency, overflows) = break_at(max_advance);
    let lines = target_lines.map_or(lines, |t| lines.max(t));
    if !(2..=MAX_LINES.min(max_lines)).contains(&lines) {
        return None;
    }
    let (mut low, mut high) = (0.0f32, max_advance);
    // To a quarter of a CSS pixel, and at most `MAX_BALANCE_TRIALS` widths: a midpoint that
    // rounds to an endpoint (adjacent large f32 widths further apart than the tolerance) ends the
    // search instead of trying it again forever.
    let mut trials = 0;
    while high - low > 0.25 * scale && trials < MAX_BALANCE_TRIALS {
        let middle = (low + high) / 2.0;
        if middle <= low || middle >= high {
            break;
        }
        trials += 1;
        let now = break_at(middle);
        if now.0 <= lines && now.1 <= emergency && now.2 <= overflows {
            high = middle;
        } else {
            low = middle;
        }
    }
    (high < max_advance).then_some(high)
}

/// pyro: `layout` broken at `width`: its lines, and those that end at an emergency break
/// (`overflow-wrap`) or overflow it, which are no balance (`balanced_wrap_limit`).
fn break_counts(layout: &mut parley::Layout<crate::node::TextBrush>, width: f32, scale: f32) -> (usize, usize, usize) {
    layout.break_all_lines(Some(width));
    let mut emergency = 0;
    let mut overflows = 0;
    for line in layout.lines() {
        let metrics = line.metrics();
        emergency += usize::from(line.break_reason() == parley::layout::BreakReason::Emergency);
        overflows += usize::from(metrics.indent + metrics.advance - metrics.hanging_advance > width + 0.01 * scale);
    }
    (layout.len(), emergency, overflows)
}

/// pyro: byte offset of the last visible content kept within `clamp` lines when clamping with an
/// ellipsis of `ellipsis_width` at `max_advance`.
fn clamped_cut_end(
    layout: &parley::Layout<crate::node::TextBrush>,
    clamp: usize,
    ellipsis_width: f32,
    max_advance: f32,
    scale: f32,
) -> usize {
    let last_non_ws_end = |line: &parley::Line<'_, crate::node::TextBrush>| -> Option<usize> {
        let mut end = None;
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                for cluster in run.visual_clusters() {
                    if !cluster.is_space_or_nbsp() && !cluster.is_hard_line_break() && cluster.advance() > 0.0 {
                        let r_end = cluster.text_range().end;
                        end = Some(end.map_or(r_end, |e: usize| e.max(r_end)));
                    }
                }
            }
        }
        end
    };
    let Some(line) = layout.get(clamp - 1) else {
        return 0;
    };
    let metrics = line.metrics();
    let epsilon = 0.01 * scale;
    if metrics.indent + metrics.advance - metrics.hanging_advance + ellipsis_width <= max_advance + epsilon {
        return last_non_ws_end(&line).unwrap_or_else(|| line.text_range().end);
    }
    let rtl = line.is_rtl();
    let line_start = if rtl {
        metrics.inline_min_coord + metrics.offset + metrics.advance
    } else {
        metrics.inline_min_coord + metrics.offset
    };
    let mut atoms: Vec<(usize, usize, f32, f32, bool, bool)> = Vec::new();
    for item in line.items() {
        if let parley::PositionedLayoutItem::GlyphRun(run) = item {
            let mut x = run.offset();
            for cluster in run.visual_clusters() {
                let adv = cluster.advance();
                let ws = cluster.is_space_or_nbsp() || cluster.is_hard_line_break() || adv <= 0.0;
                atoms.push((
                    cluster.text_range().start,
                    cluster.text_range().end,
                    x,
                    x + adv,
                    ws,
                    cluster.is_soft_wrap_opportunity(),
                ));
                x += adv;
            }
        }
    }
    atoms.sort_by_key(|a| a.0);
    let mut far = line_start;
    let mut best_fit: Option<usize> = None;
    let mut last_non_ws: Option<usize> = None;
    let fits = |f: f32| {
        let used = if rtl { line_start - f } else { f - line_start };
        metrics.indent + used + ellipsis_width <= max_advance + epsilon
    };
    for (i, &(_, end, x0, x1, ws, opp)) in atoms.iter().enumerate() {
        if i > 0 && opp && fits(far) {
            best_fit = last_non_ws.or(best_fit);
        }
        if !ws {
            far = if rtl { far.min(x0) } else { far.max(x1) };
            last_non_ws = Some(end);
        }
    }
    if fits(far) {
        return last_non_ws.unwrap_or_else(|| line.text_range().end);
    }
    if let Some(best) = best_fit {
        return best;
    }
    layout
        .get(clamp - 2)
        .and_then(|prev| last_non_ws_end(&prev).or(Some(prev.text_range().end)))
        .unwrap_or(0)
}

/// pyro: like [`break_counts`], but only for the content up to `cut_end` within `clamp` lines,
/// reserving `ellipsis_width` on the clamp line.
fn break_clamped_counts(
    layout: &mut parley::Layout<crate::node::TextBrush>,
    width: f32,
    scale: f32,
    clamp: usize,
    cut_end: usize,
    ellipsis_width: f32,
) -> (usize, usize, usize) {
    layout.break_all_lines(Some(width));
    let mut lines = 0usize;
    let mut emergency = 0usize;
    let mut overflows = 0usize;
    let mut covered_cut = false;
    for line in layout.lines() {
        lines += 1;
        let metrics = line.metrics();
        emergency += usize::from(line.break_reason() == parley::layout::BreakReason::Emergency);
        let is_last_needed = line.text_range().end >= cut_end;
        let extra = if is_last_needed { ellipsis_width } else { 0.0 };
        overflows += usize::from(
            metrics.indent + metrics.advance - metrics.hanging_advance + extra > width + 0.01 * scale,
        );
        if is_last_needed {
            covered_cut = true;
            break;
        }
        if lines >= clamp {
            break;
        }
    }
    if !covered_cut {
        lines = clamp + 1;
    }
    (lines, emergency, overflows)
}

/// pyro: `text-wrap: balance` beside floats, as in Blink: every line's room to wrap in is
/// narrowed by the same amount, the most (to a quarter of a CSS pixel) that keeps the lines'
/// count, emergency breaks and block size, found by laying the lines out again from the floats
/// as they were before them (`BlockContext::float_snapshot`) for each width tried.
#[cfg(feature = "floats")]
struct FloatBalance {
    snapshot: taffy::FloatSnapshot,
    placed_floats: usize,
    br_clear_floor: f32,
    max_lines: usize,
    /// The lines, emergency breaks and bottom of the unbalanced layout.
    first: Option<(usize, usize, f64)>,
    /// The bisection: `low` keeps the layout, `high` does not.
    low: f32,
    high: f32,
    /// The reduction the last layout was made with.
    reduction: f32,
    /// The widths tried so far (`MAX_BALANCE_TRIALS` at most).
    trials: usize,
}

#[cfg(feature = "floats")]
impl FloatBalance {
    const MAX_LINES: usize = 6;

    /// The reduction to lay out with next after a layout with `self.reduction` gave `result`
    /// (lines, emergency breaks, bottom), or `None` when that layout is the one to keep.
    fn next(&mut self, result: (usize, usize, f64), scale: f32) -> Option<f32> {
        let Some(first) = self.first else {
            if !(2..=self.max_lines).contains(&result.0) {
                return None;
            }
            self.first = Some(result);
            return Some((self.low + self.high) / 2.0);
        };
        let keeps = result.0 <= first.0 && result.1 <= first.1 && result.2 <= first.2 + 0.01 * f64::from(scale);
        if keeps {
            self.low = self.reduction;
        } else {
            self.high = self.reduction;
        }
        self.trials += 1;
        let middle = (self.low + self.high) / 2.0;
        // (A midpoint that rounds to an endpoint, or too many widths tried, ends the search.)
        if self.high - self.low > 0.25 * scale
            && self.trials < MAX_BALANCE_TRIALS
            && middle > self.low
            && middle < self.high
        {
            return Some(middle);
        }
        (self.reduction != self.low).then_some(self.low)
    }
}

/// Tolerance (in CSS px) for content fitting into a slot
#[cfg(feature = "floats")]
const FIT_TOLERANCE: f32 = 0.001;

/// Lay out the next line into `slot` (content-box relative, in CSS px)
#[cfg(feature = "floats")]
fn set_line_slot(state: &mut BreakerState, slot: &ContentSlot, scale: f32, slack: f32, mirror: bool) {
    // With huge insets, f32 rounding can make the slot slightly wider than the layout
    let max_advance = (slot.width * scale + slack).min(state.layout_max_advance());
    state.set_line_max_advance(max_advance);
    // pyro: the lines of `sideways-lr` run from the bottom, Taffy's right: a slot (left to
    // right in Taffy's axes) starts that far from the line-left side.
    let layout_width = state.layout_max_advance();
    if mirror && layout_width < f32::MAX / 2.0 {
        state.set_line_x((layout_width - (slot.x + slot.width) * scale).max(0.0));
    } else {
        state.set_line_x(slot.x * scale);
    }
    state.set_line_y((slot.y * scale) as f64);
}

/// The slot to retry a just-broken line in if it doesn't fit the slot it was laid out into
/// (CSS 2.1 §9.5): a line taller than its slot is retried in the slot narrowed by the floats
/// beside its full height, and a line whose content overflows its slot is moved down to the
/// next slot (or below the floats if there is none). Like browsers, content that can't wrap
/// (`text-wrap-mode: nowrap`) is left to overflow its slot instead of being moved down.
#[cfg(feature = "floats")]
fn retry_line_slot(
    block_ctx: &BlockContext,
    slot: &ContentSlot,
    line: &LineBreakData,
    wraps: bool,
    scale: f32,
) -> Option<ContentSlot> {
    let segment_id = slot.segment_id?;
    let line_y = (line.line_y_start / scale as f64) as f32;
    let line_height = ((line.line_y_end - line.line_y_start) / scale as f64) as f32;
    let advance = (line.metrics.advance - line.metrics.hanging_advance) / scale;

    if wraps && advance > slot.width.max(0.0) + FIT_TOLERANCE {
        if block_ctx.has_exclusions() {
            let next_x = block_ctx.find_content_slot_after_x(
                line_y,
                line_height,
                Clear::None,
                None,
                Some(slot.x + slot.width + 0.01),
            );
            if next_x.segment_id.is_some() {
                return Some(next_x);
            }
        }
        let next_slot =
            block_ctx.find_content_slot(line_y, line_height, Clear::None, Some(segment_id));
        if next_slot.segment_id.is_some() {
            return Some(next_slot);
        }
        return Some(block_ctx.find_content_slot(line_y, line_height, Clear::Both, None));
    }

    if line_height <= slot.height {
        return None;
    }
    let narrowed_slot = block_ctx.find_content_slot(line_y, line_height, Clear::None, None);
    let moved_or_narrowed = narrowed_slot.y > slot.y + FIT_TOLERANCE
        || (narrowed_slot.x >= slot.x - FIT_TOLERANCE
            && (narrowed_slot.x > slot.x + FIT_TOLERANCE
                || narrowed_slot.width < slot.width - FIT_TOLERANCE));
    moved_or_narrowed.then_some(narrowed_slot)
}

/// pyro: the slot to retry a line in that a retry narrowed for a taller attempt, when the
/// line's own height leaves it more room (the content that made the attempt taller moved on to
/// the next line): the slot beside the floats over the line's own height, if wider. Taken once
/// per line, so that the line cannot go back and forth.
#[cfg(feature = "floats")]
fn wider_line_slot(block_ctx: &BlockContext, slot: &ContentSlot, line: &LineBreakData, scale: f32) -> Option<ContentSlot> {
    slot.segment_id?;
    let line_y = (line.line_y_start / scale as f64) as f32;
    let line_height = ((line.line_y_end - line.line_y_start) / scale as f64) as f32;
    let wider = block_ctx.find_content_slot(line_y, line_height, Clear::None, None);
    let widens = wider.x < slot.x - FIT_TOLERANCE || wider.x + wider.width > slot.x + slot.width + FIT_TOLERANCE;
    (widens && (wider.y - line_y).abs() <= FIT_TOLERANCE && wider.x <= slot.x + FIT_TOLERANCE && wider.x + wider.width >= slot.x + slot.width - FIT_TOLERANCE).then_some(wider)
}

impl LayoutPassState<'_> {
    /// pyro: `::first-line` styles that change layout, for lines broken at `width`: its first line
    /// ends where it ends with all of the text in those styles (as Chromium lays out the first line
    /// in them), the text up to there is built in them, and the line may not take the (unstyled)
    /// text after it (`Layout::set_first_line_limit`). The rest is the root's own.
    fn plan_first_line(
        &mut self,
        node_id: NodeId,
        inline_layout: &mut crate::node::TextLayout,
        width: f32,
        indent: f32,
        indent_options: IndentOptions,
    ) {
        let rebuild = |state: &mut Self, inline_layout: &mut crate::node::TextLayout, end: Option<usize>| {
            inline_layout.first_line_end = end;
            let crate::BaseDocument { nodes, layout_ctx, font_ctx, viewport, .. } = &mut **state;
            let mut font_ctx = font_ctx.lock().unwrap();
            super::build_inline_layout_into(nodes, layout_ctx, &mut font_ctx, inline_layout, viewport.scale(), node_id);
            drop(font_ctx);
            inline_layout.last_break = None;
            inline_layout.last_break_nowrap = None;
            inline_layout.final_lines = None;
            inline_layout.layout.set_text_indent(indent, indent_options);
        };
        if inline_layout.first_line_end.is_some() {
            rebuild(self, inline_layout, None);
        }
        inline_layout.layout.set_first_line_limit(None);
        inline_layout.layout.break_all_lines(Some(width));
        let (end, wrapped) = match (inline_layout.layout.len(), inline_layout.layout.lines().next()) {
            (2.., Some(line)) => (line.text_range().end, line.break_reason() != parley::layout::BreakReason::Explicit),
            _ => return,
        };
        rebuild(self, inline_layout, Some(end));
        // (A forced break ends it there anyway.)
        if !wrapped {
            return;
        }
        inline_layout.layout.set_first_line_limit(Some(end));
    }

    /// Place a float laid out by inline layout at or below `min_y` (content-box relative)
    #[cfg(feature = "floats")]
    fn place_inline_float(
        &mut self,
        block_ctx: &mut BlockContext,
        float: PendingFloat,
        min_y: f32,
        container_pb: taffy::Rect<f32>,
        oof_candidates: &mut OofCandidates,
        span_offset: taffy::Point<f32>,
        containing_block_width: f32,
        containing_block_height: Option<f32>,
        containing_block_rtl: bool,
    ) {
        let PendingFloat {
            node_id,
            item: _,
            mut output,
            margin,
            direction,
            clear,
        } = float;

        // Note: `pos` is content-box relative
        let margin_box = output.size + margin.sum_axes();
        let min_y = if self.multicol_strip_depth > 0 { self.spanner_floors.get(&node_id).map_or(min_y, |floor| min_y.max(floor - container_pb.top - margin.top)) } else { min_y };
        // pyro: a float with a `shape-outside` float area (CSS Shapes 1)
        let wm = self.layout_wm;
        let node = &self.nodes[node_id];
        let image = node.element_data().and_then(|e| e.shape_images().first()).and_then(Option::as_ref).map(|d| &d.image);
        let bands = node.primary_styles().and_then(|style| {
            crate::layout::shape_outside::float_bands_for(&style, margin_box, margin, wm, containing_block_width, image)
        });
        let id = crate::taffy_node_id(node_id).into();
        let pos = match bands {
            Some(bands) => block_ctx.place_shaped_floated_box(id, margin_box, min_y, direction, clear, false, &bands),
            None => block_ctx.place_floated_box(id, margin_box, min_y, direction, clear, false),
        };

        // pyro: relatively positioned inline boxes around the float move it as they move the rest
        // of their content (CSS 2.1 § 9.4.3), not where it is placed (WPT
        // `block-in-inline-float-between-001`).
        // pyro: and its own `position: relative` offset moves it from where it is placed (CSS 2.1
        // § 9.4.3; WPT css-overflow `line-clamp-with-floats-008`). Its containing block's
        // direction decides between `left` and `right` (§ 9.4.3); a percentage `top` is against its
        // containing block's height when that is definite, else `auto` (§ 9.3.2).
        let cb_rtl = containing_block_rtl;
        let own = self.nodes[node_id]
            .primary_styles()
            .filter(|style| style.clone_position() == style::computed_values::position::T::Relative)
            .map_or(taffy::Point::ZERO, |style| {
                let mut own = crate::layout::inline::relative::relative_offset(
                    &style,
                    taffy::Size { width: containing_block_width, height: containing_block_height.unwrap_or(0.0) },
                    cb_rtl,
                );
                let percent_y = |inset: &style::values::computed::Inset| {
                    matches!(inset, style::values::computed::Inset::LengthPercentage(lp) if lp.has_percentage())
                };
                let position = style.get_position();
                let y_inset = if !matches!(position.top, style::values::computed::Inset::Auto) {
                    &position.top
                } else {
                    &position.bottom
                };
                if containing_block_height.is_none() && percent_y(y_inset) {
                    own.y = 0.0;
                }
                own
            });
        let location = taffy::Point {
            x: pos.x + margin.left + container_pb.left + span_offset.x + own.x,
            y: pos.y + margin.top + container_pb.top + span_offset.y + own.y,
        };
        let size = output.size;
        self.nodes[node_id].update_unrounded_layout(|layout| {
            layout.size = size;
            layout.location = location;
            layout.margin = margin;
        });
        self.inline_placed_floats.push((node_id, pos.y));

        // Translate anchors from item-relative to container-relative
        // coordinates and collect candidates bubbled from the float's subtree
        if !output.oof_candidates.is_empty() {
            output.oof_candidates.translate(location);
            oof_candidates.append(&mut output.oof_candidates);
        }
    }

    /// pyro: the layout of an initial letter box (`NodeFlags::IS_INITIAL_LETTER_BOX`,
    /// `layout::first_letter`): its letter on one line; the box as wide as its text indent and
    /// the ink of the glyphs, and as tall as the ink (Blink's `CalculateInitialLetterBoxInlineSize`
    /// and `AdjustInitialLetterInTextPosition`, the ink rounded out to layout units); the ink's
    /// top-left corner at the content box's top-left corner after the indent; the first baseline
    /// the ink's ascent below the content box's top.
    fn compute_initial_letter_box_layout(&mut self, node_id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        let scale = self.viewport.scale();
        let style = self.nodes[node_id].layout_style();
        let padding = style.padding().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let border = style.border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        drop(style);
        let pb = padding + border;
        let indent = self.nodes[node_id]
            .primary_styles()
            .map_or(0.0, |s| s.slow_clone_text_indent().length.resolve(CSSPixelLength::new(0.0)).px());
        let Some(mut text) = self.nodes[node_id].data.downcast_element_mut().and_then(|e| e.take_inline_layout()) else {
            return LayoutOutput::HIDDEN;
        };
        let options = AlignmentOptions { align_when_overflowing: false, last_line_alignment: None };
        // pyro: preserved white space before the letter is in the box, before the ink, and a tab
        // goes to the paragraph's tab stops (the root's space, not the letter's: Blink; WPT
        // css-inline `initial-letter-with-tab`).
        let leading_space = text.text.starts_with(|c: char| c.is_whitespace());
        if leading_space {
            let parent_size = self.nodes[node_id]
                .parent
                .and_then(|parent| self.nodes[parent].primary_styles())
                .map(|s| s.get_font().font_size.used_size.0.px());
            let own_size = self.nodes[node_id].primary_styles().map(|s| s.get_font().font_size.used_size.0.px());
            if let (Some(parent_size), Some(own_size)) = (parent_size, own_size)
                && own_size > 0.0
            {
                let (space, min_advance) = text.layout.tab_stops();
                let ratio = parent_size / own_size;
                text.layout.set_tab_stops(space * ratio, min_advance * ratio);
            }
        }
        text.layout.set_text_indent(0.0, IndentOptions::default());
        text.layout.break_all_lines(None);
        text.layout.align(parley::Alignment::Start, options);
        let baseline = text.layout.get(0).map_or(0.0, |line| line.metrics().baseline) / scale;
        let out = |v: f32, up: bool| {
            let v = v * 64.0;
            (if up { (v - 0.01).ceil() } else { (v + 0.01).floor() }) / 64.0
        };
        let [left, top, right, bottom] = match glyph_ink_bounds(&text.layout) {
            Some([l, t, r, b]) => [out(l / scale, false), out(t / scale, false), out(r / scale, true), out(b / scale, true)],
            None => [0.0, 0.0, text.layout.width() / scale, text.layout.height() / scale],
        };
        let (left, right) = match leading_space {
            // Right-to-left, the white space is on the ink's right.
            true if text.layout.is_rtl() => (left, right.max(out(text.layout.full_width() / scale, true))),
            true => (left.min(0.0), right),
            false => (left, right),
        };
        text.layout.set_text_indent((indent - left) * scale, IndentOptions::default());
        text.layout.break_all_lines(None);
        text.layout.align(parley::Alignment::Start, options);
        text.block_offset = -top;
        text.hit_reach = None;
        text.line_box_top = pb.top;
        text.counted_lines = 1;
        let size = Size {
            width: (indent + right - left).max(0.0) + pb.left + pb.right,
            height: (bottom - top).max(0.0) + pb.top + pb.bottom,
        };
        let first = pb.top + baseline - top;
        self.nodes[node_id].data.downcast_element_mut().unwrap().inline_layout_data = Some(text);
        LayoutOutput::from_sizes_and_baselines(
            size,
            taffy::ScrollableOverflow::ZERO,
            taffy::Baselines::new(Some(first), Some(first)),
        )
    }

    pub(crate) fn compute_inline_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::LayoutOutput {
        // (A floated first letter's box is laid out as any inline root.)
        if self.nodes[node_id].flags.contains(NodeFlags::IS_INITIAL_LETTER_BOX)
            && self.nodes[node_id].primary_styles().is_some_and(|style| style.slow_clone_initial_letter().size > 0.0)
        {
            return self.compute_initial_letter_box_layout(node_id, inputs);
        }
        // pyro: the floats this inline layout places (`inline_placed_floats`), apart from those
        // of the layouts it runs.
        let outer_floats = core::mem::take(&mut self.inline_placed_floats);
        let output = self.compute_inline_root_layout(node_id, inputs, block_ctx);
        self.inline_placed_floats = outer_floats;
        output
    }

    fn compute_inline_root_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::LayoutOutput {
        let LayoutInput {
            known_dimensions,
            parent_size,
            run_mode,
            ..
        } = inputs;
        let mut style = self.nodes[node_id].layout_style();
        // pyro: a box laid out in an orthogonal flow resolves its percentage padding against its
        // containing block's inline size, not the transposed parent size (`layout::writing_mode`).
        style.set_percent_basis(self.orthogonal_percent_basis_of(node_id));

        // Pull these out earlier to avoid borrowing issues
        let is_scroll_container =
            style.overflow().x.is_scroll_container() || style.overflow().y.is_scroll_container();
        let padding = style
            .padding()
            .resolve_or_zero(parent_size.width, resolve_calc_value)
            + inputs.extra_padding;
        let border = style
            .border()
            .resolve_or_zero(parent_size.width, resolve_calc_value);
        let padding_border_size = (padding + border).sum_axes();
        let box_sizing_adjustment = if style.box_sizing() == BoxSizing::ContentBox {
            padding_border_size
        } else {
            Size::ZERO
        };

        // Resolve node's preferred/min/max sizes (width/heights) against the available space (percentages resolve to pixel values)
        // For ContentSize mode, we pretend that the node has no size styles as these should be ignored.
        let (clamped_style_size, min_size, max_size, _aspect_ratio) = match inputs.sizing_mode {
            SizingMode::ContentSize => {
                let node_size = known_dimensions;
                let node_min_size = Size::NONE;
                let node_max_size = Size::NONE;
                (node_size, node_min_size, node_max_size, None)
            }
            SizingMode::InherentSize => {
                let aspect_ratio = style.aspect_ratio();
                let style_size = style
                    .size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_apply_aspect_ratio(aspect_ratio)
                    .maybe_add(box_sizing_adjustment);
                let style_min_size = style
                    .min_size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_apply_aspect_ratio(aspect_ratio)
                    .maybe_add(box_sizing_adjustment);
                let style_max_size = style
                    .max_size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_add(box_sizing_adjustment);

                let node_size =
                    known_dimensions.or(style_size.maybe_clamp(style_min_size, style_max_size));
                (node_size, style_min_size, style_max_size, aspect_ratio)
            }
        };

        // If both min and max in a given axis are set and max <= min then this determines the size in that axis
        let min_max_definite_size = min_size.zip_map(max_size, |min, max| match (min, max) {
            (Some(min), Some(max)) if max <= min => Some(min),
            _ => None,
        });

        let styled_based_known_dimensions = known_dimensions
            .or(min_max_definite_size)
            .or(clamped_style_size)
            .maybe_max(padding_border_size);

        let height_content_keyword = inputs.sizing_mode == SizingMode::InherentSize && {
            let content = |keyword: taffy::Dimension| keyword.is_sizing_keyword() && !keyword.is_stretch();
            let (min, max) = taffy::BlockContainerStyle::own_height_keywords(&style);
            content(min) || content(max)
        };

        // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
        // is ComputeSize (and thus the container's size is all that we're interested in)
        if run_mode == RunMode::ComputeSize && !(height_content_keyword && known_dimensions.height.is_none()) {
            if let Size {
                width: Some(width),
                height: Some(height),
            } = styled_based_known_dimensions
            {
                return LayoutOutput::from_outer_size(Size { width, height });
            }
        }

        drop(style);

        // Unwrap the block formatting context if one was passed, or else create a new one
        match block_ctx {
            Some(inherited_bfc) if !is_scroll_container => self.compute_inline_layout_inner(
                node_id,
                LayoutInput {
                    known_dimensions: styled_based_known_dimensions,
                    ..inputs
                },
                inherited_bfc,
            ),
            _ => {
                let mut root_bfc = BlockFormattingContext::new();
                let mut root_ctx = root_bfc.root_block_context();
                self.compute_inline_layout_inner(
                    node_id,
                    LayoutInput {
                        known_dimensions: styled_based_known_dimensions,
                        ..inputs
                    },
                    &mut root_ctx,
                )
            }
        }
    }

    /// The out-of-flow positions for which an inline span between the inline box `box_id` and its
    /// inline root `root_id` is a containing block (as `SPAN_*_CB` flags)
    fn inline_span_cb_flags(&self, root_id: NodeId, box_id: NodeId) -> StyleFlags {
        let root = &self.nodes[root_id];
        // The spans of an anonymous inline root are descendants of its parent
        let root_parent = root.is_anonymous().then_some(root.parent).flatten();

        let mut flags = StyleFlags::empty();
        let mut current = self.nodes[box_id].parent;
        while let Some(id) = current {
            if id == root_id || Some(id) == root_parent {
                return flags;
            }
            let ancestor = &self.nodes[id];
            if let Some(style) = ancestor.primary_styles() {
                let display = style.clone_display();
                if display.outside() == DisplayOutside::Inline
                    && display.inside() == DisplayInside::Flow
                {
                    let mut claims = stylo_taffy::convert::inline_containing_block_claims(&style);
                    if ancestor.element_data().is_some_and(|e| e.attrs().iter().any(|a| &*a.name.local == "drawable")) {
                        claims.fixed = true;
                    }
                    // pyro: not a split inline's: its parent lays its boxes out
                    // (`split_inline_containing_block`).
                    if claims.absolute && !(ancestor.is_split_inline() && self.split_inline_claims(id).absolute) {
                        flags |= StyleFlags::SPAN_ABSOLUTE_CB;
                    }
                    if claims.fixed && !(ancestor.is_split_inline() && self.split_inline_claims(id).fixed) {
                        flags |= StyleFlags::SPAN_FIXED_CB;
                    }
                }
            }
            current = ancestor.parent;
        }
        StyleFlags::empty()
    }

    /// pyro: the inline box (not atomic) between the out-of-flow box `box_id` and its inline root
    /// `root_id` that is its containing block: the nearest positioned one (for `position:
    /// fixed`, one that contains fixed boxes), with no other box between them that is.
    fn inline_containing_block_of(&self, root_id: NodeId, box_id: NodeId, position: taffy::Position) -> Option<NodeId> {
        let root = &self.nodes[root_id];
        let root_parent = root.is_anonymous().then_some(root.parent).flatten();
        let mut current = self.nodes[box_id].parent;
        while let Some(id) = current {
            if id == root_id || Some(id) == root_parent {
                return None;
            }
            let ancestor = &self.nodes[id];
            if let Some(style) = ancestor.primary_styles() {
                let display = style.clone_display();
                if display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow {
                    let mut claims = stylo_taffy::convert::inline_containing_block_claims(&style);
                    if ancestor.element_data().is_some_and(|e| e.attrs().iter().any(|a| &*a.name.local == "drawable")) {
                        claims.fixed = true;
                    }
                    if claims.for_position(position) {
                        return Some(id);
                    }
                }
            }
            current = ancestor.parent;
        }
        None
    }

    /// pyro: whether an in-flow atomic inline of `inline_layout` has a percentage in its width, its minimum or
    /// maximum width, or its horizontal margins or padding (which resolve against this block's width)
    fn inline_boxes_resolve_against_width(&self, inline_layout: &crate::node::TextLayout) -> bool {
        inline_layout.layout.inline_boxes().filter(|ibox| !ibox.kind.is_span_edge()).any(|ibox| {
            let style = self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]);
            if style.position().is_out_of_flow() {
                return false;
            }
            let pct = |raw: taffy::CompactLength| raw.uses_percentage();
            let (margin, padding) = (style.margin(), style.padding());
            pct(style.size().width.into_raw())
                || pct(style.min_size().width.into_raw())
                || pct(style.max_size().width.into_raw())
                || pct(margin.left.into_raw())
                || pct(margin.right.into_raw())
                || pct(padding.left.into_raw())
                || pct(padding.right.into_raw())
        })
    }

    fn compute_inline_layout_inner(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: &mut BlockContext<'_>,
    ) -> taffy::LayoutOutput {
        let scale = self.viewport.scale();
        let LayoutInput {
            known_dimensions,
            parent_size,
            available_space,
            sizing_mode,
            ..
        } = inputs;

        // Take inline layout to satisfy borrow checker
        let mut inline_layout = self.nodes[node_id]
            .data
            .downcast_element_mut()
            .unwrap()
            .take_inline_layout()
            .unwrap();

        let mut style = self.nodes[node_id].layout_style();
        // pyro: as in `compute_inline_layout`, an orthogonal box's percentages.
        style.set_percent_basis(self.orthogonal_percent_basis_of(node_id));

        // Note: both horizontal and vertical percentage padding/borders are resolved against the container's inline size (i.e. width).
        // This is not a bug, but is how CSS is specified (see: https://developer.mozilla.org/en-US/docs/Web/CSS/padding#values)
        let padding = style
            .padding()
            .resolve_or_zero(parent_size.width, resolve_calc_value)
            + inputs.extra_padding;
        let border = style
            .border()
            .resolve_or_zero(parent_size.width, resolve_calc_value);
        let container_pb = padding + border;
        let pb_sum = container_pb.sum_axes();
        let box_sizing_adjustment = if style.box_sizing() == BoxSizing::ContentBox {
            pb_sum
        } else {
            Size::ZERO
        };
        // pyro: what the box an aspect ratio is between is smaller by than the border box.
        let ratio_box_inset = if style.box_sizing() == BoxSizing::ContentBox || style.aspect_ratio_of_content_box() {
            pb_sum
        } else {
            Size::ZERO
        };

        // Scrollbar gutters are reserved when the `overflow` property is set to `Overflow::Scroll`.
        // However, the axis are switched (transposed) because a node that scrolls vertically needs
        // *horizontal* space to be reserved for a scrollbar
        // pyro: `CoreStyle::scrollbar_gutter`: which edges hold scrollbar space (classic scrollbars:
        // `overflow: auto` with a scrollbar, `scrollbar-gutter`, the start edge in `direction: rtl`).
        let gutter_edges = style.scrollbar_gutter();
        let scrollbar_gutter =
            taffy::Point { x: gutter_edges.left + gutter_edges.right, y: gutter_edges.top + gutter_edges.bottom };
        let content_box_inset = container_pb + gutter_edges;
        // The lines start after the start-edge gutters (logical; `Node::content_box_origin` and
        // `Node::gutter_insets`, which paint and hit testing read, physical).
        let container_pb =
            taffy::Rect { left: container_pb.left + gutter_edges.left, top: container_pb.top + gutter_edges.top, ..container_pb };

        let has_styles_preventing_being_collapsed_through = !style.is_block()
            || style.overflow().x.is_scroll_container()
            || style.overflow().y.is_scroll_container()
            || style.position().is_out_of_flow()
            || padding.top > 0.0
            || padding.bottom > 0.0
            || border.top > 0.0
            || border.bottom > 0.0;
        // || matches!(node_size.height, Some(h) if h > 0.0)
        // || matches!(node_min_size.height, Some(h) if h > 0.0)
        // || !inline_layout.text.is_empty();
        // || inline_layout.layout.inline_boxes().len() > 0;

        // Resolve node's preferred/min/max sizes (width/heights) against the available space (percentages resolve to pixel values)
        // For ContentSize mode, we pretend that the node has no size styles as these should be ignored.
        // pyro: `min-height`/`max-height` content keywords, applied to the final height below
        // (taffy `compute_inner` does the same for block containers).
        let height_keywords = {
            let content = |keyword: taffy::Dimension| keyword.is_sizing_keyword() && !keyword.is_stretch();
            let (min, max) = taffy::BlockContainerStyle::own_height_keywords(&style);
            (sizing_mode == SizingMode::InherentSize && content(min), sizing_mode == SizingMode::InherentSize && content(max))
        };
        // pyro: the box's own height (`height` clamped), for a known height that is no basis for
        // percentages (`LayoutInput::known_dimensions_are_definite`: a table cell's stretched height).
        let mut own_height: Option<f32> = None;
        let (node_size, node_min_size, node_max_size, aspect_ratio) = match sizing_mode {
            SizingMode::ContentSize => {
                let node_size = known_dimensions;
                let node_min_size = Size::NONE;
                let node_max_size = Size::NONE;
                (node_size, node_min_size, node_max_size, None)
            }
            SizingMode::InherentSize => {
                let aspect_ratio = style.aspect_ratio();
                let style_size = style
                    .size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_apply_aspect_ratio(aspect_ratio)
                    .maybe_add(box_sizing_adjustment);
                let style_min_size = style
                    .min_size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_apply_aspect_ratio(aspect_ratio)
                    .maybe_add(box_sizing_adjustment);
                let style_max_size = style
                    .max_size()
                    .maybe_resolve(parent_size, resolve_calc_value)
                    .maybe_add(box_sizing_adjustment);

                // pyro: the quirky html and body fill the viewport (`quirky_fill_height`)
                let mut style_min_size = style_min_size;
                if style_size.height.is_none() && known_dimensions.height.is_none() {
                    if let Some(fill) = self.quirky_fill_height(node_id, parent_size) {
                        style_min_size.height = Some(style_min_size.height.map_or(fill, |min| min.max(fill)));
                    }
                }
                let node_size =
                    known_dimensions.or(style_size.maybe_clamp(style_min_size, style_max_size));
                own_height = style_size.height.maybe_clamp(style_min_size.height, style_max_size.height);
                (node_size, style_min_size, style_max_size, aspect_ratio)
            }
        };

        let suppresses_baseline = style.contain().suppresses_baseline();
        let overflow = style.overflow();
        let is_scroll_container =
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
        drop(style);

        // Short circuit if inline context contains no text or inline boxes
        if !has_styles_preventing_being_collapsed_through
            && inline_layout.has_no_text()
            && inline_layout.layout.inline_boxes().len() == 0
        {
            // Put layout back
            self.nodes[node_id]
                .data
                .downcast_element_mut()
                .unwrap()
                .inline_layout_data = Some(inline_layout);
            // pyro: its own (or known) size still applies: a
            // `width: 200px` div holding only an empty `<i>` is 200px wide.
            let size = Size {
                width: node_size.width.unwrap_or(0.0),
                height: node_size.height.unwrap_or(0.0),
            }
            .maybe_max(pb_sum.map(Some));
            // pyro: with no line it is empty, and margins collapse through it when it has no
            // height (an empty piece of a split inline between two blocks, a div holding only an
            // empty span), as through an empty block.
            return LayoutOutput {
                margins_can_collapse_through: size.height == 0.0 && node_min_size.height.unwrap_or(0.0) <= 0.0,
                ..LayoutOutput::from_outer_size(size)
            };
        }

        // Compute available space
        let available_space = Size {
            width: known_dimensions
                .width
                .map(AvailableSpace::from)
                .unwrap_or(available_space.width)
                .maybe_set(known_dimensions.width)
                .maybe_set(node_size.width)
                .map_definite_value(|size| {
                    (size.maybe_clamp(node_min_size.width, node_max_size.width)
                        - content_box_inset.horizontal_axis_sum())
                    .max(0.0)
                }),
            height: known_dimensions
                .height
                .map(AvailableSpace::from)
                .unwrap_or(available_space.height)
                .maybe_set(known_dimensions.height)
                .maybe_set(node_size.height)
                .map_definite_value(|size| {
                    (size.maybe_clamp(node_min_size.height, node_max_size.height)
                        - content_box_inset.vertical_axis_sum())
                    .max(0.0)
                }),
        };

        // Compute size of inline boxes
        // pyro: an anonymous block is no containing block: its atomic inlines stretch to the
        // height of the one around it too (`height: stretch` on an iframe; WPT css-sizing
        // `stretch/stretch-anonymous-block-001`).
        // pyro: the quirky html and body's filled height (`quirky_fill_height`), their content box's
        let quirky_fill = if sizing_mode == SizingMode::InherentSize
            && known_dimensions.height.is_none()
            && node_size.height.is_none()
        {
            self.quirky_fill_height(node_id, parent_size)
                .map(|fill| (fill - content_box_inset.vertical_axis_sum()).max(0.0))
        } else {
            None
        };
        let child_available_space = match (self.nodes[node_id].is_anonymous(), parent_size.height) {
            (true, Some(height)) => Size { height: AvailableSpace::Definite(height), ..available_space },
            _ => match quirky_fill {
                Some(height) => Size { height: AvailableSpace::Definite(height), ..available_space },
                None => available_space,
            },
        };
        // pyro: the height `height: stretch` fills (`inline_box_inputs`): this block's content
        // height when it is definite (an anonymous block's containing block's).
        let stretch_height = if self.nodes[node_id].is_anonymous() {
            parent_size.height
        } else if known_dimensions.height.is_some() || node_size.height.is_some() {
            available_space.height.into_option()
        } else if quirky_fill.is_some() {
            quirky_fill
        } else {
            None
        };
        let quirks_percent_height = !self.nodes[node_id].is_anonymous()
            && known_dimensions.height.is_none()
            && node_size.height.is_none()
            && self.quirks_skips_for_percent_height(&self.nodes[node_id]);
        let child_inputs = taffy::tree::LayoutInput {
            known_dimensions: Size::NONE,
            available_space: child_available_space,
            sizing_mode: SizingMode::InherentSize,
            parent_size: Size {
                // pyro: while this block's own width is unknown (its intrinsic sizes are measured), the inline
                // boxes' percentage widths have no basis: they behave as `auto` (Blink; an outer definite width
                // given as the available space is no containing block; WPT css-sizing
                // `range-percent-intrinsic-size-1`)
                width: available_space.width.into_option().filter(|_| node_size.width.is_some()),
                // Anonymous blocks do not establish the containing block for percentages.
                height: if self.nodes[node_id].is_anonymous() {
                    parent_size.height
                } else if quirky_fill.is_some() {
                    quirky_fill
                } else if quirks_percent_height {
                    // pyro: the percentage height quirk (`quirks_skips_for_percent_height`)
                    parent_size.height
                } else if known_dimensions.height.is_some() && !inputs.known_dimensions_are_definite.height {
                    // pyro: a known height that is no basis (a stretched flex/grid item or table cell):
                    // its own length `height` is (`LayoutInput::known_dimensions_are_definite`).
                    own_height
                        .or(self.cell_percent_height.filter(|(cell, _)| *cell == node_id).map(|(_, height)| height))
                        .map(|height| (height - content_box_inset.vertical_axis_sum()).max(0.0))
                } else if known_dimensions.height.is_none() && node_size.height.is_none() {
                    // pyro: a table cell measured for its row: its own length `height`
                    // (`LayoutPassState::cell_percent_height`).
                    match self.cell_percent_height.filter(|(cell, _)| *cell == node_id) {
                        Some((_, height)) => Some((height - content_box_inset.vertical_axis_sum()).max(0.0)),
                        None => (sizing_mode == SizingMode::ContentSize)
                            .then_some(available_space.height.into_option())
                            .flatten(),
                    }
                } else {
                    available_space.height.into_option()
                },
            },
            // Atomic inlines (e.g. inline-block) establish independent formatting
            // contexts: their margins never collapse with their children's margins.
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            ..inputs
        };
        #[cfg(feature = "floats")]
        let float_child_inputs = taffy::tree::LayoutInput {
            available_space: Size::MAX_CONTENT,
            ..child_inputs
        };

        // Update inline boxes
        let percent_span_edges = inline_layout.percent_span_edges;
        // pyro: an in-flow atomic inline on a central baseline keeps its alphabetic baseline.
        let mut alphabetic_atomics = false;
        // pyro: for shrink-to-fit containers (`known_dimensions.width` unknown and definite
        // `available_space.width`), a replaced inline box's min-content width can differ from its
        // max-content width (e.g. percentage width/max-width: `intrinsic-percent-replaced-028`),
        // so track per-box min-content widths alongside the max-content widths stored in `ibox.width`.
        let track_replaced_min = known_dimensions.width.is_none()
            && matches!(available_space.width, AvailableSpace::Definite(_));
        let mut replaced_min_widths: Vec<(u64, f32)> = Vec::new();
        for ibox in inline_layout.layout.inline_boxes_mut() {
            // pyro: a span's edge has its width from the build, unless its margin or padding
            // is a percentage: of the containing block's width (CSS 2.1 § 8.3, 8.4), zero for
            // the intrinsic sizes.
            if ibox.kind.is_span_edge() {
                if percent_span_edges
                    && let Some(style) = self.nodes[NodeId::from_u64(ibox.id)].primary_styles()
                {
                    // (The root's own width when it is known: not while it is measured.)
                    let basis = known_dimensions
                        .width
                        .map_or(0.0, |width| (width - content_box_inset.horizontal_axis_sum()).max(0.0));
                    let (start, end, percent) = crate::layout::inline::span_edge_widths_in(&style, basis);
                    if percent {
                        let width = if ibox.kind == parley::InlineBoxKind::SpanStart { start } else { end };
                        ibox.width = width.unwrap_or(0.0) * scale;
                    }
                }
                continue;
            }
            let style = self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]);
            // pyro: an atomic inline's percentage margins are of its containing block, this
            // root's content box (zero while the root is measured, CSS Sizing 3 § 5.2.1), not of
            // the root's own parent (WPT `css/CSS2/normal-flow/intrinsic-size-with-negative-margins`).
            let margin_basis = Size {
                width: Some(
                    known_dimensions
                        .width
                        .map_or(0.0, |width| (width - content_box_inset.horizontal_axis_sum()).max(0.0)),
                ),
                height: inputs.parent_size.height,
            };
            let margin = style.margin().resolve_or_zero(margin_basis, resolve_calc_value);
            // pyro: a button with no baseline (empty, or layout-contained) has one synthesized at
            // its block-end content edge (HTML § 15.5.2 "the button element"; Chromium), not at
            // its bottom margin edge (WPT css-contain `contain-layout-button-001`).
            // `<input type=color>` likewise aligns its baseline at its block-end content edge.
            let is_color_input = self.nodes[NodeId::from_u64(ibox.id)]
                .element_data()
                .is_some_and(|element| {
                    element.name.local == markup5ever::local_name!("input")
                        && element
                            .attr(markup5ever::local_name!("type"))
                            .is_some_and(|kind| kind.eq_ignore_ascii_case("color"))
                });
            let button_content_end = (style.flags.intersects(StyleFlags::IS_BUTTON | StyleFlags::IS_BUTTON_INPUT) || is_color_input).then(|| {
                style.border().resolve_or_zero(margin_basis.width, resolve_calc_value).bottom
                    + style.padding().resolve_or_zero(margin_basis.width, resolve_calc_value).bottom
            });
            // pyro: a native checkbox or radio button (`appearance != none/base`) has its baseline
            // at its block-end border edge, its margin below it (Chromium; WPT css-writing-modes
            // `forms/{checkbox,radio}-appearance-native-vertical-*-baseline` in sideways lines).
            // With `appearance: none`, it aligns like a replaced element (bottom margin edge).
            let toggle_border_end = !matches!(
                style.style.get_box().appearance,
                style::values::specified::Appearance::Base | style::values::specified::Appearance::None
            ) && self.nodes[NodeId::from_u64(ibox.id)]
                .element_data()
                .is_some_and(|element| {
                    element.name.local == markup5ever::local_name!("input")
                        && element
                            .attr(markup5ever::local_name!("type"))
                            .is_some_and(|kind| kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio"))
                });

            #[cfg(feature = "floats")]
            let is_floated = style.float().is_floated();
            #[cfg(not(feature = "floats"))]
            let is_floated = false;

            let is_out_of_flow = style.position().is_out_of_flow();
            // `baseline-source: auto` selects the last baseline for inline-blocks and the first
            // for other atomic inlines. A block-axis scroll-container inline-block (except buttons)
            // instead uses its bottom margin edge, but only with `auto` (css-align-3 §9.1).
            // `overflow: clip` is not a scroll container. Exported scroll-container baselines
            // are clamped to the border box.
            // A layout-contained box is treated as having no baseline (css-contain-1 §3.3).
            let overflow = style.overflow();
            let box_style = style.style.get_box();
            let is_flow = matches!(
                style.effective_display().inside(),
                DisplayInside::Flow | DisplayInside::FlowRoot
            );
            let baseline_source = box_style.slow_clone_baseline_source();
            let uses_last_baseline = match baseline_source {
                BaselineSource::Auto => is_flow,
                BaselineSource::First => false,
                BaselineSource::Last => true,
            };
            let is_scroll_container = !matches!(overflow.y, Overflow::Visible | Overflow::Clip);
            let is_block_axis_scroll_container = is_flow
                && is_scroll_container
                && !style
                    .flags
                    .intersects(StyleFlags::IS_BUTTON | StyleFlags::IS_BUTTON_INPUT);
            // pyro: a block container's last baseline is its own: with no line box in it (a
            // table gives none) it has none, and sits on its bottom margin edge (CSS 2.1
            // § 10.8.1), not on its first baseline.
            let own_last_baseline = is_flow
                && !style
                    .flags
                    .intersects(StyleFlags::IS_REPLACED | StyleFlags::IS_BUTTON | StyleFlags::IS_BUTTON_INPUT);
            let is_replaced = style.flags.contains(StyleFlags::IS_REPLACED);
            let contain_layout = box_style.used_containment().contains(Contain::LAYOUT);
            let exports_baseline = !(contain_layout
                || (baseline_source == BaselineSource::Auto && is_block_axis_scroll_container));
            drop(style);

            if is_out_of_flow || is_floated {
                ibox.width = 0.0;
                ibox.height = 0.0;
                ibox.baseline = None;
            } else {
                let mut box_inputs = self.bounded_inline_inputs(NodeId::from_u64(ibox.id), child_inputs, margin, stretch_height, quirks_percent_height);
                let child_id = NodeId::from_u64(ibox.id);
                if track_replaced_min && is_replaced {
                    let min_inputs = LayoutInput {
                        available_space: Size { width: AvailableSpace::MinContent, ..box_inputs.available_space },
                        ..box_inputs
                    };
                    let min_out = self.compute_child_layout(taffy::NodeId::from(ibox.id), min_inputs);
                    let min_w = (margin.left + margin.right + min_out.size.width) * scale;
                    replaced_min_widths.push((ibox.id, min_w));
                    box_inputs.available_space.width = AvailableSpace::MaxContent;
                }
                let mut output = self.compute_child_layout(taffy::NodeId::from(ibox.id), box_inputs);
                // Flex size-only layout omits its baseline, and Taffy's measure
                // cache strips baselines on ComputeSize cache hits (e.g. during
                // classic-scrollbar relayout passes). Recompute with PerformLayout
                // so atomic inline flex and MathML boxes keep their baseline
                // instead of synthesizing a bottom-edge baseline with strut descent.
                if exports_baseline
                    && box_inputs.run_mode == RunMode::ComputeSize
                    && output.baselines.first.is_none()
                    && output.baselines.last.is_none()
                    && (self.nodes[child_id]
                        .flags
                        .intersects(NodeFlags::IS_MATH_BOX | NodeFlags::IS_MATH_FRACTION)
                        || matches!(
                            self.nodes[child_id].primary_styles().map(|s| s.clone_display().inside()),
                            Some(DisplayInside::Flex | DisplayInside::Grid)
                        ))
                {
                    output = self.compute_child_layout(
                        taffy::NodeId::from(ibox.id),
                        LayoutInput { run_mode: RunMode::PerformLayout, ..box_inputs },
                    );
                }
                ibox.width = (margin.left + margin.right + output.size.width) * scale;
                let alphabetic = if exports_baseline {
                    let baseline = if baseline_source == BaselineSource::Auto && own_last_baseline {
                        output.baselines.inline_last
                    } else if uses_last_baseline && own_last_baseline {
                        output.baselines.last
                    } else if uses_last_baseline {
                        output.baselines.last.or(output.baselines.first)
                    } else {
                        output.baselines.first.or(output.baselines.last)
                    };
                    baseline.map(|baseline| {
                        let baseline = if is_scroll_container {
                            baseline.clamp(0.0, output.size.height)
                        } else {
                            baseline
                        };
                        (margin.top + baseline) * scale
                    })
                } else {
                    None
                };
                let alphabetic = alphabetic.or_else(|| {
                    // (On alphabetic lines; a central one synthesizes its own, below.)
                    button_content_end.filter(|_| !vertical_line_kind(self.nodes[node_id].writing_mode()).0).map(|end| (margin.top + (output.size.height - end).max(0.0)) * scale)
                });
                let alphabetic = alphabetic.or_else(|| {
                    // (Its line-under border edge: block-start in inverted sideways lines, whose
                    // baselines are turned below, `sideways_inverted_lines`.)
                    let wm = self.nodes[node_id].writing_mode();
                    (toggle_border_end && !vertical_line_kind(wm).0).then(|| match sideways_inverted_lines(wm) {
                        true => margin.top * scale,
                        false => (margin.top + output.size.height) * scale,
                    })
                });
                let (central_line, inverted_line) = vertical_line_kind(self.nodes[node_id].writing_mode());
                // pyro: on a central baseline (Blink's `PhysicalBoxFragment::BaselineMetrics` with
                // `kCentralBaseline`): the box's own central baseline, from its line-over side
                // (block-end in `vertical-lr`, whose lines are inverted), or one synthesized in the
                // middle of its margin box when it has no baseline at all (replaced, orthogonal,
                // scroll-container and empty boxes). A box with only an alphabetic baseline (flex,
                // grid, table, form controls) keeps it, and the lines holding one export no central
                // baseline (`alphabetic_atomics`).
                let dominant = if !central_line || !exports_baseline {
                    None
                } else if uses_last_baseline && own_last_baseline {
                    output.baselines.dominant_last
                } else if uses_last_baseline {
                    output.baselines.dominant_last.or(output.baselines.dominant_first)
                } else {
                    output.baselines.dominant_first.or(output.baselines.dominant_last)
                };
                ibox.central = central_line && (dominant.is_some() || alphabetic.is_none());
                alphabetic_atomics |= central_line && !ibox.central;
                ibox.baseline = if ibox.central {
                    let over = match dominant {
                        Some(baseline) if inverted_line => margin.bottom + output.size.height - baseline,
                        Some(baseline) => margin.top + baseline,
                        None => (margin.top + margin.bottom + output.size.height) / 2.0,
                    };
                    Some(over * scale)
                } else if sideways_inverted_lines(self.nodes[node_id].writing_mode()) {
                    // From the line-over side, block-end (`sideways_inverted_lines`).
                    let margin_box = margin.top + margin.bottom + output.size.height;
                    alphabetic.map(|alphabetic| margin_box * scale - alphabetic)
                } else {
                    alphabetic
                };
                // Vertical margins adjust the space the box reserves in the line. A box with a
                // baseline splits that space into ascent (`margin.top + baseline`) and descent
                // (`margin.bottom + height - baseline`), either of which may be negative. A box
                // without a baseline sits on the baseline and cannot reserve negative space.
                // Kept finite: huge author lengths can sum to infinity, which is taller than
                // the line breaker's `f32::MAX` height limit, and it then yields
                // `MaxHeightExceeded` for this box forever without advancing.
                let margin_box_height = margin.top + margin.bottom + output.size.height;
                ibox.height = if ibox.baseline.is_some() {
                    (margin_box_height * scale).min(f32::MAX)
                } else {
                    (margin_box_height.max(0.0) * scale).min(f32::MAX)
                };
            }
        }

        let text_indent = self.nodes[node_id]
            .primary_styles()
            .map(|s| s.slow_clone_text_indent())
            // pyro: not on the lines of an anonymous block after its block's first line, unless
            // each line after a forced break is indented (`each-line`: the line after a block-level
            // box too, WPT css-text `text-indent-each-line-after-block-level-box`).
            .filter(|indent| {
                indent.hanging || indent.each_line || crate::layout::first_line::starts_a_block(self.doc, node_id)
            })
            .unwrap_or_else(GenericTextIndent::zero);
        // pyro: the first line of an anonymous block is the first formatted line of its parent
        // element only when the block is the parent's first box (CSS Text 3 § 8.1: "the first
        // line of an anonymous block box is only affected if it is the first child of its
        // parent element"): the text after a block child is not indented again.
        let text_indent = {
            let node = &self.nodes[node_id];
            let later_anonymous_block = node.is_anonymous()
                && !text_indent.each_line
                && node.parent.is_some_and(|parent| {
                    !crate::layout::first_line::is_flex_or_grid_container(&self.nodes[parent])
                        && self.nodes[parent]
                        .layout_children
                        .borrow()
                        .as_ref()
                        .is_some_and(|children| children.first().is_some_and(|&first| first != node_id))
                });
            if later_anonymous_block { GenericTextIndent::zero() } else { text_indent }
        };
        // pyro: the element's first formatted line is in this layout (`hanging-punctuation: first`).
        let has_first_line = crate::layout::first_line::starts_a_block(self.doc, node_id) && {
            let node = &self.nodes[node_id];
            !(node.is_anonymous()
                && node.parent.is_some_and(|parent| {
                    self.nodes[parent]
                        .layout_children
                        .borrow()
                        .as_ref()
                        .is_some_and(|children| children.first().is_some_and(|&first| first != node_id))
                }))
        };
        // pyro: an initial letter box (`layout::first_letter`) starts the first line, and holds
        // the line's text indent in its width (Blink's `CalculateInitialLetterBoxInlineSize`): the
        // text after it is not indented again.
        let initial_letter = inline_layout
            .first_letter
            .as_ref()
            .and_then(|split| Some((split.style_node, split.initial?)))
            .filter(|&(box_id, _)| {
                self.nodes.get(box_id).is_some_and(|node| node.flags.contains(NodeFlags::IS_INITIAL_LETTER_BOX))
            });
        let letter_indent = match initial_letter {
            Some(_) if !text_indent.hanging => text_indent.length.clone(),
            _ => GenericTextIndent::zero().length,
        };
        let text_indent = match initial_letter {
            Some(_) if !text_indent.hanging && !text_indent.each_line => GenericTextIndent::zero(),
            _ => text_indent,
        };
        let indent_options = IndentOptions {
            each_line: text_indent.each_line,
            hanging: text_indent.hanging,
        };
        // pyro: CSS Text 3 `hanging-punctuation: first`: opening punctuation that starts the
        // element's first line hangs outside its start edge, as a negative indent of its advance
        // (also in the intrinsic widths), unless a box edge with width comes first.
        let hang_first = self.nodes[node_id]
            .primary_styles()
            .filter(|s| {
                s.get_inherited_text().hanging_punctuation.contains(style::values::computed::HangingPunctuation::FIRST)
            })
            .filter(|_| has_first_line && initial_letter.is_none() && !text_indent.each_line && !text_indent.hanging)
            .and_then(|_| {
                inline_layout
                    .layout
                    .first_cluster_hang(&inline_layout.text, |ch| parley::hangs_at_edge(ch, true) || ch == '\u{3000}')
            })
            .unwrap_or(0.0);
        // Percentage indents do not contribute to intrinsic widths.
        let intrinsic_indent = text_indent.length.resolve(CSSPixelLength::new(0.0)).px() * scale - hang_first;
        inline_layout.layout.set_text_indent(intrinsic_indent, indent_options);

        // pyro: and the inline-axis scrollbar gutters (`content_box_inset`).
        let pbw = content_box_inset.horizontal_components().sum() * scale;
        let width = known_dimensions
            .width
            .map(|w| (w * scale) - pbw)
            .unwrap_or_else(|| {
                // pyro: the content widths of a layout without in-flow inline boxes are
                // kept with its shaped text (`TextLayout::content_widths`); with inline boxes, whose
                // sizes depend on whether this measures under a min-content or max-content
                // constraint, they are measured here.
                let content_sizes = inline_layout.content_widths(intrinsic_indent);
                let max_content_width = content_sizes.max;
                let mut min_content_width = if replaced_min_widths.is_empty() {
                    content_sizes.min
                } else {
                    let mut saved = Vec::with_capacity(replaced_min_widths.len());
                    for ibox in inline_layout.layout.inline_boxes_mut() {
                        if ibox.kind.is_span_edge() {
                            continue;
                        }
                        if let Some(&(_, min_w)) = replaced_min_widths.iter().find(|&&(id, _)| id == ibox.id) {
                            saved.push((ibox.id, ibox.width));
                            ibox.width = min_w;
                        }
                    }
                    let min_w = inline_layout.content_widths(intrinsic_indent).min;
                    for ibox in inline_layout.layout.inline_boxes_mut() {
                        if ibox.kind.is_span_edge() {
                            continue;
                        }
                        if let Some(&(_, max_w)) = saved.iter().find(|&&(id, _)| id == ibox.id) {
                            ibox.width = max_w;
                        }
                    }
                    min_w
                };
                // Quirks Mode §3.3 (The table cell width calculation quirk): in quirks mode,
                // adjacent `<img>` boxes inside an auto-width table cell do not break between
                // each other when calculating min-content width.
                if self.nodes.quirks_mode
                    && matches!(available_space.width, AvailableSpace::MinContent | AvailableSpace::Definite(_))
                    && self.nodes[node_id].primary_styles().is_some_and(|s| {
                        matches!(
                            s.get_box().display.inside(),
                            style::values::specified::box_::DisplayInside::TableCell
                        ) && matches!(s.get_position().width, style::values::computed::Size::Auto)
                    })
                {
                    let mut run_width = 0.0f32;
                    let mut max_run_width = 0.0f32;
                    let mut prev_end: Option<usize> = None;
                    for ibox in inline_layout.layout.inline_boxes() {
                        if ibox.kind != parley::InlineBoxKind::InFlow {
                            continue;
                        }
                        let box_w = replaced_min_widths
                            .iter()
                            .find(|&&(id, _)| id == ibox.id)
                            .map_or(ibox.width, |&(_, min_w)| min_w);
                        let child_node = &self.nodes[NodeId::from_u64(ibox.id)];
                        let is_img = child_node
                            .element_data()
                            .is_some_and(|el| el.name.local == markup5ever::local_name!("img"));
                        if is_img {
                            let adjacent = prev_end.is_some_and(|end| {
                                inline_layout
                                    .text
                                    .get(end..ibox.index)
                                    .is_some_and(|between| between.is_empty())
                            });
                            run_width = if adjacent { run_width + box_w } else { box_w };
                            max_run_width = max_run_width.max(run_width);
                            prev_end = Some(ibox.index);
                        } else {
                            run_width = 0.0;
                            prev_end = None;
                        }
                    }
                    min_content_width = min_content_width.max(max_run_width);
                }

                #[cfg(feature = "floats")]
                let float_width = match available_space.width {
                    AvailableSpace::MinContent => {
                        let mut width: f32 = 0.0;
                        for ibox in inline_layout.layout.inline_boxes_mut() {
                            if ibox.kind.is_span_edge() {
                                continue;
                            }
                            let (is_floated, margin) = {
                                let style =
                                    self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]);
                                (
                                    style.float().is_floated(),
                                    style
                                        .margin()
                                        .resolve_or_zero(inputs.parent_size, resolve_calc_value),
                                )
                            };

                            if is_floated {
                                let output = self.compute_child_layout(
                                    taffy::NodeId::from(ibox.id),
                                    subtract_margins(child_inputs, margin),
                                );
                                width = width.max(output.size.width + margin.left + margin.right);
                            }
                        }

                        width * scale
                    }
                    // A definite available width only occurs here when shrink-to-fit sizing,
                    // which needs the max-content contribution of the floats.
                    AvailableSpace::MaxContent | AvailableSpace::Definite(_) => {
                        // When computing a max-content size the available width is effectively
                        // infinite, so floats never wrap onto a new "band" due to a lack of
                        // horizontal space. They only move below preceding floats when the `clear`
                        // property forces them to.
                        //
                        // Floats that share a band sit side-by-side and so their widths sum, whereas
                        // floats pushed onto a new band (via `clear`) stack vertically and so we
                        // take the maximum extent across bands rather than summing.
                        let mut left_band: f32 = 0.0;
                        let mut right_band: f32 = 0.0;
                        let mut width: f32 = 0.0;
                        let mut br_idx: usize = 0;
                        let br_offsets = &inline_layout.br_offsets;
                        for ibox in inline_layout.layout.inline_boxes_mut() {
                            if ibox.kind.is_span_edge() {
                                continue;
                            }
                            while br_offsets.get(br_idx).is_some_and(|&(off, _)| off < ibox.index) {
                                left_band = 0.0;
                                right_band = 0.0;
                                br_idx += 1;
                            }
                            let (float, clear, margin) = {
                                let style =
                                    self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]);
                                (
                                    style.float(),
                                    style.clear(),
                                    style
                                        .margin()
                                        .resolve_or_zero(inputs.parent_size, resolve_calc_value),
                                )
                            };

                            if float.is_floated() {
                                if matches!(clear, Clear::Left | Clear::Both) {
                                    left_band = 0.0;
                                }
                                if matches!(clear, Clear::Right | Clear::Both) {
                                    right_band = 0.0;
                                }

                                let output = self.compute_child_layout(
                                    taffy::NodeId::from(ibox.id),
                                    subtract_margins(child_inputs, margin),
                                );
                                let box_width = output.size.width + margin.left + margin.right;

                                match float {
                                    Float::Left => left_band += box_width,
                                    Float::Right => right_band += box_width,
                                    Float::None => {}
                                }
                                width = width.max(left_band + right_band);
                            }
                        }

                        width * scale
                    }
                };

                #[cfg(not(feature = "floats"))]
                let float_width = 0.0;

                let computed_width = match available_space.width {
                    AvailableSpace::MinContent => min_content_width.max(float_width),
                    AvailableSpace::MaxContent => max_content_width + float_width,
                    AvailableSpace::Definite(limit) => (limit * scale)
                        .min(max_content_width + float_width)
                        .max(min_content_width),
                };
                // Up to Chromium's layout unit (1/64 px), not a whole pixel:
                // a shrink-to-fit box is as wide as its text.
                let computed_width = ceil_layout_unit(computed_width, scale);

                let style_width = node_size.width.map(|w| w * scale);
                let min_width = node_min_size.width.map(|w| w * scale);
                let max_width = node_max_size.width.map(|w| w * scale);

                (style_width)
                    .unwrap_or(computed_width + pbw)
                    .max(computed_width)
                    .maybe_clamp(min_width, max_width)
                    - pbw
            });

        // pyro: a shrink-to-fit block whose inline boxes have percentage widths (or margins or padding) measured
        // them with no basis (`child_inputs`: they behaved as `auto`); now that its width is known they resolve
        // against it, as a block laid out at that width (Blink: an inline-block's `width: 50%` input; WPT
        // css-sizing `range-percent-intrinsic-size-1`).
        if known_dimensions.width.is_none()
            && !(inputs.run_mode == taffy::RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal)
            && self.inline_boxes_resolve_against_width(&inline_layout)
        {
            self.nodes[node_id].data.downcast_element_mut().unwrap().inline_layout_data = Some(inline_layout);
            let known = Size { width: Some((width + pbw) / scale), height: known_dimensions.height };
            return self.compute_inline_layout_inner(node_id, LayoutInput { known_dimensions: known, ..inputs }, block_ctx);
        }

        #[cfg(not(feature = "floats"))]
        let _ = block_ctx; // Suppress unused variable warning

        // Set block context width if this is a block context root
        #[cfg(feature = "floats")]
        let is_bfc_root = block_ctx.is_bfc_root();
        #[cfg(feature = "floats")]
        if is_bfc_root {
            block_ctx.set_width((width + pbw) / scale);
            if inputs.run_mode == taffy::RunMode::PerformLayout {
                for (left, right, top, bottom, clear_full) in taffy::LayoutBlockContainer::take_parallel_exclusions(self, crate::taffy_node_id(node_id)) {
                    block_ctx.add_exclusion(
                        left,
                        right,
                        top,
                        bottom,
                        if clear_full { taffy::WrapFlow::Clear } else { taffy::WrapFlow::Both },
                        false,
                    );
                }
            }
        }

        // Create sub-context to account for the inline layout's padding/border
        #[cfg(feature = "floats")]
        let outer_block_ctx = block_ctx;
        #[cfg(feature = "floats")]
        let mut block_ctx = outer_block_ctx.sub_context(
            container_pb.top,
            FloatInsets::new(container_pb.left, container_pb.right),
        );
        // block_ctx.apply_content_box_inset([container_pb.left, container_pb.right]);

        if inputs.run_mode == taffy::RunMode::ComputeSize
            && inputs.axis == RequestedAxis::Horizontal
        {
            // Put layout back
            self.nodes[node_id]
                .data
                .downcast_element_mut()
                .unwrap()
                .inline_layout_data = Some(inline_layout);

            let measured_size = inputs.known_dimensions.unwrap_or(taffy::Size {
                width: ceil_layout_unit(width, scale) / scale,
                // Height is ignored if RequestedAxis if Horizontal
                height: 0.0,
            });

            let clamped_size = inputs
                .known_dimensions
                .or(node_size)
                .unwrap_or(measured_size + content_box_inset.sum_axes())
                .maybe_clamp(node_min_size, node_max_size)
                .maybe_max(pb_sum.map(Some));

            return LayoutOutput::from_outer_size(clamped_size);
        }

        let resolved_text_indent = text_indent
            .length
            .resolve(CSSPixelLength::new((width / scale).max(0.0)))
            .px();
        inline_layout
            .layout
            .set_text_indent(resolved_text_indent * scale - hang_first, indent_options);

        // pyro: `::first-line` styles that change layout (`TextLayout::first_line_layout`): the
        // build gave them to the text up to where the first line ended last time (all of it at
        // first); a first line that ends elsewhere at this width builds the text again with that end.
        if inline_layout.first_line_layout {
            self.plan_first_line(node_id, &mut inline_layout, width, resolved_text_indent * scale - hang_first, indent_options);
        }

        // Content sized to fit exactly (e.g. shrink-to-fit) can end up a few ulps wider than
        // `width`: the width goes through round trips in CSS px, and the line breaker sums
        // advances in a different order to `calculate_content_widths`. Give the line breaker a
        // few ulps of slack in that case so that the content doesn't wrap.
        let max_advance = {
            let max_content_width = inline_layout.content_widths(resolved_text_indent * scale - hang_first).max;
            let fit_width = width.max(max_content_width);
            let rounding_error = (fit_width + pbw).abs() * 8.0 * f32::EPSILON;
            // pyro: and the layout unit (1/64 px) each atomic inline's width was rounded up to
            // (`ceil_layout_unit`): text that fits beside them as Chromium measures it fits here
            // (WPT css-pseudo `highlight-painting-004-ref*`: `qui` and an inline-block `ck` in a box
            // as wide as `quick`).
            let atomics = inline_layout
                .layout
                .inline_boxes()
                .filter(|ibox| ibox.kind == parley::InlineBoxKind::InFlow && ibox.width > 0.0)
                .count();
            let rounding_error = rounding_error + atomics as f32 * scale / 64.0;
            if (max_content_width - width).abs() <= rounding_error {
                fit_width + rounding_error
            } else {
                width
            }
        };
        let slack = max_advance - width;
        let mirror_slots = self.nodes[node_id].writing_mode().contains(stylo_taffy::WritingMode::WRITING_MODE_SIDEWAYS_LR);

        #[cfg(not(feature = "floats"))]
        {
            inline_layout.layout.break_all_lines(Some(max_advance));
            inline_layout.hit_reach = None;
        }

        // Out-of-flow candidates bubbled up from this container and its in-flow subtree.
        // These are laid out by the out-of-flow positioning pass (`compute_oof_layout`).
        let mut oof_candidates = OofCandidates::new();

        // The bottoms of the last two line boxes (indexed by line index % 2), including any
        // space skipped to move them down past floats. Only the last counted line is read, which
        // is at most one line before the last.
        #[cfg(feature = "floats")]
        let mut line_bottoms = [0.0f64; 2];
        #[cfg(feature = "floats")]
        let mut line_count_so_far = 0usize;
        // pyro: the lowest point a `<br>` with `clear` moved the content to (layout px).
        let mut br_clear_floor = 0.0f32;

        // Perform inline layout
        #[cfg(feature = "floats")]
        {
            if !block_ctx.has_exclusions() {
                let cb_w = (width / scale + container_pb.left + container_pb.right
                    - border.left - border.right)
                    .max(0.0);
                let cb_h = child_inputs.parent_size.height;
                let cb_rtl = self.child_layout_style(&self.nodes[node_id]).direction()
                    == taffy::Direction::Rtl;
                for ibox in inline_layout.layout.inline_boxes() {
                    if ibox.kind.is_span_edge() {
                        continue;
                    }
                    let box_id = NodeId::from_u64(ibox.id);
                    let style = self.child_layout_style(&self.nodes[box_id]);
                    if !style.position().is_out_of_flow() {
                        continue;
                    }
                    let wrap_flow = style.wrap_flow();
                    if wrap_flow == taffy::WrapFlow::Auto {
                        continue;
                    }
                    let inset = style.inset();
                    let inset_left = inset.left.maybe_resolve(Some(cb_w), resolve_calc_value);
                    let inset_right = inset.right.maybe_resolve(Some(cb_w), resolve_calc_value);
                    let inset_top = inset.top.maybe_resolve(cb_h, resolve_calc_value);
                    let inset_bottom = inset.bottom.maybe_resolve(cb_h, resolve_calc_value);
                    let margin = style
                        .margin()
                        .map(|m| m.maybe_resolve(Some(cb_w), resolve_calc_value).unwrap_or(0.0));
                    let sz = style.size();
                    let w_opt = sz
                        .width
                        .maybe_resolve(Some(cb_w), resolve_calc_value)
                        .or_else(|| match (inset_left, inset_right) {
                            (Some(l), Some(r)) => {
                                Some((cb_w - l - r - margin.left - margin.right).max(0.0))
                            }
                            _ => None,
                        });
                    let h_opt = sz
                        .height
                        .maybe_resolve(cb_h, resolve_calc_value)
                        .or_else(|| match (inset_top, inset_bottom, cb_h) {
                            (Some(t), Some(b), Some(h)) => {
                                Some((h - t - b - margin.top - margin.bottom).max(0.0))
                            }
                            _ => None,
                        });
                    if let (Some(w), Some(h)) = (w_opt, h_opt) {
                        let pad_left = container_pb.left - border.left;
                        let pad_top = container_pb.top - border.top;
                        let left = inset_left
                            .or_else(|| {
                                inset_right.map(|r| cb_w - r - w - margin.left - margin.right)
                            })
                            .map_or(0.0, |l| l - pad_left);
                        let top = inset_top
                            .or_else(|| match (inset_bottom, cb_h) {
                                (Some(b), Some(ch)) => {
                                    Some(ch - b - h - margin.top - margin.bottom)
                                }
                                _ => None,
                            })
                            .map_or(0.0, |t| t - pad_top);
                        block_ctx.add_exclusion(
                            left,
                            left + w + margin.left + margin.right,
                            top,
                            top + h + margin.top + margin.bottom,
                            wrap_flow,
                            cb_rtl,
                        );
                    }
                }
            }
            // pyro: breaking again with the inputs of the last break (no floats
            // involved) gives the same lines. When no line wrapped and every
            // line's advance still fits within the new `max_advance`, breaking
            // can also be skipped (updating only `inline_max_coord`).
            let (content_key, break_key) = {
                use std::hash::{Hash, Hasher};
                let (content_key, mut h) = inline_break_content_key(
                    &self.nodes,
                    node_id,
                    &inline_layout,
                    resolved_text_indent,
                    initial_letter.is_some(),
                );
                max_advance.to_bits().hash(&mut h);
                (content_key, h.finish())
            };
            let floats_involved = block_ctx.find_content_slot(0.0, 0.0, Clear::None, None).segment_id.is_some()
                || inline_layout
                    .layout
                    .inline_boxes()
                    .any(|ibox| ibox.kind == parley::InlineBoxKind::CustomOutOfFlow);
            let nowrap_reuse = !floats_involved
                && inline_layout.last_break != Some(break_key)
                && inline_layout.last_break_nowrap.is_some_and(|(ck, req)| ck == content_key && max_advance >= req);
            if nowrap_reuse {
                if inputs.run_mode != RunMode::PerformLayout
                    && !self.nodes[node_id].flags.contains(NodeFlags::FINAL_LAYOUT_STALE)
                    && inline_layout.final_lines.is_some_and(|laid_out| {
                        laid_out.geometry.is_none()
                            && laid_out.last_break.is_some()
                            && laid_out.last_break == inline_layout.last_break
                    })
                {
                    let geometry = inline_layout.line_geometry();
                    if let Some(laid_out) = inline_layout.final_lines.as_mut() {
                        laid_out.geometry = Some(geometry);
                    }
                }
                inline_layout.layout.set_unwrapped_max_advance(max_advance);
                inline_layout.last_break = Some(break_key);
            } else if floats_involved || inline_layout.last_break != Some(break_key) {
                // pyro: a measuring run breaks the lines of the last final layout again: note where
                // they are first, to tell whether it leaves them elsewhere (see the end of this run).
                if inputs.run_mode != RunMode::PerformLayout
                    && !self.nodes[node_id].flags.contains(NodeFlags::FINAL_LAYOUT_STALE)
                    && inline_layout.final_lines.is_some_and(|laid_out| {
                        laid_out.geometry.is_none()
                            && laid_out.last_break.is_some()
                            && laid_out.last_break == inline_layout.last_break
                    })
                {
                    let geometry = inline_layout.line_geometry();
                    if let Some(laid_out) = inline_layout.final_lines.as_mut() {
                        laid_out.geometry = Some(geometry);
                    }
                }
                let wraps = self.nodes[node_id].primary_styles().is_none_or(|s| {
                    s.clone_text_wrap_mode() == stylo_to_parley::stylo::TextWrapMode::Wrap
                });
                inline_layout.hit_reach = None;
                // pyro: the relative offset of the inline boxes a float is in (`place_inline_float`).
                let relative_spans = inline_layout.relative_spans;
                let br_clears = std::mem::take(&mut inline_layout.br_clears);
                let root_id = node_id;
                // (The content height of the container, the floats' containing block, when definite.)
                let float_cb_height = known_dimensions.height.map(|height| (height - container_pb.vertical_axis_sum()).max(0.0));
                let span_cb = taffy::Size {
                    width: width / scale,
                    height: if self.nodes[node_id].is_anonymous() {
                        parent_size.height.unwrap_or(0.0)
                    } else {
                        float_cb_height.unwrap_or(0.0)
                    },
                };
                let float_cb_rtl = self.nodes[node_id].layout_style().direction() == Direction::Rtl;
                let float_span_offset = |nodes: &crate::NodeTree, float_id: NodeId| match nodes[float_id].parent {
                    Some(parent) if relative_spans => {
                        crate::layout::inline::inline_span_flow_offset(nodes, parent, root_id, span_cb)
                    }
                    _ => taffy::Point::ZERO,
                };
                // pyro: `text-wrap-style: balance` (CSS Text 4 § 6.2): the lines wrap at the least
                // advance that keeps their count, found by bisection as in Blink, for up to its
                // six lines. Beside floats (whose lines differ in width) every line's room is
                // narrowed by the most that keeps the count, as in Blink (see `FloatBalance`).
                let balance_wanted = wraps
                    && !self.has_auto_clamp_in_bfc(node_id)
                    && self.nodes[node_id].primary_styles().is_some_and(|s| {
                        s.slow_clone_text_wrap_style() == style::values::computed::TextWrapStyle::Balance
                    });
                // Lines that `line-clamp` would cut off are left as they are.
                // pyro: and so are those an ancestor's line clamp cuts: only the lines it leaves
                // this block balance (WPT css-overflow `line-clamp/line-clamp-balance-002`).
                let ancestor_clamp = self.clamp_lines_left(node_id);
                let own_clamp = self
                    .line_clamp_of(node_id)
                    .filter(|spec| spec.lines != u32::MAX)
                    .map(|spec| (spec.lines as usize, node_id, false));
                let active_clamp = match (own_clamp, ancestor_clamp) {
                    (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
                    (a, b) => a.or(b),
                };
                let balance_clamp = active_clamp.map_or(usize::MAX, |(lines, _, _)| lines.max(1));
                let float_clamp_ellipsis = active_clamp
                    .filter(|_| floats_involved)
                    .map(|(lines_left, clamp_root, _)| {
                        let ellipsis_text = self.clamp_ellipsis_text(clamp_root);
                        let ellipsis_width = if ellipsis_text.is_empty() {
                            0.0
                        } else {
                            let ellipsis = self.shape_ellipsis(node_id, &ellipsis_text);
                            ellipsis
                                .lines()
                                .next()
                                .map_or(0.0, |l| (ellipsis.full_width().max(0.0) - l.metrics().hanging_advance).max(0.0))
                        };
                        (lines_left, ellipsis_width)
                    });
                let text_end_trimmed = inline_layout.text.trim_end().len();
                let mut group_balance_limits: Vec<Option<f32>> = Vec::new();
                let balance_limit = if balance_wanted && !floats_involved {
                    let clamp = balance_clamp;
                    // pyro: with layout-changing `::first-line` styles each width tried has its
                    // own first line, built again for it (`plan_first_line`).
                    let first_line = inline_layout.first_line_layout;
                    let indent = resolved_text_indent * scale - hang_first;
                    if first_line {
                        self.plan_first_line(node_id, &mut inline_layout, max_advance, indent, indent_options);
                    }
                    inline_layout.layout.break_all_lines(Some(max_advance));
                    let has_forced_break = inline_layout
                        .layout
                        .lines()
                        .take(inline_layout.layout.len().saturating_sub(1))
                        .any(|line| line.break_reason() == parley::layout::BreakReason::Explicit);
                    if !has_forced_break {
                        let clamped_balance = active_clamp.and_then(|(lines_left, clamp_root, has_following)| {
                            let total_lines = inline_layout.layout.len();
                            if lines_left < 2 || lines_left > 6 {
                                return None;
                            }
                            if total_lines < lines_left || (total_lines == lines_left && !has_following) {
                                return None;
                            }
                            let ellipsis_text = self.clamp_ellipsis_text(clamp_root);
                            let ellipsis = if ellipsis_text.is_empty() {
                                Box::default()
                            } else {
                                self.shape_ellipsis(node_id, &ellipsis_text)
                            };
                            let ellipsis_width = ellipsis
                                .lines()
                                .next()
                                .map_or(0.0, |l| (ellipsis.full_width().max(0.0) - l.metrics().hanging_advance).max(0.0));
                            let cut_end = clamped_cut_end(&inline_layout.layout, lines_left, ellipsis_width, max_advance, scale);
                            Some((lines_left, cut_end, ellipsis_width))
                        });
                        let limit = if let Some((target, cut_end, ellipsis_width)) = clamped_balance {
                            balanced_wrap_limit_with_target(
                                |width| {
                                    if first_line {
                                        self.plan_first_line(node_id, &mut inline_layout, width, indent, indent_options);
                                    }
                                    break_clamped_counts(&mut inline_layout.layout, width, scale, target, cut_end, ellipsis_width)
                                },
                                max_advance,
                                scale,
                                clamp,
                                Some(target),
                            )
                        } else {
                            balanced_wrap_limit(
                                |width| {
                                    if first_line {
                                        self.plan_first_line(node_id, &mut inline_layout, width, indent, indent_options);
                                    }
                                    break_counts(&mut inline_layout.layout, width, scale)
                                },
                                max_advance,
                                scale,
                                clamp,
                            )
                        };
                        if first_line {
                            self.plan_first_line(node_id, &mut inline_layout, limit.unwrap_or(width), indent, indent_options);
                        }
                        limit
                    } else {
                        // pyro: CSS Text 4 § 6.2: groups of lines separated by a forced line break
                        // are balanced separately.
                        let mut group_state = {
                            let mut b = inline_layout.layout.break_lines();
                            b.state_mut().set_layout_max_advance(max_advance);
                            b.state_mut().set_line_max_advance(max_advance);
                            b.state().clone()
                        };
                        let mut lines_so_far = 0usize;
                        loop {
                            let start_state = group_state.clone();
                            let group_idx = group_balance_limits.len();
                            let limit = balanced_wrap_limit(
                                |try_width| {
                                    if first_line && group_idx == 0 {
                                        self.plan_first_line(node_id, &mut inline_layout, try_width, indent, indent_options);
                                    }
                                    let mut b = inline_layout.layout.break_lines();
                                    b.revert_to(start_state.clone());
                                    b.state_mut().set_layout_max_advance(max_advance);
                                    b.state_mut().set_line_max_advance(max_advance);
                                    b.state_mut().set_wrap_limit(try_width);
                                    let mut lines = 0usize;
                                    let mut emergency = 0usize;
                                    let mut overflows = 0usize;
                                    while let Some(yd) = b.break_next() {
                                        if let parley::layout::YieldData::LineBreak(d) = yd {
                                            lines += 1;
                                            emergency += usize::from(d.reason == parley::layout::BreakReason::Emergency);
                                            overflows += usize::from(
                                                d.metrics.indent + d.metrics.advance - d.metrics.hanging_advance
                                                    > try_width + 0.01 * scale,
                                            );
                                            if d.reason == parley::layout::BreakReason::Explicit {
                                                break;
                                            }
                                        }
                                    }
                                    (lines, emergency, overflows)
                                },
                                max_advance,
                                scale,
                                clamp.saturating_sub(lines_so_far),
                            );
                            group_balance_limits.push(limit);
                            if first_line && group_idx == 0 {
                                self.plan_first_line(node_id, &mut inline_layout, limit.unwrap_or(width), indent, indent_options);
                            }
                            let mut group_breaker = inline_layout.layout.break_lines();
                            group_breaker.revert_to(start_state);
                            group_breaker.state_mut().set_layout_max_advance(max_advance);
                            group_breaker.state_mut().set_line_max_advance(max_advance);
                            group_breaker.state_mut().set_wrap_limit(limit.unwrap_or(max_advance));
                            let mut ended_explicit = false;
                            let mut any_line = false;
                            while let Some(yd) = group_breaker.break_next() {
                                if let parley::layout::YieldData::LineBreak(d) = yd {
                                    any_line = true;
                                    lines_so_far += 1;
                                    if d.reason == parley::layout::BreakReason::Explicit {
                                        ended_explicit = true;
                                        break;
                                    }
                                }
                            }
                            if !any_line || !ended_explicit {
                                break;
                            }
                            group_state = group_breaker.state().clone();
                        }
                        group_balance_limits.first().copied().flatten()
                    }
                } else {
                    None
                };
                // pyro: CSS `text-fit` (CSS Text 5), not beside floats or with an initial letter,
                // as in Blink. `consistent` scales every line by what the widest (narrowest) line
                // needs, measured on the lines broken without it.
                let text_fit = self.nodes[node_id]
                    .primary_styles()
                    .and_then(|s| stylo_to_parley::text_fit(&s))
                    .filter(|_| !floats_involved && initial_letter.is_none());
                inline_layout.layout.set_text_fit(text_fit.unwrap_or_default(), None);
                if let Some(fit) = text_fit.filter(|fit| fit.target == parley::TextFitTarget::Consistent) {
                    inline_layout.layout.break_all_lines(Some(max_advance));
                    let scale = inline_layout.layout.text_fit_block_scale();
                    inline_layout.layout.set_text_fit(fit, scale);
                }
                let mut float_balance = (balance_wanted
                    && floats_involved
                    && initial_letter.is_none()
                    && text_fit.is_none()
                    && max_advance.is_finite())
                .then(|| FloatBalance {
                    snapshot: block_ctx.float_snapshot(),
                    placed_floats: self.inline_placed_floats.len(),
                    br_clear_floor,
                    max_lines: FloatBalance::MAX_LINES.min(balance_clamp),
                    first: None,
                    low: 0.0,
                    high: max_advance,
                    reduction: 0.0,
                    trials: 0,
                });
                #[cfg(feature = "floats")]
                let mut deferred_floats: Vec<usize> = Vec::new();
                #[cfg(feature = "floats")]
                let overflow_snapshot = floats_involved.then(|| {
                    (block_ctx.float_snapshot(), self.inline_placed_floats.len(), br_clear_floor)
                });
                let kept = loop {
                    #[cfg(feature = "floats")]
                    let mut line_placed_mid_float: Option<usize> = None;
                    #[cfg(feature = "floats")]
                    let mut retry_overflow = false;
                    let mut breaker = inline_layout.layout.break_lines();
                    let mut line_slot = block_ctx.find_content_slot(0.0, 0.0, Clear::None, None);
                    let mut has_active_floats = line_slot.segment_id.is_some();
                    let mut pending_floats: Vec<PendingFloat> = Vec::new();
                    // pyro: the item of the last float placed in this pass. A line that wraps before
                    // a float it placed meets it again on the next line: it keeps its place. (The
                    // floats before it are all placed: a float met after one left for below its line
                    // is left for below it too.)
                    let mut placed_through: Option<usize> = None;
                    // pyro: the initial letter placed on the first line, until that line ends: its box
                    // and the margin box `place_initial_letter` excluded, which move down with the
                    // line's text when the line's annotations need more room than the letter's raise
                    // left (see `LineMetrics::annotation_shift`).
                    let mut letter_on_line: Option<(NodeId, Point<f32>, Size<f32>, taffy::FloatDirection)> = None;
                    let state = breaker.state_mut();
                    state.set_layout_max_advance(max_advance);
                    if let Some(limit) = balance_limit {
                        state.set_wrap_limit(limit);
                    }
                    if let Some(balance) = &float_balance {
                        state.set_wrap_reduction(balance.reduction);
                    }
                    // pyro: a block that starts with an initial letter starts below the initial
                    // letters before it (CSS Inline 3 § 7.6, Blink's `InitialLetterClearanceOffset`).
                    if initial_letter.is_some()
                        && let Some(clear) = block_ctx.initial_letter_clearance().filter(|&clear| clear > 0.0)
                    {
                        state.set_line_y(f64::from(clear * scale));
                        line_slot = block_ctx.find_content_slot(clear, 0.0, Clear::None, None);
                        has_active_floats = line_slot.segment_id.is_some();
                    }
                    set_line_slot(state, &line_slot, scale, slack, mirror_slots);
                    // Without floats every line after the first gets the same geometry, so breaking
                    // can continue after the lines kept from the last build, when the text changed
                    // after them (parley checks the rest: same width, indent and line geometry, LTR,
                    // no inline boxes). Justified text is broken from the start, conservatively;
                    // `hyphens` and `::first-line` are not supported, so there is nothing to check.
                    let is_justified = self.nodes[node_id].primary_styles().is_some_and(|s| {
                        stylo_to_parley::text_align(s.clone_text_align()) == parley::Alignment::Justify
                            || stylo_to_parley::text_align_last(s.clone_text_align_last())
                                == Some(parley::Alignment::Justify)
                    });
                    // Lines after the first get x 0 and `max_advance` (see `YieldData::LineBreak`
                    // below).
                    let kept = if !floats_involved && !is_justified && balance_limit.is_none() && group_balance_limits.is_empty() {
                        breaker.resume(0.0, max_advance)
                    } else {
                        0
                    };
                    if kept > 0 {
                        // The kept lines were counted by the break they come from; the last of them
                        // ends where the breaker resumes (no floats: nothing was skipped).
                        line_bottoms[(kept - 1) % 2] = breaker.state().line_y();
                        line_count_so_far = kept;
                    }

                    // The state at the start of the current line, which is reverted to when the line
                    // needs to be retried lower down (or narrower) to avoid floats.
                    // `None` if the line can't be retried (no floats beside it, or a float was placed
                    // part way through it).
                    #[cfg(feature = "floats")]
                    let has_exclusions = block_ctx.has_exclusions();
                    #[cfg(not(feature = "floats"))]
                    let has_exclusions = false;
                    let mut line_start_state = (has_active_floats || has_exclusions).then(|| breaker.state().clone());
                    // pyro: whether the current line was retried, and whether in a wider slot
                    // (`wider_line_slot`).
                    let (mut line_narrowed, mut line_widened) = (false, false);
                    #[cfg(feature = "floats")]
                    let mut row_max_y_end: Option<f64> = None;

                    let mut balance_group_idx = 0usize;
                    while let Some(yield_data) = breaker.break_next() {
                        match yield_data {
                            YieldData::LineBreak(line_break_data) => {
                                if let Some(saved_state) = line_start_state.take()
                                    && let Some(retry_slot) = {
                                        let keep_on_clamp_line = float_clamp_ellipsis.is_some_and(|(lines_left, ew)| {
                                            line_count_so_far + 1 == lines_left
                                                && line_break_data.metrics.inline_max_coord > 0.0
                                                && line_slot.width * scale >= ew - 0.01 * scale
                                                && line_break_data.text_end < text_end_trimmed
                                        });
                                        retry_line_slot(&block_ctx, &line_slot, &line_break_data, wraps && !keep_on_clamp_line, scale)
                                    }
                                    .or_else(|| {
                                            let wider = (line_narrowed && !line_widened)
                                                .then(|| wider_line_slot(&block_ctx, &line_slot, &line_break_data, scale))
                                                .flatten();
                                            line_widened |= wider.is_some();
                                            wider
                                        })
                                {
                                    line_narrowed = true;
                                    // Floats queued during this line attempt will be encountered again
                                    pending_floats.clear();
                                    line_slot = retry_slot;
                                    has_active_floats = line_slot.segment_id.is_some() || has_exclusions;
                                    breaker.revert_to(saved_state);
                                    set_line_slot(breaker.state_mut(), &line_slot, scale, slack, mirror_slots);
                                    line_start_state = (has_active_floats || has_exclusions).then(|| breaker.state().clone());
                                    continue;
                                }
                                #[cfg(feature = "floats")]
                                if let Some(float_item) = line_placed_mid_float.take() {
                                    let line_advance =
                                        line_break_data.metrics.advance - line_break_data.metrics.hanging_advance;
                                    if line_advance > breaker.state().line_max_advance() + 0.001 * scale {
                                        deferred_floats.push(float_item);
                                        retry_overflow = true;
                                        break;
                                    }
                                }
                                line_bottoms[line_count_so_far % 2] = row_max_y_end
                                    .unwrap_or(0.0)
                                    .max(line_break_data.line_y_end);
                                line_count_so_far += 1;
                                line_narrowed = false;
                                line_widened = false;

                                // pyro: the initial letter's cap height stays on its first line's text
                                // (Blink places it after the line, `PostPlaceInitialLetterBox`): what
                                // the line's annotations push the text down by beyond the room the
                                // letter's raise left moves the letter, and its exclusion, too (WPT
                                // css-inline `initial-letter-block-position-*-over-ruby*`).
                                if let Some((letter_id, at, size, direction)) = letter_on_line.take() {
                                    let metrics = &line_break_data.metrics;
                                    let extra = (metrics.annotation_overflow[0] - metrics.annotation_shift) / scale;
                                    if extra > 0.0 {
                                        self.nodes[letter_id].update_unrounded_layout(|layout| layout.location.y += extra);
                                        block_ctx.place_initial_letter(
                                            at,
                                            Size { width: size.width, height: size.height + extra },
                                            direction,
                                        );
                                    }
                                }

                                let state = breaker.state_mut();
                                if line_break_data.reason == BreakReason::Explicit && !group_balance_limits.is_empty() {
                                    balance_group_idx += 1;
                                    let limit = group_balance_limits
                                        .get(balance_group_idx)
                                        .copied()
                                        .flatten()
                                        .unwrap_or(max_advance);
                                    state.set_wrap_limit(limit);
                                }

                                // pyro: a `<br>` with `clear` ended the line: what follows starts
                                // below the floats it clears.
                                if line_break_data.reason == BreakReason::Explicit
                                    && let Some(&(_, br)) = br_clears
                                        .iter()
                                        .find(|&&(offset, _)| offset + 1 == line_break_data.text_end)
                                {
                                    let clear = self.child_layout_style(&self.nodes[br]).clear();
                                    let y = state.line_y() as f32 / scale;
                                    let cleared = block_ctx.find_content_slot(y, 0.0, clear, None).y;
                                    // The end of the floats beside the line: a trimmed last line
                                    // (`text-box-trim`) does not end the content above it.
                                    let line_top = line_break_data.line_y_start as f32 / scale;
                                    let beside = block_ctx.find_content_slot(line_top, 0.0, clear, None).y;
                                    if beside > line_top {
                                        br_clear_floor = br_clear_floor.max(beside * scale);
                                    }
                                    if cleared > y {
                                        let cleared = f64::from(cleared * scale);
                                        state.set_line_y(cleared);
                                        line_bottoms[(line_count_so_far - 1) % 2] = cleared;
                                        br_clear_floor = br_clear_floor.max(cleared as f32);
                                        has_active_floats = true;
                                    }
                                }

                                // pyro: a float met past the point where the line wrapped is met
                                // again on the next line, and placed after that one (CSS 2.1 §9.5.1
                                // rule 6; WPT `floats-line-wrap-shifted-001`).
                                let next_item = state.item_index();
                                pending_floats.retain(|float| float.item < next_item);
                                if !pending_floats.is_empty() {
                                    let min_y = state.line_y() as f32 / scale;
                                    for float in pending_floats.drain(..) {
                                        placed_through = placed_through.max(Some(float.item));
                                        let span_offset = float_span_offset(&self.nodes, float.node_id);
                                        self.place_inline_float(
                                            &mut block_ctx,
                                            float,
                                            min_y,
                                            container_pb,
                                            &mut oof_candidates,
                                            span_offset,
                                            width / scale,
                                            float_cb_height,
                                            float_cb_rtl,
                                        );
                                    }
                                    has_active_floats = true;
                                }

                                #[cfg(feature = "floats")]
                                let mut stayed_on_row = false;
                                #[cfg(feature = "floats")]
                                if block_ctx.has_exclusions() {
                                    let line_y_start = (line_break_data.line_y_start / scale as f64) as f32;
                                    let line_h = ((line_break_data.line_y_end - line_break_data.line_y_start)
                                        / scale as f64) as f32;
                                    let next_on_row = block_ctx.find_content_slot_after_x(
                                        line_y_start,
                                        line_h,
                                        Clear::None,
                                        None,
                                        Some(line_slot.x + line_slot.width + 0.01),
                                    );
                                    if next_on_row.segment_id.is_some()
                                        && next_on_row.x >= line_slot.x + line_slot.width - 0.01
                                        && (next_on_row.y - line_y_start).abs() <= FIT_TOLERANCE
                                    {
                                        row_max_y_end = Some(
                                            row_max_y_end
                                                .unwrap_or(0.0)
                                                .max(line_break_data.line_y_end),
                                        );
                                        state.set_line_y(line_break_data.line_y_start);
                                        line_slot = next_on_row;
                                        has_active_floats = true;
                                        set_line_slot(state, &line_slot, scale, slack, mirror_slots);
                                        stayed_on_row = true;
                                    } else if let Some(row_end) = row_max_y_end.take() {
                                        let next_y = row_end.max(state.line_y());
                                        state.set_line_y(next_y);
                                    }
                                }
                                #[cfg(not(feature = "floats"))]
                                let stayed_on_row = false;

                                if !stayed_on_row {
                                    if has_active_floats || has_exclusions {
                                        let min_y = state.line_y() / scale as f64;
                                        line_slot =
                                            block_ctx.find_content_slot(min_y as f32, 0.0, Clear::None, None);
                                        has_active_floats = line_slot.segment_id.is_some() || has_exclusions;
                                        set_line_slot(state, &line_slot, scale, slack, mirror_slots);
                                    } else {
                                        state.set_line_x(0.0);
                                        state.set_line_max_advance(max_advance);
                                    }
                                }

                                line_start_state = (has_active_floats || has_exclusions).then(|| breaker.state().clone());
                                continue;
                            }
                            YieldData::MaxHeightExceeded(_data) => {
                                // TODO
                                continue;
                            }
                            YieldData::InlineBoxBreak(box_break_data) => {
                                let item = breaker.state().item_index();
                                let state = breaker.state_mut();
                                let node_id = NodeId::from_u64(box_break_data.inline_box_id);

                                // pyro: met again after its line wrapped before it: it keeps its place.
                                if placed_through.is_some_and(|placed| item <= placed) {
                                    state.append_inline_box_to_line(
                                        box_break_data.advance,
                                        f32::NEG_INFINITY,
                                        f32::NEG_INFINITY,
                                    );
                                    continue;
                                }

                                // pyro: the initial letter box (`layout::first_letter`) is placed by
                                // the first line, which it starts: at the line's start (after the
                                // text indent, beside the floats along its whole height), its cap
                                // height on the line's, its baseline on the sink's line (Blink's
                                // `PostPlaceInitialLetterBox`), an exclusion from the line's top to
                                // its margin box's bottom. Raised and sunken letters move the
                                // line's text down.
                                if let Some((_, letter)) = initial_letter.filter(|&(box_id, _)| box_id == node_id) {
                                    let line_top = state.line_y() as f32 / scale;
                                    let (margin, rtl) = {
                                        let style = self.child_layout_style(&self.nodes[node_id]);
                                        (
                                            style.margin().resolve_or_zero(inputs.parent_size, resolve_calc_value),
                                            style.float() == Float::Right,
                                        )
                                    };
                                    let output = self.compute_child_layout(crate::taffy_node_id(node_id), float_child_inputs);
                                    let size = output.size;
                                    let ascent = output.baselines.first.unwrap_or(size.height);
                                    let (offset, mut shift) = initial_letter_offset(&letter, ascent, size.height);
                                    let border_top = offset + margin.top;
                                    // `text-box-trim` at the start of the first line cancels the text's
                                    // move (Blink's `ApplyTextBoxTrim`): the box stays where it is drawn
                                    // over the moved text, its exclusion where it would be.
                                    let mut drawn_top = border_top;
                                    if shift > 0.0 && crate::layout::text_box::block_trim(self.doc, root_id).0.is_some() {
                                        drawn_top -= shift;
                                        shift = 0.0;
                                    }
                                    let extent_top = offset.min(0.0);
                                    let mut extent_bottom = border_top + size.height + margin.bottom;
                                    if letter.size < letter.sink as f32 {
                                        extent_bottom = extent_bottom.max(letter.line_height * letter.sink as f32);
                                    }
                                    let slot = block_ctx.find_content_slot(
                                        line_top,
                                        extent_bottom.max(letter.line_height),
                                        Clear::None,
                                        None,
                                    );
                                    let indent = letter_indent.resolve(CSSPixelLength::new((width / scale).max(0.0))).px();
                                    let margin_box_width = (margin.left + size.width + margin.right).max(0.0);
                                    let (x, border_x) = if rtl {
                                        let right = slot.x + slot.width - indent;
                                        (right - margin_box_width, right - margin.right - size.width)
                                    } else {
                                        let left = slot.x + indent;
                                        (left, left + margin.left)
                                    };
                                    let excluded = (
                                        node_id,
                                        Point { x, y: line_top + extent_top },
                                        Size { width: margin_box_width, height: (extent_bottom - extent_top).max(0.0) },
                                        if rtl { taffy::FloatDirection::Right } else { taffy::FloatDirection::Left },
                                    );
                                    block_ctx.place_initial_letter(excluded.1, excluded.2, excluded.3);
                                    letter_on_line = Some(excluded);
                                    let location = Point {
                                        x: border_x + container_pb.left,
                                        y: line_top + drawn_top + container_pb.top,
                                    };
                                    self.nodes[node_id].update_unrounded_layout(|layout| {
                                        layout.size = size;
                                        layout.location = location;
                                        layout.margin = margin;
                                    });
                                    placed_through = placed_through.max(Some(item));
                                    let line_y = line_top + shift;
                                    state.set_line_y(f64::from(line_y * scale));
                                    // An annotation over the line's text takes the room the raise
                                    // leaves before the text moves further (Blink's
                                    // `BlockStartAnnotationSpace`).
                                    state.set_annotation_space(shift * scale);
                                    line_slot = block_ctx.find_content_slot(line_y, 0.0, Clear::None, None);
                                    has_active_floats = line_slot.segment_id.is_some();
                                    set_line_slot(state, &line_slot, scale, slack, mirror_slots);
                                    state.append_inline_box_to_line(
                                        box_break_data.advance,
                                        f32::NEG_INFINITY,
                                        f32::NEG_INFINITY,
                                    );
                                    line_start_state = has_active_floats.then(|| breaker.state().clone());
                                    continue;
                                }

                                let (direction, clear, margin, sizing) = {
                                    let style = self.child_layout_style(&self.nodes[node_id]);
                                    // We can assume that the box is a float because we only set `break_on_box: true` for floats
                                    let direction = match style.float() {
                                        Float::Left => taffy::FloatDirection::Left,
                                        Float::Right => taffy::FloatDirection::Right,
                                        Float::None => unreachable!(),
                                    };
                                    let container_width = width / scale;
                                    let mut sizing = float_child_inputs;
                                    sizing.parent_size.width = Some(container_width);
                                    sizing.available_space.width = AvailableSpace::Definite(container_width);
                                    let margin = style.margin().resolve_or_zero(sizing.parent_size, resolve_calc_value);
                                    (direction, style.clear(), margin, sizing)
                                };

                                let box_inputs = self.bounded_inline_inputs(node_id, sizing, margin, stretch_height, quirks_percent_height);

                                let output = self.compute_child_layout(
                                    crate::taffy_node_id(node_id),
                                    box_inputs,
                                );
                                let float_width = (output.size.width + margin.left + margin.right) * scale;
                                let float = PendingFloat {
                                    node_id,
                                    item,
                                    output,
                                    margin,
                                    direction,
                                    clear,
                                };

                                // A float that doesn't fit beside the content already on the line is
                                // placed below the line (CSS 2.1 §9.5.1), as are any floats after it
                                // (a float may not be higher than an earlier float).
                                let fits_on_line = pending_floats.is_empty()
                                    && !deferred_floats.contains(&item)
                                    && (box_break_data.advance <= 0.0
                                        || box_break_data.advance + float_width
                                            <= state.line_max_advance() + 0.001 * scale);
                                // pyro: nothing precedes the float on its line.
                                let leads_line = box_break_data.advance <= 0.0;
                                if !fits_on_line {
                                    pending_floats.push(float);
                                } else {
                                    if !leads_line {
                                        line_placed_mid_float = Some(item);
                                    }
                                    let min_y = state.line_y() as f32 / scale;
                                    placed_through = placed_through.max(Some(item));
                                    let span_offset = float_span_offset(&self.nodes, node_id);
                                    self.place_inline_float(
                                        &mut block_ctx,
                                        float,
                                        min_y,
                                        container_pb,
                                        &mut oof_candidates,
                                        span_offset,
                                        width / scale,
                                        float_cb_height,
                                        float_cb_rtl,
                                    );

                                    let min_y = state.line_y() / scale as f64;
                                    line_slot =
                                        block_ctx.find_content_slot(min_y as f32, 0.0, Clear::None, None);
                                    has_active_floats = line_slot.segment_id.is_some();
                                    set_line_slot(state, &line_slot, scale, slack, mirror_slots);

                                    // The float can't be unplaced, so the line can no longer be retried
                                    line_start_state = None;
                                }

                                // Floats are out-of-flow and must not contribute to the line's height.
                                state.append_inline_box_to_line(
                                    box_break_data.advance,
                                    f32::NEG_INFINITY,
                                    f32::NEG_INFINITY,
                                );

                                // pyro: a float placed with nothing before it on the line leaves
                                // the line to be retried from here, after the float: content that does
                                // not fit beside it moves down, the float stays (CSS 2.1 §9.5.1; WPT
                                // `floats-placement-004`, `c414-flt-fit-001`).
                                if fits_on_line && leads_line && has_active_floats {
                                    line_start_state = Some(breaker.state().clone());
                                }

                                // if float.is_floated() {
                                //     println!("INLINE FLOATED BOX ({}) {:?}", ibox.id, float);
                                //     println!(
                                //         "w:{} h:{} x:{}, y:{}",
                                //         layout.size.width, layout.size.height, 0, 0
                                //     );
                                // }
                            }
                        }
                    }
                    breaker.finish();
                    #[cfg(feature = "floats")]
                    if retry_overflow {
                        if let Some((snapshot, placed_len, saved_floor)) = &overflow_snapshot {
                            block_ctx.restore_floats(snapshot);
                            self.inline_placed_floats.truncate(*placed_len);
                            br_clear_floor = *saved_floor;
                        }
                        oof_candidates = OofCandidates::new();
                        line_bottoms = [0.0; 2];
                        line_count_so_far = 0;
                        continue;
                    }
                    // pyro: balancing beside floats: the next width to try, from a fresh start.
                    let Some(balance) = float_balance.as_mut() else { break kept };
                    let lines = &inline_layout.layout;
                    let emergency =
                        lines.lines().filter(|line| line.break_reason() == BreakReason::Emergency).count();
                    let bottom = line_count_so_far.checked_sub(1).map_or(0.0, |last| line_bottoms[last % 2]);
                    let Some(reduction) = balance.next((lines.len(), emergency, bottom), scale) else { break kept };
                    balance.reduction = reduction;
                    block_ctx.restore_floats(&balance.snapshot);
                    self.inline_placed_floats.truncate(balance.placed_floats);
                    br_clear_floor = balance.br_clear_floor;
                    oof_candidates = OofCandidates::new();
                    line_bottoms = [0.0; 2];
                    line_count_so_far = 0;
                };
                inline_layout.br_clears = br_clears;
                inline_layout.last_break = (!floats_involved).then_some(break_key);
                inline_layout.applied_line_shifts.clear();
                inline_layout.last_break_nowrap = if !floats_involved
                    && !balance_wanted
                    && text_fit.is_none()
                    && initial_letter.is_none()
                    && !inline_layout.first_line_layout
                    && inline_layout.br_clears.is_empty()
                    && inline_layout.layout.lines().all(|l| matches!(l.break_reason(), BreakReason::None | BreakReason::Explicit))
                {
                    let req = inline_layout
                        .layout
                        .lines()
                        .map(|l| {
                            let m = l.metrics();
                            (m.indent + m.advance).max(0.0)
                        })
                        .fold(0.0f32, f32::max);
                    Some((content_key, req))
                } else {
                    None
                };
                let resumed_at = match kept {
                    0 => 0,
                    kept => inline_layout.layout.get(kept - 1).map_or(0, |line| line.text_range().end),
                };
                crate::phase_profile::broke(kept, inline_layout.text.len().saturating_sub(resumed_at));
            }
        }

        // Propagate the height consumed by floats placed within this container to the
        // enclosing block context (so that the BFC root can contain them)
        #[cfg(feature = "floats")]
        let float_height_contribution = block_ctx.floated_content_height_contribution();
        #[cfg(feature = "floats")]
        outer_block_ctx.add_child_floated_content_height_contribution(
            container_pb.top + float_height_contribution,
        );

        // pyro: span edges (`SpanStart`/`SpanEnd`) have no box of their own and are
        // skipped inside the inline-box placement loop below. Only non-span-edge inline
        // boxes require walking line items or aligning during `ComputeSize`.
        let has_inline_boxes = inline_layout
            .layout
            .inline_boxes()
            .any(|ibox| !ibox.kind.is_span_edge());

        // pyro: during initial `ComputeSize` (no prior `final_lines` to compare against,
        // and no non-span-edge inline boxes to position), inline alignment only shifts
        // glyph X coordinates and never affects block height; `PerformLayout` will align.
        let skip_align = inputs.run_mode == RunMode::ComputeSize
            && !has_inline_boxes
            && inline_layout.final_lines.is_none();
        if !skip_align {
            let (alignment, last_line_alignment, group_left) = self.nodes[node_id]
                .primary_styles()
                .map(|s| {
                    use style::values::computed::TextGroupAlign as G;
                    let text_align = s.clone_text_align();
                    let alignment = stylo_to_parley::text_align(text_align);
                    // pyro: `text-align: justify-all` justifies the last line too (unless
                    // `text-align-last` says otherwise).
                    let last_line_alignment = stylo_to_parley::text_align_last(s.clone_text_align_last()).or(
                        (text_align == style::values::specified::TextAlignKeyword::JustifyAll)
                            .then_some(parley::Alignment::Justify),
                    );
                    let rtl = inline_layout.layout.is_rtl();
                    let group_left = match s.get_text().text_group_align {
                        G::None => None,
                        G::Left => Some(0.0),
                        G::Right => Some(1.0),
                        G::Center => Some(0.5),
                        G::Start => Some(if rtl { 1.0 } else { 0.0 }),
                        G::End => Some(if rtl { 0.0 } else { 1.0 }),
                    };
                    (alignment, last_line_alignment, group_left)
                })
                .unwrap_or((parley::layout::Alignment::Start, None, None));

            // pyro: aligning moves each line with its runs (the glyph
            // reach is measured per line, `TextLayout::hit_reach`), except that
            // justification spaces the runs out within it: justifying now or
            // before measures again.
            let justified = alignment == parley::layout::Alignment::Justify
                || last_line_alignment == Some(parley::layout::Alignment::Justify);
            if justified || inline_layout.justified {
                inline_layout.hit_reach = None;
            }
            inline_layout.justified = justified;
            let options = AlignmentOptions {
                align_when_overflowing: false,
                last_line_alignment,
            };
            let trim_slack = slack > 0.0
                && (group_left.is_some() || self.nodes[node_id].writing_mode().is_vertical());
            let saved_max = trim_slack.then(|| inline_layout.layout.trim_max_coord_slack(slack));
            match group_left {
                Some(left) => inline_layout.layout.align_in_group(alignment, options, left),
                None => inline_layout.layout.align(alignment, options),
            }
            if let Some(saved) = saved_max {
                inline_layout.layout.restore_max_coords(&saved);
            }
        }
        if self.multicol_strip_depth > 0 {
            let wanted = self.line_shifts.get(&node_id).map(|v| v.as_slice()).unwrap_or(&[]);
            if !wanted.is_empty() || !inline_layout.applied_line_shifts.is_empty() {
                let n = wanted.len().max(inline_layout.applied_line_shifts.len());
                let mut deltas = vec![0.0f32; n];
                for i in 0..n {
                    let w = wanted.get(i).copied().unwrap_or(0.0) * scale;
                    let a = inline_layout.applied_line_shifts.get(i).copied().unwrap_or(0.0);
                    deltas[i] = w - a;
                }
                inline_layout.layout.shift_lines(&deltas);
                inline_layout.applied_line_shifts = wanted.iter().map(|&w| w * scale).collect();
            }
        }

        // Parley lays out empty text as a single strut-height line (text-editor semantics),
        // but a line box containing no text, inline boxes or other in-flow content is a
        // zero-height line box in CSS (CSS2 §9.4.2).
        // pyro: out-of-flow boxes are no content: a line of empty inline boxes (their struts) and
        // absolutely positioned boxes is zero-height.
        let has_inline_content = !inline_layout.has_no_text()
            || inline_layout.layout.inline_boxes().any(|inline_box| {
                !matches!(inline_box.kind, parley::InlineBoxKind::OutOfFlow | parley::InlineBoxKind::CustomOutOfFlow)
            });

        // pyro: a line with an inline box's inline-axis margin, border or padding (a span edge,
        // also of zero width) is no phantom line box (CSS Inline 3 § 2.1): margins do not
        // collapse through its block, whatever its height.
        let has_span_edges = inline_layout.layout.inline_boxes().any(|inline_box| inline_box.kind.is_span_edge());
        let has_visible_text = inline_layout.text.chars().any(|c| {
            // (a no-break space is content: WPT css-color `t32-opacity-offscreen-multiple-boxes-2-c`)
            !matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{C}') && !matches!(c, '\u{200B}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2061}' | '\u{FFFC}')
        });

        let mut height = if has_inline_content {
            inline_layout.layout.height()
        } else if crate::layout::is_editing_host(&self.nodes, node_id) {
            let h = inline_layout.layout.height();
            if h > 0.0 {
                h
            } else {
                crate::layout::editing_host_strut_height(self.doc, node_id, scale).unwrap_or(0.0) * scale
            }
        } else {
            0.0
        };

        // A forced line break (e.g. `<br>` or a preserved newline) at the end of the inline
        // content ends the final line box without starting a new one. Parley still emits an
        // empty line after it (so that editors have a line to place the cursor on), so that
        // line is excluded from the measured height (and from the last baseline).
        let line_count = inline_layout.layout.len();
        let mut trailing_empty_line = None;
        if line_count >= 2
            && let (Some(prev_line), Some(last_line)) = (
                inline_layout.layout.get(line_count - 2),
                inline_layout.layout.get(line_count - 1),
            )
            && prev_line.break_reason() == BreakReason::Explicit
            && last_line.text_range().is_empty()
            && last_line.items().next().is_none()
        {
            height -= last_line.metrics().line_height;
            trailing_empty_line = Some(line_count - 1);
        }

        // Parley's height is the sum of the line heights, which misses the space skipped when a
        // line is moved down past floats, so extend it to the bottom of the last counted line
        // (Parley doesn't count an empty last line either).
        #[cfg(feature = "floats")]
        {
            let counted_lines = match inline_layout.layout.get(line_count.wrapping_sub(1)) {
                Some(last_line) if last_line.is_empty() => line_count - 1,
                _ => trailing_empty_line.unwrap_or(line_count),
            };
            if has_inline_content
                && let Some(bottom) = counted_lines
                    .checked_sub(1)
                    .filter(|&last| last < line_count_so_far && last + 2 >= line_count_so_far)
                    .map(|last| line_bottoms[last % 2])
            {
                height = height.max(bottom as f32);
            }
        }

        // pyro: `text-box-trim` of the block whose first or last formatted line is here: the
        // lines move up by what the first line loses over its edge, and the content is shorter
        // by that and by what the last line loses under its edge (`layout::text_box`).
        let mut text_box_shift = 0.0;
        let mut text_box_end_trim = 0.0;
        let mut text_box_overflows = false;
        let mut text_box_float_shift = None;
        if has_inline_content {
            let (start, end) = crate::layout::text_box::block_trim(self.doc, node_id);
            let layout = &inline_layout.layout;
            if let Some(trim) = start
                && let Some(line) = layout.get(0)
            {
                // An inverted line (`vertical-lr`) has its under side at the block start.
                text_box_shift = crate::layout::text_box::line_trim(&line, trim);
            }
            // pyro: the last formatted line: not a phantom line holding only floats or empty
            // boxes (CSS Inline 3 § 4.1), which the end trim passes over.
            let last_formatted = {
                let mut last = trailing_empty_line.unwrap_or(line_count);
                while last > 1 && layout.get(last - 1).is_some_and(|line| line.metrics().invisible) {
                    last -= 1;
                }
                last.checked_sub(1)
            };
            let mut end_trim = 0.0;
            if let Some(trim) = end
                && let Some(line) = last_formatted.and_then(|i| layout.get(i))
            {
                end_trim = crate::layout::text_box::line_trim(&line, trim);
            }
            // pyro: an under-ruby annotation on the last line that overflows its bare line box
            // can bleed into the box's bottom padding without expanding its height (CSS Ruby 1
            // § 4.4, matching `line_clamp.rs` for `line-clamp-auto-with-ruby-005.tentative`).
            let ruby_under = if end.is_none()
                && padding.bottom > 0.0
                && let Some(line) = last_formatted.and_then(|i| layout.get(i))
            {
                line.metrics().annotation_overflow[1].max(0.0).min(padding.bottom * scale)
            } else {
                0.0
            };
            // (Not above where a `<br>`'s clearance put the end of the content.)
            height = (height - text_box_shift - end_trim - ruby_under).max((br_clear_floor - text_box_shift).min(height));
            text_box_end_trim = end_trim;
            text_box_overflows = text_box_shift > 0.0 || end_trim > 0.0;
            // pyro: the floats placed among the lines move with them; one placed after the last
            // line moves up by its trimmed end too, as that line box itself is shorter (Blink).
            let last_bottom = last_formatted
                .and_then(|i| layout.get(i))
                .map_or(f32::INFINITY, |line| line.metrics().block_max_coord / scale);
            if text_box_shift > 0.0 || end_trim > 0.0 {
                text_box_float_shift = Some((text_box_shift / scale, end_trim / scale, last_bottom));
            }
        }

        #[cfg(feature = "floats")]
        {
            // pyro: but for a `line-clamp` container: its height ends with its lines, floats or
            // not (WPT css-overflow `line-clamp-with-floats-016`).
            let line_clamp = self.nodes[node_id].primary_styles().is_some_and(|style| {
                let clamp = &style.get_box().line_clamp;
                !clamp.webkit_legacy && !clamp.max_lines.is_none()
            });
            // pyro: floats moved with the trimmed lines (`text_box_float_shift`) contribute where
            // they are now.
            let mut float_height_contribution = float_height_contribution;
            if let Some((start, end, last_bottom)) = text_box_float_shift {
                let mut bottom = f32::NEG_INFINITY;
                for (float_id, top) in core::mem::take(&mut self.inline_placed_floats) {
                    let shift = if top >= last_bottom { start + end } else { start };
                    let mut margin_bottom = 0.0;
                    self.nodes[float_id].update_unrounded_layout(|layout| {
                        layout.location.y -= shift;
                        margin_bottom = layout.location.y + layout.size.height + layout.margin.bottom;
                    });
                    bottom = bottom.max(margin_bottom - container_pb.top);
                }
                if bottom.is_finite() {
                    float_height_contribution = bottom.max(0.0);
                }
            }
            if is_bfc_root && !line_clamp {
                height = height.max(float_height_contribution * scale)
            };
        }

        // Note: `width` and `height` are content-box measurements of the inline content.
        // `known_dimensions` must not be substituted in here: those are border-box sizes, and
        // using them for the scrollable overflow rect (which adds padding below) would
        // double-count padding, incorrectly making the container's content overflow it.
        let measured_size = taffy::Size {
            width: width / scale,
            height: height / scale,
        };

        // Unbreakable content (e.g. `white-space: pre` text) may overflow the max advance the
        // lines were broken at. `width` is the advance the lines were broken at, so the actual
        // extent of the line boxes must be taken from the laid-out lines for `content_size`.
        let max_line_scrollable = inline_layout
            .layout
            .lines()
            .map(|line| {
                let m = line.metrics();
                m.offset + m.advance - m.collapsed_advance
            })
            .fold(0.0f32, f32::max);
        let content_width = f32_max(width, f32_max(inline_layout.layout.width(), max_line_scrollable)) / scale;

        let clamped_size = inputs
            .known_dimensions
            .or(node_size)
            .unwrap_or(measured_size + content_box_inset.sum_axes())
            .maybe_clamp(node_min_size, node_max_size);
        // pyro: content keywords in `min-height`/`max-height` (WPT css-sizing
        // `hori-block-size-small-or-larger-than-container-with-min-or-max-content-1`).
        let clamped_size = {
            let content_height = measured_size.height + content_box_inset.vertical_axis_sum();
            let mut height = clamped_size.height;
            if height_keywords.1 {
                height = height.min(content_height);
            }
            if height_keywords.0 {
                height = height.max(content_height);
            }
            Size { height, ..clamped_size }
        };
        let final_size = Size {
            width: clamped_size.width,
            // pyro: through the box the ratio is between (the content box under `box-sizing:
            // content-box` or `aspect-ratio: auto <ratio>`), clamped by `min-height`/`max-height`
            // (WPT css-sizing `aspect-ratio/block-aspect-ratio-027`).
            height: f32_max(
                clamped_size.height,
                aspect_ratio
                    .map(|ratio| {
                        let inset = ratio_box_inset;
                        let height = (clamped_size.width - inset.width).max(0.0) / ratio + inset.height;
                        height.maybe_clamp(node_min_size.height, node_max_size.height)
                    })
                    .unwrap_or(0.0),
            ),
        }
        .maybe_max(pb_sum.map(Some));

        let container_direction = self.nodes[node_id].layout_style().direction();

        // `align-content` aligns the line boxes (as a single unit) within the content box in
        // the block axis. Floats are positioned relative to the formatting context and are not
        // moved. The offset is stored on the text layout for painting and hit-testing.
        let align_content = BlockContainerStyle::align_content(&self.nodes[node_id].layout_style());
        let is_button = self.nodes[node_id].element_data().is_some_and(|el| {
            el.name.local == crate::local_name!("button")
                || (el.name.local == crate::local_name!("input")
                    && el.attr(crate::local_name!("type")).is_some_and(|t| {
                        t.eq_ignore_ascii_case("button")
                            || t.eq_ignore_ascii_case("submit")
                            || t.eq_ignore_ascii_case("reset")
                    }))
        });
        let block_offset = if align_content.keyword() == taffy::AlignContentKeyword::Normal {
            if is_button {
                let free_space =
                    final_size.height - content_box_inset.vertical_axis_sum() - measured_size.height;
                (free_space / 2.0).max(0.0)
            } else {
                0.0
            }
        } else {
            let free_space =
                final_size.height - content_box_inset.vertical_axis_sum() - measured_size.height;
            taffy::compute_block_align_content_offset(align_content, free_space)
        };
        let block_offset = block_offset - text_box_shift / scale;
        inline_layout.block_offset = block_offset;
        inline_layout.block_end_trim = text_box_end_trim;
        let line_box_top = container_pb.top + block_offset;
        // pyro: for a line clamp (`layout::line_clamp`), which a later layout of the box that
        // clamps sets again.
        inline_layout.line_box_top = line_box_top;
        // pyro: invisible line boxes at the end (phantom lines: CSS Inline 3 § 4.1) count for no
        // line clamp (WPT css-overflow `line-clamp-037`).
        inline_layout.counted_lines = match has_inline_content {
            true => {
                let mut counted = trailing_empty_line.unwrap_or(line_count);
                while counted > 1 && inline_layout.layout.get(counted - 1).is_some_and(|line| line.metrics().invisible) {
                    counted -= 1;
                }
                counted as u32
            }
            false => 0,
        };
        inline_layout.clamp = None;

        // Store sizes and positions of inline boxes. Walking a line's items builds every
        // glyph run on it, so lines are only walked when there are non-span-edge boxes to find.
        let mut ibox_order: u32 = 0;
        let mut span_cb_flags = StyleFlags::empty();
        let lines = has_inline_boxes.then(|| inline_layout.layout.lines());
        for line in lines.into_iter().flatten() {
            let mut line_has_in_flow_content = false;
            for item in line.items() {
                if let parley::layout::PositionedLayoutItem::GlyphRun(run) = &item {
                    line_has_in_flow_content |= run.advance() > 0.0;
                }
                if let parley::layout::PositionedLayoutItem::InlineBox(ibox) = item {
                    // pyro: a span's edge is part of the span, which has no box of its own. It is
                    // content of its line (CSS 2.1 § 9.4.2: a line with a margin, border or
                    // padding is no empty line): a block-level box after it would start below.
                    if ibox.kind.is_span_edge() {
                        line_has_in_flow_content = true;
                        continue;
                    }
                    let order = ibox_order;
                    ibox_order += 1;
                    if inputs.run_mode == RunMode::PerformLayout {
                        span_cb_flags |=
                            self.inline_span_cb_flags(node_id, NodeId::from_u64(ibox.id));
                    }
                    let node = &self.nodes[NodeId::from_u64(ibox.id)];
                    let style = self.child_layout_style(node);
                    let padding = style
                        .padding()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                    let border = style
                        .border()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                    let margin = style
                        .margin()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);

                    #[cfg(feature = "floats")]
                    let is_floated = style.float() != Float::None;
                    #[cfg(not(feature = "floats"))]
                    let is_floated = false;

                    let position = style.position();
                    let is_absolute = position.is_out_of_flow();
                    let item_direction = style.direction();
                    // Inline formatting contexts have no `justify-items`/`align-items` for an
                    // `auto` self-alignment to defer to, so it behaves as `normal`.
                    let justify_self =
                        OofItemStyle::justify_self(&style).unwrap_or(taffy::AlignItems::NORMAL);
                    let align_self =
                        OofItemStyle::align_self(&style).unwrap_or(taffy::AlignItems::NORMAL);

                    // The static position of an absolutely positioned box depends on the
                    // display its hypothetical box would have had (the display specified
                    // before position:absolute blockified it): inline-level boxes sit at
                    // their position within the line, while block-level boxes start at the
                    // content-box left edge of their containing block.
                    let is_inline_level =
                        style.style.get_box().original_display.outside() == DisplayOutside::Inline;

                    // Resolve relative inset offsets against the containing block
                    // (the content box of the inline container).
                    let container_content_size = final_size - content_box_inset.sum_axes();
                    let inset_style = style.inset();
                    let inset = taffy::Rect {
                        left: inset_style
                            .left
                            .maybe_resolve(container_content_size.width, resolve_calc_value),
                        right: inset_style
                            .right
                            .maybe_resolve(container_content_size.width, resolve_calc_value),
                        top: inset_style
                            .top
                            .maybe_resolve(container_content_size.height, resolve_calc_value),
                        bottom: inset_style
                            .bottom
                            .maybe_resolve(container_content_size.height, resolve_calc_value),
                    };
                    drop(style);

                    if is_absolute {
                        // The static-position rectangle
                        // (https://www.w3.org/TR/css-position-3/#staticpos-rect):
                        // - An inline-level box's rectangle is zero-width at its position
                        //   within the line (`ibox.y` is the baseline as out-of-flow boxes are
                        //   zero-sized) and spans the line box in the block axis.
                        // - A block-level box's rectangle spans the containing block's content
                        //   box in the inline axis and is zero-height at the top of the line
                        //   box, or below it if in-flow content precedes it on the line (its
                        //   hypothetical box would start a new line after that content).
                        let line_metrics = line.metrics();
                        // pyro: relatively positioned inline boxes around it move its static
                        // position, as they move what else they hold.
                        // (Not in a vertical writing mode, where the lines are laid out turned
                        // and the offset is not applied to them.)
                        let span_offset = match self.nodes[NodeId::from_u64(ibox.id)].parent {
                            Some(parent) if inline_layout.relative_spans => {
                                let span_cb = taffy::Size {
                                    width: container_content_size.width,
                                    height: if self.nodes[node_id].is_anonymous() {
                                        parent_size.height.unwrap_or(0.0)
                                    } else {
                                        container_content_size.height
                                    },
                                };
                                crate::layout::inline::inline_span_flow_offset(&self.nodes, parent, node_id, span_cb)
                            }
                            _ => taffy::Point::ZERO,
                        };
                        let line_top = (line_metrics.block_min_coord / scale) + line_box_top + span_offset.y;
                        let line_bottom = (line_metrics.block_max_coord / scale) + line_box_top + span_offset.y;
                        let (inline_area, block_area) = if is_inline_level {
                            let x = (ibox.x / scale) + container_pb.left + span_offset.x;
                            (
                                taffy::Line { start: x, end: x },
                                taffy::Line {
                                    start: line_top,
                                    end: line_bottom,
                                },
                            )
                        } else {
                            // pyro: in-flow content logically before it on the line (bidi
                            // reordering can put later content visually before it).
                            let preceded = if inline_layout.layout.is_rtl() || line_is_reordered(&line) {
                                let at = inline_layout
                                    .layout
                                    .inline_boxes()
                                    .find(|candidate| candidate.id == ibox.id)
                                    .map_or(0, |candidate| candidate.index);
                                first_in_flow_index(&line, &inline_layout.layout).is_some_and(|first| first < at)
                            } else {
                                line_has_in_flow_content
                            };
                            // pyro: the static-position rectangle is the line box's block
                            // extent, on the next line when content precedes the box, with no
                            // inline extent at the line's start (Blink; WPT css-align
                            // abspos/align-self-static-position-003/004/007).
                            let line_height = line_bottom - line_top;
                            let y = if preceded { line_bottom } else { line_top };
                            let x = if container_direction.is_rtl() {
                                final_size.width - container_pb.right + span_offset.x
                            } else {
                                container_pb.left + span_offset.x
                            };
                            (
                                taffy::Line { start: x, end: x },
                                taffy::Line { start: y, end: y + line_height },
                            )
                        };

                        // pyro: an inline-level box is put on the start side of its place in
                        // the direction of the text there (the bidi level it resolved to), not
                        // in the container's: Latin text in a right-to-left paragraph runs left
                        // to right, and so does the box after it (Blink's `InlineItem::Direction()`;
                        // WPT `static-position/htb-rtl-*`). A block-level box takes the container's.
                        // On a line with no in-flow content the box resolves to no text's level:
                        // it takes the container's direction (WPT css-text
                        // `text-indent-with-absolute-pos-child`, right to left).
                        let static_direction = if is_inline_level
                            && ibox.is_rtl != inline_layout.layout.is_rtl()
                            && first_in_flow_index(&line, &inline_layout.layout).is_some()
                        {
                            match container_direction {
                                Direction::Ltr => Direction::Rtl,
                                Direction::Rtl => Direction::Ltr,
                            }
                        } else {
                            container_direction
                        };
                        oof_candidates.push(OofCandidate { containing_block: None,
                            node: taffy::NodeId::from(ibox.id),
                            order,
                            position,
                            static_position: taffy::Point {
                                x: AxisStaticPosition::from_alignment(
                                    justify_self.resolve_self_relative(
                                        item_direction,
                                        static_direction,
                                        true,
                                    ),
                                    inline_area,
                                    static_direction.is_rtl(),
                                ),
                                y: AxisStaticPosition::from_alignment(
                                    align_self.resolve_self_relative(
                                        item_direction,
                                        container_direction,
                                        false,
                                    ),
                                    block_area,
                                    false,
                                ),
                            },
                        });
                    } else if is_floated {
                        // pyro: its scrollbar gutters (classic scrollbars), as Taffy's layouts carry
                        // them: clientWidth/Height (`CoreStyle::scrollbar_gutter_size`).
                        let scrollbar_size = taffy::CoreStyle::scrollbar_gutter_size(&self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]));
                        self.nodes[NodeId::from_u64(ibox.id)].update_unrounded_layout(|layout| {
                            layout.scrollbar_size = scrollbar_size;
                            layout.padding = padding; //.map(|p| p / scale);
                            layout.border = border; //.map(|p| p / scale);
                            layout.margin = margin;
                        });
                    } else {
                        line_has_in_flow_content = true;
                        let box_inputs = self.bounded_inline_inputs(NodeId::from_u64(ibox.id), child_inputs, margin, stretch_height, quirks_percent_height);
                        // Re-measure the box to get its border-box size (this hits the layout
                        // cache). The size cannot be recovered from `ibox` dimensions as the
                        // space reserved in the line is clamped to be non-negative.
                        let mut output =
                            self.compute_child_layout(taffy::NodeId::from(ibox.id), box_inputs);
                        let size = output.size;
                        // pyro: its scrollbar gutters (classic scrollbars), as Taffy's layouts carry them.
                        let scrollbar_size = taffy::CoreStyle::scrollbar_gutter_size(
                            &self.child_layout_style(&self.nodes[NodeId::from_u64(ibox.id)]),
                        );
                        // pyro: relatively positioned inline boxes around it move it too.
                        let span_offset = match self.nodes[NodeId::from_u64(ibox.id)].parent {
                            Some(parent) if inline_layout.relative_spans => {
                                let span_cb = taffy::Size {
                                    width: container_content_size.width,
                                    height: if self.nodes[node_id].is_anonymous() {
                                        parent_size.height.unwrap_or(0.0)
                                    } else {
                                        container_content_size.height
                                    },
                                };
                                crate::layout::inline::inline_span_flow_offset(&self.nodes, parent, node_id, span_cb)
                            }
                            _ => taffy::Point::ZERO,
                        };
                        let wm = self.nodes[node_id].writing_mode();
                        let node = &mut self.nodes[NodeId::from_u64(ibox.id)];

                        let is_relative = position == taffy::Position::Relative;
                        let inset_offset = if is_relative {
                            taffy::Point {
                                x: if container_direction == Direction::Rtl {
                                    inset.right.map(|x| -x).or(inset.left).unwrap_or(0.0)
                                } else {
                                    inset.left.or(inset.right.map(|x| -x)).unwrap_or(0.0)
                                },
                                y: inset.top.or(inset.bottom.map(|x| -x)).unwrap_or(0.0),
                            }
                        } else {
                            taffy::Point::ZERO
                        };

                        let overflow = output.scrollable_overflow_rect;
                        // pyro: the lines of `vertical-lr` are inverted (line-over at block-end):
                        // the box goes to the other side of its line's slot. The lines of
                        // `sideways-lr` run from the bottom: it goes to the other end of its line.
                        let mut ibox_y = ibox.y;
                        let mut ibox_x = ibox.x;
                        // (A box that keeps its alphabetic baseline keeps its place too.)
                        let central_box = || {
                            inline_layout
                                .layout
                                .inline_boxes()
                                .find(|candidate| candidate.id == ibox.id && candidate.kind == parley::InlineBoxKind::InFlow)
                                .is_some_and(|candidate| candidate.central)
                        };
                        if (vertical_line_kind(wm).1 && central_box()) || sideways_inverted_lines(wm) {
                            let metrics = line.metrics();
                            ibox_y = metrics.block_min_coord + metrics.block_max_coord - ibox.y - ibox.height;
                        } else if wm.contains(stylo_taffy::WritingMode::WRITING_MODE_SIDEWAYS_LR) {
                            ibox_x = container_content_size.width * scale - ibox.x - ibox.width;
                        }
                        let location = taffy::Point {
                            x: (ibox_x / scale) + margin.left + container_pb.left + inset_offset.x + span_offset.x,
                            // Parley positions the margin box; offset to the border box even
                            // when a negative top margin makes it extend above the margin box.
                            y: (ibox_y / scale) + margin.top + line_box_top + inset_offset.y + span_offset.y,
                        };
                        node.update_unrounded_layout(|layout| {
                            layout.size = size;
                            layout.scrollbar_size = scrollbar_size;
                            layout.scrollable_overflow_rect = overflow;
                            layout.location = location;
                            layout.padding = padding; //.map(|p| p / scale);
                            layout.border = border; //.map(|p| p / scale);
                            layout.margin = margin;
                        });

                        // Translate anchors from item-relative to container-relative
                        // coordinates and collect candidates bubbled from the box's subtree
                        if !output.oof_candidates.is_empty() {
                            output.oof_candidates.translate(location);
                            oof_candidates.append(&mut output.oof_candidates);
                        }
                    }
                }
            }
        }

        // println!("INLINE LAYOUT FOR {:?}. max_advance: {:?}", node_id, max_advance);
        // dbg!(&inline_layout.text);
        // println!("Computed: w: {} h: {}", inline_layout.layout.width(), inline_layout.layout.height());
        // println!("known_dimensions: w: {:?} h: {:?}", inputs.known_dimensions.width, inputs.known_dimensions.height);
        // println!("\n");

        // Lay out InFlow inline boxes inside ruby annotations (`<rt><div style="..."></div></rt>`)
        // so they have unrounded layouts and Taffy child geometry for painting.
        if inputs.run_mode == RunMode::PerformLayout && !inline_layout.annotations.is_empty() {
            for ann in &mut inline_layout.annotations {
                let mut changed = false;
                for ibox in ann.layout.inline_boxes_mut() {
                    if ibox.kind != parley::InlineBoxKind::InFlow {
                        continue;
                    }
                    let child_dom_id = NodeId::from_u64(ibox.id);
                    let style = self.child_layout_style(&self.nodes[child_dom_id]);
                    if style.position().is_out_of_flow() {
                        continue;
                    }
                    let padding = style
                        .padding()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                    let border = style
                        .border()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                    let margin = style
                        .margin()
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                    let scrollbar_size = taffy::CoreStyle::scrollbar_gutter_size(&style);
                    drop(style);
                    let box_inputs = self.bounded_inline_inputs(child_dom_id, child_inputs, margin, stretch_height, quirks_percent_height);
                    let output = self.compute_child_layout(taffy::NodeId::from(ibox.id), box_inputs);
                    let size = output.size;
                    let overflow = output.scrollable_overflow_rect;
                    self.nodes[child_dom_id].update_unrounded_layout(|layout| {
                        layout.size = size;
                        layout.scrollbar_size = scrollbar_size;
                        layout.scrollable_overflow_rect = overflow;
                        layout.location = taffy::Point::ZERO;
                        layout.padding = padding;
                        layout.border = border;
                        layout.margin = margin;
                    });
                    let w = (margin.left + margin.right + size.width).max(0.0) * scale;
                    let h = (margin.top + margin.bottom + size.height).max(0.0) * scale;
                    if ibox.width != w || ibox.height != h {
                        ibox.width = w;
                        ibox.height = h;
                        changed = true;
                    }
                }
                if changed {
                    ann.layout.break_all_lines(None);
                }
            }
        }

        // pyro: an out-of-flow box whose containing block is an inline box (a positioned span)
        // is laid out against the padding box the span's fragments bound (CSS 2.1 § 10.1 4.1),
        // moved by the span's relative offset.
        if inputs.run_mode == RunMode::PerformLayout && !oof_candidates.is_empty() {
            let content_size = final_size - content_box_inset.sum_axes();
            for candidate in oof_candidates.as_mut_slice() {
                if candidate.containing_block.is_some() {
                    continue;
                }
                let Some(span) = self.inline_containing_block_of(node_id, crate::dom_node_id(candidate.node), candidate.position)
                else {
                    continue;
                };
                // pyro: a split inline's box spans its head, its block-level content and its tail:
                // its parent lays the box out (`split_inline_containing_block`).
                if self.nodes[span].is_split_inline() && self.split_inline_claims(span).for_position(candidate.position) {
                    continue;
                }
                let Some((x, y, width, height)) = span_padding_box(&self.nodes, &inline_layout, span, scale) else {
                    continue;
                };
                let offset = if inline_layout.relative_spans {
                    let span_cb = taffy::Size {
                        width: content_size.width,
                        height: if self.nodes[node_id].is_anonymous() {
                            parent_size.height.unwrap_or(0.0)
                        } else {
                            content_size.height
                        },
                    };
                    crate::layout::inline::inline_span_flow_offset(&self.nodes, span, node_id, span_cb)
                } else {
                    taffy::Point::ZERO
                };
                candidate.containing_block = Some((
                    Size { width, height },
                    Point { x: x + container_pb.left + offset.x, y: y + line_box_top + offset.y },
                ));
            }
            if oof_candidates.as_mut_slice().len() > 1 {
                let root_parent = self.nodes[node_id].is_anonymous().then_some(self.nodes[node_id].parent).flatten();
                let cb_depth = |box_id: NodeId, pos: taffy::Position| {
                    let mut depth = 0usize;
                    let mut cur = self.nodes[box_id].parent;
                    while let Some(id) = cur {
                        if id == node_id || Some(id) == root_parent {
                            break;
                        }
                        let anc = &self.nodes[id];
                        if anc.is_non_atomic_inline()
                            && let Some(style) = anc.primary_styles()
                            && stylo_taffy::convert::inline_containing_block_claims(&style).for_position(pos)
                        {
                            depth += 1;
                        }
                        cur = anc.parent;
                    }
                    depth
                };
                oof_candidates.as_mut_slice().sort_by_key(|c| {
                    core::cmp::Reverse(cb_depth(crate::dom_node_id(c.node), c.position))
                });
            }
        }

        let sideways_inverted = sideways_inverted_lines(self.nodes[node_id].writing_mode());
        let line_baseline = |line: parley::Line<'_, _>| {
            let m = line.metrics();
            let baseline = if sideways_inverted { m.block_min_coord + m.block_max_coord - m.baseline } else { m.baseline };
            (baseline / scale) + line_box_top
        };
        let exports_baseline = has_inline_content && !suppresses_baseline;
        let first_baseline = exports_baseline
            .then(|| inline_layout.layout.lines().next().map(line_baseline))
            .flatten();
        // pyro: the last line box that is not a phantom one (CSS Inline 3 § 4.1: one holding only
        // floats or collapsed white space after a `<br>` has no baseline; WPT css-flexbox
        // `flexbox-baseline-multi-line-vert-001` whose reference is such an inline-block).
        let last_line_index = trailing_empty_line.unwrap_or(line_count).checked_sub(1).map(|mut last| {
            while last > 0 && inline_layout.layout.get(last).is_some_and(|line| line.metrics().invisible) {
                last -= 1;
            }
            last
        });
        let last_baseline = exports_baseline
            .then(|| last_line_index.and_then(|i| inline_layout.layout.get(i)))
            .flatten()
            .map(line_baseline);
        // pyro: in a vertical writing mode with a central dominant baseline (text not sideways; Blink's
        // `ComputedStyle::GetFontBaseline`), the baselines from the block-start edge, for grid baseline
        // alignment. The lines of `vertical-lr` are painted turned within their slot (line-over at block-end).
        // (Sideways text keeps `first_baseline`/`last_baseline`, turned in `vertical-lr`: `sideways_inverted_lines`.)
        let (dominant_first, dominant_last) = {
            let wm = self.nodes[node_id].writing_mode();
            if wm.is_vertical() && !wm.is_sideways() && exports_baseline && !alphabetic_atomics {
                // (An inline-block in a line of its parent keeps the half pixel: the parent line places it by
                // that baseline, and WPT css-writing-modes `available-size-001` matches its text to the
                // parent's with no rounding in between; the round-up is of a block's own export.)
                let inline_level = self.nodes[node_id]
                    .primary_styles()
                    .is_some_and(|style| style.clone_display().outside() == DisplayOutside::Inline);
                let dominant = |line: parley::Line<'_, _>| {
                    let m = line.metrics();
                    // pyro: Blink's `FontMetrics` rounds the font's ascent and descent to whole pixels
                    // each, and the central baseline is half of their sum from the top of the content
                    // area: a whole or a half pixel (WPT css-flexbox `flex-align-baseline-001`).
                    // For a line of text only Blink then rounds that half pixel up (WPT css-flexbox
                    // `flex-align-baseline-001..003`, text lines of 16, 20 and 30px). A line holding
                    // an inline-block is positioned by the box's own half height and keeps the half
                    // pixel (`flex-align-baseline-flex-002`, `-flex-004`, `-overflow-002`).
                    let ascent = (m.baseline_content_over / scale).round();
                    let descent = (m.baseline_content_under / scale).round();
                    let half = (ascent + descent) / 2.0;
                    let atomic = line
                        .items()
                        .any(|item| matches!(item, parley::layout::PositionedLayoutItem::InlineBox(_)));
                    let central = (m.baseline - m.baseline_content_over) / scale + if atomic || inline_level { half } else { half.ceil() };
                    let central = if wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED) {
                        (m.block_min_coord + m.block_max_coord) / scale - central
                    } else {
                        central
                    };
                    central + line_box_top
                };
                (
                    inline_layout.layout.lines().next().map(dominant),
                    last_line_index.and_then(|i| inline_layout.layout.get(i)).map(dominant),
                )
            } else {
                (None, None)
            }
        };

        let (block_offset_bits, line_box_top_bits) = (inline_layout.block_offset.to_bits(), line_box_top.to_bits());
        if inputs.run_mode == RunMode::PerformLayout {
            inline_layout.final_lines = Some(crate::node::LaidOutLines {
                last_break: inline_layout.last_break,
                block_offset: block_offset_bits,
                line_box_top: line_box_top_bits,
                inline_box_sizes: inline_layout.inline_box_sizes(),
                geometry: None,
            });
        } else if let Some(laid_out) = inline_layout.final_lines
            && !self.nodes[node_id].flags.contains(NodeFlags::FINAL_LAYOUT_STALE)
        {
            let stale = match (laid_out.last_break, inline_layout.last_break) {
                (Some(final_break), Some(last_break)) => {
                    laid_out.block_offset != block_offset_bits
                        || laid_out.line_box_top != line_box_top_bits
                        || (final_break != last_break
                            && (laid_out.inline_box_sizes != inline_layout.inline_box_sizes()
                                || laid_out.geometry != Some(inline_layout.line_geometry())))
                }
                _ => true,
            };
            if stale {
                self.mark_final_layout_stale(node_id);
            }
        }

        if inputs.run_mode == RunMode::PerformLayout {
            inline_layout.span_cb_flags = span_cb_flags;
            // pyro: lines taller than the box reach into what follows it (`FLOW_CONTENT_OVERFLOWS`).
            // So do lines trimmed by `text-box-trim` and inline boxes with a border or padding
            // over or under them.
            let overflows = measured_size.height > final_size.height - content_box_inset.vertical_axis_sum() + 0.01
                || text_box_overflows
                || inline_layout.span_block_edges;
            let flags = &mut self.nodes[node_id].flags;
            flags.remove(NodeFlags::FLOW_BOXES_OVERLAP);
            flags.set(NodeFlags::FLOW_CONTENT_OVERFLOWS, overflows);
        }

        // Put layout back
        self.nodes[node_id]
            .data
            .downcast_element_mut()
            .unwrap()
            .inline_layout_data = Some(inline_layout);

        let oof_position_inset = border + gutter_edges;

        LayoutOutput {
            size: final_size,
            scrollable_overflow_rect: {
                let content_extent = taffy::Size {
                    width: content_width,
                    height: measured_size.height,
                } + padding.sum_axes();
                let mut rect = taffy::Rect {
                    left: 0.0,
                    right: content_extent.width,
                    top: 0.0,
                    bottom: content_extent.height + block_offset.max(0.0),
                };
                let client_width =
                    final_size.width - border.left - border.right - scrollbar_gutter.x;
                let is_rtl = container_direction.is_rtl();
                if is_rtl {
                    rect.left = (client_width - rect.right).min(0.0);
                    rect.right = client_width.max(0.0);
                }
                if is_scroll_container {
                    rect.left = if is_rtl { rect.left } else { 0.0 };
                    rect.top = 0.0;
                }
                taffy::ScrollableOverflow::new(
                    rect,
                    taffy::Point {
                        x: is_scroll_container && is_rtl,
                        y: false,
                    },
                )
            },
            baselines: taffy::Baselines {
                dominant_first,
                dominant_last,
                ..taffy::Baselines::new(first_baseline, last_baseline)
            },
            top_margin: CollapsibleMarginSet::ZERO,
            bottom_margin: CollapsibleMarginSet::ZERO,
            // pyro: nor through lines that hold text, however short (`font-size: 0`, `line-height:
            // 0`): they are line boxes (CSS 2.1 §8.3.1; WPT css-fonts `font-size-zero-1`)
            margins_can_collapse_through: !has_styles_preventing_being_collapsed_through
                && !has_span_edges
                && final_size.height == 0.0
                && measured_size.height == 0.0
                && !has_visible_text,
            oof_candidates,
            oof_positioning_area: Some(OofPositioningArea {
                size: final_size - oof_position_inset.sum_axes(),
                offset: Point {
                    x: oof_position_inset.left,
                    y: oof_position_inset.top,
                },
            }),
        }
    }
}

#[inline(always)]
fn f32_max(a: f32, b: f32) -> f32 {
    a.max(b)
}

/// pyro: whether bidi reordering may have changed the order of `line`'s items (it has right-to-left
/// runs or boxes, or the layout is right-to-left).
fn line_is_reordered(line: &parley::Line<'_, crate::node::TextBrush>) -> bool {
    line.items().any(|item| match item {
        parley::layout::PositionedLayoutItem::GlyphRun(run) => run.run().is_rtl(),
        _ => false,
    })
}

/// pyro: the text index of the logically first in-flow content on `line` (a glyph run with an
/// advance, or an atomic inline box).
fn first_in_flow_index(line: &parley::Line<'_, crate::node::TextBrush>, layout: &parley::Layout<crate::node::TextBrush>) -> Option<usize> {
    line.items()
        .filter_map(|item| match item {
            parley::layout::PositionedLayoutItem::GlyphRun(run) if run.advance() > 0.0 => {
                Some(run.run().text_range().start)
            }
            parley::layout::PositionedLayoutItem::InlineBox(ibox)
                if ibox.kind == parley::InlineBoxKind::InFlow || ibox.kind.is_span_edge() =>
            {
                layout
                    .inline_boxes()
                    .find(|candidate| candidate.id == ibox.id && candidate.kind == ibox.kind)
                    .map(|candidate| candidate.index)
            }
            _ => None,
        })
        .min()
}

/// pyro: the padding box of the inline box (not atomic) `span` in the lines of `text_layout`, as
/// the containing block of the out-of-flow boxes in it (CSS 2.1 § 10.1 4.1): from the top and
/// left padding edges of its first fragment to the bottom and right padding edges of its last
/// (right and left where it is right-to-left), `(x, y, width, height)` in CSS px from the lines'
/// origin. A fragment is what the span holds on a line: text, atomic boxes, its own edges
/// without their margin and border, and the places of out-of-flow boxes; its block extent is the
/// span's content area and block-axis padding, or nothing on a line without content (a span
/// holding only the out-of-flow box is at the line's top). `None` when it is on no line.
fn span_padding_box(
    nodes: &crate::NodeTree,
    text_layout: &crate::node::TextLayout,
    span: NodeId,
    scale: f32,
) -> Option<(f32, f32, f32, f32)> {
    use parley::InlineBoxKind;
    use parley::layout::PositionedLayoutItem;
    use style::values::computed::{Length, LengthPercentage, Margin};
    use style::values::generics::length::GenericMargin;

    let layout = &text_layout.layout;
    let styles = layout.styles();
    // The style the span made, when the content of style `index` is in the span.
    let span_style = |mut index: u16| -> Option<u16> {
        let mut found = None;
        loop {
            let style = styles.get(usize::from(index))?;
            if style.brush.id == span {
                found = Some(index);
            } else if found.is_some() {
                break;
            }
            if index == 0 {
                break;
            }
            index = layout.style_parent(index);
        }
        found
    };
    let rtl_of = |style: &style::properties::ComputedValues| {
        style.clone_direction() == style::computed_values::direction::T::Rtl
    };
    let style = nodes[span].primary_styles()?;
    let length = |v: &LengthPercentage| v.resolve(Length::new(0.0)).px() * scale;
    let margin = |v: &Margin| match v {
        GenericMargin::LengthPercentage(v) => length(v),
        _ => 0.0,
    };
    let (b, p, m) = (style.get_border(), style.get_padding(), style.get_margin());
    let border = |width: &style::values::computed::BorderSideWidth, style: style::values::computed::BorderStyle| {
        if style.none_or_hidden() { 0.0 } else { width.0.to_f32_px() * scale }
    };
    // pyro: in a vertical writing mode a span edge is its margin only (`span_edge_widths_in`).
    let (outer_left, outer_right) = if style.writing_mode.is_vertical() {
        let (start, end) = crate::layout::inline::span_edge_margins(&style, 0.0);
        if rtl_of(&style) { (end * scale, start * scale) } else { (start * scale, end * scale) }
    } else {
        (
            margin(&m.margin_left) + border(&b.border_left_width, b.border_left_style),
            margin(&m.margin_right) + border(&b.border_right_width, b.border_right_style),
        )
    };
    let (padding_top, padding_bottom) = (length(&p.padding_top.0), length(&p.padding_bottom.0));
    let rtl = rtl_of(&style);
    drop(style);

    // (x0, x1, top, bottom) of the first and the last fragment.
    let mut first: Option<(f32, f32, f32, f32)> = None;
    let mut last = None;
    for line in layout.lines() {
        let mut fragment: Option<(f32, f32, u16)> = None;
        let mut line_has_content = false;
        for item in line.items() {
            let (style_index, x0, x1) = match &item {
                PositionedLayoutItem::GlyphRun(run) => {
                    line_has_content |= run.advance() > 0.0;
                    (run.style_index(), run.offset(), run.offset() + run.advance())
                }
                PositionedLayoutItem::InlineBox(ibox) => match ibox.kind {
                    InlineBoxKind::InFlow => {
                        line_has_content = true;
                        (ibox.style_index, ibox.x, ibox.x + ibox.width)
                    }
                    InlineBoxKind::SpanStart | InlineBoxKind::SpanEnd => {
                        line_has_content = true;
                        let (mut x0, mut x1) = (ibox.x, ibox.x + ibox.width);
                        if ibox.id == span.as_u64() {
                            if (ibox.kind == InlineBoxKind::SpanStart) != rtl {
                                x0 += outer_left;
                            } else {
                                x1 -= outer_right;
                            }
                        }
                        (ibox.style_index, x0, x1)
                    }
                    _ => (ibox.style_index, ibox.x, ibox.x),
                },
            };
            let Some(own) = span_style(style_index) else {
                continue;
            };
            fragment = Some(match fragment {
                Some((left, right, own)) => (left.min(x0), right.max(x1), own),
                None => (x0, x1, own),
            });
        }
        if let Some((x0, mut x1, own)) = fragment {
            // pyro: the collapsible white space hanging past the end of a left-to-right line is in
            // no box (`LineMetrics::collapsed_advance`): a right-to-left span whose run ends the
            // line holds it all the same, which put its edge past the line's (WPT css-position
            // `multicol/*-ltr-rtl-in-multicols`).
            let metrics = line.metrics();
            if !layout.is_rtl() && metrics.collapsed_advance > 0.0 {
                let content_end = metrics.offset + metrics.advance - metrics.collapsed_advance;
                if x1 > content_end && x1 - content_end <= metrics.collapsed_advance + 0.01 {
                    x1 = content_end.max(x0);
                }
            }
            let (top, bottom) = if line_has_content {
                let (top, bottom) = line.span_box_area(own);
                (top - padding_top, bottom + padding_bottom)
            } else {
                let top = line.metrics().block_min_coord;
                (top, top)
            };
            first.get_or_insert((x0, x1, top, bottom));
            last = Some((x0, x1, top, bottom));
        }
    }
    let (first, last) = (first?, last?);
    // pyro: the start edge of the first fragment and the end edge of the last are those of the
    // lines' direction, the block container's, not the span's own (Blink: an `rtl` span in an
    // `ltr` line contains from the left of its first fragment to the right of its last; WPT
    // css-position `multicol/*-ltr-rtl-in-multicols`, `*-rtl-ltr-*`).
    let (left, right) = if layout.is_rtl() { (last.0, first.1) } else { (first.0, last.1) };
    let (top, bottom) = (first.2, last.3);
    Some((left / scale, top / scale, (right - left).max(0.0) / scale, (bottom - top).max(0.0) / scale))
}

impl LayoutPassState<'_> {
    /// pyro: which out-of-flow positions the split inline `span` is a containing block for
    /// (positioned inlines for `absolute`; inlines with `filter`/`transform`/etc. for both
    /// `absolute` and `fixed`; `split_inline_containing_block`, in the logical axes layout runs
    /// in, so vertical writing modes too).
    pub(crate) fn split_inline_claims(&self, span: NodeId) -> taffy::ContainingBlockClaims {
        self.nodes[span]
            .primary_styles()
            .map_or(taffy::ContainingBlockClaims::NONE, |style| {
                stylo_taffy::convert::inline_containing_block_claims(&style)
            })
    }

    /// pyro: whether a layout child of `parent` is a split inline that is a containing block
    /// ([`Self::split_inline_claims`]).
    pub(crate) fn has_positioned_split_inline_child(&self, parent: NodeId) -> bool {
        self.nodes[parent].layout_children.borrow().as_ref().is_some_and(|children| {
            children.iter().any(|&child| {
                if !self.nodes[child].is_split_inline() {
                    return false;
                }
                let claims = self.split_inline_claims(child);
                claims.absolute || claims.fixed
            })
        })
    }

    /// pyro: the split inline that is the containing block of the out-of-flow box `box_id`
    /// (`position`), when it is a layout child of `parent`: the box's nearest containing-block
    /// ancestor for `position`.
    pub(crate) fn split_inline_holding(
        &self,
        parent: NodeId,
        box_id: NodeId,
        position: taffy::Position,
    ) -> Option<NodeId> {
        self.doc.split_inline_holding(parent, box_id, position)
    }
}

impl crate::BaseDocument {
    /// pyro: the split inline child of `parent` that holds the out-of-flow box `box_id`.
    pub(crate) fn split_inline_holding(
        &self,
        parent: NodeId,
        box_id: NodeId,
        position: taffy::Position,
    ) -> Option<NodeId> {
        split_inline_holding_in(&self.nodes, parent, box_id, position)
    }
}

pub(crate) fn split_inline_holding_in(
    nodes: &crate::NodeTree,
    parent: NodeId,
    box_id: NodeId,
    position: taffy::Position,
) -> Option<NodeId> {
    let mut current = nodes[box_id].parent;
    while let Some(id) = current {
        if id == parent {
            return None;
        }
        let node = &nodes[id];
        if let Some(style) = node.primary_styles() {
            let claims = if node.is_split_inline() {
                stylo_taffy::convert::inline_containing_block_claims(&style)
            } else {
                stylo_taffy::convert::containing_block_claims(&style)
            };
            if claims.for_position(position) {
                return (node.is_split_inline() && node.layout_parent.get() == Some(parent)).then_some(id);
            }
        }
        current = node.parent;
    }
    None
}

impl LayoutPassState<'_> {
    /// pyro: the containing block of the absolutely positioned boxes in the split inline `span`
    /// (a positioned inline box split around block-level content), a layout child of `parent`: the
    /// bounding box of the padding boxes of its first and last fragments (CSS 2.1 § 10.1 4.1), its
    /// head at the end of the anonymous block before its box and its tail at the start of the one
    /// after, moved by its relative offset; as `(size, offset)` from `parent`'s border box. A piece
    /// with no fragment there (an empty head or tail) is a point: the end of the last line before,
    /// the start of the first line after, or the top or the bottom of its box without such a line
    /// (as Chromium places an empty fragment; WPT `position-absolute-in-inline-003`,
    /// `position-absolute-dynamic-relayout-*`).
    pub(crate) fn split_inline_containing_block(
        &self,
        parent: NodeId,
        span: NodeId,
    ) -> Option<(taffy::Size<f32>, taffy::Point<f32>)> {
        let scale = self.viewport.scale();
        let children = self.nodes[parent].layout_children.borrow();
        let children = children.as_ref()?;
        let at = children.iter().position(|&child| child == span)?;
        let style = self.nodes[span].primary_styles()?;
        let rtl = style.clone_direction() == style::computed_values::direction::T::Rtl;
        let parent_layout = self.nodes[parent].unrounded_layout();
        let cb_size = taffy::Size {
            width: parent_layout.size.width - parent_layout.border.left - parent_layout.border.right
                - parent_layout.padding.left - parent_layout.padding.right,
            height: parent_layout.size.height - parent_layout.border.top - parent_layout.border.bottom
                - parent_layout.padding.top - parent_layout.padding.bottom,
        };
        let parent_wm = self.nodes[parent].layout_data().writing_mode;
        let parent_rtl = self.nodes[parent]
            .primary_styles()
            .is_some_and(|style| style.clone_direction() == style::computed_values::direction::T::Rtl);
        let relative = if style.clone_position() == style::computed_values::position::T::Relative {
            crate::layout::inline::relative::relative_offset_in_wm(&style, cb_size, parent_wm, parent_rtl)
        } else {
            taffy::Point::ZERO
        };
        drop(style);
        // The box laid out for the span's block-level content, without its relative offset.
        let own = self.nodes[span].unrounded_layout();
        let own_x = own.location.x - relative.x;
        let own_y = own.location.y - relative.y;
        // (x0, y0, x1, y1) of a piece, from the parent's border box.
        // (An anonymous block next to the box holds the head or the tail; when the span starts or
        // ends with a block-level box, its empty fragment is on that block's line all the same.)
        // (The flag says whether the piece is a fragment of the span, not a point.)
        let piece = |anonymous: NodeId, last: bool| -> Option<(f32, f32, f32, f32, bool)> {
            let node = &self.nodes[anonymous];
            if !node.is_anonymous() {
                return None;
            }
            let text_layout = node.data.downcast_element()?.inline_layout_data.as_deref()?;
            let location = node.unrounded_layout().location;
            let origin = (location.x, location.y + text_layout.line_box_top);
            if let Some((x, y, width, height)) = span_padding_box(&self.nodes, text_layout, span, scale) {
                return Some((origin.0 + x, origin.1 + y, origin.0 + x + width, origin.1 + y + height, true));
            }
            let line = if last { text_layout.layout.lines().last() } else { text_layout.layout.lines().next() };
            let metrics = *line?.metrics();
            let start = metrics.offset / scale;
            let end = (metrics.offset + metrics.advance - metrics.collapsed_advance) / scale;
            // The end of the last line (in the line's direction), the start of the first.
            let x = if last != rtl { end } else { start };
            let (top, bottom) = (metrics.block_min_coord / scale, metrics.block_max_coord / scale);
            Some((origin.0 + x, origin.1 + top, origin.0 + x, origin.1 + bottom, false))
        };
        let empty_x = if parent_rtl { own_x + own.size.width } else { own_x };
        let head = at
            .checked_sub(1)
            .and_then(|before| piece(children[before], true))
            .unwrap_or((empty_x, own_y, empty_x, own_y, false));
        let tail = children
            .get(at + 1)
            .and_then(|&after| piece(after, false))
            .unwrap_or((empty_x, own_y + own.size.height, empty_x, own_y + own.size.height, false));
        // The start edge and the top of the first fragment, the end edge and the bottom of the last
        // (CSS 2.1 § 10.1 4.1: left/top of the first box, right/bottom of the last, in `ltr`); the
        // tail's line can start left of the head's (WPT `position-absolute-in-inline-007b`).
        // An empty piece (a point) gives no inline edge when the other piece is a fragment: a span
        // that ends (starts) with its block-level box spans its head (tail) alone (Chromium; WPT
        // `abspos-in-block-in-inline-in-relpos-inline-002`).
        let (first, last) = match (head.4, tail.4) {
            (true, false) => (head, head),
            (false, true) => (tail, tail),
            _ => (head, tail),
        };
        let (x0, x1) = if rtl { (last.0, first.2) } else { (first.0, last.2) };
        let (y0, y1) = (head.1, tail.3);
        let x1 = x1.max(x0);
        Some((
            taffy::Size { width: (x1 - x0).max(0.0), height: (y1 - y0).max(0.0) },
            taffy::Point { x: x0 + relative.x, y: y0 + relative.y },
        ))
    }
}

#[inline]
fn inline_break_content_key(
    nodes: &crate::NodeTree,
    node_id: NodeId,
    inline_layout: &crate::node::TextLayout,
    resolved_text_indent: f32,
    has_initial_letter: bool,
) -> (u64, rustc_hash::FxHasher) {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    resolved_text_indent.to_bits().hash(&mut h);
    inline_layout.first_line_layout.hash(&mut h);
    has_initial_letter.hash(&mut h);
    for ibox in inline_layout.layout.inline_boxes() {
        (ibox.id, ibox.width.to_bits(), ibox.height.to_bits(), ibox.baseline.map(f32::to_bits)).hash(&mut h);
    }
    // pyro: and `text-fit`.
    if let Some(fit) = nodes[node_id].primary_styles().and_then(|s| stylo_to_parley::text_fit(&s)) {
        (fit.kind as u8, fit.target as u8, fit.limit.map(f32::to_bits)).hash(&mut h);
    }
    (h.finish(), h)
}

/// pyro: pre-compute `content_widths(0.0)` and unwrapped line breaks (`max_advance = INFINITY`)
/// on rayon worker threads during `resolve_deferred_tasks`. Short, simple inline roots (table
/// cells, badges, labels) that fit on a single line without wrapping will then hit BOTH the
/// `content_widths` cache during Taffy intrinsic sizing AND `nowrap_reuse` during Taffy row/block
/// sizing, moving `BreakLines` off the single-threaded layout critical path onto all CPU cores.
pub(crate) fn prebreak_unwrapped_inline_layout(
    nodes: &crate::NodeTree,
    node_id: NodeId,
    inline_layout: &mut crate::node::TextLayout,
) {
    if inline_layout.first_line_layout
        || inline_layout.first_letter.is_some()
        || inline_layout.has_no_text()
        || inline_layout.text.len() > 256
        || !inline_layout.layout.inline_boxes().all(|b| b.kind.is_span_edge())
    {
        return;
    }
    let Some(styles) = nodes[node_id].primary_styles() else {
        return;
    };
    if styles.writing_mode.is_vertical() {
        return;
    }
    let inherited_text = styles.get_inherited_text();
    let text_indent = &inherited_text.text_indent;
    if text_indent.hanging
        || text_indent.each_line
        || text_indent.length.to_length().map_or(true, |l| l.px() != 0.0)
    {
        return;
    }
    if !inherited_text.hanging_punctuation.is_empty() {
        return;
    }
    if stylo_to_parley::text_fit(&styles).is_some() {
        return;
    }
    if styles.slow_clone_text_wrap_style() == style::values::computed::TextWrapStyle::Balance {
        return;
    }
    if styles.slow_clone_line_clamp().max_lines.lines_value().is_some() {
        return;
    }
    drop(styles);

    // 1. Pre-populate `content_widths` cache in parallel (used by Taffy/table column sizing).
    let _ = inline_layout.content_widths(0.0);

    // 2. Break at infinite max_advance so single-line cells hit `nowrap_reuse` on the main thread.
    inline_layout.layout.break_all_lines(None);
    if inline_layout
        .layout
        .lines()
        .all(|l| matches!(l.break_reason(), BreakReason::None | BreakReason::Explicit))
    {
        let req = inline_layout
            .layout
            .lines()
            .map(|l| {
                let m = l.metrics();
                (m.indent + m.advance).max(0.0)
            })
            .fold(0.0f32, f32::max);
        let (content_key, _) = inline_break_content_key(nodes, node_id, inline_layout, 0.0, false);
        inline_layout.last_break = None;
        inline_layout.last_break_nowrap = Some((content_key, req));
    }
}
