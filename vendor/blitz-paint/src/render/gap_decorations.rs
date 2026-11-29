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
//! - the row rules are painted over the column rules (`rule-overlap`, the initial `row-over-column`).
//!
//! Not painted yet: `rule-break: none | intersection`, `rule-visibility-items`, the inset
//! properties, vertical writing modes, and rules in a fragmented container.

use super::ElementCx;
use crate::color::ToColorColor;
use anyrender::PaintScene;
use blitz_dom::{CopyStyleGetters, dom_node_id};
use kurbo::Rect;
use style::computed_values::flex_direction::T as FlexDirection;
use style::values::computed::BorderStyle;
use style::values::computed::column::RuleOverlap;
use style::values::specified::box_::DisplayInside;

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
    /// Where the bar starts and ends, along it.
    from: f64,
    to: f64,
}

/// The space between two intervals of one axis (empty, with `lo > hi`, when they overlap).
fn between(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    if b.0 >= a.1 { (a.1, b.0) } else { (b.1, a.0) }
}

impl ElementCx<'_, '_> {
    /// The gap rules of a flex or grid container, clipped to `clip_rect` (screen space) for the
    /// marks of a dotted or dashed one.
    pub(super) fn draw_gap_rules(&self, scene: &mut impl PaintScene, clip_rect: Rect) {
        let inside = self.style.clone_display().inside();
        let flex = inside == DisplayInside::Flex;
        if !(flex || inside == DisplayInside::Grid) || self.style.writing_mode.is_vertical() || !self.node.paints_gap_rules() {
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
        // The visible part of the element's space (device px), for dotted and dashed rules.
        let screen = kurbo::Affine::translate((-self.context.initial_x, -self.context.initial_y));
        let visible = (screen * self.transform).inverse().transform_rect_bbox(clip_rect);
        let bound = |from: f64, to: f64| (if from.is_nan() { f64::NEG_INFINITY } else { from }, if to.is_nan() { f64::INFINITY } else { to });
        let (seen_x, seen_y) = (bound(visible.x0, visible.x1), bound(visible.y0, visible.y1));
        // css-gaps-1 §3.5 `rule-overlap`: the decorations of one direction are painted above the other's.
        let rows_over = column.rule_overlap == RuleOverlap::RowOverColumn;
        for pass in 0..2 {
            let row_pass = (pass == 1) == rows_over;
            for rule in rules.iter().filter(|rule| rule.row == row_pass) {
                let (style, width, color) = if rule.row {
                    (
                        *column.row_rule_style.for_gap(rule.index, rule.total),
                        column.row_rule_width.for_gap(rule.index, rule.total).0.to_f64_px(),
                        column.row_rule_color.for_gap(rule.index, rule.total).resolve_to_absolute(&self.style.clone_color()).as_srgb_color(),
                    )
                } else {
                    (
                        *column.column_rule_style.for_gap(rule.index, rule.total),
                        column.column_rule_width.for_gap(rule.index, rule.total).0.to_f64_px(),
                        column.column_rule_color.for_gap(rule.index, rule.total).resolve_to_absolute(&self.style.clone_color()).as_srgb_color(),
                    )
                };
                if matches!(style, BorderStyle::None | BorderStyle::Hidden) || width <= 0.0 || color.components[3] <= 0.0 {
                    continue;
                }
                // As the column rules of a multi-column container are snapped: the thickness to whole
                // device pixels, the bar centred in the gap, its ends to whole pixels.
                let thickness = (width * scale).round().max(1.0);
                let across = (rule.center * scale - thickness / 2.0).round();
                let (from, to) = ((rule.from * scale).round(), (rule.to * scale).round());
                if to <= from {
                    continue;
                }
                let rect = if rule.vertical { Rect::new(across, from, across + thickness, to) } else { Rect::new(from, across, to, across + thickness) };
                let visible = if rule.vertical { (seen_y.0 - rect.y0, seen_y.1 - rect.y0) } else { (seen_x.0 - rect.x0, seen_x.1 - rect.x0) };
                self.draw_rule(scene, rect, !rule.vertical, style, color, visible);
            }
        }
    }

    /// The gaps of a flex container: between the items of each line (as tall, or wide, as the line)
    /// and between the lines (as wide, or tall, as the content box).
    fn flex_gap_rules(&self, out: &mut Vec<GapRule>) {
        let Some(info) = self.node.flex_lines() else { return };
        let dom = self.context.dom.as_ref();
        let tree = dom.tree();
        let layout = self.node.unrounded_layout();
        let inset = (layout.padding + layout.border + self.node.gutter_insets()).map(f64::from);
        let (width, height) = (layout.size.width as f64, layout.size.height as f64);
        let row = matches!(self.style.get_position().flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        let rtl = self.style.clone_direction() == style::computed_values::direction::T::Rtl;
        // The content box along the main axis: where the rules between lines reach.
        let content = if row { (inset.left, width - inset.right) } else { (inset.top, height - inset.bottom) };
        // The lines in physical order along the cross axis (a wrap-reverse container and a right-to-left
        // column lay them out last first).
        let mut lines: Vec<&taffy::FlexLineInfo> = info.lines.iter().collect();
        lines.sort_by(|a, b| a.cross_start.total_cmp(&b.cross_start));
        let spans: Vec<(f64, f64)> = lines.iter().map(|line| (line.cross_start as f64, (line.cross_start + line.cross_size) as f64)).collect();
        // Between two lines: a row rule in a row container (the lines are stacked down), else a column rule.
        let total = spans.len().saturating_sub(1);
        for (index, pair) in spans.windows(2).enumerate() {
            let (lo, hi) = between(pair[0], pair[1]);
            if hi < lo {
                continue;
            }
            out.push(GapRule { row, vertical: !row, index, total, center: (lo + hi) / 2.0, from: content.0, to: content.1 });
        }
        // Between two items of a line: a column rule in a row container, else a row rule. Each line has
        // its own gaps (css-gaps-1 §3.1), counted from the line's start, and a rule runs the line's cross
        // size and stops there, where the gap to the next line begins (§3.1: the endpoint of a junction is
        // where the crossing gap is entered; WPT css-gaps `flex-gap-decorations-045`, whose row rules
        // do not reach into the column rule they meet, and `-059`).
        for (line, &(from, to)) in lines.iter().zip(&spans) {
            if to <= from {
                continue;
            }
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
                    Some(((start - before) as f64, (start + size + after) as f64))
                })
                .collect();
            if items.len() < 2 {
                continue;
            }
            items.sort_by(|a, b| a.0.total_cmp(&b.0));
            let total = items.len() - 1;
            for (j, pair) in items.windows(2).enumerate() {
                // (Items that overlap leave no gap.)
                if pair[1].0 < pair[0].1 {
                    continue;
                }
                let index = if rtl && row { items.len() - 2 - j } else { j };
                out.push(GapRule { row: !row, vertical: row, index, total, center: (pair[0].1 + pair[1].0) / 2.0, from, to });
            }
        }
    }

    /// The gaps of a grid container: between each two tracks, along the tracks, and not where an
    /// item spans the gap (css-gaps-1 §3.3: `rule-break: normal` stops at an item that spans it).
    fn grid_gap_rules(&self, out: &mut Vec<GapRule>) {
        let taffy::DetailedLayoutInfo::Grid(info) = &self.element.detailed_layout_info else { return };
        // (Not painted yet: right-to-left grids (the tracks' order), subgrids (their axes' tracks are the
        // parent's) and grids with collapsed `auto-fit` tracks (the gutters of those overlap).)
        if self.style.clone_direction() == style::computed_values::direction::T::Rtl
            || info.columns.subgrid
            || info.rows.subgrid
            || !info.columns.collapsed_tracks.is_empty()
            || !info.rows.collapsed_tracks.is_empty()
        {
            return;
        }
        let (columns, rows) = (info.columns.positions.as_slice(), info.rows.positions.as_slice());
        let (column_gaps, row_gaps) = (columns.len().saturating_sub(1), rows.len().saturating_sub(1));
        if column_gaps == 0 && row_gaps == 0 {
            return;
        }
        // (A grid with this many cells is not painted with rules.)
        if columns.len().saturating_mul(rows.len()) > 1 << 22 {
            return;
        }
        // Whether an item spans the column gap `g` in row `r` (`[g * rows + r]`), or the row gap `h` in column `c`.
        let mut column_spanned = vec![false; column_gaps * rows.len()];
        let mut row_spanned = vec![false; row_gaps * columns.len()];
        for item in &info.items {
            // (1-based grid lines of the whole grid, implicit tracks included.)
            let span = |start: u16, end: u16, tracks: usize| {
                let start = (start as usize).saturating_sub(1).min(tracks);
                (start, (end as usize).saturating_sub(1).clamp(start, tracks))
            };
            let (c0, c1) = span(item.column_start, item.column_end, columns.len());
            let (r0, r1) = span(item.row_start, item.row_end, rows.len());
            for g in c0..c1.saturating_sub(1) {
                column_spanned[g * rows.len() + r0..g * rows.len() + r1].fill(true);
            }
            for h in r0..r1.saturating_sub(1) {
                row_spanned[h * columns.len() + c0..h * columns.len() + c1].fill(true);
            }
        }
        let extent = |tracks: &[taffy::Line<f32>], from: usize, to: usize| {
            (tracks[from].start.min(tracks[to].start) as f64, tracks[from].end.max(tracks[to].end) as f64)
        };
        let gap_center = |tracks: &[taffy::Line<f32>], g: usize| {
            let (lo, hi) = between((tracks[g].start as f64, tracks[g].end as f64), (tracks[g + 1].start as f64, tracks[g + 1].end as f64));
            (lo + hi) / 2.0
        };
        // A rule runs along every run of tracks that no item spans the gap of.
        let mut runs = |spanned: &[bool], along: &[taffy::Line<f32>], center: f64, vertical: bool, index: usize, total: usize| {
            let mut start = None;
            for i in 0..=along.len() {
                let open = i < along.len() && !spanned[i];
                match (open, start) {
                    (true, None) => start = Some(i),
                    (false, Some(first)) => {
                        let (from, to) = extent(along, first, i - 1);
                        out.push(GapRule { row: !vertical, vertical, index, total, center, from, to });
                        start = None;
                    }
                    _ => {}
                }
            }
        };
        for g in 0..column_gaps {
            runs(&column_spanned[g * rows.len()..(g + 1) * rows.len()], rows, gap_center(columns, g), true, g, column_gaps);
        }
        for h in 0..row_gaps {
            runs(&row_spanned[h * columns.len()..(h + 1) * columns.len()], columns, gap_center(rows, h), false, h, row_gaps);
        }
    }
}
