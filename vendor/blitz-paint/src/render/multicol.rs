//! pyro: multi-column containers (blitz-dom `layout/multicol.rs`).
//!
//! A multi-column container's content is laid out in one strip a column wide; each column shows
//! a range of it (`ColumnFragment`). The content is painted once per column, moved to the column
//! and clipped to its range in the block axis only (what overflows a column sideways shows, as in
//! Chromium; the first column shows what lies above the strip, the last what lies below it). A box
//! a break goes through is drawn in both columns, each showing its part: `box-decoration-break:
//! slice`. The column rules are painted between columns that both have content, over the border
//! and under the content.

use super::ElementCx;
use anyrender::PaintScene;
use blitz_dom::CopyStyleGetters;
use kurbo::{Affine, Point, Rect, Vec2};
use peniko::{BlendMode, Fill};
use style::values::computed::BorderStyle;

/// Far enough in every direction to leave a column's content unclipped sideways (device px).
const UNBOUNDED: f64 = 1e7;

impl ElementCx<'_, '_> {
    /// Paints the content of a multi-column container, once per column. `false` (and nothing
    /// painted) when the element is no multi-column container.
    pub(super) fn draw_columns(&mut self, scene: &mut impl PaintScene, pos: Point, clip_rect: Rect) -> bool {
        // pyro: a vertical writing mode's columns are in its logical axes (block = y): its block
        // axis is physical x, running right to left in `vertical-rl` from the border box's width.
        let Some((columns, axes)) = self.node.columns_with_axes() else { return false };
        let vertical = self.node.vertical_column_fragments();
        let base = self.transform;
        let screen = Affine::translate((-self.context.initial_x, -self.context.initial_y));
        let scale = self.scale;
        let single = columns.fragments.len() == 1;
        // pyro: the out-of-flow boxes the container is the containing block of are placed against
        // it, not in a column: painted once, after the columns (`multicol_skips`).
        let outer_pass = self.context.multicol_pass.replace(Some((self.node.id, false)));
        let row_spanners = self.context.dom.as_ref().column_spanners_in_order(self.node.id);
        let mut spanner_row = 0usize;
        // pyro: when any paint child has a relative offset or transform (`subtree_has_post_frag_offset`),
        // its post-fragmentation offset can move it into `clip_rect` from a column whose pre-offset
        // `shown` rect lies outside `clip_rect` (WPT css-break `out-of-flow-in-multicolumn-058`, `-062`, `-090`).
        let vertical_rtl = vertical.map(|(_, rtl)| rtl);
        let has_post_frag = self.node.paint_children.borrow().as_deref().is_some_and(|children| {
            let tree = self.context.dom.as_ref().tree();
            children.iter().any(|&c| super::subtree_has_post_frag_offset(tree, c, true, vertical_rtl))
        });
        // pyro: and after them the table header and footer groups repeated in some of them
        // (`ColumnFragments::repeated`): each a piece of the strip painted as a column of its own.
        for fragment in columns.fragments.iter().chain(columns.repeated.iter()) {
            let (start, end) = (fragment.start as f64, fragment.end as f64);
            let offset = (axes * Point::new(fragment.offset.x as f64, fragment.offset.y as f64) - axes * Point::ORIGIN) * scale;
            let block_range = |low: f64, high: f64| (Affine::scale(scale) * axes).transform_rect_bbox(Rect::new(-UNBOUNDED / scale, low.max(-UNBOUNDED / scale), UNBOUNDED / scale, high.min(UNBOUNDED / scale)));
            let range = block_range(start, end);
            // pyro: a spanner's row shows its outline over the row's edges too.
            // pyro: a spanner's row paints its spanner alone (`spanner_row_spanner`), unclipped in
            // the block axis: what overflows it shows (the rows are in the spanners' order).
            let row_spanner = if fragment.spanner {
                spanner_row += 1;
                row_spanners.get(spanner_row - 1).copied()
            } else {
                None
            };
            // (A spanner's row that is the last fragment shows what comes after it too: a second
            // pass, clipped at its start, without the spanner.)
            let last_row_rest = row_spanner.filter(|_| fragment.end.is_infinite()).map(|spanner| {
                let outline = self.spanner_ink_outset() * scale;
                (spanner, block_range(start - outline / scale, f64::INFINITY))
            });
            let range = if fragment.spanner {
                match row_spanner {
                    Some(_) => block_range(f64::NEG_INFINITY, f64::INFINITY),
                    None => {
                        let outline = self.spanner_ink_outset() * scale;
                        block_range(start - outline / scale, end + outline / scale)
                    }
                }
            } else {
                range
            };
            // (Restored on every way out of this column, culled or painted.)
            let row_guard = Restore::set(&self.context.spanner_row_spanner, row_spanner);
            let column_guard = Restore::set(
                &self.context.column_pass_container,
                (!fragment.spanner).then_some(self.node.id),
            );
            let _inline_origin = Restore::set(
                &self.context.column_inline_origin,
                (!fragment.spanner && vertical.is_none() && fragment.exact_x.is_finite())
                    .then_some((self.node.id, fragment.offset.x + (fragment.exact_x - fragment.x))),
            );
            let _block_offset = Restore::set(&self.context.column_block_offset, self.context.column_block_offset.get() + if vertical.is_none() { f64::from(fragment.offset.y) } else { 0.0 });
            let _rounding = Restore::set(&self.context.column_block_rounding_error, self.context.column_block_rounding_error.get() + f64::from(fragment.block_rounding_error));
            let spanner_row_guard = Restore::set(
                &self.context.spanner_row_container,
                fragment.spanner.then_some(self.node.id),
            );
            let transform = base.pre_translate(offset);
            // The column's part of what is visible, for culling its content; a column out of
            // sight is not painted (`Rect::intersect` never gives a negative size: overlap it is).
            let shown = (screen * transform).transform_rect_bbox(range);
            if !single && !has_post_frag && !clip_rect.overlaps(shown) {
                continue;
            }
            let column_clip = if has_post_frag { clip_rect } else { clip_rect.intersect(shown) };
            let pushed = self.context.layer_manager.maybe_push_layer(
                scene,
                !single,
                BlendMode::default(),
                1.0,
                transform,
                &range,
                None,
                None,
            );
            self.transform = transform;
            let outer_inline_range = self
                .context
                .inline_column_range
                .replace((!single && vertical.is_none()).then_some((self.node.id, fragment.start, fragment.end)));
            let outer_transform_range = self
                .context
                .transform_column_range
                .replace((!single).then_some((self.node.id, fragment.start, fragment.end)));
            // (A spanner's row, unclipped in the block axis, shows its spanner alone: not the
            // container's own lines, which are the columns', nor its marker, unless the row is
            // its first fragment: WPT css-multicol `multicol-list-item-005`,
            // `multicol-span-all-list-item-001`.)
            if row_spanner.is_none() {
                self.draw_inline_layout(scene, pos);
            }
            // (The marker in a spanner's row only where its line is in that row's strip range: the
            // row is unclipped, and the marker would show at each row's offset otherwise.)
            if row_spanner.is_none() {
                self.draw_marker(scene, pos);
            } else {
                let row = block_range(start, end);
                let pushed = self.context.layer_manager.maybe_push_layer(scene, true, BlendMode::default(), 1.0, transform, &row, None, None);
                self.draw_marker(scene, pos);
                self.context.layer_manager.maybe_pop_layer(scene, pushed);
            }
            // pyro: the container's boxes are not clipped to the column in the block axis, as in
            // Chromium: a box the column holds whole is painted with what overflows it, above or
            // below; a box a break goes through is sliced; a box another column holds is left to
            // it (`PaintContext::column_range`, `draw_paint_child`). (Vertical writing modes keep
            // the clip.)
            let unclipped = !single;
            if unclipped {
                self.context.layer_manager.maybe_pop_layer(scene, pushed);
            }
            let outer_range = self
                .context
                .column_range
                .replace((unclipped || fragment.end.is_finite()).then_some((self.node.id, fragment.start, fragment.end, transform, range)));
            if vertical.is_none() && !fragment.spanner && fragment.start.is_finite() {
                let lead = (fragment.start + fragment.offset.y - fragment.top) as f64;
                if lead > 0.5 / scale {
                    let head = Rect::new(-UNBOUNDED, (start - lead) * scale, UNBOUNDED, start * scale);
                    let shown = (screen * transform).transform_rect_bbox(head);
                    if clip_rect.overlaps(shown) {
                        let pushed = self.context.layer_manager.maybe_push_layer(
                            scene,
                            true,
                            BlendMode::default(),
                            1.0,
                            transform,
                            &head,
                            None,
                            None,
                        );
                        self.draw_broken_boxes_lead(scene, transform, self.node.id, Vec2::ZERO, fragment.start, lead as f32, 0);
                        self.context.layer_manager.maybe_pop_layer(scene, pushed);
                    }
                }
            }
            self.draw_children(scene, transform, if single || unclipped { clip_rect } else { column_clip });
            self.context.column_range.set(outer_range);
            if let Some((spanner, rest_range)) = last_row_rest {
                let outer_row_spanner = self.context.spanner_row_spanner.replace(None);
                let outer_except = self.context.spanner_row_except.replace(Some(spanner));
                // (Sorted as a column's boxes: what starts in the row shows its overflow above.)
                let outer_range = self
                    .context
                    .column_range
                    .replace(Some((self.node.id, fragment.start, fragment.end, transform, rest_range)));
                self.draw_children(scene, transform, clip_rect);
                self.context.column_range.set(outer_range);
                self.context.spanner_row_except.set(outer_except);
                self.context.spanner_row_spanner.set(outer_row_spanner);
            }
            // (Kept while the column's boxes paint too: an inline root below the container
            // records its positioned boxes for the column as the container's own lines do.)
            self.context.inline_column_range.set(outer_inline_range);
            self.context.transform_column_range.set(outer_transform_range);
            if !unclipped {
                self.context.layer_manager.maybe_pop_layer(scene, pushed);
            }
            drop((spanner_row_guard, column_guard, row_guard));
            // pyro: a box broken at the column's end fills the rest of the column (its fragment
            // is as tall as the column: Chromium; WPT css-multicol `multicol-fill-balance-041`).
            // (Not in the rows of an explicit `column-height`, where Chromium keeps a broken box
            // to its content: WPT css-multicol `column-height-024`.)
            let explicit_height = !matches!(
                self.style.get_column().column_height,
                style::values::generics::length::LengthPercentageOrAuto::Auto
            );
            if vertical.is_none() && !explicit_height && !fragment.spanner && fragment.end.is_finite() {
                // (Where the strip's `end` is shown, to the column box's bottom.)
                let free = (fragment.top + fragment.height - fragment.extended - (fragment.end + fragment.offset.y)) as f64;
                if free > 0.5 / scale {
                    let rest = Rect::new(-UNBOUNDED, (end * scale).round(), UNBOUNDED, ((end + free) * scale).round());
                    let shown = (screen * transform).transform_rect_bbox(rest);
                    if clip_rect.overlaps(shown) {
                        let pushed =
                            self.context.layer_manager.maybe_push_layer(scene, true, BlendMode::default(), 1.0, transform, &rest, None, None);
                        let outer_tr = self.context.transform_column_range.replace((!single).then_some((self.node.id, fragment.start, fragment.end)));
                        self.draw_broken_boxes(scene, transform, self.node.id, Vec2::ZERO, fragment.end, free as f32, 0);
                        self.context.transform_column_range.set(outer_tr);
                        self.context.layer_manager.maybe_pop_layer(scene, pushed);
                    }
                }
            }
        }
        self.transform = base;
        self.context.multicol_pass.set(Some((self.node.id, true)));
        self.draw_children(scene, base, clip_rect);
        self.context.multicol_pass.set(outer_pass);
        true
    }

    /// pyro: the backgrounds and borders of the in-flow block boxes below `parent` (its border
    /// box at `origin`, CSS px from the container's) that a column break at strip position `at`
    /// goes through, as `free` CSS px taller: drawn under a clip to the rest of the column, they
    /// fill it (a slice's block-end border stays out of view, `box-decoration-break: slice`).
    #[allow(clippy::too_many_arguments)]
    fn draw_broken_boxes(
        &self,
        scene: &mut impl PaintScene,
        transform: Affine,
        parent: blitz_dom::NodeId,
        origin: Vec2,
        at: f32,
        free: f32,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let tree = self.context.dom.as_ref().tree();
        let parent_is_item_container = tree[parent].primary_styles().is_some_and(|style| {
            matches!(
                style.clone_display().inside(),
                style::values::specified::box_::DisplayInside::Flex
                    | style::values::specified::box_::DisplayInside::Grid
                    | style::values::specified::box_::DisplayInside::GridLanes
                    | style::values::specified::box_::DisplayInside::Table
            )
        });
        let children = tree[parent].layout_children.borrow();
        for &id in children.iter().flatten() {
            let node = &tree[id];
            let Some(style) = node.primary_styles() else { continue };
            if node.element_data().is_none()
                || (node.is_out_of_flow() && (depth == 0 || node.containing_block() != Some(parent)))
            {
                continue;
            }
            let display = style.clone_display();
            let block = matches!(
                display.inside(),
                style::values::specified::box_::DisplayInside::Flow
                    | style::values::specified::box_::DisplayInside::FlowRoot
                    | style::values::specified::box_::DisplayInside::Flex
                    | style::values::specified::box_::DisplayInside::Grid
                    | style::values::specified::box_::DisplayInside::GridLanes
                    | style::values::specified::box_::DisplayInside::Table
                    | style::values::specified::box_::DisplayInside::TableCell
            ) && (display.outside() == style::values::specified::box_::DisplayOutside::Block
                || display.inside() == style::values::specified::box_::DisplayInside::TableCell
                || parent_is_item_container);
            let visible = |o: style::values::computed::Overflow| {
                matches!(o, style::values::computed::Overflow::Visible | style::values::computed::Overflow::Clip)
            };
            let b = style.get_box();
            if !block || !visible(b.overflow_x) || !visible(b.overflow_y) || node.column_fragments().is_some() {
                continue;
            }
            let layout = *node.final_layout();
            let top = origin.y as f32 + layout.location.y;
            let bottom = top + layout.size.height;
            if !(top < at - 0.01 && bottom - layout.border.bottom > at + 0.01) {
                continue;
            }
            let at_box = origin + Vec2::new(layout.location.x as f64, layout.location.y as f64);
            // pyro: a box of `box-decoration-break: clone` that holds its content ends its fragment
            // with its own block-end border and padding, drawn by `draw_clone_fragment` (for the
            // container's own children) over that room: a background drawn here would cover them.
            let has_in_flow_child = node.layout_children.borrow().as_deref().is_some_and(|kids| {
                kids.iter().any(|&cid| !tree[cid].is_out_of_flow())
            });
            let cloned = style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone
                && style.get_position().box_sizing != style::computed_values::box_sizing::T::BorderBox
                && (layout.scrollable_overflow_rect.bottom() <= layout.size.height + 0.01 || has_in_flow_child)
                && layout.border.bottom + layout.padding.bottom > 0.0;
            if !cloned {
                // pyro: an auto-height grid breaking cleanly between rows (no in-flow item
                // straddling `at`) does not extend its border/background over the unused space
                // below the last row in the fragmentainer (WPT css-grid `grid-item-mixed-baseline-004`).
                let skip_grid_box = matches!(
                    display.inside(),
                    style::values::specified::box_::DisplayInside::Grid
                        | style::values::specified::box_::DisplayInside::GridLanes
                )
                    && style.get_position().height.is_auto()
                    && {
                        let kids = node.layout_children.borrow();
                        let mut has_in_flow = false;
                        let mut any_straddles = false;
                        for &cid in kids.iter().flatten() {
                            let child = &tree[cid];
                            if child.is_out_of_flow() {
                                continue;
                            }
                            has_in_flow = true;
                            let cl = child.final_layout();
                            let ctop = at_box.y as f32 + cl.location.y;
                            let cbot = ctop + cl.size.height;
                            if ctop < at - 0.01 && cbot > at + 0.01 {
                                any_straddles = true;
                                break;
                            }
                        }
                        has_in_flow && !any_straddles
                    };
                let skip_table_box = !style.writing_mode.is_vertical()
                    && node.element_data().is_some_and(|el| {
                        matches!(&el.special_data, blitz_dom::node::SpecialElementData::TableRoot(table)
                            if table.grid_box.borrow().is_some_and(|(gtop, gheight)| {
                                !(top + gtop < at - 0.01 && top + gtop + gheight - layout.border.bottom > at + 0.01)
                            }))
                    });
                let mut taller = layout;
                taller.size.height += free;
                let dx = self
                    .context
                    .fragment_inline_rect(id)
                    .filter(|_| !super::flex_items_shifted_for_parallel_floats(node))
                    .map_or(0.0, |(dx, _)| f64::from(dx));
                let box_transform = transform.pre_translate((at_box + Vec2::new(dx, 0.0)) * self.scale);
                let cx = self.context.element_cx(node, taller, box_transform, None);
                if !skip_grid_box && !skip_table_box {
                    cx.draw_background(scene);
                    cx.draw_border(scene);
                }
                if matches!(
                    display.inside(),
                    style::values::specified::box_::DisplayInside::Grid
                        | style::values::specified::box_::DisplayInside::GridLanes
                        | style::values::specified::box_::DisplayInside::Flex
                ) && node.paints_gap_rules()
                {
                    cx.draw_gap_rules_extension(scene, (at - top) as f64, (at - top + free) as f64);
                }
            }
            self.draw_broken_boxes(scene, transform, id, at_box, at, free, depth + 1);
        }
    }

    /// pyro: paints non-cloned ancestor boxes that straddle `at` over the `lead` strip at the top
    /// of a column shifted down by a nested `box-decoration-break: clone` box.
    #[allow(clippy::too_many_arguments)]
    fn draw_broken_boxes_lead(
        &self,
        scene: &mut impl PaintScene,
        transform: Affine,
        parent: blitz_dom::NodeId,
        origin: Vec2,
        at: f32,
        lead: f32,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let tree = self.context.dom.as_ref().tree();
        let parent_is_item_container = tree[parent].primary_styles().is_some_and(|style| {
            matches!(
                style.clone_display().inside(),
                style::values::specified::box_::DisplayInside::Flex
                    | style::values::specified::box_::DisplayInside::Grid
                    | style::values::specified::box_::DisplayInside::GridLanes
                    | style::values::specified::box_::DisplayInside::Table
            )
        });
        let children = tree[parent].layout_children.borrow();
        for &id in children.iter().flatten() {
            let node = &tree[id];
            let Some(style) = node.primary_styles() else { continue };
            if node.element_data().is_none()
                || (node.is_out_of_flow() && (depth == 0 || node.containing_block() != Some(parent)))
            {
                continue;
            }
            let display = style.clone_display();
            let block = matches!(
                display.inside(),
                style::values::specified::box_::DisplayInside::Flow
                    | style::values::specified::box_::DisplayInside::FlowRoot
                    | style::values::specified::box_::DisplayInside::Flex
                    | style::values::specified::box_::DisplayInside::Grid
                    | style::values::specified::box_::DisplayInside::GridLanes
                    | style::values::specified::box_::DisplayInside::Table
                    | style::values::specified::box_::DisplayInside::TableCell
            ) && (display.outside() == style::values::specified::box_::DisplayOutside::Block
                || display.inside() == style::values::specified::box_::DisplayInside::TableCell
                || parent_is_item_container);
            let visible = |o: style::values::computed::Overflow| {
                matches!(o, style::values::computed::Overflow::Visible | style::values::computed::Overflow::Clip)
            };
            let b = style.get_box();
            if !block || !visible(b.overflow_x) || !visible(b.overflow_y) || node.column_fragments().is_some() {
                continue;
            }
            let layout = *node.final_layout();
            let top = origin.y as f32 + layout.location.y;
            let bottom = top + layout.size.height;
            if !(top < at - 0.01 && bottom - layout.border.bottom > at + 0.01) {
                continue;
            }
            let at_box = origin + Vec2::new(layout.location.x as f64, layout.location.y as f64);
            let cloned = style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone;
            if !cloned {
                let mut taller = layout;
                taller.size.height += lead;
                let dx = self
                    .context
                    .fragment_inline_rect(id)
                    .filter(|_| !super::flex_items_shifted_for_parallel_floats(node))
                    .map_or(0.0, |(dx, _)| f64::from(dx));
                let shifted = Vec2::new(at_box.x + dx, at_box.y - lead as f64);
                let box_transform = transform.pre_translate(shifted * self.scale);
                let cx = self.context.element_cx(node, taller, box_transform, None);
                cx.draw_background(scene);
                cx.draw_border(scene);
            }
            self.draw_broken_boxes_lead(scene, transform, id, at_box, at, lead, depth + 1);
        }
    }

    /// pyro: how far the outlines of the container's spanners reach out of their rows (CSS px):
    /// an outline's width and positive offset.
    fn spanner_ink_outset(&self) -> f64 {
        let dom = self.context.dom.as_ref();
        let tree = dom.tree();
        let mut out = 0.0f64;
        let mut stack: Vec<blitz_dom::NodeId> = tree[self.node.id].layout_children.borrow().iter().flatten().copied().collect();
        let mut seen = 0;
        while let Some(id) = stack.pop() {
            seen += 1;
            if seen > 4096 {
                break;
            }
            if dom.is_column_spanner_of(self.node.id, id) {
                if let Some(style) = tree[id].primary_styles() {
                    let outline = style.get_outline();
                    // (An outline that is drawn: `none` keeps its computed width.)
                    let drawn = match outline.outline_style {
                        style::values::computed::OutlineStyle::Auto => true,
                        style::values::computed::OutlineStyle::BorderStyle(style) => !style.none_or_hidden(),
                    };
                    if drawn {
                        let reach = outline.outline_width.0.to_f64_px() + outline.outline_offset.px(outline.outline_width.0.to_f64_px()).max(0.0);
                        out = out.max(reach);
                    }
                }
                continue;
            }
            if let Some(children) = tree[id].layout_children.borrow().as_deref() {
                stack.extend(children.iter().copied());
            }
        }
        out
    }

    /// The column and row rules of a multi-column container (`column-rule`, `row-rule`, css-gaps-1),
    /// delegated to `gap_decorations::draw_multicol_gap_rules`.
    pub(super) fn draw_column_rules(&self, scene: &mut impl PaintScene, clip_rect: Rect) {
        self.draw_multicol_gap_rules(scene, clip_rect);
    }

    /// One rule in `rect` (device px, the element's space), painted as Chromium paints it: as the left
    /// side of a box (`BoxBorderPainter::DrawLineForBoxSide`), or the top side of one when `horizontal`
    /// (a row rule of a flex or grid container), its style the one a collapsed table border would have
    /// (`inset` as `ridge`, `outset` as `groove`). `visible`: the part of the rule along it that shows.
    pub(super) fn draw_rule(&self, scene: &mut impl PaintScene, rect: Rect, horizontal: bool, style: BorderStyle, color: peniko::Color, visible: (f64, f64)) {
        use super::border::{grooved_edge_colors, straight_side_marks};
        use crate::kurbo_css::Edge;
        let t = if horizontal { rect.height() } else { rect.width() };
        let style = match style {
            BorderStyle::Inset => BorderStyle::Ridge,
            BorderStyle::Outset => BorderStyle::Groove,
            style => style,
        };
        let fill = |scene: &mut _, color, r: &Rect| PaintScene::fill(scene, Fill::NonZero, self.transform, color, None, r);
        match style {
            BorderStyle::Double if t >= 3.0 => {
                if horizontal {
                    fill(scene, color, &Rect::new(rect.x0, rect.y0, rect.x1, rect.y0 + t / 3.0));
                    fill(scene, color, &Rect::new(rect.x0, rect.y1 - t / 3.0, rect.x1, rect.y1));
                } else {
                    fill(scene, color, &Rect::new(rect.x0, rect.y0, rect.x0 + t / 3.0, rect.y1));
                    fill(scene, color, &Rect::new(rect.x1 - t / 3.0, rect.y0, rect.x1, rect.y1));
                }
            }
            BorderStyle::Groove | BorderStyle::Ridge if t >= 2.0 => {
                let (outer, inner) = grooved_edge_colors(color, if horizontal { Edge::Top } else { Edge::Left }, style == BorderStyle::Ridge);
                if horizontal {
                    let half = rect.y0 + t / 2.0;
                    // Draw bottom half first, then top half, matching `border-bottom` paint order
                    // when `t` is odd and the two halves meet at a half-pixel seam.
                    fill(scene, inner, &Rect::new(rect.x0, half, rect.x1, rect.y1));
                    fill(scene, outer, &Rect::new(rect.x0, rect.y0, rect.x1, half));
                } else {
                    let half = rect.x0 + t / 2.0;
                    fill(scene, outer, &Rect::new(rect.x0, rect.y0, half, rect.y1));
                    fill(scene, inner, &Rect::new(half, rect.y0, rect.x1, rect.y1));
                }
            }
            BorderStyle::Dashed | BorderStyle::Dotted => {
                let mut marks = kurbo::BezPath::new();
                let (along, across, length) = if horizontal {
                    (Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0), rect.width())
                } else {
                    (Vec2::new(0.0, 1.0), Vec2::new(1.0, 0.0), rect.height())
                };
                straight_side_marks(
                    &mut marks,
                    &mut Vec::new(),
                    style,
                    Point::new(rect.x0, rect.y0),
                    (along, across),
                    (length, t),
                    self.scale,
                    Some(visible),
                );
                scene.fill(Fill::NonZero, self.transform, color, None, &marks);
            }
            _ => fill(scene, color, &rect),
        }
    }
}

/// pyro: a paint-context cell set for a while: its earlier value is put back when this is dropped,
/// on every way out of the scope that set it.
struct Restore<'c, T: Copy> {
    cell: &'c std::cell::Cell<T>,
    outer: T,
}

impl<'c, T: Copy> Restore<'c, T> {
    fn set(cell: &'c std::cell::Cell<T>, value: T) -> Self {
        Self { cell, outer: cell.replace(value) }
    }
}

impl<T: Copy> Drop for Restore<'_, T> {
    fn drop(&mut self) {
        self.cell.set(self.outer);
    }
}
