//! pyro: the legacy line clamp (`-webkit-line-clamp` on a `display: -webkit-box` box with
//! `-webkit-box-orient: vertical`; Stylo's `WEBKIT_LINE_CLAMP_APPLIES`), as Blink lays it out.
//!
//! The box is a block container (Stylo computes its display to `flow-root`). Its lines are the
//! line boxes of its block formatting context, in tree order: its own, and those of its in-flow
//! block descendants that establish no formatting context of their own. When there are more
//! than the clamp's count, the box with an auto height ends at the bottom of the line that
//! count names, that line ends with "…" (in the style of the block that holds it), and the
//! lines after it in the same block are not painted. Lines in later blocks are left to the
//! box's `overflow`, which the pages that clamp set.
//!
//! The clamp is found after the box's own layout ([`LayoutPassState::clamp_lines`]): the line
//! boxes and block positions it reads are the ones that layout made. A measuring run of the
//! box therefore runs as a full layout.

use taffy::{LayoutInput, LayoutOutput, ResolveOrZero as _, MaybeResolve as _, MaybeMath as _};

use super::{LayoutPassState, resolve_calc_value};
use crate::node::{LineClamp, NodeFlags};
use crate::NodeId;
use markup5ever::local_name;

/// pyro: how a box clamps its lines ([`LayoutPassState::line_clamp_of`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClampSpec {
    /// The most lines it keeps (`u32::MAX`: no count).
    pub(crate) lines: u32,
    /// `line-clamp: auto`: no more lines than fit in its block size.
    pub(crate) auto: bool,
}

impl LayoutPassState<'_> {
    /// How `node_id` clamps its lines (the legacy line clamp, or `line-clamp`), if it does.
    pub(crate) fn line_clamp_of(&self, node_id: NodeId) -> Option<ClampSpec> {
        use style::computed_value_flags::ComputedValueFlags;
        let style = self.nodes[node_id].primary_styles()?;
        let box_style = style.get_box();
        let clamp = &box_style.line_clamp;
        // pyro: and `line-clamp` (CSS Overflow 4, not the legacy shorthand) on a block container,
        // laid out the same way (WPT css-inline `text-box-trim-line-clamp-*`).
        let is_standard_container = || {
            use style::values::specified::box_::{DisplayInside, DisplayOutside};
            let display = box_style.display;
            // (An inline-block is a block container too: WPT css-overflow `line-clamp-015`.)
            (display.outside() == DisplayOutside::Block
                && matches!(display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
                || display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::FlowRoot)
                // (Not a multi-column container, nor a fieldset: WPT css-overflow `line-clamp-039`,
                // `line-clamp-form-fieldset-001`.)
                && !super::multicol::is_multicol_style(&style)
                && self.nodes[node_id]
                    .data
                    .downcast_element()
                    .is_none_or(|el| el.name.local != local_name!("fieldset"))
        };
        let standard = !clamp.webkit_legacy && is_standard_container();
        if !standard && !style.flags.contains(ComputedValueFlags::WEBKIT_LINE_CLAMP_APPLIES) {
            return None;
        }
        // pyro: `line-clamp: auto` (and `<integer> auto`) clamps where the lines would overflow
        // the box's block size (CSS Overflow 4 § 5.2 `max-lines`; WPT css-overflow
        // `line-clamp-auto-*`).
        let auto = standard && matches!(clamp.max_lines.kw, style::values::generics::box_::MaxLinesKeyword::Auto);
        let lines = match clamp.max_lines.lines.clone().into_rust() {
            Some(lines) => u32::try_from(lines.0).ok().filter(|&lines| lines > 0)?,
            None if auto => u32::MAX,
            None => {
                // pyro: `continue: collapse | discard` on a block container clamps at its block size
                // (and optional `max-lines` count).
                if standard
                    && matches!(
                        box_style.continue_,
                        style::values::computed::Continue::Collapse | style::values::computed::Continue::Discard
                    )
                {
                    let max_lines = match &box_style.max_lines {
                        style::values::computed::MaxLinesProp::Lines(lines) => {
                            u32::try_from(lines.0).ok().filter(|&lines| lines > 0)?
                        }
                        style::values::computed::MaxLinesProp::None => u32::MAX,
                    };
                    return Some(ClampSpec { lines: max_lines, auto: true });
                }
                return None;
            }
        };
        Some(ClampSpec { lines, auto })
    }

    /// Clamps the lines of `root` (laid out to `output` from `inputs`) to `max_lines`: marks the
    /// line it ends at and ends an auto-height box there.
    pub(crate) fn clamp_lines(&mut self, root: NodeId, spec: ClampSpec, inputs: LayoutInput, output: &mut LayoutOutput) {
        let style = self.nodes[root].layout_style();
        use taffy::CoreStyle as _;
        let padding = style.padding().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let border = style.border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let min = style.min_size().height.maybe_resolve(inputs.parent_size.height, resolve_calc_value);
        let max = style.max_size().height.maybe_resolve(inputs.parent_size.height, resolve_calc_value);
        let height = style.size().height.maybe_resolve(inputs.parent_size.height, resolve_calc_value);
        let inset = padding.top + border.top + padding.bottom + border.bottom;
        let box_sizing_inset = if style.box_sizing() == taffy::BoxSizing::ContentBox { inset } else { 0.0 };
        let (min, max) = (min.map(|v| v + box_sizing_inset), max.map(|v| v + box_sizing_inset));
        let auto_height = inputs.known_dimensions.height.is_none() && style.size().height.is_auto();
        drop(style);
        // `auto`: the lines end where the content box does, at the box's block size (its height,
        // else its maximum height), from the top of its border box.
        let limit = spec
            .auto
            // (A `min-height` above the `max-height` wins: WPT css-overflow `line-clamp-auto-014`.)
            // (The used height: the authored one within `min-height` and `max-height`.)
            .then(|| {
                inputs
                    .known_dimensions
                    .height
                    .or(height.map(|h| (h + box_sizing_inset).maybe_clamp(min, max)))
                    .or(max.map(|max| min.map_or(max, |min| min.max(max))))
            })
            .flatten()
            .map(|block_size| block_size - padding.bottom - border.bottom);
        let content_top = padding.top + border.top;
        let root_width = output.size.width - padding.left - padding.right - border.left - border.right;
        let mut found = self.find_clamp_line(root, spec.lines, limit, padding.bottom, content_top, root_width);
        if spec.auto {
            let ellipsis_text = self.clamp_ellipsis_text(root);
            for _ in 0..4 {
                let candidates = self.balanced_inline_roots_in_bfc(root, found.map(|(_, b)| b));
                if candidates.is_empty() {
                    break;
                }
                let mut changed = false;
                for block in candidates {
                    let (kept_lines, has_following) = self.nodes[block]
                        .data
                        .downcast_element()
                        .and_then(|el| el.inline_layout_data.as_deref())
                        .and_then(|t| t.clamp.as_ref().map(|c| (Some(c.lines as usize), true)))
                        .unwrap_or((None, false));
                    let block_width = if block == root {
                        root_width
                    } else {
                        self.nodes[block].unrounded_layout().content_box_width()
                    };
                    if self.rebalance_for_auto_clamp(root, block, block_width, kept_lines, has_following, &ellipsis_text) {
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
                found = self.find_clamp_line(root, spec.lines, limit, padding.bottom, content_top, root_width);
            }
        }
        self.nodes[root].flags.set(NodeFlags::CLAMPS_LINES, found.is_some());
        let Some((bottom, block)) = found else { return };
        // pyro: the blocks the clamp line is in end after it (CSS Overflow 4 § 5.4: the content
        // after the clamp point is discarded), their own bottom padding and border below it, and
        // what follows them is not painted (WPT css-overflow `line-clamp-012`,
        // `line-clamp-auto-020`).
        // pyro: the last baseline is the clamp line's, the last line kept (an inline-block sits on
        // it: WPT css-overflow `line-clamp-015`).
        let clamp_baseline = {
            let scale = self.doc.viewport.scale();
            let mut top = 0.0f32;
            let mut at = block;
            while at != root {
                top += self.nodes[at].unrounded_layout().location.y;
                match self.nodes[at].layout_parent.get() {
                    Some(parent) => at = parent,
                    None => break,
                }
            }
            let wm = self.nodes[block].writing_mode();
            self.nodes[block].data.downcast_element().and_then(|el| el.inline_layout_data.as_deref()).and_then(|text| {
                let kept = text.clamp.as_ref()?.lines as usize;
                let line = text.layout.get(kept.checked_sub(1)?)?;
                let m = line.metrics();
                let sideways_inverted = wm.is_vertical() && wm.is_sideways() && wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED);
                let baseline = if sideways_inverted { m.block_min_coord + m.block_max_coord - m.baseline } else { m.baseline };
                // pyro: and in a vertical mode with a central dominant baseline (text not sideways), the kept
                // line's central one, as `compute_inline_layout` exports the last line's (WPT css-flexbox
                // `flex-align-baseline-line-clamp-002`, `-003`).
                let dominant = (wm.is_vertical() && !wm.is_sideways()).then(|| {
                    let ascent = ((m.baseline - m.content_block_min_coord) / scale).round();
                    let descent = ((m.content_block_max_coord - m.baseline) / scale).round();
                    let central = m.content_block_min_coord / scale + (ascent + descent) / 2.0;
                    let central = if wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED) {
                        (m.block_min_coord + m.block_max_coord) / scale - central
                    } else {
                        central
                    };
                    top + text.line_box_top + central
                });
                Some((top + text.line_box_top + baseline / scale, dominant))
            })
        };
        if let Some((baseline, dominant)) = clamp_baseline {
            output.baselines.last = Some(baseline);
            output.baselines.inline_last = Some(baseline);
            if output.baselines.dominant_last.is_some() {
                output.baselines.dominant_last = dominant.or(output.baselines.dominant_last);
            }
        }
        let bottom = self.end_blocks_at_clamp(root, block, bottom);
        // pyro: what was discarded adds no scrollable overflow: the content ends at the clamp
        // point (and its bottom padding).
        let overflow = output.scrollable_overflow_rect;
        if !overflow.is_reversed().y {
            // (From the top of the padding box.)
            let mut rect = overflow.rect();
            rect.bottom = rect.bottom.min((bottom - border.top + padding.bottom).max(0.0));
            output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(rect, overflow.is_reversed());
        }
        if !auto_height {
            return;
        }
        let height = (bottom + padding.bottom + border.bottom).maybe_clamp(min, max).max(inset);
        output.size.height = height;
    }

    /// Walks `root`'s block formatting context in tree order and collects all inline-root boxes up
    /// to `stop` (`None`: all) that want `text-wrap: balance`.
    fn balanced_inline_roots_in_bfc(&self, root: NodeId, stop: Option<NodeId>) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if self.nodes[id].flags.is_inline_root() {
                let balanced = self.nodes[id].primary_styles().is_some_and(|s| {
                    s.slow_clone_text_wrap_style() == style::values::computed::TextWrapStyle::Balance
                });
                if balanced {
                    out.push(id);
                }
                if stop == Some(id) {
                    break;
                }
                continue;
            }
            if stop == Some(id) {
                break;
            }
            let children = self.nodes[id].layout_children.borrow();
            let Some(children) = children.as_ref() else { continue };
            let first = stack.len();
            for &child_id in children.iter() {
                let child = &self.nodes[child_id];
                let anonymous = matches!(child.data, crate::node::NodeData::AnonymousBlock(_));
                let in_context = anonymous
                    || child.is_element()
                        && child.taffy_display() == taffy::Display::Block
                        && child.data.downcast_element().is_some_and(|el| el.name.local != local_name!("fieldset"))
                        && self.line_clamp_of(child_id).is_none()
                        && child.primary_styles().is_some_and(|style| {
                            use style::values::computed::Overflow;
                            let box_style = style.get_box();
                            box_style.display.inside() != style::values::specified::box_::DisplayInside::FlowRoot
                                && !box_style.float.is_floating()
                                && !crate::node::style_is_out_of_flow(&style)
                                && matches!(box_style.overflow_x, Overflow::Visible | Overflow::Clip)
                                && matches!(box_style.overflow_y, Overflow::Visible | Overflow::Clip)
                        });
                if in_context {
                    stack.push(child_id);
                }
            }
            stack[first..].reverse();
        }
        out
    }

    /// Forgets the clamp a box that no longer clamps its lines left on them.
    pub(crate) fn unclamp_lines(&mut self, root: NodeId) {
        self.find_clamp_line(root, u32::MAX, None, 0.0, 0.0, 0.0);
        self.nodes[root].flags.remove(NodeFlags::CLAMPS_LINES);
    }

    /// Walks the line boxes of `root`'s block formatting context in tree order and marks the
    /// one `max_lines` names as the clamp line when more lines follow it (every other block
    /// loses its mark). Returns that line's bottom from the top of `root`'s border box.
    /// pyro: with `limit` (`line-clamp: auto`), no line whose bottom is past it stays: the clamp
    /// line is then the last one above it (or none, the box keeping no line: its content ends at
    /// `content_top`).
    fn find_clamp_line(
        &mut self,
        root: NodeId,
        max_lines: u32,
        limit: Option<f32>,
        padding_bottom: f32,
        content_top: f32,
        root_width: f32,
    ) -> Option<(f32, NodeId)> {
        let scale = self.doc.viewport.scale();
        // pyro: the clamp line is the box's last formatted line: `text-box-trim: trim-end` trims
        // its block-end side (WPT css-inline `text-box-trim-line-clamp-*`).
        let trims_end = self.nodes[root].primary_styles().is_some_and(|style| {
            style.slow_clone_text_box_trim().contains(style::values::computed::TextBoxTrim::TRIM_END)
        });
        // pyro: the standard `line-clamp` discards what follows the clamp line (`continue:
        // discard`): later blocks' lines are not painted either.
        let discards = self.nodes[root].primary_styles().is_some_and(|style| !style.get_box().line_clamp.webkit_legacy);
        // pyro: and its `block-ellipsis` (the legacy clamp's is always "…").
        let ellipsis_text = self.clamp_ellipsis_text(root);
        let mut discarded: Vec<NodeId> = Vec::new();
        let mut count = 0u32;
        // The clamp point: after `kept` lines of an inline root (`ClampPoint::Lines`), or after a
        // block-level box whose lines are not the root's (`ClampPoint::Box`), and its bottom.
        let mut clamp_line: Option<ClampPoint> = None;
        let mut clamped = false;
        // Whether the clamp line is laid out again (`LineClamp::relaid`).
        let mut relaid_line = false;
        // The last clamp point before the one at hand: after the last line of a block whose lines
        // all stay, or after a box of its own (WPT css-overflow `line-clamp-auto-034`, `-039`).
        let mut last_lines: Option<ClampPoint> = None;
        // Blocks to visit (last first) with their top from the root's border box. (`whole`: a
        // block-level box whose lines are not the root's, a clamp point after it.) What must fit
        // under the limit for a clamp point is where the root's content would end with it: the
        // blocks around the point closed after it (`clamp_point_end`: their bottom padding,
        // border and collapsing margins, their own `height`, `min-height`, `max-height`; WPT
        // css-overflow `line-clamp-auto-029`, `-035`, `-040`, `-042`..`-044`).
        let mut stack: Vec<(NodeId, f32, bool)> = vec![(root, 0.0, false)];
        while let Some((id, top, whole)) = stack.pop() {
            if whole {
                let layout = *self.nodes[id].unrounded_layout();
                let bottom = top + layout.size.height;
                let point = ClampPoint::Box(id, bottom);
                if clamp_line.is_none() {
                    // (A box whose margins collapse through it adds nothing past where it is: they
                    // collapse with the margin before it, counted already: WPT css-overflow
                    // `line-clamp-auto-032`.)
                    let self_collapsing = layout.size.height == 0.0
                        && layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom == 0.0;
                    let margin = if self_collapsing { 0.0 } else { layout.margin.bottom };
                    let end = match self.nodes[id].layout_parent.get() {
                        Some(parent) if parent != root => self.clamp_point_end(root, parent, bottom, margin),
                        _ => bottom + margin,
                    };
                    if limit.is_some_and(|limit| end > limit + 0.01) {
                        clamp_line = Some(last_lines.unwrap_or(ClampPoint::Lines(id, 0, content_top)));
                        clamped = true;
                    } else {
                        last_lines = Some(point);
                    }
                } else if layout.size.height > 0.0 {
                    clamped = true;
                }
                continue;
            }
            if self.nodes[id].flags.is_inline_root() {
                // (What an earlier clamp hid in it shows again unless this one hides it.)
                let all: Vec<NodeId> = self.nodes[id].layout_children.borrow().iter().flatten().copied().collect();
                for child_id in all {
                    self.nodes[child_id].flags.remove(NodeFlags::HIDDEN_BY_CLAMP);
                }
                let node = &mut self.nodes[id];
                let Some(text_layout) = node.data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut())
                else {
                    continue;
                };
                text_layout.clamp = None;
                let lines = text_layout.counted_lines;
                let root_style = trims_end.then(|| node.primary_styles()).flatten();
                let text_layout = node.data.downcast_element().and_then(|el| el.inline_layout_data.as_ref()).unwrap();
                // The bottom of line `index` from the top of the root's border box.
                let line_bottom = |index: u32| {
                    top + text_layout.line_box_top
                        + text_layout.layout.get(index as usize).map_or(0.0, |line| {
                            let trim = root_style
                                .as_deref()
                                .map_or(0.0, |style| super::text_box::fragment_line_trim(&line, style, false));
                            (line.metrics().block_max_coord - trim) / scale
                        })
                };
                let bottoms: Vec<f32> = (0..lines).map(|index| line_bottom(index)).collect();
                let ann_under: Vec<f32> = (0..lines)
                    .map(|index| {
                        text_layout.layout.get(index as usize).map_or(0.0, |line| line.metrics().annotation_overflow[1] / scale)
                    })
                    .collect();
                let _ = line_bottom;
                drop(root_style);
                // pyro: the bottom each line would have as the clamp line laid out again with root
                // text alone beside the ellipsis (`LineClamp::relaid`), if it would be.
                let relaid: Vec<Option<f32>> = if clamp_line.is_none() && lines > 0 && !ellipsis_text.is_empty() {
                    // (The root's layout is not stored yet: its width from the caller.)
                    let width = if id == root { root_width } else { self.nodes[id].unrounded_layout().content_box_width() };
                    self.relaid_clamp_line_bottoms(id, top, &ellipsis_text, lines, width)
                } else {
                    vec![None; lines as usize]
                };
                if clamp_line.is_none() && lines > 0 {
                    // The lines of this block that stay: no more than the count leaves, and none
                    // that ends past the limit.
                    let mut kept = (max_lines - count).min(lines);
                    if let Some(limit) = limit {
                        let end_of = |this: &Self, bottom: f32| if id == root { bottom } else { this.clamp_point_end(root, id, bottom, 0.0) };
                        let last_fit = (0..kept).rfind(|&index| {
                            let i = index as usize;
                            let end = end_of(self, bottoms[i]);
                            // (Under-line annotations such as ruby `<rt>` may overflow into the
                            // root's bottom padding: WPT css-overflow `line-clamp-auto-with-ruby-005`.)
                            let ann = ann_under[i].min(padding_bottom);
                            end - ann <= limit + 0.01
                                || relaid[i].is_some_and(|b| end_of(self, b) <= limit + 0.01)
                        });
                        kept = last_fit.map_or(0, |index| index + 1);
                    }
                    if kept == 0 {
                        // The clamp point is before this block's first line: after the last line
                        // of an earlier block, or before any line.
                        clamp_line = Some(last_lines.unwrap_or(ClampPoint::Lines(id, 0, content_top)));
                        clamped = true;
                        if discards || last_lines.is_some() {
                            discarded.push(id);
                        }
                    } else if kept < lines || count + lines >= max_lines {
                        clamped = lines > kept;
                        let index = kept as usize - 1;
                        let bottom = match relaid[index] {
                            Some(relaid) if clamped => {
                                relaid_line = true;
                                relaid
                            }
                            _ => bottoms[index],
                        };
                        clamp_line = Some(ClampPoint::Lines(id, kept, bottom));
                    } else {
                        last_lines = Some(ClampPoint::Lines(id, lines, bottoms[lines as usize - 1]));
                    }
                } else if clamp_line.is_some() && lines > 0 {
                    clamped = true;
                    if discards {
                        discarded.push(id);
                    }
                }
                count = count.saturating_add(lines);
                continue;
            }
            // (What an earlier clamp hid shows again unless this one hides it.)
            let all: Vec<NodeId> = self.nodes[id].layout_children.borrow().iter().flatten().copied().collect();
            for child_id in all {
                self.nodes[child_id].flags.remove(NodeFlags::HIDDEN_BY_CLAMP);
            }
            let children = self.nodes[id].layout_children.borrow();
            let Some(children) = children.as_ref() else { continue };
            let first = stack.len();
            for &child_id in children.iter() {
                let child = &self.nodes[child_id];
                // An anonymous block (of the box's own lines), or a block in flow and in this
                // formatting context.
                let anonymous = matches!(child.data, crate::node::NodeData::AnonymousBlock(_));
                let in_context = anonymous
                    || child.is_element()
                        && child.taffy_display() == taffy::Display::Block
                        // (A fieldset is a formatting context of its own.)
                        && child.data.downcast_element().is_some_and(|el| el.name.local != local_name!("fieldset"))
                        // (A box that clamps its own lines keeps its clamp: WPT-less, review of
                        // round 6. A standard line clamp is an independent formatting context.)
                        && self.line_clamp_of(child_id).is_none()
                        && child.primary_styles().is_some_and(|style| {
                            use style::values::computed::Overflow;
                            let box_style = style.get_box();
                            // (A flow root's lines are its own: WPT css-overflow `line-clamp-auto-034`.)
                            box_style.display.inside() != style::values::specified::box_::DisplayInside::FlowRoot
                                && !box_style.float.is_floating()
                                && !crate::node::style_is_out_of_flow(&style)
                                && matches!(box_style.overflow_x, Overflow::Visible | Overflow::Clip)
                                && matches!(box_style.overflow_y, Overflow::Visible | Overflow::Clip)
                        });
                // (An empty block is a box of its own, a clamp point after it: WPT css-overflow
                // `line-clamp-auto-039`.)
                // (Out-of-flow children leave a block empty: WPT css-overflow
                // `line-clamp-with-abspos-023`.)
                let descends = in_context
                    && (child.flags.is_inline_root()
                        || child.layout_children.borrow().as_ref().is_some_and(|c| c.iter().any(|&c| !self.nodes[c].is_out_of_flow())));
                // Any other box of the normal flow here is block-level and a clamp point after it.
                let whole = !descends
                    && !anonymous
                    && child.is_element()
                    && child.primary_styles().is_some_and(|style| {
                        !style.get_box().float.is_floating()
                            && !crate::node::style_is_out_of_flow(&style)
                            && style.get_box().display != style::values::specified::box_::Display::None
                    });
                if descends || whole {
                    let layout = child.unrounded_layout();
                    stack.push((child_id, top + layout.location.y, whole));
                }
            }
            stack[first..].reverse();
        }
        let (id, kept, bottom) = match clamp_line.filter(|_| clamped)? {
            ClampPoint::Lines(id, kept, bottom) => (id, Some(kept), bottom),
            // (No line ends at it: no ellipsis.)
            ClampPoint::Box(id, bottom) => (id, None, bottom),
        };
        let Some(kept) = kept else {
            for &other in &discarded {
                self.hide_children_below(other, f32::NEG_INFINITY);
            }
            for id in discarded {
                if let Some(text_layout) =
                    self.nodes[id].data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut())
                {
                    text_layout.clamp = Some(LineClamp { lines: 0, ellipsis: Box::default(), hyphenated_ellipsis: Box::default(), relaid: false, at_soft_wraps: discards });
                }
            }
            return Some((bottom, id));
        };
        // (The legacy `-webkit-line-clamp` too puts its ellipsis at a soft wrap opportunity, as
        // Chromium does: WPT css-overflow `line-clamp/webkit-line-clamp-035`.)
        self.set_clamp(id, kept, true, &ellipsis_text);
        if relaid_line {
            if let Some(clamp) =
                self.nodes[id].data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut()).and_then(|t| t.clamp.as_mut())
            {
                clamp.relaid = true;
            }
        }
        // pyro: the floats and atomic inlines of the clamp line's block below its clamp line,
        // and those of the blocks discarded after it, are hidden with the lines (WPT css-overflow
        // `line-clamp-with-floats-003`, `-005`).
        let block_top: f32 = {
            let mut top = 0.0;
            let mut at = id;
            while at != root {
                top += self.nodes[at].unrounded_layout().location.y;
                match self.nodes[at].layout_parent.get() {
                    Some(parent) => at = parent,
                    None => break,
                }
            }
            top
        };
        self.hide_children_below(id, bottom - block_top);
        for &other in &discarded {
            self.hide_children_below(other, f32::NEG_INFINITY);
        }
        for id in discarded {
            if let Some(text_layout) =
                self.nodes[id].data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut())
            {
                text_layout.clamp = Some(LineClamp { lines: 0, ellipsis: Box::default(), hyphenated_ellipsis: Box::default(), relaid: false, at_soft_wraps: discards });
            }
        }
        // pyro: match `inline/layout.rs` where under-ruby annotation overflow on the last kept line
        // bleeds into that block's bottom padding without expanding its height (`line-clamp-028`).
        let ruby_under = Some(kept)
            .filter(|&k| k > 0 && !relaid_line)
            .filter(|_| crate::layout::text_box::block_trim(self.doc, id).1.is_none())
            .and_then(|k| {
                let pad_b = if id == root {
                    padding_bottom
                } else {
                    self.nodes[id].unrounded_layout().padding.bottom
                };
                if pad_b <= 0.0 {
                    return None;
                }
                let scale = self.doc.viewport.scale();
                let text_layout = self.nodes[id].data.downcast_element()?.inline_layout_data.as_deref()?;
                let line = text_layout.layout.get(k as usize - 1)?;
                Some((line.metrics().annotation_overflow[1] / scale).max(0.0).min(pad_b))
            })
            .unwrap_or(0.0);
        Some((bottom - ruby_under, id))
    }

    /// pyro: ends the blocks from `block` (the one holding the clamp line, whose bottom is
    /// `bottom` from the top of `root`'s border box) up to `root` at the clamp point: an auto
    /// height ends below it by the block's bottom padding and border, and the boxes in flow after
    /// each are hidden (`NodeFlags::HIDDEN_BY_CLAMP`). Returns where the content of `root` ends.
    fn end_blocks_at_clamp(&mut self, root: NodeId, block: NodeId, bottom: f32) -> f32 {
        let mut chain = Vec::new();
        let mut id = block;
        while id != root {
            chain.push(id);
            match self.nodes[id].layout_parent.get() {
                Some(parent) => id = parent,
                None => return bottom,
            }
        }
        let top: f32 = chain.iter().map(|&id| self.nodes[id].unrounded_layout().location.y).sum();
        // The clamp point in the coordinates of the block at hand, and the margin below it that
        // collapses through the bottom of the blocks around it (CSS 2.1 § 8.3.1; WPT css-overflow
        // `line-clamp-auto-029`).
        let mut inner = bottom - top;
        let mut margin = 0.0f32;
        for (index, &id) in chain.iter().enumerate() {
            let layout = *self.nodes[id].unrounded_layout();
            let end;
            (end, margin) = self.close_block(id, inner, margin);
            if end < layout.size.height {
                self.nodes[id].update_unrounded_layout(|unrounded| unrounded.size.height = end);
            }
            let parent = chain.get(index + 1).copied().unwrap_or(root);
            self.hide_boxes_after(parent, id);
            inner = layout.location.y + end;
        }
        inner + margin
    }

    /// pyro: for each of the `lines` lines of the inline root `id` (whose border box's top is
    /// `top` from the clamp root's), its bottom (from the same top) as the clamp line laid out
    /// again, when the ellipsis would leave root text alone beside it (or nothing): its top plus
    /// the height of a line of the ellipsis, which is in the root's style (Chromium; WPT
    /// css-overflow `line-clamp/block-ellipsis-036`, `-039`, `line-clamp-auto-041`).
    fn relaid_clamp_line_bottoms(&mut self, id: NodeId, top: f32, text: &str, lines: u32, width: f32) -> Vec<Option<f32>> {
        let scale = self.doc.viewport.scale();
        let ellipsis = self.shape_ellipsis(id, text);
        let Some(ellipsis_line) = ellipsis.lines().next() else { return vec![None; lines as usize] };
        let (ellipsis_width, ellipsis_height) = (ellipsis.full_width().max(0.0), ellipsis_line.metrics().line_height);
        let width = width * scale;
        let Some(text_layout) = self.nodes[id].data.downcast_element().and_then(|el| el.inline_layout_data.as_deref()) else {
            return vec![None; lines as usize];
        };
        if text_layout.layout.is_rtl() {
            return vec![None; lines as usize];
        }
        (0..lines as usize)
            .map(|index| {
                let line = text_layout.layout.get(index)?;
                let metrics = line.metrics();
                let root_style = line.root_style();
                let width = if metrics.inline_max_coord > 0.0 { width.min(metrics.inline_max_coord) } else { width };
                let epsilon = scale / 64.0;
                // The line's atoms in visual order: (x0, x1, space, soft wrap opportunity before
                // it, root text).
                let mut atoms: Vec<(f32, f32, bool, bool, bool)> = Vec::new();
                for item in line.items() {
                    match item {
                        parley::PositionedLayoutItem::GlyphRun(run) => {
                            let root = run.style_index() == root_style;
                            let mut x = run.offset();
                            for cluster in run.run().visual_clusters() {
                                let advance = cluster.advance();
                                let space = cluster.is_space_or_nbsp() || cluster.is_hard_line_break() || advance <= 0.0;
                                atoms.push((x, x + advance, space, cluster.is_soft_wrap_opportunity(), root));
                                x += advance;
                            }
                        }
                        parley::PositionedLayoutItem::InlineBox(ibox) => {
                            if ibox.kind == parley::InlineBoxKind::InFlow {
                                atoms.push((ibox.x, ibox.x + ibox.width, false, false, false));
                            }
                        }
                    }
                }
                atoms.sort_by(|a, b| a.0.total_cmp(&b.0));
                let fits = |far: f32| far + ellipsis_width <= width + epsilon;
                let mut far = metrics.inline_min_coord + metrics.offset;
                let mut kept_end = 0usize;
                for (i, &(_, x1, space, opportunity, _)) in atoms.iter().enumerate() {
                    if i > 0 && opportunity && fits(far) {
                        kept_end = i;
                    }
                    if !space {
                        far = far.max(x1);
                    }
                }
                if fits(far) {
                    // (The whole line fits beside the ellipsis: it stays as it is.)
                    return None;
                }
                let root_only = atoms[..kept_end].iter().all(|&(_, _, space, _, root)| root || space);
                root_only.then(|| top + text_layout.line_box_top + metrics.block_min_coord / scale + ellipsis_height / scale)
            })
            .collect()
    }

    /// pyro: the ellipsis string `root`'s line clamp paints (`"…"` for legacy `-webkit-line-clamp`).
    pub(super) fn clamp_ellipsis_text(&self, root: NodeId) -> String {
        let Some(style) = self.nodes[root].primary_styles() else {
            return "\u{2026}".to_owned();
        };
        let box_style = style.get_box();
        if box_style.line_clamp.webkit_legacy {
            return "\u{2026}".to_owned();
        }
        if !box_style.line_clamp.is_none() {
            use style::values::generics::box_::BlockEllipsis;
            match &box_style.line_clamp.block_ellipsis {
                BlockEllipsis::Ellipsis => "\u{2026}".to_owned(),
                BlockEllipsis::NoEllipsis => String::new(),
                BlockEllipsis::String(text) => text.to_string(),
            }
        } else {
            use style::values::computed::BlockEllipsisProp;
            match &box_style.block_ellipsis {
                BlockEllipsisProp::None => String::new(),
                BlockEllipsisProp::Auto => "\u{2026}".to_owned(),
                BlockEllipsisProp::String(text) => text.to_string(),
            }
        }
    }

    /// pyro: `text` shaped as an ellipsis in the style of the inline root `id` ([`Self::set_clamp`]).
    pub(super) fn shape_ellipsis(&mut self, id: NodeId, text: &str) -> Box<parley::layout::Layout<crate::node::TextBrush>> {
        let scale = self.doc.viewport.scale();
        let doc = &mut *self.doc;
        let node = &doc.nodes[id];
        let Some(style) =
            node.primary_styles().or_else(|| node.parent.and_then(|parent| doc.nodes[parent].primary_styles()))
        else {
            return Box::default();
        };
        let mut parley_style = crate::stylo_to_parley::style(id, &style);
        parley_style.white_space_collapse = parley::WhiteSpaceCollapse::Preserve;
        drop(style);
        let mut font_ctx = doc.font_ctx.lock().unwrap();
        let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
        builder.push_text(text);
        let mut layout = builder.build().0;
        layout.break_all_lines(None);
        Box::new(layout)
    }

    /// pyro: block `id` closed after content ending at `inner` (its border box's coordinates)
    /// with `margin` below it collapsing through its bottom: its block size then (no more than
    /// laid out, at least its `min-height`; its `height` when not `auto`) and the margin below
    /// its bottom edge.
    fn close_block(&self, id: NodeId, inner: f32, margin: f32) -> (f32, f32) {
        let node = &self.nodes[id];
        let layout = node.unrounded_layout();
        let min = {
            use taffy::CoreStyle as _;
            let style = node.layout_style();
            let inset = layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom;
            let inset = if style.box_sizing() == taffy::BoxSizing::ContentBox { inset } else { 0.0 };
            style.min_size().height.maybe_resolve(None, resolve_calc_value).map_or(0.0, |min| min + inset)
        };
        let (end, margin) = if block_end_collapses_through(node) {
            (inner.max(layout.padding.top + layout.border.top), margin)
        } else if height_is_auto(node) {
            let top_inset = layout.padding.top + layout.border.top;
            ((inner + margin).max(top_inset) + layout.padding.bottom + layout.border.bottom, 0.0)
        } else {
            return (layout.size.height, collapse_margins(0.0, layout.margin.bottom));
        };
        // (A box that keeps a `min-height` past the point, or overflows its `max-height`, does not
        // let a margin through.)
        let floored = end.max(min);
        let margin = if floored > end || end > layout.size.height { 0.0 } else { margin };
        (floored.min(layout.size.height), collapse_margins(margin, layout.margin.bottom))
    }

    /// pyro: where the content of the clamp root `root` ends (from its border box's top) for a
    /// clamp point at `bottom` (from the same top) in its descendant block `block`, `margin`
    /// below it: the blocks from `block` up closed after it ([`Self::close_block`]).
    fn clamp_point_end(&self, root: NodeId, block: NodeId, bottom: f32, margin: f32) -> f32 {
        let mut chain = Vec::new();
        let mut id = block;
        while id != root {
            chain.push(id);
            match self.nodes[id].layout_parent.get() {
                Some(parent) => id = parent,
                None => return bottom + margin,
            }
        }
        let top: f32 = chain.iter().map(|&id| self.nodes[id].unrounded_layout().location.y).sum();
        let (mut inner, mut margin) = (bottom - top, margin);
        for &id in &chain {
            let location = self.nodes[id].unrounded_layout().location.y;
            let end;
            (end, margin) = self.close_block(id, inner, margin);
            inner = location + end;
        }
        inner + margin
    }

    /// pyro: hides the children of the inline root `block` laid out in it (floats, atomic
    /// inlines; not absolutely positioned boxes) whose top is at `y` or below (its coordinates).
    fn hide_children_below(&mut self, block: NodeId, y: f32) {
        let children: Vec<NodeId> = self.nodes[block].layout_children.borrow().iter().flatten().copied().collect();
        let scale = self.doc.viewport.scale();
        for id in children {
            let out_of_flow = self.nodes[id].primary_styles().is_some_and(|style| crate::node::style_is_out_of_flow(&style));
            if !out_of_flow {
                if self.nodes[id].unrounded_layout().location.y >= y - 0.01 {
                    self.nodes[id].flags.insert(NodeFlags::HIDDEN_BY_CLAMP);
                }
                continue;
            }
            // pyro: an absolutely positioned box whose containing block is a positioned inline of
            // this block that is after the clamp point (its placeholder on a discarded line) is
            // discarded with it; one contained by this block or above stays (CSS Overflow 4;
            // WPT css-overflow `line-clamp-with-abspos-015`, `-024`).
            let mut inline_cb = None;
            let mut at = self.nodes[id].parent;
            while let Some(parent) = at {
                if parent == block || self.nodes[block].parent == Some(parent) {
                    break;
                }
                if self.nodes[parent].primary_styles().is_some_and(|style| {
                    style.get_box().position != style::computed_values::position::T::Static
                }) {
                    inline_cb = Some(parent);
                    break;
                }
                at = self.nodes[parent].parent;
            }
            let Some(cb) = inline_cb else { continue };
            // (Where the containing inline starts: its first text, else the box's placeholder. One
            // that starts before the clamp point contains it: WPT css-overflow
            // `line-clamp-with-abspos-016`.)
            let is_inside = |mut node: NodeId| loop {
                if node == cb {
                    break true;
                }
                match self.nodes[node].parent {
                    Some(parent) if parent != block => node = parent,
                    _ => break false,
                }
            };
            let split = if y == f32::NEG_INFINITY { None } else { self.clamp_split_offset(block) };
            let after = y == f32::NEG_INFINITY
                || self.nodes[block].data.downcast_element().and_then(|el| el.inline_layout_data.as_ref()).is_some_and(|text| {
                    let kept = text.clamp.as_ref().map_or(0, |c| c.lines as usize);
                    // (The first character of the inline's text that is not white space: the node's
                    // range may start with the space that belongs to the text before it.)
                    let start = text
                        .text_nodes
                        .iter()
                        .filter(|(node, _)| is_inside(*node))
                        .map(|(_, range)| {
                            let slice = text.text.get(range.clone()).unwrap_or("");
                            range.start + (slice.len() - slice.trim_start_matches(' ').len())
                        })
                        .min();
                    text.layout.lines().enumerate().any(|(index, line)| {
                        let top = text.line_box_top + line.metrics().block_min_coord / scale;
                        let starts_here = match start {
                            Some(start) => line.text_range().contains(&start),
                            None => line.items().any(|item| {
                                matches!(item, parley::PositionedLayoutItem::InlineBox(ibox) if ibox.id == id.as_u64())
                            }),
                        };
                        let displaced = index + 1 == kept
                            && split.is_some_and(|split| start.is_some_and(|s| s >= split));
                        (top >= y - 0.01 && starts_here) || (displaced && starts_here)
                    })
                });
            if after {
                self.nodes[id].flags.insert(NodeFlags::HIDDEN_BY_CLAMP);
            }
        }
    }

    /// pyro: byte offset where the clamp line of `block` is cut by its ellipsis, if any content on
    /// that line is displaced (CSS Overflow 4; WPT css-overflow `line-clamp-with-abspos-017`).
    fn clamp_split_offset(&self, block: NodeId) -> Option<usize> {
        let scale = self.doc.viewport.scale();
        let text_layout = self.nodes[block].data.downcast_element().and_then(|el| el.inline_layout_data.as_deref())?;
        let clamp = text_layout.clamp.as_ref().filter(|c| c.at_soft_wraps)?;
        let line = text_layout.layout.get(clamp.lines.checked_sub(1)? as usize)?;
        let ellipsis_width = Some(clamp.ellipsis.full_width()).filter(|w| w.is_finite()).map_or(0.0, |w| w.max(0.0));
        let ellipsis_fit = clamp.ellipsis.lines().next().map_or(ellipsis_width, |l| (ellipsis_width - l.metrics().hanging_advance).max(0.0));
        if clamp.ellipsis.lines().next().is_none() {
            return None;
        }
        let metrics = line.metrics();
        let box_width = self.nodes[block].unrounded_layout().content_box_width() * scale;
        let width = if metrics.inline_max_coord > 0.0 {
            if box_width > 0.0 { box_width.min(metrics.inline_max_coord) } else { metrics.inline_max_coord }
        } else {
            box_width
        };
        let rtl = line.is_rtl();
        let epsilon = scale / 64.0;
        let mut atoms: Vec<(f64, f32, f32, bool, Option<usize>)> = Vec::new();
        for item in line.items() {
            match item {
                parley::PositionedLayoutItem::GlyphRun(run) => {
                    let mut x = run.offset();
                    for cluster in run.run().visual_clusters() {
                        let advance = cluster.advance();
                        let space = cluster.is_space_or_nbsp() || cluster.is_hard_line_break() || advance <= 0.0;
                        let opportunity = cluster.is_soft_wrap_opportunity().then_some(cluster.text_range().start);
                        atoms.push((cluster.text_range().start as f64, x, x + advance, space, opportunity));
                        x += advance;
                    }
                }
                parley::PositionedLayoutItem::InlineBox(ibox) if ibox.kind == parley::InlineBoxKind::InFlow => {
                    atoms.push((f64::NAN, ibox.x, ibox.x + ibox.width, false, None));
                }
                parley::PositionedLayoutItem::InlineBox(_) => {}
            }
        }
        atoms.sort_by(|a, b| a.1.total_cmp(&b.1));
        if rtl {
            atoms.reverse();
        }
        let mut prev = line.text_range().start as f64 - 1.0;
        for atom in &mut atoms {
            if atom.0.is_nan() {
                atom.0 = prev + 0.5;
            } else {
                prev = atom.0;
            }
        }
        atoms.sort_by(|a, b| a.0.total_cmp(&b.0));
        let line_start = if rtl { metrics.inline_min_coord + metrics.offset + metrics.advance } else { metrics.inline_min_coord + metrics.offset };
        let mut far = line_start;
        let fits = |f: f32| if rtl { f - ellipsis_fit >= -epsilon } else { f + ellipsis_fit <= width + epsilon };
        let mut best: Option<usize> = None;
        for (i, &(_, x0, x1, space, opp)) in atoms.iter().enumerate() {
            if i > 0 && let Some(offset) = opp && fits(far) {
                best = Some(offset);
            }
            if !space {
                far = if rtl { far.min(x0) } else { far.max(x1) };
            }
        }
        (!fits(far)).then(|| best.unwrap_or(line.text_range().start))
    }

    /// pyro: hides the boxes in flow (floats too) among `parent`'s children after `child`.
    fn hide_boxes_after(&mut self, parent: NodeId, child: NodeId) {
        let children: Vec<NodeId> = self.nodes[parent].layout_children.borrow().iter().flatten().copied().collect();
        let Some(at) = children.iter().position(|&id| id == child) else { return };
        for &id in &children[at + 1..] {
            let out_of_flow = self.nodes[id].primary_styles().is_some_and(|style| crate::node::style_is_out_of_flow(&style));
            if !out_of_flow {
                self.nodes[id].flags.insert(NodeFlags::HIDDEN_BY_CLAMP);
            }
        }
    }

    /// Marks the block `id` as ending at its line `kept` with an ellipsis, shaped in its style.
    pub(super) fn set_clamp(&mut self, id: NodeId, kept: u32, at_soft_wraps: bool, text: &str) {
        let scale = self.doc.viewport.scale();
        let doc = &mut *self.doc;
        let node = &doc.nodes[id];
        let Some(style) =
            node.primary_styles().or_else(|| node.parent.and_then(|parent| doc.nodes[parent].primary_styles()))
        else {
            return;
        };
        let mut parley_style = crate::stylo_to_parley::style(id, &style);
        parley_style.white_space_collapse = parley::WhiteSpaceCollapse::Preserve;
        let rtl = node
            .data
            .downcast_element()
            .and_then(|el| el.inline_layout_data.as_ref())
            .is_some_and(|text_layout| {
                kept.checked_sub(1)
                    .and_then(|i| text_layout.layout.get(i as usize))
                    .map_or_else(|| text_layout.layout.is_rtl(), |line| line.is_rtl())
            });
        // (`no-ellipsis`: none at all; an empty text would still shape a line.)
        let mut shape = |text: &str| -> Box<parley::layout::Layout<crate::node::TextBrush>> {
            if text.is_empty() {
                return Box::default();
            }
            let mut font_ctx = doc.font_ctx.lock().unwrap();
            let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
            builder.set_base_direction(if rtl { parley::BaseDirection::Rtl } else { parley::BaseDirection::Ltr });
            builder.push_text(text);
            let mut layout = builder.build().0;
            layout.break_all_lines(None);
            Box::new(layout)
        };
        let ellipsis = shape(text);
        let hyphenated_ellipsis = if text.is_empty() { Box::default() } else { shape(&format!("-{text}")) };
        // pyro: a right-aligned or centred clamp line whose content and ellipsis fit is aligned
        // with the ellipsis (Chromium; WPT css-overflow `line-clamp/webkit-line-clamp-051`, `-052`).
        let alignment = crate::stylo_to_parley::text_align(stylo_taffy::CopyStyleGetters::clone_text_align(&**style));
        drop(style);
        let ellipsis_width = ellipsis.full_width().max(0.0);
        if kept > 0
            && ellipsis_width > 0.0
            && !rtl
            && let Some(text_layout) = doc.nodes[id].data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut())
        {
            let index = kept as usize - 1;
            if alignment == parley::Alignment::Justify {
                let atomic = text_layout.layout.get(index).is_some_and(|line| {
                    line.items().any(|item| {
                        matches!(item, parley::PositionedLayoutItem::InlineBox(ibox) if ibox.kind == parley::InlineBoxKind::InFlow)
                    })
                });
                if !atomic {
                    text_layout.layout.adjust_line_justification(index, ellipsis_width);
                }
            }
            let shift = text_layout.layout.get(index).and_then(|line| {
                let atomic = line.items().any(|item| {
                    matches!(item, parley::PositionedLayoutItem::InlineBox(ibox) if ibox.kind == parley::InlineBoxKind::InFlow)
                });
                let offset = line.metrics().offset;
                let share = match alignment {
                    parley::Alignment::Right | parley::Alignment::End => 1.0,
                    parley::Alignment::Center => 0.5,
                    _ => return None,
                };
                (!atomic && offset >= ellipsis_width * share - 0.01).then(|| offset - ellipsis_width * share)
            });
            if let Some(offset) = shift {
                text_layout.layout.set_line_offset(index, offset);
            }
        }
        if let Some(text_layout) = doc.nodes[id].data.downcast_element_mut().and_then(|el| el.inline_layout_data.as_mut()) {
            text_layout.clamp = Some(LineClamp { lines: kept, ellipsis, hyphenated_ellipsis, relaid: false, at_soft_wraps });
        }
    }

    /// pyro: places `ellipsis` on the last line of `root` (a multicol container with
    /// `continue: discard`) whose strip bottom is at or before `end`.
    pub(super) fn set_multicol_discard_ellipsis(&mut self, root: NodeId, end: f32, ellipsis: &str) {
        let scale = self.doc.viewport.scale();
        let mut target: Option<(NodeId, u32)> = None;
        let mut stack = vec![(root, 0.0f32)];
        while let Some((id, top)) = stack.pop() {
            let node = &self.nodes[id];
            let next_top = if id == root { top } else { top + node.unrounded_layout().location.y };
            if let Some(text) = node.data.downcast_element().and_then(|el| el.inline_layout_data.as_deref()) {
                let mut kept = 0u32;
                for (i, line) in text.layout.lines().enumerate() {
                    let m = line.metrics();
                    let line_bottom = next_top + text.line_box_top + m.block_max_coord / scale;
                    if line_bottom <= end + 0.01 {
                        kept = (i + 1) as u32;
                    } else {
                        break;
                    }
                }
                if kept > 0 {
                    target = Some((id, kept));
                }
            }
            for &child_id in node.children.iter().rev() {
                let child = &self.nodes[child_id];
                if child.is_element() && !child.is_out_of_flow() && child.primary_styles().is_some_and(|s| !s.get_box().display.is_none()) {
                    stack.push((child_id, next_top));
                }
            }
        }
        if let Some((id, kept)) = target {
            self.set_clamp(id, kept, true, ellipsis);
        }
    }
}

/// pyro: whether the bottom margin of a block's last child collapses with the block's own: an
/// auto height and no bottom padding or border (CSS 2.1 § 8.3.1; the blocks a line clamp walks
/// are in its formatting context).
fn block_end_collapses_through(node: &crate::node::Node) -> bool {
    let layout = node.unrounded_layout();
    height_is_auto(node) && layout.padding.bottom == 0.0 && layout.border.bottom == 0.0
}

fn height_is_auto(node: &crate::node::Node) -> bool {
    use taffy::CoreStyle as _;
    node.is_anonymous() || node.layout_style().size().height.is_auto()
}

/// Two adjoining margins collapsed: the largest positive one less the most negative one.
fn collapse_margins(a: f32, b: f32) -> f32 {
    a.max(b).max(0.0) + a.min(b).min(0.0)
}

/// pyro: where a line clamp's content ends: after `kept` lines of an inline root, or after a
/// block-level box; with its bottom from the top of the clamp root's border box.
#[derive(Clone, Copy)]
enum ClampPoint {
    Lines(NodeId, u32, f32),
    Box(NodeId, f32),
}
