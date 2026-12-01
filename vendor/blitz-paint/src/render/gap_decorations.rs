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

/// The crossing gap at an endpoint of a rule that lies at a junction: its size along the rule
/// (CSS px), and which of the other direction's rules crosses (`RuleList::for_gap`).
#[derive(Clone, Copy)]
struct Join {
    gap: f64,
    row: bool,
    index: usize,
    total: usize,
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
    /// Where the bar starts and ends, along it, and what its ends are: a junction or a cap.
    from: f64,
    to: f64,
    start: Option<Join>,
    end: Option<Join>,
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

/// Whether `rule-visibility-items` lets a rule show beside two cells (css-gaps-1 §3.4); `normal` is
/// `all` for a grid.
fn shows(mode: RuleVisibilityItems, before: bool, after: bool) -> bool {
    match mode {
        RuleVisibilityItems::Normal | RuleVisibilityItems::All => true,
        RuleVisibilityItems::Around => before || after,
        RuleVisibilityItems::Between => before && after,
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

    /// An endpoint's inset (CSS px, positive inwards): `inset` where the rule ends at a cap, or at a
    /// junction `join` that something is painted at (css-gaps-1 §3.3: a percentage is of the crossing
    /// gap's width, 0 at a cap; `overlap-join` goes into the junction to the far edge of the crossing rule).
    fn inset_px(&self, inset: &style::values::computed::length::RuleInset, join: Option<Join>) -> f64 {
        let join = join.filter(|join| self.rule_on(join.row, join.index, join.total)).map(|join| {
            let column = self.style.get_column();
            let width = if join.row {
                column.row_rule_width.for_gap(join.index, join.total).0.to_f64_px()
            } else {
                column.column_rule_width.for_gap(join.index, join.total).0.to_f64_px()
            };
            (join.gap, width)
        });
        match inset {
            GenericRuleInset::LengthPercentage(length) => length.resolve(CSSPixelLength::new(join.map_or(0.0, |(gap, _)| gap) as f32)).px() as f64,
            GenericRuleInset::OverlapJoin => join.map_or(0.0, |(gap, width)| -(gap / 2.0 + width / 2.0)),
        }
    }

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
        let rtl = self.style.clone_direction() == style::computed_values::direction::T::Rtl;
        let unvisited = if blitz_dom::node::UnvisitedPaint::active() { None } else { self.style.pyro_unvisited_view() };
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
                let (style, width) = if rule.row {
                    (*column.row_rule_style.for_gap(rule.index, rule.total), column.row_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
                } else {
                    (*column.column_rule_style.for_gap(rule.index, rule.total), column.column_rule_width.for_gap(rule.index, rule.total).0.to_f64_px())
                };
                let color = self.gap_color(rule.row, rule.index, rule.total, unvisited.as_ref());
                if matches!(style, BorderStyle::None | BorderStyle::Hidden) || width <= 0.0 || color.components[3] <= 0.0 {
                    continue;
                }
                // The insets of its ends: the start end is the one nearest the start of the gap's axis
                // (a row rule starts at the right in a right-to-left container).
                let (cap_start, cap_end, junction_start, junction_end) = if rule.row {
                    (&column.row_rule_inset_cap_start, &column.row_rule_inset_cap_end, &column.row_rule_inset_junction_start, &column.row_rule_inset_junction_end)
                } else {
                    (&column.column_rule_inset_cap_start, &column.column_rule_inset_cap_end, &column.column_rule_inset_junction_start, &column.column_rule_inset_junction_end)
                };
                let flip = rtl && !rule.vertical;
                // (A junction is where another rule that is painted touches: else the end is a cap.)
                let live = |join: Option<Join>| join.filter(|join| self.rule_on(join.row, join.index, join.total));
                let (start_join, end_join) = if flip { (live(rule.end), live(rule.start)) } else { (live(rule.start), live(rule.end)) };
                let start_inset = self.inset_px(if start_join.is_some() { junction_start } else { cap_start }, start_join);
                let end_inset = self.inset_px(if end_join.is_some() { junction_end } else { cap_end }, end_join);
                let (from, to) = if flip { (rule.from + end_inset, rule.to - start_inset) } else { (rule.from + start_inset, rule.to - end_inset) };
                // As the column rules of a multi-column container are snapped: the thickness to whole
                // device pixels, the bar centred in the gap, its ends to whole pixels.
                let thickness = (width * scale).round().max(1.0);
                let across = (rule.center * scale - thickness / 2.0).round();
                let (from, to) = ((from * scale).round(), (to * scale).round());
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
        let column = self.style.get_column();
        let flex_direction = self.style.get_position().flex_direction;
        let row = matches!(flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        // Whether the items run from the end of the main axis (the gaps of a line are counted from there).
        let rtl = self.style.clone_direction() == style::computed_values::direction::T::Rtl;
        let main_reversed = match flex_direction {
            FlexDirection::Row => rtl,
            FlexDirection::RowReverse => !rtl,
            FlexDirection::Column => false,
            FlexDirection::ColumnReverse => true,
        };
        // The content box along the main axis: where the rules between lines reach.
        let content = if row { (inset.left, width - inset.right) } else { (inset.top, height - inset.bottom) };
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
            let rule = |from: f64, to: f64, start: Option<Join>, end: Option<Join>| GapRule { row, vertical: !row, index: i, total: lines_total, center, from, to, start, end };
            if cross_break != RuleBreak::Intersection {
                out.push(rule(content.0, content.1, None, None));
                continue;
            }
            // `intersection`: the rule is cut around the gaps of the lines on both sides of it.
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
            notches.sort_by(|x, y| x.0.total_cmp(&y.0));
            let mut merged: Vec<(f64, f64, usize)> = Vec::new();
            for notch in notches {
                if merged.last().is_some_and(|last| notch.0 <= last.1) {
                    if let Some(last) = merged.last_mut() {
                        last.1 = last.1.max(notch.1);
                    }
                } else {
                    merged.push(notch);
                }
            }
            let mut at = content.0;
            let mut after: Option<Join> = None;
            for (a, b, j) in merged {
                if b <= at || a >= content.1 {
                    continue;
                }
                let join = Join { gap: b - a, row: !row, index: j, total: most };
                if a > at {
                    out.push(rule(at, a, after, Some(join)));
                }
                at = b;
                after = Some(join);
            }
            if content.1 > at {
                out.push(rule(at, content.1, after, None));
            }
        }
        // The gaps between the items of a line: a rule runs the line's cross size and ends there, where
        // the gap to the next line begins, a junction with the rule of that gap (WPT css-gaps
        // `flex-gap-decorations-009`, `-045`: it does not go on into the other rule, and `-059`: the space
        // `align-content` adds around lines is no junction).
        for (k, line_regions) in regions.iter().enumerate() {
            let (from, to) = spans[k];
            let before = if k > 0 { cross[k - 1].map(|(lo, hi)| Join { gap: hi - lo, row, index: k - 1, total: lines_total }) } else { None };
            let after = cross.get(k).copied().flatten().map(|(lo, hi)| Join { gap: hi - lo, row, index: k, total: lines_total });
            // (The ends of the rule are the low and high ones; the neighbour in flex order is on the high side
            // unless the lines run the other way.)
            let (start, end) = if spans.len() > 1 && spans[0].0 > spans[1].0 { (after, before) } else { (before, after) };
            if to <= from {
                continue;
            }
            for (j, region) in line_regions.iter().enumerate() {
                let Some((a, b)) = *region else { continue };
                out.push(GapRule { row: !row, vertical: row, index: first_gap[k] + j, total: most, center: (a + b) / 2.0, from, to, start, end });
            }
        }
    }

    /// The gaps of a grid container: between each two tracks, along the tracks, and not where an
    /// item spans the gap (css-gaps-1 §3.3: `rule-break: normal` stops at an item that spans it).
    fn grid_gap_rules(&self, out: &mut Vec<GapRule>) {
        let taffy::DetailedLayoutInfo::Grid(info) = &self.element.detailed_layout_info else { return };
        // (Not painted yet: right-to-left grids (the tracks' order) and subgrids (their axes' tracks
        // are the parent's).)
        if self.style.clone_direction() == style::computed_values::direction::T::Rtl || info.columns.subgrid || info.rows.subgrid {
            return;
        }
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
                    Junction {
                        left,
                        right,
                        touched: (left && row_painted(j, g)) || (right && row_painted(j, g + 1)),
                        gap: (rows[j + 1].0 - rows[j].1).max(0.0),
                    }
                })
                .collect();
            Self::grid_pieces(out, false, g, column_gaps, (lo + hi) / 2.0, column.column_rule_break, &bands, &junctions);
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
                    Junction {
                        left: above,
                        right: below,
                        touched: (above && column_painted(j, h)) || (below && column_painted(j, h + 1)),
                        gap: (cols[j + 1].0 - cols[j].1).max(0.0),
                    }
                })
                .collect();
            Self::grid_pieces(out, true, h, row_gaps, (lo + hi) / 2.0, column.row_rule_break, &bands, &junctions);
        }
    }

    /// The rules of one grid gap (css-gaps-1 §3.3): runs of the bands where a rule shows (an item that
    /// spans the gap ends a run, but for `none`, which runs behind it).
    #[allow(clippy::too_many_arguments)]
    fn grid_pieces(out: &mut Vec<GapRule>, row: bool, index: usize, total: usize, center: f64, mode: RuleBreak, bands: &[Band], junctions: &[Junction]) {
        let painted = |band: &Band| if mode == RuleBreak::None { band.visible } else { band.exists && band.visible };
        // A rule's end at junction `j`: a junction where the other direction's rule touches, else a cap.
        let join = |j: usize| junctions[j].touched.then_some(Join { gap: junctions[j].gap, row: !row, index: j, total: junctions.len() });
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
            let start = if first > 0 { join(first - 1) } else { None };
            let end = if i + 1 < bands.len() { join(i) } else { None };
            out.push(GapRule { row, vertical: !row, index, total, center, from: bands[first].from, to: bands[i].to, start, end });
            i += 1;
        }
    }
}
