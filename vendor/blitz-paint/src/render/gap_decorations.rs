//! pyro: gap decorations of flex and grid containers (css-gaps-1).
//!
//! A rule is painted in the middle of each gap between two items of a flex line, between two flex
//! lines, and between two tracks of a grid, over the container's border and under its content
//! (§3: "just above the container's border"). The geometry is read from the layout: a flex container
//! keeps its lines (`Node::flex_lines`, recorded by taffy while the container paints rules), a grid
//! its tracks and placed items (`DetailedGridInfo`). Nothing here runs for a container whose
//! `column-rule-style` and `row-rule-style` are all `none` (`Node::paints_gap_rules`).
//!
//! What is painted, as Chromium paints it (WPT css-gaps `flex/`, `grid/`):
//! - a column rule between the items of a flex line is as tall as the line (not the container), a
//!   row rule between two flex lines is as wide as the container's content box (§3.1: a flex line
//!   has its own gaps; the gaps between lines reach the content edges);
//! - a grid rule runs along the tracks, from the first to the last, and is left out where an item
//!   spans the gap (§3.3, `rule-break: normal` and `rule-visibility-items: normal`);
//! - `rule-break: intersection` ends a rule at every junction (a flex column rule at its line's edge,
//!   a flex row rule around the gaps of the lines it runs between, a grid rule at a crossing gap),
//!   `none` runs it through; the insets move the ends of a rule (cap: at the container's edge, or
//!   a junction nothing is painted at; junction: where another rule touches); `rule-visibility-items`
//!   leaves out the parts of a grid rule beside empty cells;
//! - the row rules are painted over the column rules (`rule-overlap`, the initial `row-over-column`).
//!
//! Not painted yet: vertical writing modes, right-to-left grids, subgrids, and rules in a fragmented
//! container.

use super::ElementCx;
use crate::color::ToColorColor;
use anyrender::PaintScene;
use blitz_dom::{CopyStyleGetters, dom_node_id};
use kurbo::Rect;
use style::computed_values::flex_direction::T as FlexDirection;
use style::values::computed::column::{RuleBreak, RuleOverlap, RuleVisibilityItems};
use style::values::computed::{BorderStyle, CSSPixelLength};
use style::values::generics::column::RuleEntry;
use style::values::generics::length::GenericRuleInset;
use style::values::specified::box_::DisplayInside;

/// The crossing gap at an endpoint of a rule that lies at a junction or dangling crossing gap:
/// its size along the rule (CSS px), which of the other direction's rules crosses
/// (`RuleList::for_gap`), and whether that crossing rule is actually painted at this junction.
#[derive(Clone, Copy)]
struct Join {
    gap: f64,
    row: bool,
    index: usize,
    total: usize,
    touched: bool,
}

/// One rule to paint: the line of a gap, in CSS px of the container's border box.
struct GapRule {
    /// A row rule (`row-rule-*`, between rows) or a column rule (`column-rule-*`).
    row: bool,
    /// A vertical bar (the gap is between things side by side) or a horizontal one.
    vertical: bool,
    /// Which of the `total` gaps of its list this is (`RuleList::for_gap`).
    index: usize,
    total: usize,
    /// The middle of the gap, across the bar.
    center: f64,
    /// Half the width of the gap across the bar (`(hi - lo) / 2.0`), for fragment-break suppression.
    gap_half: f64,
    /// Where the bar starts and ends, along it, and what its ends are: a junction or a cap.
    from: f64,
    to: f64,
    start: Option<Join>,
    end: Option<Join>,
    /// Snap solid bar thickness outwards to cover fractional column edges (multicol `equal-gap-and-rule`).
    snap_outwards: bool,
}

/// The space between two intervals of one axis (empty, with `lo > hi`, when they overlap).
fn between(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    if b.0 >= a.1 { (a.1, b.0) } else { (b.1, a.0) }
}

/// One gap segment of a grid gap: the part of the gap beside one track of the other axis.
struct Band {
    from: f64,
    to: f64,
    /// No item spans the gap here.
    exists: bool,
    /// `rule-visibility-items` lets a rule show here.
    visible: bool,
}

/// The junction between two bands of a grid gap: where a gap of the other axis meets it.
struct Junction {
    /// The other gap is there on each side of the rule (not spanned by an item): both is a crossing,
    /// one a T, none no junction.
    left: bool,
    right: bool,
    /// A rule is painted in the other gap on at least one side.
    touched: bool,
    /// The other gap's size along the rule.
    gap: f64,
}

/// The tracks of an axis that are not collapsed (`auto-fit` tracks nothing is placed in), by index.
fn live_tracks(len: usize, collapsed: &[std::ops::Range<usize>]) -> Vec<usize> {
    (0..len).filter(|i| !collapsed.iter().any(|range| range.contains(i))).collect()
}

/// Whether `rule-visibility-items` lets a rule show beside two cells in a grid (css-gaps-1 §3.4);
/// `normal` is `all` for a grid.
fn shows(mode: RuleVisibilityItems, before: bool, after: bool) -> bool {
    match mode {
        RuleVisibilityItems::Normal | RuleVisibilityItems::All => true,
        RuleVisibilityItems::Around => before || after,
        RuleVisibilityItems::Between => before && after,
    }
}

/// Whether `rule-visibility-items` lets a rule show beside two columns/rows in a multi-column
/// container (css-gaps-1 §3.4); `normal` is `between` for multicol.
fn shows_multicol(mode: RuleVisibilityItems, before: bool, after: bool) -> bool {
    match mode {
        RuleVisibilityItems::All => true,
        RuleVisibilityItems::Around => before || after,
        RuleVisibilityItems::Normal | RuleVisibilityItems::Between => before && after,
    }
}

impl ElementCx<'_, '_> {
    /// Whether rule `index` of `total` in a direction is painted at all: a style other than `none`
    /// and `hidden`, and a width.
    fn rule_on(&self, row: bool, index: usize, total: usize) -> bool {
        let column = self.style.get_column();
        let (style, width) = if row {
            (*column.row_rule_style.for_gap(index, total), column.row_rule_width.for_gap(index, total).0.to_f64_px())
        } else {
            (*column.column_rule_style.for_gap(index, total), column.column_rule_width.for_gap(index, total).0.to_f64_px())
        };
        !matches!(style, BorderStyle::None | BorderStyle::Hidden) && width > 0.0
    }

    /// The colour of rule `index` of `total` in a direction. `unvisited`: the container's style as
    /// unvisited, when it is in a visited link: a `:visited` rule gives a colour its rgb only, the alpha
    /// is the unvisited colour's, and a list of colours is no colour for a visited link (Chromium takes
    /// `currentcolor`), as in WPT css-gaps `grid-gap-decorations-visited-alpha-clamp` and `-025`.
    fn gap_color(&self, row: bool, index: usize, total: usize, unvisited: Option<&style::properties::ComputedValues>) -> crate::color::Color {
        let column = self.style.get_column();
        let list = if row { &column.row_rule_color } else { &column.column_rule_color };
        let mut color = list.for_gap(index, total).resolve_to_absolute(&self.style.clone_color()).as_srgb_color();
        if let Some(unvisited) = unvisited {
            let before = unvisited.get_column();
            let before = if row { &before.row_rule_color } else { &before.column_rule_color };
            if list != before {
                if !matches!(&*list.0, [RuleEntry::Single(_)]) {
                    color = self.style.clone_color().as_srgb_color();
                }
                color.components[3] = before.for_gap(index, total).resolve_to_absolute(&unvisited.clone_color()).as_srgb_color().components[3];
            }
        }
        color
    }

    /// Whether `join` is an active junction (a crossing rule is actually painted there).
    fn join_active(&self, join: Option<Join>) -> bool {
        join.is_some_and(|j| j.touched && self.rule_on(j.row, j.index, j.total))
    }

    /// An endpoint's inset (CSS px, positive inwards): `inset` where the rule ends at a cap, or at a
    /// junction `join` (css-gaps-1 §3.3: a percentage is of the crossing gap's width, 0 at a
    /// geometric edge with no crossing gap; `overlap-join` goes into the crossing gap to the far
    /// edge of the crossing rule, or to the gap's center when no crossing rule is painted).
    fn inset_px(&self, inset: &style::values::computed::length::RuleInset, join: Option<Join>) -> f64 {
        let gap = join.map_or(0.0, |j| j.gap);
        let crossing_width = join
            .filter(|j| j.touched && self.rule_on(j.row, j.index, j.total))
            .map_or(0.0, |j| {
                let column = self.style.get_column();
                if j.row {
                    column.row_rule_width.for_gap(j.index, j.total).0.to_f64_px()
                } else {
                    column.column_rule_width.for_gap(j.index, j.total).0.to_f64_px()
                }
            });
        match inset {
            GenericRuleInset::LengthPercentage(length) => length.resolve(CSSPixelLength::new(gap as f32)).px() as f64,
            GenericRuleInset::OverlapJoin => {
                if self.join_active(join) {
                    -(gap / 2.0 + crossing_width / 2.0)
                } else {
                    -gap / 2.0
                }
            }
        }
    }

    /// Whether Taffy's inline axis runs in reverse (high-to-low) for this container's writing mode
    /// and direction (`direction: rtl` in horizontal-tb / vertical-*, or `sideways-lr` with `ltr`).
    fn inline_is_reversed(&self) -> bool {
        let wm = self.style.writing_mode;
        let taffy_left = if wm.is_vertical() {
            style::logical_geometry::PhysicalSide::Top
        } else {
            style::logical_geometry::PhysicalSide::Left
        };
        wm.inline_start_physical_side() != taffy_left
    }

    /// The gap rules of a flex or grid container, clipped to `clip_rect` (screen space) for the
    /// marks of a dotted or dashed one.
    pub(super) fn draw_gap_rules(&self, scene: &mut impl PaintScene, clip_rect: Rect) {
        let inside = self.style.clone_display().inside();
        let flex = inside == DisplayInside::Flex;
        if !(flex || inside == DisplayInside::Grid) || !self.node.paints_gap_rules() {
            return;
        }
        let mut rules = Vec::new();
        if flex {
            self.flex_gap_rules(&mut rules);
        } else {
            self.grid_gap_rules(&mut rules);
        }
        self.paint_gap_rules(scene, clip_rect, &rules, flex);
    }

    /// Extends vertical gap rules of a broken flex or grid container through the empty space
    /// `(from_y, to_y)` at the bottom of a column fragment (e.g. left by a suppressed row gap).
    pub(super) fn draw_gap_rules_extension(&self, scene: &mut impl PaintScene, from_y: f64, to_y: f64) {
        let inside = self.style.clone_display().inside();
        let flex = inside == DisplayInside::Flex;
        if !(flex || inside == DisplayInside::Grid) || self.style.writing_mode.is_vertical() || !self.node.paints_gap_rules() || to_y <= from_y {
            return;
        }
        let mut rules = Vec::new();
        if flex {
            self.flex_gap_rules(&mut rules);
        } else {
            self.grid_gap_rules(&mut rules);
        }
        if rules.is_empty() {
            return;
        }
        let column = self.style.get_column();
        let scale = self.scale;
        let unvisited = if blitz_dom::node::UnvisitedPaint::active() { None } else { self.style.pyro_unvisited_view() };
        for rule in &rules {
            if !rule.vertical {
                continue;
            }
            let crosses = rule.from < from_y - 0.5
                && (rule.to > from_y + 0.5
                    || (!flex
                        && (((rule.to - from_y).abs() <= 0.5 && rule.end.is_some())
                            || rule.end.is_some_and(|j| rule.to + j.gap >= from_y - 0.5))));
            if !crosses {
                continue;
            }
            let (style, width) = if rule.row {
                (*column.row_rule_style.for_gap(rule.index, rule.total), column.row_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
            } else {
                (*column.column_rule_style.for_gap(rule.index, rule.total), column.column_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
            };
            let color = self.gap_color(rule.row, rule.index, rule.total, unvisited.as_ref());
            if matches!(style, BorderStyle::None | BorderStyle::Hidden) || width <= 0.0 || color.components[3] <= 0.0 {
                continue;
            }
            let cap_end = if rule.row { &column.row_rule_inset_cap_end } else { &column.column_rule_inset_cap_end };
            let end_inset = self.inset_px(cap_end, None);
            let to = to_y - end_inset;
            let thickness = (width * scale).round().max(1.0);
            let across = (rule.center * scale - thickness / 2.0).round();
            let (p_from, p_to) = ((from_y * scale).round(), (to * scale).round());
            if p_to <= p_from {
                continue;
            }
            let rect = Rect::new(across, p_from, across + thickness, p_to);
            self.draw_rule(scene, rect, false, style, color, (f64::NEG_INFINITY, f64::INFINITY));
        }
    }

    /// The column and row gap rules of a multi-column container (css-gaps-1).
    pub(super) fn draw_multicol_gap_rules(&self, scene: &mut impl PaintScene, clip_rect: Rect) {
        if !self.node.paints_gap_rules() {
            return;
        }
        let mut rules = Vec::new();
        self.multicol_gap_rules(&mut rules);
        self.paint_gap_rules(scene, clip_rect, &rules, true);
    }

    fn paint_gap_rules(&self, scene: &mut impl PaintScene, clip_rect: Rect, rules: &[GapRule], merge_solid: bool) {
        if rules.is_empty() {
            return;
        }
        let column = self.style.get_column();
        let scale = self.scale;
        let wm = self.style.writing_mode;
        let vertical_wm = wm.is_vertical();
        let vertical_lr = wm.is_vertical_lr();
        let phys_width = self.node.final_layout().size.width as f64;
        let inline_rtl = self.inline_is_reversed();
        let unvisited = if blitz_dom::node::UnvisitedPaint::active() { None } else { self.style.pyro_unvisited_view() };
        // The visible part of the element's space (device px), for dotted and dashed rules.
        let screen = kurbo::Affine::translate((-self.context.initial_x, -self.context.initial_y));
        let visible = (screen * self.transform).inverse().transform_rect_bbox(clip_rect);
        let bound = |from: f64, to: f64| (if from.is_nan() { f64::NEG_INFINITY } else { from }, if to.is_nan() { f64::INFINITY } else { to });
        let (seen_x, seen_y) = (bound(visible.x0, visible.x1), bound(visible.y0, visible.y1));
        // When this container is fragmented inside an outer multi-column container, find the
        // current column fragment's block range `(frag_lo, frag_hi)` in this container's
        // border-box coordinates so rules are clipped to the fragment and suppressed at breaks.
        let frag_bounds: Option<(f64, f64)> = if !vertical_wm {
            self.context.inline_column_range.get().and_then(|(container_id, frag_start, frag_end)| {
                if container_id == self.node.id {
                    return None;
                }
                let tree = self.context.dom.as_ref().tree();
                let mut box_y = 0.0f64;
                let mut cur = self.node.id;
                let mut found = false;
                for _ in 0..64 {
                    let node = &tree[cur];
                    box_y += node.final_layout().location.y as f64;
                    match node.layout_parent.get() {
                        Some(parent) if parent == container_id => {
                            found = true;
                            break;
                        }
                        Some(parent) => cur = parent,
                        None => break,
                    }
                }
                if !found {
                    return None;
                }
                let lo = if frag_start.is_finite() { frag_start as f64 - box_y } else { f64::NEG_INFINITY };
                let hi = if frag_end.is_finite() { frag_end as f64 - box_y } else { f64::INFINITY };
                Some((lo, hi))
            })
        } else {
            None
        };
        // css-gaps-1 §3.5 `rule-overlap`: the decorations of one direction are painted above the other's.
        let is_grid = self.style.clone_display().inside() == DisplayInside::Grid;
        let rows_over = column.rule_overlap == RuleOverlap::RowOverColumn;
        for pass in 0..2 {
            let row_pass = (pass == 1) == rows_over;
            // Collect solid segments per (gap index, physical horizontal, across, thickness, color)
            // so overlapping segments of the same solid gap rule (e.g. `overlap-join` with alpha)
            // are unioned instead of double-painting semi-transparent color.
            let mut solid_runs: Vec<(usize, bool, f64, f64, crate::color::Color, Vec<(f64, f64)>)> = Vec::new();
            for rule in rules.iter().filter(|rule| rule.row == row_pass) {
                let (style, width) = if rule.row {
                    (*column.row_rule_style.for_gap(rule.index, rule.total), column.row_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
                } else {
                    (*column.column_rule_style.for_gap(rule.index, rule.total), column.column_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
                };
                let color = self.gap_color(rule.row, rule.index, rule.total, unvisited.as_ref());
                if matches!(style, BorderStyle::None | BorderStyle::Hidden) || width <= 0.0 || color.components[3] <= 0.0 {
                    continue;
                }
                let (mut rule_from, mut rule_to, mut rule_start, mut rule_end) = (rule.from, rule.to, rule.start, rule.end);
                if let Some((frag_lo, frag_hi)) = frag_bounds {
                    if !rule.vertical {
                        // CSSWG #11520: suppress a row gap decoration if the gap is split across
                        // a fragmentainer break or is the last/first content at a break boundary.
                        let gap_lo = rule.center - rule.gap_half;
                        let gap_hi = rule.center + rule.gap_half;
                        if gap_lo <= frag_lo + 0.5 || gap_hi >= frag_hi - 0.5 {
                            continue;
                        }
                    } else {
                        if rule_to <= frag_lo + 0.5 || rule_from >= frag_hi - 0.5 {
                            continue;
                        }
                        if rule_from <= frag_lo + 0.5 {
                            rule_from = rule_from.max(frag_lo);
                            rule_start = None;
                        } else if is_grid && rule_start.is_some_and(|j| rule_from - j.gap <= frag_lo + 0.5) {
                            rule_from = frag_lo;
                            rule_start = None;
                        }
                        if rule_to >= frag_hi - 0.5 {
                            rule_to = rule_to.min(frag_hi);
                            rule_end = None;
                        } else if is_grid && rule_end.is_some_and(|j| rule_to + j.gap >= frag_hi - 0.5) {
                            rule_to = frag_hi;
                            rule_end = None;
                        }
                    }
                }
                // The insets of its ends: the start end is the one nearest the start of the gap's axis
                // (a row rule starts at the inline-start side, which is high-x when `inline_rtl`).
                let (cap_start, cap_end, junction_start, junction_end) = if rule.row {
                    (&column.row_rule_inset_cap_start, &column.row_rule_inset_cap_end, &column.row_rule_inset_junction_start, &column.row_rule_inset_junction_end)
                } else {
                    (&column.column_rule_inset_cap_start, &column.column_rule_inset_cap_end, &column.column_rule_inset_junction_start, &column.column_rule_inset_junction_end)
                };
                let flip = inline_rtl && !rule.vertical;
                let (start_join, end_join) = if flip { (rule_end, rule_start) } else { (rule_start, rule_end) };
                let start_inset = self.inset_px(if self.join_active(start_join) { junction_start } else { cap_start }, start_join);
                let end_inset = self.inset_px(if self.join_active(end_join) { junction_end } else { cap_end }, end_join);
                let (from, to) = if flip { (rule_from + end_inset, rule_to - start_inset) } else { (rule_from + start_inset, rule_to - end_inset) };
                if to <= from {
                    continue;
                }
                // Map from the container's logical border-box space to physical space, then snap:
                // thickness to whole device pixels, bar centered in the gap, ends to whole pixels.
                let mut thickness = (width * scale).round().max(1.0);
                let (horizontal, across, p_from, p_to) = if !vertical_wm {
                    let center_px = rule.center * scale;
                    let outwards = rule.snap_outwards && style == BorderStyle::Solid && (width - rule.gap_half * 2.0).abs() <= 0.5;
                    let across = if outwards {
                        ((rule.center - rule.gap_half) * scale).round()
                    } else {
                        (center_px - thickness / 2.0).round()
                    };
                    if outwards {
                        thickness = (((rule.center + rule.gap_half) * scale).round() - across).max(thickness);
                    }
                    (!rule.vertical, across, (from * scale).round(), (to * scale).round())
                } else if rule.vertical {
                    // Logical vertical (constant logical x, running along logical y/block) ->
                    // physical horizontal (constant physical y, running along physical x).
                    let across = (rule.center * scale - thickness / 2.0).round();
                    let (pf, pt) = if vertical_lr { (from, to) } else { (phys_width - to, phys_width - from) };
                    (true, across, (pf * scale).round(), (pt * scale).round())
                } else {
                    // Logical horizontal (constant logical y/block, running along logical x/inline) ->
                    // physical vertical (constant physical x, running along physical y).
                    let phys_center = if vertical_lr { rule.center } else { phys_width - rule.center };
                    let across = (phys_center * scale - thickness / 2.0).round();
                    (false, across, (from * scale).round(), (to * scale).round())
                };
                if p_to <= p_from {
                    continue;
                }
                if merge_solid && style == BorderStyle::Solid {
                    if let Some(entry) = solid_runs.iter_mut().find(|e| e.1 == horizontal && e.2 == across && e.3 == thickness && e.4 == color) {
                        entry.5.push((p_from, p_to));
                    } else {
                        solid_runs.push((rule.index, horizontal, across, thickness, color, vec![(p_from, p_to)]));
                    }
                } else {
                    let rect = if horizontal {
                        Rect::new(p_from, across, p_to, across + thickness)
                    } else {
                        Rect::new(across, p_from, across + thickness, p_to)
                    };
                    let visible = if horizontal { (seen_x.0 - rect.x0, seen_x.1 - rect.x0) } else { (seen_y.0 - rect.y0, seen_y.1 - rect.y0) };
                    self.draw_rule(scene, rect, horizontal, style, color, visible);
                }
            }
            for (_, horizontal, across, thickness, color, mut intervals) in solid_runs {
                intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut merged: Vec<(f64, f64)> = Vec::with_capacity(intervals.len());
                for (a, b) in intervals {
                    if let Some(last) = merged.last_mut()
                        && a <= last.1
                    {
                        last.1 = last.1.max(b);
                    } else {
                        merged.push((a, b));
                    }
                }
                for (p_from, p_to) in merged {
                    let rect = if horizontal {
                        Rect::new(p_from, across, p_to, across + thickness)
                    } else {
                        Rect::new(across, p_from, across + thickness, p_to)
                    };
                    let visible = if horizontal { (seen_x.0 - rect.x0, seen_x.1 - rect.x0) } else { (seen_y.0 - rect.y0, seen_y.1 - rect.y0) };
                    self.draw_rule(scene, rect, horizontal, BorderStyle::Solid, color, visible);
                }
            }
        }
    }

    /// The gaps of a flex container: between the items of each line (as tall, or wide, as the line)
    /// and between the lines (as wide, or tall, as the content box).
    fn flex_gap_rules(&self, out: &mut Vec<GapRule>) {
        let Some(info) = self.node.flex_lines() else { return };
        let dom = self.context.dom.as_ref();
        let tree = dom.tree();
        let wm = self.style.writing_mode;
        let (width, height, inset_left, inset_right, inset_top, inset_bottom) = if !wm.is_vertical() {
            let layout = self.node.unrounded_layout();
            let inset = (layout.padding + layout.border + self.node.gutter_insets()).map(f64::from);
            (layout.size.width as f64, layout.size.height as f64, inset.left, inset.right, inset.top, inset.bottom)
        } else {
            let layout = self.node.final_layout();
            let inset = (layout.padding + layout.border + self.node.gutter_insets()).map(f64::from);
            let (top, bottom) = if wm.is_vertical_lr() { (inset.left, inset.right) } else { (inset.right, inset.left) };
            (layout.size.height as f64, layout.size.width as f64, inset.top, inset.bottom, top, bottom)
        };
        let column = self.style.get_column();
        let flex_direction = match taffy::FlexboxContainerStyle::flex_direction(&self.node.layout_style()) {
            taffy::FlexDirection::Row => FlexDirection::Row,
            taffy::FlexDirection::RowReverse => FlexDirection::RowReverse,
            taffy::FlexDirection::Column => FlexDirection::Column,
            taffy::FlexDirection::ColumnReverse => FlexDirection::ColumnReverse,
        };
        let row = matches!(flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        // Whether the items run from the end of the main axis (the gaps of a line are counted from there).
        let inline_rtl = self.inline_is_reversed();
        let main_reversed = match flex_direction {
            FlexDirection::Row => inline_rtl,
            FlexDirection::RowReverse => !inline_rtl,
            FlexDirection::Column => false,
            FlexDirection::ColumnReverse => true,
        };
        // The content box along the main axis: where the rules between lines reach.
        let content = if row { (inset_left, width - inset_right) } else { (inset_top, height - inset_bottom) };
        // `rule-break` of the rules between lines (`normal` is `none` for a flex container: css-gaps-1 §3.2).
        let cross_break = if row { column.row_rule_break } else { column.column_rule_break };
        // The lines in flex order (a wrap-reverse container has its first line last on the screen): a
        // list of rules is counted along them (WPT css-gaps `flex-gap-decorations-multi-value-wrap-reverse-uneven-lines`).
        let lines = &info.lines;
        let spans: Vec<(f64, f64)> = lines.iter().map(|line| (line.cross_start as f64, (line.cross_start + line.cross_size) as f64)).collect();
        // The gaps between the items of each line, along the main axis: the space between the margin
        // boxes of two neighbours, `None` where they overlap.
        let regions: Vec<Vec<Option<(f64, f64)>>> = lines
            .iter()
            .map(|line| {
                let mut items: Vec<(f64, f64)> = line
                    .items
                    .iter()
                    .filter_map(|id| {
                        let element = tree[dom_node_id(*id)].element_data()?;
                        let laid = &element.layout_data().unrounded_layout;
                        let (start, size, before, after) = if row {
                            (laid.location.x, laid.size.width, laid.margin.left, laid.margin.right)
                        } else {
                            (laid.location.y, laid.size.height, laid.margin.top, laid.margin.bottom)
                        };
                        // (A negative margin does not widen the gap: WPT css-gaps `flex-gap-decorations-027`.)
                        Some(((start - before.max(0.0)) as f64, (start + size + after.max(0.0)) as f64))
                    })
                    .collect();
                items.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut gaps: Vec<Option<(f64, f64)>> = items.windows(2).map(|pair| (pair[1].0 >= pair[0].1).then_some((pair[0].1, pair[1].0))).collect();
                if main_reversed {
                    gaps.reverse();
                }
                gaps
            })
            .collect();
        // Each line has its own gaps (css-gaps-1 §3.1), counted on from those of the lines before it.
        let mut first_gap = Vec::with_capacity(regions.len());
        let mut most = 0;
        for line in &regions {
            first_gap.push(most);
            most += line.len();
        }
        let lines_total = spans.len().saturating_sub(1);
        // The gaps between lines.
        let cross: Vec<Option<(f64, f64)>> = spans
            .windows(2)
            .map(|pair| {
                let (lo, hi) = between(pair[0], pair[1]);
                (hi >= lo).then_some((lo, hi))
            })
            .collect();
        for (i, gap) in cross.iter().enumerate() {
            let Some((lo, hi)) = *gap else { continue };
            let center = (lo + hi) / 2.0;
            let gap_half = (hi - lo) / 2.0;
            let rule = |from: f64, to: f64, start: Option<Join>, end: Option<Join>| GapRule { row, vertical: !row, index: i, total: lines_total, center, gap_half, from, to, start, end, snap_outwards: false };
            if cross_break != RuleBreak::Intersection {
                out.push(rule(content.0, content.1, None, None));
                continue;
            }
            // `intersection`: the rule is cut at every crossing gap of the lines on both sides of it,
            // ordered by gap midpoint (two overlapping gaps from adjacent lines keep their own
            // intersections rather than merging into one giant notch).
            let mut notches: Vec<(f64, f64, usize)> = Vec::new();
            for line in [i, i + 1] {
                for (j, region) in regions[line].iter().enumerate() {
                    if let Some((a, b)) = *region
                        && self.rule_on(!row, first_gap[line] + j, most)
                    {
                        notches.push((a, b, first_gap[line] + j));
                    }
                }
            }
            let use_overlap_join = if row {
                matches!(column.row_rule_inset_junction_start, GenericRuleInset::OverlapJoin)
                    || matches!(column.row_rule_inset_junction_end, GenericRuleInset::OverlapJoin)
            } else {
                matches!(column.column_rule_inset_junction_start, GenericRuleInset::OverlapJoin)
                    || matches!(column.column_rule_inset_junction_end, GenericRuleInset::OverlapJoin)
            };
            let notches: Vec<(f64, f64, usize)> = if use_overlap_join {
                notches.sort_by(|x, y| ((x.0 + x.1) * 0.5).total_cmp(&((y.0 + y.1) * 0.5)));
                let mut deduped: Vec<(f64, f64, usize)> = Vec::with_capacity(notches.len());
                for notch in notches {
                    let mid = (notch.0 + notch.1) * 0.5;
                    if let Some(last) = deduped.last_mut()
                        && (mid - (last.0 + last.1) * 0.5).abs() <= 1e-3
                    {
                        if notch.1 - notch.0 > last.1 - last.0 {
                            *last = notch;
                        }
                    } else {
                        deduped.push(notch);
                    }
                }
                deduped
            } else {
                notches.sort_by(|x, y| x.0.total_cmp(&y.0));
                let mut merged: Vec<(f64, f64, usize)> = Vec::with_capacity(notches.len());
                for notch in notches {
                    if let Some(last) = merged.last_mut()
                        && notch.0 <= last.1
                    {
                        last.1 = last.1.max(notch.1);
                    } else {
                        merged.push(notch);
                    }
                }
                merged
            };
            let mut at = content.0;
            let mut after: Option<Join> = None;
            for (a, b, j) in notches {
                if (!use_overlap_join && b <= at) || b <= content.0 || a >= content.1 {
                    continue;
                }
                let join = Join { gap: b - a, row: !row, index: j, total: most, touched: true };
                if use_overlap_join || a > at {
                    out.push(rule(at, a, after, Some(join)));
                }
                at = b;
                after = Some(join);
            }
            if use_overlap_join || content.1 > at {
                out.push(rule(at, content.1, after, None));
            }
        }
        // The gaps between the items of a line: a rule runs the line's cross size and ends there, where
        // the gap to the next line begins, a junction with the rule of that gap (WPT css-gaps
        // `flex-gap-decorations-009`, `-045`: it does not go on into the other rule, and `-059`: the space
        // `align-content` adds around lines is no junction).
        for (k, line_regions) in regions.iter().enumerate() {
            let (from, to) = spans[k];
            let before = if k > 0 { cross[k - 1].map(|(lo, hi)| Join { gap: hi - lo, row, index: k - 1, total: lines_total, touched: true }) } else { None };
            let after = cross.get(k).copied().flatten().map(|(lo, hi)| Join { gap: hi - lo, row, index: k, total: lines_total, touched: true });
            // (The ends of the rule are the low and high ones; the neighbour in flex order is on the high side
            // unless the lines run the other way.)
            let (start, end) = if spans.len() > 1 && spans[0].0 > spans[1].0 { (after, before) } else { (before, after) };
            if to <= from {
                continue;
            }
            for (j, region) in line_regions.iter().enumerate() {
                let Some((a, b)) = *region else { continue };
                out.push(GapRule { row: !row, vertical: row, index: first_gap[k] + j, total: most, center: (a + b) / 2.0, gap_half: (b - a) / 2.0, from, to, start, end, snap_outwards: false });
            }
        }
    }

    /// The gaps of a grid container (including subgrids): between each two tracks, along the tracks,
    /// and not where an item spans the gap (css-gaps-1 §3.3: `rule-break: normal` stops at an item
    /// that spans it).
    fn grid_gap_rules(&self, out: &mut Vec<GapRule>) {
        let taffy::DetailedLayoutInfo::Grid(info) = &self.element.detailed_layout_info else { return };
        // The tracks that are there: the gutters of collapsed `auto-fit` tracks overlap, a gap is
        // between the tracks on both sides of them.
        let column_tracks = live_tracks(info.columns.positions.len(), &info.columns.collapsed_tracks);
        let row_tracks = live_tracks(info.rows.positions.len(), &info.rows.collapsed_tracks);
        let cols: Vec<(f64, f64)> = column_tracks.iter().map(|&i| (info.columns.positions[i].start as f64, info.columns.positions[i].end as f64)).collect();
        let rows: Vec<(f64, f64)> = row_tracks.iter().map(|&i| (info.rows.positions[i].start as f64, info.rows.positions[i].end as f64)).collect();
        let (nc, nr) = (cols.len(), rows.len());
        // (A grid with this many cells is not painted with rules.)
        if nc == 0 || nr == 0 || (nc < 2 && nr < 2) || nc.saturating_mul(nr) > 1 << 22 {
            return;
        }
        // Which cells hold an item, whether an item spans the column gap `g` in row `r` (`[g * nr + r]`),
        // and the row gap `h` in column `c` (`[h * nc + c]`).
        let mut occupied = vec![false; nc * nr];
        let mut column_spanned = vec![false; (nc - 1) * nr];
        let mut row_spanned = vec![false; (nr - 1) * nc];
        // (An item's 1-based grid lines of the whole grid, implicit tracks included, as the live tracks it covers.)
        let covered = |live: &[usize], start: u16, end: u16| {
            let (start, end) = ((start as usize).saturating_sub(1), (end as usize).saturating_sub(1));
            (live.partition_point(|&i| i < start), live.partition_point(|&i| i < end))
        };
        for item in &info.items {
            let (c0, c1) = covered(&column_tracks, item.column_start, item.column_end);
            let (r0, r1) = covered(&row_tracks, item.row_start, item.row_end);
            if c1 <= c0 || r1 <= r0 {
                continue;
            }
            for r in r0..r1 {
                occupied[r * nc + c0..r * nc + c1].fill(true);
            }
            for g in c0..c1.saturating_sub(1) {
                column_spanned[g * nr + r0..g * nr + r1].fill(true);
            }
            for h in r0..r1.saturating_sub(1) {
                row_spanned[h * nc + c0..h * nc + c1].fill(true);
            }
        }
        let column = self.style.get_column();
        let (column_gaps, row_gaps) = (nc - 1, nr - 1);
        let inline_rtl = self.inline_is_reversed();
        // Whether a rule is painted in column gap `g` beside row `r`, and in row gap `h` beside column `c`.
        let column_painted = |g: usize, r: usize| {
            self.rule_on(false, g, column_gaps) && shows(column.column_rule_visibility_items, occupied[r * nc + g], occupied[r * nc + g + 1])
        };
        let row_painted = |h: usize, c: usize| {
            self.rule_on(true, h, row_gaps) && shows(column.row_rule_visibility_items, occupied[h * nc + c], occupied[(h + 1) * nc + c])
        };
        for g in 0..column_gaps {
            let (lo, hi) = between(cols[g], cols[g + 1]);
            if hi < lo {
                continue;
            }
            let bands: Vec<Band> = (0..nr)
                .map(|r| Band {
                    from: rows[r].0,
                    to: rows[r].1,
                    exists: !column_spanned[g * nr + r],
                    visible: shows(column.column_rule_visibility_items, occupied[r * nc + g], occupied[r * nc + g + 1]),
                })
                .collect();
            let junctions: Vec<Junction> = (0..row_gaps)
                .map(|j| {
                    let (left, right) = (!row_spanned[j * nc + g], !row_spanned[j * nc + g + 1]);
                    let (jlo, jhi) = between(rows[j], rows[j + 1]);
                    Junction {
                        left,
                        right,
                        touched: (left && row_painted(j, g)) || (right && row_painted(j, g + 1)),
                        gap: (jhi - jlo).max(0.0),
                    }
                })
                .collect();
            Self::grid_pieces(out, false, g, column_gaps, (lo + hi) / 2.0, (hi - lo) / 2.0, column.column_rule_break, &bands, &junctions, false);
        }
        for h in 0..row_gaps {
            let (lo, hi) = between(rows[h], rows[h + 1]);
            if hi < lo {
                continue;
            }
            let bands: Vec<Band> = (0..nc)
                .map(|c| Band {
                    from: cols[c].0,
                    to: cols[c].1,
                    exists: !row_spanned[h * nc + c],
                    visible: shows(column.row_rule_visibility_items, occupied[h * nc + c], occupied[(h + 1) * nc + c]),
                })
                .collect();
            let junctions: Vec<Junction> = (0..column_gaps)
                .map(|j| {
                    let (above, below) = (!column_spanned[j * nr + h], !column_spanned[j * nr + h + 1]);
                    let (jlo, jhi) = between(cols[j], cols[j + 1]);
                    Junction {
                        left: above,
                        right: below,
                        touched: (above && column_painted(j, h)) || (below && column_painted(j, h + 1)),
                        gap: (jhi - jlo).max(0.0),
                    }
                })
                .collect();
            Self::grid_pieces(out, true, h, row_gaps, (lo + hi) / 2.0, (hi - lo) / 2.0, column.row_rule_break, &bands, &junctions, inline_rtl);
        }
    }

    /// The rules of one grid gap (css-gaps-1 §3.3): runs of the bands where a rule shows (an item that
    /// spans the gap ends a run, but for `none`, which runs behind it).
    #[allow(clippy::too_many_arguments)]
    fn grid_pieces(out: &mut Vec<GapRule>, row: bool, index: usize, total: usize, center: f64, gap_half: f64, mode: RuleBreak, bands: &[Band], junctions: &[Junction], reversed: bool) {
        let painted = |band: &Band| if mode == RuleBreak::None { band.visible } else { band.exists && band.visible };
        // A rule's end at junction `j`: present whenever a crossing gap exists on at least one side
        // (`touched` distinguishes a real junction with a painted crossing rule from a dangling cap).
        let join = |j: usize| {
            (junctions[j].left || junctions[j].right).then_some(Join {
                gap: junctions[j].gap,
                row: !row,
                index: j,
                total: junctions.len(),
                touched: junctions[j].touched,
            })
        };
        // Whether a rule goes on through a junction: `none` and `normal` go on (a rule that an item
        // spans ends there instead: the band after it is not painted), `intersection` stops wherever
        // another gap meets it (WPT css-gaps `grid-gap-decorations-column-rule-between-spanning-items`:
        // a row rule runs on past the column gap that an item spans below it).
        let goes_on = |junction: &Junction| match mode {
            RuleBreak::None | RuleBreak::Normal => true,
            RuleBreak::Intersection => !junction.left && !junction.right,
        };
        let mut i = 0;
        while i < bands.len() {
            if !painted(&bands[i]) {
                i += 1;
                continue;
            }
            let first = i;
            while i + 1 < bands.len() && painted(&bands[i + 1]) && goes_on(&junctions[i]) {
                i += 1;
            }
            let j_first = if first > 0 { join(first - 1) } else { None };
            let j_last = if i + 1 < bands.len() { join(i) } else { None };
            let (from, to, start, end) = if reversed {
                (bands[i].from, bands[first].to, j_last, j_first)
            } else {
                (bands[first].from, bands[i].to, j_first, j_last)
            };
            out.push(GapRule { row, vertical: !row, index, total, center, gap_half, from, to, start, end, snap_outwards: false });
            i += 1;
        }
    }

    /// The column and row gap rules of a multi-column container (css-gaps-1 §3):
    /// each row of columns is a band along the block axis, spanners act like full-width spanning
    /// items (`rule-break: normal` stops at them, `none` crosses them), and empty columns up to
    /// the container's used column count are included for `rule-visibility-items: all | around`.
    fn multicol_gap_rules(&self, out: &mut Vec<GapRule>) {
        let (columns, vertical_wm) = match self.context.dom.column_fragments(self.node.id) {
            Some(columns) => (columns, false),
            None => match self.node.vertical_column_fragments() {
                Some((columns, _)) => (columns, true),
                None => return,
            },
        };
        if columns.fragments.is_empty() {
            return;
        }
        struct MulticolRow {
            top: f64,
            bottom: f64,
            has_spanner_before: bool,
            cols: Vec<(f64, f64, bool)>,
        }
        let mut col_rows: Vec<MulticolRow> = Vec::new();
        let mut spanner_before_next = false;
        for fragment in &columns.fragments {
            if fragment.spanner {
                if !col_rows.is_empty() {
                    spanner_before_next = true;
                }
                continue;
            }
            let exact = fragment.exact_x.is_finite();
            let fractional_exact = exact && (fragment.exact_x - fragment.exact_x.round()).abs() > 1e-3;
            let x = if exact { fragment.exact_x as f64 } else { fragment.x as f64 };
            let w = fragment.width as f64;
            let same_row = !spanner_before_next
                && col_rows.last().is_some_and(|row| (row.top - fragment.top as f64).abs() <= 0.5);
            if same_row {
                if let Some(row) = col_rows.last_mut() {
                    row.bottom = row.bottom.max((fragment.top + fragment.height) as f64);
                    row.cols.push((x, w, fractional_exact));
                }
            } else {
                col_rows.push(MulticolRow {
                    top: fragment.top as f64,
                    bottom: (fragment.top + fragment.height) as f64,
                    has_spanner_before: spanner_before_next,
                    cols: vec![(x, w, fractional_exact)],
                });
                spanner_before_next = false;
            }
        }
        let nr = col_rows.len();
        if nr == 0 {
            return;
        }
        let col_w = col_rows[0].cols[0].1;
        let layout = self.node.final_layout();
        let inset = (layout.padding + layout.border + self.node.gutter_insets()).map(f64::from);
        let (content_start, content_end) = if !vertical_wm {
            (inset.left, layout.size.width as f64 - inset.right)
        } else {
            (inset.top, layout.size.height as f64 - inset.bottom)
        };
        let inline_size = (content_end - content_start).max(0.0);
        // Used column gap: from any row with >= 2 columns, else resolved from `column-gap`.
        let col_gap = col_rows
            .iter()
            .find(|r| r.cols.len() >= 2)
            .map(|r| {
                let (lo, hi) = between((r.cols[0].0, r.cols[0].0 + r.cols[0].1), (r.cols[1].0, r.cols[1].0 + r.cols[1].1));
                (hi - lo).max(0.0)
            })
            .unwrap_or_else(|| match &self.style.get_position().column_gap {
                style::values::generics::length::GenericLengthPercentageOrNormal::Normal => {
                    self.style.slow_clone_font_size().used_size().px() as f64
                }
                style::values::generics::length::GenericLengthPercentageOrNormal::LengthPercentage(lp) => {
                    lp.0.resolve(CSSPixelLength::new(inline_size as f32)).px() as f64
                }
            });
        let col_stride = col_w + col_gap;
        let used_cols = if col_stride > 0.5 {
            ((inline_size + col_gap + 0.5) / col_stride).floor().max(1.0) as usize
        } else {
            1
        };
        let max_row_cols = col_rows.iter().map(|r| r.cols.len()).max().unwrap_or(0);
        let nc = used_cols.max(max_row_cols);
        if nc == 0 || (nc < 2 && nr < 2) {
            return;
        }
        let inline_rtl = self.inline_is_reversed();
        let mut cols = Vec::with_capacity(nc);
        let mut cols_exact = Vec::with_capacity(nc);
        for c in 0..nc {
            if let Some(&(x, w, exact)) = col_rows.iter().find_map(|r| r.cols.get(c)) {
                cols.push((x, x + w));
                cols_exact.push(exact);
            } else {
                let x = if inline_rtl {
                    content_end - c as f64 * col_stride - col_w
                } else {
                    content_start + c as f64 * col_stride
                };
                cols.push((x, x + col_w));
                cols_exact.push(false);
            }
        }
        let mut occupied = vec![false; nr * nc];
        for (r, row) in col_rows.iter().enumerate() {
            for c in 0..row.cols.len().min(nc) {
                occupied[r * nc + c] = true;
            }
        }
        let explicit_col_height = match &self.style.get_column().column_height {
            style::values::generics::length::LengthPercentageOrAuto::LengthPercentage(lp) => {
                Some(lp.0.px() as f64)
            }
            style::values::generics::length::LengthPercentageOrAuto::Auto => None,
        };
        let mut row_gap_index: Vec<Option<usize>> = Vec::with_capacity(nr.saturating_sub(1));
        let mut total_row_gaps = 0usize;
        let mut cum_row_h = col_rows[0].bottom - col_rows[0].top;
        for h in 0..nr.saturating_sub(1) {
            let gap_h = col_rows[h + 1].top - col_rows[h].bottom;
            let is_continuation = !col_rows[h + 1].has_spanner_before
                && gap_h <= 0.5
                && explicit_col_height.is_some_and(|ch| cum_row_h < ch - 0.5);
            if col_rows[h + 1].has_spanner_before || is_continuation {
                row_gap_index.push(None);
                if is_continuation {
                    cum_row_h += col_rows[h + 1].bottom - col_rows[h + 1].top;
                } else {
                    cum_row_h = col_rows[h + 1].bottom - col_rows[h + 1].top;
                }
            } else {
                row_gap_index.push(Some(total_row_gaps));
                total_row_gaps += 1;
                cum_row_h = col_rows[h + 1].bottom - col_rows[h + 1].top;
            }
        }
        let column = self.style.get_column();
        let column_gaps = nc - 1;
        // Column rules: between each adjacent pair of columns, broken at spanners (`normal`/`intersection`)
        // and at row gaps (`intersection`).
        for g in 0..column_gaps {
            let (lo, hi) = between(cols[g], cols[g + 1]);
            if hi < lo {
                continue;
            }
            let center = (lo + hi) / 2.0;
            let snap_outwards = cols_exact[g] && cols_exact[g + 1] && !vertical_wm;
            let bands: Vec<Band> = (0..nr)
                .map(|r| Band {
                    from: col_rows[r].top,
                    to: col_rows[r].bottom,
                    exists: true,
                    visible: shows_multicol(column.column_rule_visibility_items, occupied[r * nc + g], occupied[r * nc + g + 1]),
                })
                .collect();
            let mode = column.column_rule_break;
            let in_overflow_cols = g >= used_cols.saturating_sub(1);
            let mut i = 0;
            while i < nr {
                if !bands[i].visible {
                    i += 1;
                    continue;
                }
                let first = i;
                while i + 1 < nr
                    && bands[i + 1].visible
                    && (mode == RuleBreak::None || (in_overflow_cols && col_rows[i + 1].has_spanner_before))
                {
                    i += 1;
                }
                let make_join = |j: usize| -> Option<Join> {
                    let rgi = row_gap_index[j]?;
                    let left_vis = shows_multicol(column.row_rule_visibility_items, occupied[j * nc + g], occupied[(j + 1) * nc + g]);
                    let right_vis = shows_multicol(column.row_rule_visibility_items, occupied[j * nc + g + 1], occupied[(j + 1) * nc + g + 1]);
                    let touched = self.rule_on(true, rgi, total_row_gaps) && (left_vis || right_vis);
                    let gap = (col_rows[j + 1].top - col_rows[j].bottom).max(0.0);
                    Some(Join { gap, row: true, index: rgi, total: total_row_gaps, touched })
                };
                let start = if first > 0 { make_join(first - 1) } else { None };
                let end = if i + 1 < nr { make_join(i) } else { None };
                out.push(GapRule {
                    row: false,
                    vertical: true,
                    index: g,
                    total: column_gaps,
                    center,
                    gap_half: (hi - lo) / 2.0,
                    from: bands[first].from,
                    to: bands[i].to,
                    start,
                    end,
                    snap_outwards,
                });
                i += 1;
            }
        }
        // Row rules: between each adjacent pair of non-spanner rows.
        for h in 0..nr.saturating_sub(1) {
            let Some(rgi) = row_gap_index[h] else { continue };
            let (lo, hi) = (col_rows[h].bottom, col_rows[h + 1].top);
            if hi < lo {
                continue;
            }
            let bands: Vec<Band> = (0..nc)
                .map(|c| Band {
                    from: cols[c].0,
                    to: cols[c].1,
                    exists: true,
                    visible: shows_multicol(column.row_rule_visibility_items, occupied[h * nc + c], occupied[(h + 1) * nc + c]),
                })
                .collect();
            let junctions: Vec<Junction> = (0..column_gaps)
                .map(|j| {
                    let above_vis = shows_multicol(column.column_rule_visibility_items, occupied[h * nc + j], occupied[h * nc + j + 1]);
                    let below_vis = shows_multicol(column.column_rule_visibility_items, occupied[(h + 1) * nc + j], occupied[(h + 1) * nc + j + 1]);
                    let (jlo, jhi) = between(cols[j], cols[j + 1]);
                    Junction {
                        left: above_vis,
                        right: below_vis,
                        touched: self.rule_on(false, j, column_gaps) && (above_vis || below_vis),
                        gap: (jhi - jlo).max(0.0),
                    }
                })
                .collect();
            Self::grid_pieces(out, true, rgi, total_row_gaps, (lo + hi) / 2.0, (hi - lo) / 2.0, column.row_rule_break, &bands, &junctions, inline_rtl);
        }
    }
}
