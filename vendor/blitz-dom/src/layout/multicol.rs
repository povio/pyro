//! pyro: CSS Multi-column Layout (<https://drafts.csswg.org/css-multicol/>).
//!
//! A multi-column container lays its content out once, in a strip one column wide (its flow
//! thread, as legacy WebKit's `RenderFlowThread`), picks where the strip breaks into columns, and
//! keeps each column as a fragment: a range of the strip shown at the column's place. Every box
//! keeps its one layout, in strip coordinates (the container's border box); paint (blitz-paint
//! `render/multicol.rs`), hit testing, the scrollable overflow and the geometry queries map them
//! through the fragments. A box a break goes through is drawn sliced, which is what
//! `box-decoration-break: slice` (the initial value) asks for: its borders, background and shadow
//! are cut at the break.
//!
//! Breaks (CSS Fragmentation 3):
//! - A line box, a replaced element, a scroll container, a table, a flex or grid container and a
//!   nested multi-column container are monolithic: a break goes before them, unless one is taller
//!   than a column, which is then cut where the column ends.
//! - A block container breaks between its children and anywhere through its own empty space
//!   (a tall empty box is cut where the column ends).
//! - `orphans`, `widows` and `break-inside: avoid` keep lines and boxes together where a column
//!   can hold them; balancing grows the columns until they can.
//! - Margins at a break are truncated: the column after a break between two blocks starts at the
//!   second one's border box.
//!
//! Columns are balanced (the shortest height that fits the content in `column-count` columns)
//! unless `column-fill: auto` and the height is definite. Content that does not fit the
//! container's height continues in columns past its inline end, as in Chromium.
//!
//! A column spanner (an in-flow block with `column-span: all` that is the container's child, or
//! a descendant through in-flow block boxes that make no formatting context of their own) is laid
//! out in the strip as wide as the container's content box (`LayoutPassState::column_spanners`)
//! and shown as a row of its own: the content before it is balanced into a row of columns above
//! it, the content after it into a row below.
//!
//! Not supported: `break-before`/
//! `break-after` forced column breaks, and vertical writing modes (the container is laid out as a
//! single column there).

use style::computed_values::column_fill::T as ColumnFill;
use style::properties::ComputedValues;
use style::values::computed::{ColumnSpan, Float, Length, Overflow};
use style::values::generics::column::ColumnCount;
use style::values::generics::length::{LengthPercentageOrAuto, LengthPercentageOrNormal};
use style::values::specified::BreakWithin;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use stylo_taffy::CopyStyleGetters as _;
use taffy::{
    AvailableSpace, CollapsibleMarginSet, CoreStyle as _, GridContainerStyle as _, LayoutInput, LayoutOutput, Line, MaybeMath as _,
    MaybeResolve as _, NodeId, OofPositioningArea, Point, Rect, RequestedAxis, ResolveOrZero as _, RunMode,
    ScrollableOverflow, Size, SizingMode, compute_block_layout,
};

use super::{LayoutPassState, resolve_calc_value};
use crate::{BaseDocument, Node, dom_node_id};

/// How many columns a container makes at most (its content is cut off past them).
const MAX_COLUMNS: usize = 1000;
/// pyro: how many column fragments one container makes at most, nested rows included (what is
/// left past them goes to its last column).
const MAX_FRAGMENTS: usize = 10_000;
/// pyro: a container's column fragments as they are made. [`FragmentSink::push`] is the only way
/// one is added: it checks and debits both the container's cap (`MAX_FRAGMENTS`) and the layout
/// pass's budget (`COLUMN_FRAGMENT_BUDGET`) before it adds anything. The last fragment either
/// allows is the rest of the strip from there (spanners and all), and nothing is added after it;
/// with the budget spent a container makes none (its strip is shown as it is, one column).
struct FragmentSink {
    fragments: Vec<ColumnFragment>,
    /// How many more the container may add.
    room: usize,
    /// What is left of the layout pass's budget (`LayoutPassState::column_fragment_budget`).
    budget: usize,
    closed: bool,
    /// The end of the strip, and the first column's left edge and width (the last fragment's).
    strip_end: f32,
    x: f32,
    width: f32,
    pb_left: f32,
}

impl FragmentSink {
    fn new(budget: usize, strip_end: f32, x: f32, width: f32, pb_left: f32) -> Self {
        let room = budget.min(MAX_FRAGMENTS);
        Self { fragments: Vec::new(), room, budget, closed: room == 0, strip_end, x, width, pb_left }
    }

    /// Whether nothing more is added (the last fragment is in, or there was no room at all).
    fn closed(&self) -> bool {
        self.closed
    }

    /// How many more fragments may be added (none once closed).
    fn room(&self) -> usize {
        if self.closed { 0 } else { self.room }
    }

    /// Adds `fragment`, or, where it takes the last room, one fragment holding the rest of the
    /// strip from its start; once closed, nothing.
    fn push(&mut self, fragment: ColumnFragment) {
        if self.closed || self.room == 0 || self.budget == 0 {
            self.closed = true;
            return;
        }
        self.room -= 1;
        self.budget -= 1;
        let fragment = if self.room == 0 || self.budget == 0 {
            self.closed = true;
            let start = fragment.start;
            ColumnFragment {
                start,
                end: f32::INFINITY,
                strip_end: f32::INFINITY,
                x: self.x,
                width: self.width,
                top: fragment.top,
                height: (self.strip_end - start).max(0.0),
                offset: Point { x: self.x - self.pb_left, y: fragment.top - start },
                spanner: false,
                extended: 0.0,
                exact_x: f32::NAN,
                block_rounding_error: 0.0,
            }
        } else {
            fragment
        };
        self.fragments.push(fragment);
    }

    /// The fragments, what is left of the budget, and whether it closed.
    fn finish(self) -> (Vec<ColumnFragment>, usize, bool) {
        (self.fragments, self.budget, self.closed)
    }
}

/// pyro: how many column fragments a layout pass makes in all its multi-column containers, nested
/// ones included (`LayoutPassState::column_fragment_budget`); past them a container makes none,
/// its strip shown as it is (`FragmentSink`; a page cannot make millions: a thousand columns in each of a thousand nested rows).
pub(crate) const COLUMN_FRAGMENT_BUDGET: usize = 200_000;
/// pyro: how many column fragments a layout pass makes in all, in the runs that only measure its
/// multi-column containers (`LayoutPassState::column_measure_budget`): each such run is held to
/// the pass's budget too, but a container measured again and again would make its fragments each
/// time. Past it a measured container makes none (its strip is measured as it is).
pub(crate) const MEASURE_FRAGMENT_BUDGET: usize = 1_000_000;

#[cfg(test)]
thread_local! {
    /// pyro: the fragments measure runs made (tests: `MEASURE_FRAGMENT_BUDGET` holds).
    static MEASURED_FRAGMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// pyro: the fragments rect mapping visited (tests: a rect visits the fragments it reaches).
    static MAPPED_FRAGMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SPANNER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// pyro: how many extra strip layouts the multi-column containers of one layout pass make to
/// fragment the ones nested in them (`LayoutPassState::nested_pass_budget`): nesting multiplies
/// them otherwise.
pub(crate) const NESTED_PASS_BUDGET: usize = 256;
/// Positions closer than this are the same (CSS px).
const EPSILON: f32 = 1.0 / 128.0;

/// Whether `style` makes its box a multi-column container: a `column-count` or `column-width`
/// other than `auto` on a block container (`block`, `flow-root`, `inline-block`, `list-item`). In
/// a vertical writing mode the container is laid out in its logical axes and its columns are shown
/// through the container's logical-to-physical column transform.
#[inline]
pub(crate) fn is_multicol_style(style: &ComputedValues) -> bool {
    if !style.get_column().is_multicol() {
        return false;
    }
    let display = style.clone_display();
    let block_container = match display.inside() {
        // pyro: a table cell is a block container too (Chromium makes it a multi-column one).
        DisplayInside::FlowRoot | DisplayInside::TableCell => true,
        DisplayInside::Flow => display.outside() == DisplayOutside::Block,
        _ => false,
    };
    block_container
}

/// The columns of a multi-column container, in its border-box coordinates (CSS px, rounded to
/// device pixels): the strip's block ranges and where each is shown.
#[derive(Debug, Clone, Default)]
pub struct ColumnFragments {
    /// In order: the first shows the strip from its start, the last to its end. Columns of one
    /// row share their `top`; a column spanner is a row of its own.
    pub fragments: Vec<ColumnFragment>,
    /// pyro: the repeated table headers and footers (CSS Tables 3 § 4.1 fragmentation; Chromium
    /// repeats a header or footer group that has `break-inside: avoid`): each a piece of the strip
    /// (the section's rows) shown again in a column the table goes on in, at the top for a header
    /// and the bottom for a footer. Painted like columns, but no column of the container: not
    /// among `fragments` (geometry and the column rules go by those).
    pub repeated: Vec<ColumnFragment>,
    /// pyro: the outer fragmentation this container was laid out in, as a multi-column container
    /// nested in another's columns (`LayoutPassState::nested_fragmentation`): the outer column
    /// height and how far down its column the box starts.
    pub nested: Option<(f32, f32, usize, f32)>,
    /// pyro: so nested, its first row (not at the top of its outer column) cannot hold its first
    /// column's content without breaking what is kept together or overflowing it: the outer
    /// container breaks before it instead.
    pub pushed: bool,
    /// pyro: where the strip's content ends (the last fragment's real end, which shows to the
    /// strip's end): see `BaseDocument::collect_breaks` on nested containers.
    pub strip_end: f32,
    pub first_after_spanner: std::collections::BTreeMap<crate::NodeId, usize>,
    pub run_wrappers: std::collections::BTreeSet<crate::NodeId>,
    pub wrapper_initial_consumption: std::collections::HashMap<crate::NodeId, f32>,
    continuation_ends: std::collections::HashMap<crate::NodeId, f32>,
    consumed_by_owner: std::collections::HashMap<crate::NodeId, f32>,
    fragment_inline_rects: std::collections::HashMap<crate::NodeId, Vec<(f32, f32, f32, f32)>>,
}

/// One column of a multi-column container, or a column spanner (`column-span: all`) between
/// rows of columns.
#[derive(Debug, Clone, Copy)]
pub struct ColumnFragment {
    /// The strip range the column shows, `start..end` in the block axis (the first column's
    /// start is `-inf`, the last column's end `+inf`: what overflows the strip's ends shows).
    pub start: f32,
    pub end: f32,
    pub strip_end: f32,
    /// The column box: its left edge, width, top and height.
    pub x: f32,
    pub width: f32,
    pub top: f32,
    pub height: f32,
    /// What is added to a strip position to show it in this column.
    pub offset: Point<f32>,
    /// A column spanner's row: no column rule beside it.
    pub spanner: bool,
    /// pyro: how much of `height` reaches past the column's own height to the end of a
    /// definite-height box's content box (its last row, for its rules): no content fills it.
    pub extended: f32,
    /// pyro: the column box's left edge before it is snapped to device pixels (`x`): where its
    /// rules are placed in the gaps.
    pub exact_x: f32,
    pub block_rounding_error: f32,
}

impl ColumnFragment {
    /// Whether the column shows strip position `y`.
    #[inline]
    fn shows(&self, y: f32) -> bool {
        y >= self.start && y < self.end
    }
}

impl ColumnFragments {
    pub fn owner_spends_slot(&self, owner: crate::NodeId, end: f32) -> bool {
        self.consumed_by_owner.get(&owner).is_some_and(|start| end > *start)
    }

    pub fn continuation_end(&self, owner: crate::NodeId) -> Option<f32> {
        self.continuation_ends.get(&owner).copied()
    }
    /// pyro: `(dx, width)` border-box inline rect for `child` in the fragment `start..end`, if its
    /// auto width varies per fragmentainer beside parent-BFC floats.
    pub fn fragment_inline_rect(&self, child: crate::NodeId, start: f32, end: f32) -> Option<(f32, f32)> {
        let slices = self.fragment_inline_rects.get(&child)?;
        let best = slices
            .iter()
            .filter_map(|&(y0, y1, dx, w)| {
                let overlap = y1.min(end) - y0.max(start);
                (overlap > EPSILON).then_some((overlap, dx, w))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))?;
        Some((best.1, best.2))
    }
    pub fn child_start(&self, child: crate::NodeId, start: f32) -> Option<f32> {
        let Some(first) = self.first_after_spanner.get(&child).map(|&index| &self.fragments[index]) else { return Some(start) };
        (start >= first.start).then_some(if start == first.start { f32::NEG_INFINITY } else { start })
    }

    /// The column that shows strip position `y` (the first one before the strip, the last after).
    /// A position in a margin truncated at a break (after one column's end, before the next
    /// one's start) is in the column after the break, where what follows it is shown.
    pub fn fragment_at(&self, y: f32) -> Option<&ColumnFragment> {
        self.fragments.iter().find(|f| f.shows(y) || f.start > y).or_else(|| self.fragments.last())
    }

    /// The move (CSS px) of the column that shows strip position `y` (none past the columns).
    pub fn shift_at(&self, y: f32) -> (f32, f32) {
        self.fragment_at(y).map_or((0.0, 0.0), |f| (f.offset.x, f.offset.y))
    }

    /// Where strip point `point` is shown.
    pub fn strip_to_columns(&self, point: Point<f32>) -> Point<f32> {
        match self.fragment_at(point.y) {
            Some(f) => Point { x: point.x + f.offset.x, y: point.y + f.offset.y },
            None => point,
        }
    }

    /// pyro: the columns that show a box hoisted out of this container (a stacking context
    /// painted by an ancestor) whose strip range is `top..bottom`: those its range reaches, not
    /// spanners' rows, in strip order. Paint shows it in each (blitz-paint
    /// `draw_hoisted_children`), and hit testing finds it there only (`Node::hoisted_hit_points`).
    pub fn hoisted_columns(&self, top: f32, bottom: f32) -> impl DoubleEndedIterator<Item = &ColumnFragment> {
        let first = self.fragments.partition_point(|f| f.end <= top);
        let last = self.fragments.partition_point(|f| f.start < bottom).max(first);
        self.fragments[first..last].iter().filter(move |f| !f.spanner && top < f.end && bottom > f.start)
    }

    /// Like [`Self::hoisted_columns`], but includes column-spanner fragments when an anchor is inside a spanner.
    pub fn anchor_fragments(&self, top: f32, bottom: f32) -> impl DoubleEndedIterator<Item = &ColumnFragment> {
        let first = self.fragments.partition_point(|f| f.end <= top);
        let last = self.fragments.partition_point(|f| f.start < bottom).max(first);
        self.fragments[first..last].iter().filter(move |f| top < f.end && bottom > f.start)
    }

    /// The strip point shown at `point` (container coordinates), through the column nearest to
    /// it in the inline axis (a gap split down its middle). Above a column other than the first
    /// and below one other than the last nothing of the strip is shown: the point is moved past
    /// the strip's end.
    pub fn columns_to_strip(&self, point: Point<f32>) -> Point<f32> {
        let (Some(first), Some(last)) = (self.fragments.first(), self.fragments.last()) else {
            return point;
        };
        // The row under the point: the first above the rows, the last below them.
        let row_top = if point.y < first.top {
            first.top
        } else if point.y >= last.top + last.height {
            last.top
        } else {
            match self.fragments.iter().find(|f| point.y >= f.top && point.y < f.top + f.height) {
                Some(f) => f.top,
                None => return Point { x: point.x, y: f32::MAX },
            }
        };
        let nearest = self.fragments.iter().enumerate().filter(|(_, f)| f.top == row_top).min_by(|(_, a), (_, b)| {
            let da = (point.x - (a.x + a.width / 2.0)).abs();
            let db = (point.x - (b.x + b.width / 2.0)).abs();
            da.total_cmp(&db)
        });
        let last = self.fragments.len() - 1;
        match nearest {
            Some((i, f)) if (i == 0 || point.y >= f.top) && (i == last || point.y < f.top + f.height) => {
                // pyro: a point in a header or footer group shown again in this column is in that
                // group (not in the rows the column's strip shows at that place).
                if let Some(r) = self.repeated.iter().find(|r| r.x == f.x && point.y >= r.top && point.y < r.top + r.height) {
                    return Point { x: point.x - r.offset.x, y: point.y - r.offset.y };
                }
                Point { x: point.x - f.offset.x, y: point.y - f.offset.y }
            }
            _ => Point { x: point.x, y: f32::MAX },
        }
    }

    /// A rectangle of the strip (device px, `scale` per CSS px), cut at the column breaks and
    /// shown in the columns: the bounding box of the pieces.
    /// pyro: the fragments a strip range `from..to` (CSS px) can reach, as a slice range: those
    /// whose range ends at `from` or after and starts at `to` or before (fragments are in strip
    /// order, their starts and ends ascending).
    fn reaching(&self, from: f64, to: f64) -> (usize, usize) {
        let first = self.fragments.partition_point(|f| (f.end as f64) < from);
        let last = self.fragments.partition_point(|f| (f.start as f64) <= to).max(first);
        (first, last)
    }

    pub fn map_rect(&self, rect: kurbo::Rect, scale: f64) -> kurbo::Rect {
        self.map_child_rect(None, rect, scale)
    }

    pub fn map_child_rect(&self, child: Option<crate::NodeId>, rect: kurbo::Rect, scale: f64) -> kurbo::Rect {
        let mut out: Option<kurbo::Rect> = None;
        // pyro: a rect only touching a fragment's range is not in it (a spanner's row starts where
        // the column before it ends: mapped through that column too, it widened the container's
        // scrollable overflow by its offset); an empty rect goes through one fragment.
        let empty = rect.y1 <= rect.y0;
        // (Only the fragments the rect can reach: they are in strip order.)
        let (mut first, mut last) = self.reaching(rect.y0 / scale, rect.y1 / scale);
        if let Some(index) = child.and_then(|id| self.first_after_spanner.get(&id)).copied() {
            first = first.max(index);
            last = last.max(index + 1);
        }
        for f in &self.fragments[first..last] {
            #[cfg(test)]
            MAPPED_FRAGMENTS.with(|m| m.set(m.get() + 1));
            let Some(start) = child.map_or(Some(f.start), |id| self.child_start(id, f.start)) else { continue };
            let y0 = rect.y0.max(start as f64 * scale);
            let y1 = rect.y1.min(f.end as f64 * scale);
            if y1 < y0 || (!empty && y1 <= y0) || (empty && out.is_some()) {
                continue;
            }
            let (x0, x1) = match child.and_then(|id| self.fragment_inline_rect(id, f.start, f.end)) {
                Some((dx, w)) => {
                    let x0 = rect.x0 + dx as f64 * scale;
                    (x0, x0 + w as f64 * scale)
                }
                None => (rect.x0, rect.x1),
            };
            let piece = kurbo::Rect::new(x0, y0, x1, y1)
                + kurbo::Vec2::new(f.offset.x as f64 * scale, f.offset.y as f64 * scale);
            out = Some(out.map_or(piece, |o| o.union(piece)));
        }
        out.unwrap_or(rect)
    }
}

/// Where a container's strip may break, from its laid-out content (container border-box
/// coordinates).
#[derive(Debug, Default, Clone)]
struct Breaks {
    /// The strip's content: `start..end` (`inflow_end` excludes out-of-flow overflow).
    start: f32,
    end: f32,
    inflow_end: f32,
    /// What no break may go through when the columns can help it: line boxes, monolithic boxes,
    /// lines `orphans` and `widows` keep together, `break-inside: avoid` boxes. Merged: sorted,
    /// disjoint (touching ranges stay apart).
    strict: Vec<(f32, f32)>,
    /// What no break may go through except when only orphans/widows block: line boxes, monolithic
    /// boxes, `break-*: avoid`. Merged: sorted, disjoint.
    avoid_break: Vec<(f32, f32)>,
    /// `break-before`/`break-after: avoid` spans `(prev_unit_top, end, boundary)` that only avoid
    /// breaking early once a column reaches `boundary` (`limit >= boundary - EPSILON`).
    avoid_joins: Vec<(f32, f32, f32)>,
    /// pyro: monolithic boxes in parallel grid/table rows that overflow their column without
    /// expanding the shared column height `(id, top, bottom)`.
    parallel_monolithic_overflows: Vec<(crate::NodeId, f32, f32)>,
    /// What no break may go through at all (unless it is taller than a column): line boxes and
    /// monolithic boxes. Merged.
    loose: Vec<(f32, f32)>,
    /// pyro: the container has `column-height: 0`: its columns hold what cannot break whole
    /// (`fill`).
    whole_in_empty_columns: bool,
    /// pyro: the container has no block size (a size-contained one) and no `column-height`: its
    /// strip goes in one column, not in a run of 1px ones.
    one_column_when_empty: bool,
    suppress_whole_flag: bool,
    /// pyro: line boxes and monolithic boxes a column holds whole even when they are taller than
    /// it, overflowing it (`held_whole`). Merged.
    whole: Vec<(f32, f32)>,
    /// pyro: monolithic boxes overflowing a definite-height constrained ancestor `(top, bottom,
    /// ancestor_bottom)`: when the column reaches `ancestor_bottom`, the monolithic box stays in
    /// that column (overflowing it) rather than pushing the ancestor to the next column (CSSWG #6056).
    constrained_whole: Vec<(f32, f32, f32)>,
    /// The space between consecutive in-flow blocks (their margins): a column after a break in it
    /// starts at its end. Sorted by start.
    gaps: Vec<(f32, f32)>,
    /// pyro: alignment gaps (e.g. `space-between`) that suppress across a single break but must not skip whole columns.
    alignment_gaps: Vec<(f32, f32)>,
    interior_gaps: Vec<(f32, f32)>,
    /// pyro: lines `text-box-trim` trims where they start or end a column (`layout::text_box`):
    /// `(top, bottom, start trim, end trim)`, sorted by top.
    trims: Vec<(f32, f32, f32, f32)>,
    /// pyro: forced breaks (`break-before`/`break-after: column`, `page`, ...), sorted.
    forced: Vec<f32>,
    /// pyro: forced breaks on flex items pushed via `forced_parallel_items` (`spanner_floors`):
    /// split balanced columns during `balance_range` without truncating earlier columns in `fill`.
    balance_forced: Vec<f32>,
    /// pyro: a forced break-after on a zero-height box right at `start` (CSS Break 3 § 3.2:
    /// allowed at fragmentainer block-start when it is a valid class A break point).
    forced_at_start: bool,
    /// pyro: forced breaks at the end of a table row (`break-after: column` on a row/group),
    /// where a repeated footer is placed immediately after the row rather than at column bottom.
    forced_row_ends: Vec<f32>,
    overflow_breaks: Vec<FlowContinuation>,
    overlapping_starts: Vec<FlowContinuation>,
    overflow_parents: Vec<FlowContinuation>,
    definite_boxes: Vec<(crate::NodeId, f32, f32)>,
    definite_expansions: Vec<(f32, f32, f32)>,
    column_flex_expandable: Vec<(crate::NodeId, f32, f32, f32)>,
    overflow_continuations: std::collections::HashMap<crate::NodeId, f32>,
    parallel_floats: Vec<(crate::NodeId, f32, f32, f32, f32, bool)>,
    /// pyro: monolithic children inside side-by-side flex/grid items `(child_id, parent_top, top, bottom, push_if_tall)`.
    parallel_items: Vec<(crate::NodeId, f32, f32, f32, bool)>,
    /// pyro: `break-inside: avoid` items sharing a breakable multi-item flex row `(id, parent_top, top, bottom)`,
    /// checked by outer nested fragmentation when the row straddles an outer fragmentainer boundary.
    parallel_row_avoid_items: Vec<(crate::NodeId, f32, f32, f32)>,
    /// pyro: inline-root auto-height items in parallel lanes `(item_id, allow_first_line_shift, lines)`.
    parallel_inline_items: Vec<(crate::NodeId, bool, Vec<(f32, f32)>)>,
    /// pyro: items in parallel flex/grid-lanes columns with a forced break before them `(id, parent_top, top, prev_top)`.
    forced_parallel_items: Vec<(crate::NodeId, f32, f32, Option<f32>)>,
    /// pyro: `(id, top, bottom, is_whole)` omitted from `strict`/`loose`/`whole` while `fixed_columns`
    /// lets `parallel_items` push the box cleanly; promoted back when `!push_if_tall` and taller than `height`.
    deferred_whole: Vec<(crate::NodeId, f32, f32, bool)>,
    /// pyro: tallest content segment between forced breaks in parallel column-flex lanes.
    forced_lane_min_height: f32,
    /// pyro: collapsed top margins `(parent, child_index, gap_start, child_top)` overlapped by an
    /// earlier sibling's parallel overflow; truncated at unforced breaks by shifting the child up
    /// rather than truncating the whole strip (CSS Break 3 § 5.2).
    parallel_margins: Vec<(crate::NodeId, usize, f32, f32)>,
    /// pyro: row-gaps in parallel column-flex lines `(remaining_item_ids, gap_start, gap_end)`
    /// overlapped by another line's item; truncated at unforced breaks by shifting those items up.
    parallel_lane_gaps: Vec<(Vec<crate::NodeId>, f32, f32)>,
    /// pyro: grid and row-subgrid containers `(id, parent_grid, top, is_row_subgrid)` for per-fragment
    /// gap suppression and track-start expansion at unforced breaks.
    grid_nodes: Vec<(crate::NodeId, Option<crate::NodeId>, f32, bool)>,
    /// pyro: the multi-column containers in the strip's flow (no other break context between
    /// them and the container) and their tops.
    nested: Vec<(crate::NodeId, f32)>,
    /// pyro: the baselines of the strip's lines (its inline formatting contexts', not nested
    /// containers'), in tree order: `(alphabetic, dominant, middle)`. The container's first
    /// baseline is the highest a column shows, its last the lowest one the last row's columns show.
    /// Each is with the middle of its line box, which says the column the line is in (a baseline on
    /// a column's bottom edge, as of a line of `line-height: 0`, is that column's).
    baselines: Vec<(f32, Option<f32>, f32)>,
    /// pyro: inline line ranges `(lines, orphans)` for blocks with `orphans > 1`, so `fill_range`
    /// enforces per-fragment `orphans` when a `widows` break would otherwise leave too few lines
    /// in a continuation column (CSS Break 3 § 3.3; WPT `widows-orphans-018`, `-019`).
    orphan_groups: Vec<(Vec<(f32, f32)>, usize)>,
    /// pyro: the boxes of `box-decoration-break: clone` (their border boxes' block ranges and
    /// block-start and block-end border and padding): a column that starts inside one shows its
    /// block-start border and padding again first, so its content is that much lower, and a column
    /// that ends inside one ends with its block-end border and padding, so it holds that much less
    /// (css-break-3 § 5.3.1: each fragment of the box has its own borders and padding;
    /// [`Breaks::clone_room`]).
    clones: Vec<(f32, f32, f32, f32)>,
    /// pyro: the tables with a header or footer group to repeat in each column they go on in
    /// ([`Repeat`]).
    repeats: Vec<Repeat>,
}

/// pyro: a table whose header and footer row groups repeat when it is fragmented: its border
/// box's block range, and the block range of the rows of its header group and of its footer group
/// (those that have `break-inside: avoid`; Chromium repeats no other, measured on Chrome 158).
#[derive(Debug, Clone, Copy)]
struct Repeat {
    top: f32,
    bottom: f32,
    header: Option<(f32, f32)>,
    footer: Option<(f32, f32)>,
}

impl Repeat {
    /// Whether a column `height` tall has room left for rows once both sections are in it: with
    /// none it repeats nothing (a section that would fill the column is not repeated).
    fn fits(&self, height: f32) -> bool {
        let size = |s: Option<(f32, f32)>| s.map_or(0.0, |(a, b)| b - a);
        size(self.header) + size(self.footer) + 1.0 <= height
    }

    /// Whether the opening fragmentainer (`opening_height` tall) is tall enough to mark this
    /// table's header/footer repeatable (`(header + footer) * 2 <= opening_height`, Blink
    /// `ComputeRepeatableSection`; WPT `variable-fragmentainer-size-*`).
    fn allows(&self, opening_height: f32) -> bool {
        let size = |s: Option<(f32, f32)>| s.map_or(0.0, |(a, b)| b - a);
        let both = size(self.header) + size(self.footer);
        both * 2.0 <= opening_height + EPSILON && both + 1.0 <= opening_height
    }
}

/// pyro: the rows of a multi-column container with an explicit `column-height` and wrapping
/// columns (css-multicol-2), as Chromium lays them out (measured on Chrome 158 with WPT
/// css-multicol `column-height-006`, `-017`..`-020`): row `k` is the slot `origin + k * stride`,
/// `height` tall, `stride` being the column height plus the row gap. Column content and spanners
/// share a slot: content before a spanner is balanced within what is left of its slot, a spanner
/// follows it at once when it fits in the rest of the slot (or starts a slot; it may then reach
/// past the slot's end, into the gap and the slots after it) and otherwise starts the next slot,
/// and content after a spanner goes on in what is left of the slot the spanner ends in.
#[derive(Clone, Copy)]
struct RowSlots {
    origin: f32,
    height: f32,
    stride: f32,
}

impl RowSlots {
    fn plan(self, run: Part<'_>, row_top: f32, count: usize, left: usize, balance: bool) -> Vec<(f32, f32, f32, f32)> {
        let rows = self;
        let (top, available) = rows.content_start(row_top);
        // The row the run starts in may be partly taken (after a spanner): its
        // columns are as tall as what is left of it, the rows after it whole.
        let mut placed: Vec<(f32, f32, f32, f32)> = Vec::new(); // (start, end, row top, row height)
        let mut rest = Some(run);
        let mut row = (top, available);
        if available < rows.height - EPSILON {
            let first = run.fill(available, count + 1).columns;
            rest = first.get(count).map(|&(start, _)| Part { start, ..run });
            placed.extend(first.into_iter().take(count).map(|(a, b)| (a, b, top, available)));
            row = (rows.next(rows.slot(top).0), rows.height);
        }
        if let Some(rest) = rest {
            for (i, (a, b)) in rest.fill(rows.height, left.saturating_sub(placed.len()).max(1)).columns.into_iter().enumerate() {
                placed.push((a, b, row.0 + (i / count.max(1)) as f32 * rows.stride, rows.height));
            }
        }
        // `column-fill: balance` balances the last row within its height.
        if balance
            && let Some(&(_, _, last_top, limit)) = placed.last()
        {
            let from = placed.iter().position(|p| p.2 == last_top).unwrap_or(0);
            let tail = Part { breaks: run.breaks, start: placed[from].0, end: run.end };
            let height = tail.balance(count, Some(limit)).min(limit);
            let refilled = tail.fill(height, left).columns;
            if refilled.len() <= count {
                placed.truncate(from);
                placed.extend(refilled.into_iter().map(|(a, b)| (a, b, last_top, height)));
            }
        }
        placed
    }

    /// The slot `y` is in or after: its top and its end.
    fn slot(&self, y: f32) -> (f32, f32) {
        if self.stride <= EPSILON {
            return (y, y + self.height);
        }
        let index = ((y - self.origin) / self.stride + 1e-4).floor().max(0.0);
        let top = self.origin + index * self.stride;
        (top, top + self.height)
    }

    /// The top of the slot after the one that starts at `top`.
    fn next(&self, top: f32) -> f32 {
        top + self.stride
    }

    /// Where column content goes that follows what ended at `y`, and the height its first row
    /// has: the rest of the slot `y` is in, or the next slot whole.
    fn content_start(&self, y: f32) -> (f32, f32) {
        let (top, end) = self.slot(y);
        if (y - top).abs() <= EPSILON {
            (top, self.height)
        } else if y < end - EPSILON {
            (y, end - y)
        } else {
            (self.next(top), self.height)
        }
    }

    /// Where a spanner `height` tall goes that follows what ended at `y`.
    fn spanner_top(&self, y: f32, height: f32) -> f32 {
        let (top, end) = self.slot(y);
        if (y - top).abs() <= EPSILON || y + height <= end + EPSILON { y } else { self.next(top) }
    }
}

/// pyro: a part of a strip (between spanners, or from a row on), its breaks shared.
#[derive(Clone, Copy)]
struct Part<'a> {
    breaks: &'a Breaks,
    start: f32,
    end: f32,
}

impl Part<'_> {
    fn fill(&self, height: f32, max_columns: usize) -> FillRun {
        self.breaks.fill_range(self.start, self.end, height, max_columns)
    }

    fn balance(&self, count: usize, limit: Option<f32>) -> f32 {
        let to = if self.breaks.inflow_end > self.start + EPSILON {
            self.end.min(self.breaks.inflow_end).max(self.start)
        } else {
            self.end
        };
        self.breaks.balance_range(self.start, self.breaks.unexpanded_to(self.start, to), count, limit)
    }
}

/// How a strip fills columns of one height.
struct FillRun {
    /// Each column's strip range (`start..end`).
    columns: Vec<(f32, f32)>,
    /// The least growth of the columns that would move a break further on.
    shortage: Option<f32>,
    /// Breaks through what `Breaks::strict` keeps together.
    violations: usize,
}

#[derive(Debug, Clone, Copy)]
struct FlowContinuation {
    owner: crate::NodeId,
    resume: crate::NodeId,
    origin: f32,
    consumed: f32,
}

impl FlowContinuation {
    fn next_start(self, run: &FillRun, slot_height: Option<f32>) -> Option<f32> {
        let position = self.origin + self.consumed;
        let next = run.columns.partition_point(|&(start, _)| start < position - EPSILON);
        run.columns.get(next).map(|column| column.0).or_else(|| {
            let height = slot_height?;
            run.columns.last().filter(|_| next < MAX_COLUMNS).map(|column| column.0 + height)
        })
    }
}

/// The merged form of `ranges`: sorted, overlapping ranges joined (touching ones kept apart, as a
/// break may go between them), empty ones dropped.
fn merge(mut ranges: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    ranges.retain(|&(a, b)| b - a > EPSILON);
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a < last.1 - EPSILON => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The merged range `y` lies strictly inside.
fn containing(ranges: &[(f32, f32)], y: f32) -> Option<(f32, f32)> {
    let index = ranges.partition_point(|&(a, _)| a < y - EPSILON);
    let (a, b) = *ranges.get(index.checked_sub(1)?)?;
    (b > y + EPSILON).then_some((a, b))
}

impl Breaks {
    /// pyro: what the line that starts at `start` loses over its edge when it starts a column.
    fn start_trim(&self, start: f32) -> f32 {
        let index = self.trims.partition_point(|t| t.0 < start - EPSILON);
        self.trims.get(index).filter(|t| (t.0 - start).abs() <= EPSILON).map_or(0.0, |t| t.2)
    }

    /// pyro: a column end of `limit`, moved to the bottom of the line it cuts when that line fits
    /// above `limit` once its end is trimmed.
    fn trimmed_limit(&self, limit: f32) -> f32 {
        let index = self.trims.partition_point(|t| t.0 < limit);
        match index.checked_sub(1).and_then(|i| self.trims.get(i)) {
            Some(&(_, bottom, _, end)) if end > 0.0 && bottom > limit && bottom - end <= limit + EPSILON => bottom,
            _ => limit,
        }
    }

    /// The break of a column that starts at `start` and holds up to `limit`: the furthest
    /// position after `start` and no further than `limit` that no range of `ranges` goes
    /// through, and how much further the range in the way reaches. `None`: a range taller than
    /// the column is in the way.
    fn break_before(ranges: &[(f32, f32)], start: f32, limit: f32) -> (Option<f32>, Option<f32>) {
        match containing(ranges, limit) {
            None => (Some(limit), None),
            Some((a, b)) => ((a > start + EPSILON).then_some(a), Some(b - limit)),
        }
    }

    fn break_before_with_joins(
        ranges: &[(f32, f32)],
        joins: &[(f32, f32, f32)],
        start: f32,
        limit: f32,
        max_span: Option<f32>,
    ) -> (Option<f32>, Option<f32>) {
        let mut end = limit;
        let mut shortage: Option<f32> = None;
        for _ in 0..64 {
            let mut moved = None;
            if let Some((a, b)) = containing(ranges, end) {
                shortage = Some(shortage.map_or(b - limit, |s: f32| s.max(b - limit)));
                if max_span.is_some_and(|cap| b - a > cap + EPSILON) {
                    return (None, shortage);
                }
                moved = Some(a);
            }
            for &(a, b, boundary) in joins {
                if limit >= boundary - EPSILON && a < end - EPSILON && b > end + EPSILON {
                    shortage = Some(shortage.map_or(b - limit, |s: f32| s.max(b - limit)));
                    if max_span.is_some_and(|cap| b - a > cap + EPSILON) {
                        return (None, shortage);
                    }
                    moved = Some(moved.map_or(a, |m: f32| m.min(a)));
                }
            }
            match moved {
                Some(a) if a > start + EPSILON => end = a,
                Some(_) => return (None, shortage),
                None => return (Some(end), shortage),
            }
        }
        (None, shortage)
    }

    /// Where the column before a break at `at` ends and the column after it starts: at the
    /// margins it lies in, the first ends where they start and the second starts past them.
    fn break_at(&self, at: f32) -> (f32, f32) {
        let index = self.gaps.partition_point(|&(a, _)| a <= at + EPSILON);
        let found = self.gaps[..index]
            .iter()
            .rev()
            .take(4)
            .find(|&&(a, b)| a <= at + EPSILON && at <= b + EPSILON)
            .map(|&(a, b)| (a.min(at), b.max(at)));
        if let Some(res) = found {
            return res;
        }
        let idx2 = self.interior_gaps.partition_point(|&(a, _)| a < at - EPSILON);
        self.interior_gaps[..idx2]
            .iter()
            .rev()
            .take(4)
            .find(|&&(a, b)| a + EPSILON < at && at <= b + EPSILON)
            .map_or((at, at), |&(a, b)| (a.min(at), b.max(at)))
    }

    fn break_at_with_height(&self, at: f32, height: f32) -> (f32, f32) {
        let (end, next) = self.break_at(at);
        if next > at + EPSILON {
            return (end, next);
        }
        let index = self.alignment_gaps.partition_point(|&(a, _)| a <= at + EPSILON);
        self.alignment_gaps[..index]
            .iter()
            .rev()
            .take(4)
            .find(|&&(a, b)| a <= at + EPSILON && at < b - EPSILON && b - a <= height + EPSILON)
            .map_or((at, at), |&(a, b)| (a.min(at), b.max(at)))
    }

    /// The strip in columns of height `height`, at most `max_columns` of them (the last takes the
    /// rest).
    fn fill(&self, height: f32, max_columns: usize) -> FillRun {
        self.fill_range(self.start, self.end, height, max_columns)
    }

    /// pyro: what a column gives up of its height to what is repeated in each fragment: the
    /// block-start border and padding of the `box-decoration-break: clone` boxes it starts inside
    /// (repeated first), and the block-end ones of the boxes it ends inside (those whose end lies
    /// past `start + height` less the first: a box that ends in the column keeps its own end;
    /// Chromium; WPT css-break `box-decoration-break-clone-001`); the header group of a table it
    /// starts inside, and the footer group of one it ends inside ([`Self::header_repeated`],
    /// [`Self::footer_repeated`]; WPT css-break `table/repeated-section/header-footer`). Nothing,
    /// and no scan, when the strip has no such box.
    fn clone_room(&self, start: f32, height: f32) -> f32 {
        if self.clones.is_empty() && self.repeats.is_empty() {
            return 0.0;
        }
        let size = |s: Option<(f32, f32)>| s.map_or(0.0, |(a, b)| b - a);
        let top: f32 = self.clones.iter().filter(|c| start > c.0 + EPSILON && start < c.1 - EPSILON).map(|c| c.2).sum::<f32>()
            + size(self.header_repeated(start, height));
        let limit = start + height - top;
        let bottom: f32 = self.clones.iter().filter(|c| c.0 < limit - EPSILON && c.1 > limit + EPSILON).map(|c| c.3).sum::<f32>()
            + size(self.footer_repeated(limit, height));
        // (Never so much that the column has no room left: it makes progress.)
        (top + bottom).min((height - 1.0).max(0.0))
    }

    /// pyro: the rows of the header group a column `height` tall that starts at `start` shows
    /// again above its content: that of a table the column starts inside, past its header.
    fn header_repeated(&self, start: f32, height: f32) -> Option<(f32, f32)> {
        self.repeats
            .iter()
            .filter(|r| r.fits(height))
            .find_map(|r| r.header.filter(|h| start > h.0 + EPSILON && start < r.bottom - EPSILON))
    }

    /// pyro: the rows of the footer group a column `height` tall that ends in a break at `end`
    /// shows again below its content: that of a table the break goes through.
    fn footer_repeated(&self, end: f32, height: f32) -> Option<(f32, f32)> {
        self.repeats
            .iter()
            .filter(|r| r.fits(height))
            .find_map(|r| r.footer.filter(|_| end > r.top + EPSILON && end < r.bottom - EPSILON))
    }

    /// pyro: minimum block-end in this fragment required by `orphans` when a column starts inside
    /// an inline formatting context (CSS Break 3 § 3.3).
    fn orphans_min_end(&self, start: f32, limit: f32) -> Option<f32> {
        let mut req: Option<f32> = None;
        for (lines, orphans) in &self.orphan_groups {
            if *orphans <= 1 || lines.len() < *orphans {
                continue;
            }
            if start < lines[0].0 - EPSILON || start >= lines[lines.len() - 1].1 - EPSILON {
                continue;
            }
            let k = lines.partition_point(|&(_, b)| b <= start + EPSILON);
            if k + *orphans <= lines.len() {
                let end = lines[k + *orphans - 1].1;
                if end <= limit + EPSILON {
                    req = Some(req.map_or(end, |r| r.max(end)));
                }
            }
        }
        req
    }

    fn promote_tall_parallel_whole(&mut self, height: Option<f32>) {
        let Some(height) = height else { return };
        if self.deferred_whole.is_empty() {
            return;
        }
        let eff_h = height.max(1.0);
        let mut added_strict = false;
        let mut added_whole = false;
        for &(id, top, bottom, is_whole) in &self.deferred_whole {
            let unpushed = self.parallel_items.iter().any(|&(pid, _, pt, pb, push_if_tall)| {
                pid == id && !push_if_tall && height > EPSILON && pb - pt > eff_h + EPSILON
            }) || height <= EPSILON;
            if unpushed {
                self.strict.push((top, bottom));
                self.avoid_break.push((top, bottom));
                self.loose.push((top, bottom));
                added_strict = true;
                if is_whole && !self.suppress_whole_flag {
                    self.whole.push((top, bottom));
                    added_whole = true;
                }
            }
        }
        if added_strict {
            self.strict = merge(std::mem::take(&mut self.strict));
            self.avoid_break = merge(std::mem::take(&mut self.avoid_break));
            self.loose = merge(std::mem::take(&mut self.loose));
        }
        if added_whole {
            self.whole = merge(std::mem::take(&mut self.whole));
        }
        if !self.suppress_whole_flag && height > EPSILON {
            let max_iters = self.deferred_whole.len().min(64);
            for _ in 0..max_iters {
                let run = self.fill(eff_h, MAX_FRAGMENTS);
                let mut promoted = false;
                for &(_, top, bottom, is_whole) in &self.deferred_whole {
                    if !is_whole || bottom - top <= eff_h + EPSILON {
                        continue;
                    }
                    if self.whole.iter().any(|&(a, b)| a <= top + EPSILON && b >= bottom - EPSILON) {
                        continue;
                    }
                    let idx = run.columns.partition_point(|&(_, end)| end <= top + EPSILON);
                    let at_start = run.columns.get(idx).is_some_and(|&(s, _)| top <= s + EPSILON);
                    if at_start {
                        self.avoid_break.push((top, bottom));
                        self.strict.push((top, bottom));
                        self.loose.push((top, bottom));
                        self.whole.push((top, bottom));
                        promoted = true;
                    }
                }
                if !promoted {
                    break;
                }
                self.avoid_break = merge(std::mem::take(&mut self.avoid_break));
                self.strict = merge(std::mem::take(&mut self.strict));
                self.loose = merge(std::mem::take(&mut self.loose));
                self.whole = merge(std::mem::take(&mut self.whole));
            }
        }
    }

    /// pyro: [`Self::fill`] for the part `from..to` of the strip (no copy of the breaks per
    /// part or row).
    fn fill_range(&self, from: f32, to: f32, height: f32, max_columns: usize) -> FillRun {
        self.fill_range_with_forced(from, to, height, max_columns, false)
    }

    fn fill_range_with_forced(&self, from: f32, to: f32, height: f32, max_columns: usize, include_balance_forced: bool) -> FillRun {
        let no_height = self.whole_in_empty_columns && height <= EPSILON;
        if self.one_column_when_empty && height <= EPSILON {
            return FillRun { columns: vec![(from, to)], shortage: None, violations: 0 };
        }
        let height = height.max(1.0);
        let mut run = FillRun { columns: Vec::new(), shortage: None, violations: 0 };
        let mut start = from;
        let note = |run: &mut FillRun, s: Option<f32>| {
            if let Some(s) = s.filter(|&s| s > EPSILON) {
                run.shortage = Some(run.shortage.map_or(s, |m: f32| m.min(s)));
            }
        };
        loop {
            // pyro: a column after a break starts below the half-leading its first line trims, and
            // holds a line whose trimmed end fits.
            if !run.columns.is_empty() {
                start += self.start_trim(start);
            }
            // (What the boxes of `box-decoration-break: clone` keep of the column's height.)
            let cap = start + height - self.clone_room(start, height);
            let limit = self.trimmed_limit(cap);
            // pyro: a forced break before the column's end ends it there.
            if run.columns.is_empty()
                && self.forced_at_start
                && (start - self.start).abs() <= EPSILON
                && run.columns.len() + 1 < max_columns
                && to > start + EPSILON
            {
                run.columns.push((start, start));
                continue;
            }
            let forced = (run.columns.len() + 1 < max_columns)
                .then(|| {
                    let f1 = self.forced.get(self.forced.partition_point(|&f| f <= start + EPSILON)).copied().filter(|&f| f < to - EPSILON);
                    let f2 = include_balance_forced
                        .then(|| self.balance_forced.get(self.balance_forced.partition_point(|&f| f <= start + EPSILON)).copied().filter(|&f| f < to - EPSILON))
                        .flatten();
                    match (f1, f2) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    }
                })
                .flatten();
            if let Some(f) = forced.filter(|&f| f <= limit.max(cap) + EPSILON) {
                run.columns.push((start, f));
                start = f;
                continue;
            }
            if limit >= to - EPSILON || run.columns.len() + 1 >= max_columns {
                run.columns.push((start, to.max(start)));
                return run;
            }
            // pyro: a monolithic box overflowing a constrained ancestor that fits in this column
            // stays in this column (overflowing it) rather than pushing the ancestor to the next
            // column (CSSWG #6056; WPT css-break `tall-content-inside-constrained-block-*`).
            if let Some(&(_, b, _)) = self
                .constrained_whole
                .iter()
                .find(|&&(a, b, anc_end)| {
                    a >= start - EPSILON
                        && a < limit - EPSILON
                        && b > limit + EPSILON
                        && anc_end <= limit + EPSILON
                        && (a < anc_end - EPSILON || a <= start + EPSILON)
                })
            {
                let end = b.min(to);
                let next_start = self.break_at(end).1.max(end);
                run.columns.push((start, end.max(start)));
                if next_start >= to - EPSILON {
                    return run;
                }
                start = next_start;
                continue;
            }
            // pyro: a monolithic row right after a repeated table header that is taller than the
            // remaining room in any continuation column stays after the header in this column
            // rather than leaving an empty header-only column (WPT css-break
            // `table/repeated-section/tall-monolithic-after-repeated-header.tentative`).
            if let Some(&(_, b)) = self.whole.iter().find(|&&(a, b)| {
                a > start + EPSILON
                    && a < limit - EPSILON
                    && b > limit + EPSILON
                    && (b - a) > (height - self.clone_room(a, height)) + EPSILON
                    && self.repeats.iter().any(|r| {
                        r.fits(height)
                            && r.header.is_some_and(|h| (h.0 - start).abs() <= EPSILON && (h.1 - a).abs() <= EPSILON)
                    })
            }) {
                let end = b.min(to);
                run.columns.push((start, end.max(start)));
                if end >= to - EPSILON {
                    return run;
                }
                start = end;
                continue;
            }
            // pyro: a break that would leave the column nothing but the margins before it is none
            // (a monolithic box after a margin at the column's start is cut where the column ends,
            // not moved to the next column; WPT css-grid `alignment/grid-item-mixed-baseline-004`).
            let holds_content = |end: &f32| self.break_at(*end).0 > start + EPSILON;
            let (strict, strict_short) = Self::break_before_with_joins(&self.strict, &self.avoid_joins, start, limit, None);
            // pyro: a break that leaves the column nothing but margins is none: the column must grow past the
            // next unbreakable range to hold it (the margin before a monolithic box at the strip's start is
            // no column of its own; Chromium, WPT css-multicol `multicol-fill-balance-009`).
            let strict_short = match strict {
                Some(end) if !holds_content(&end) => {
                    let next = self.strict.partition_point(|&(a, _)| a < limit - EPSILON);
                    self.strict.get(next).map(|&(_, b)| b - limit).filter(|&s| s > EPSILON).or(strict_short)
                }
                _ => strict_short,
            };
            let strict = strict.filter(holds_content).map(|end| {
                if let Some(min_end) = self.orphans_min_end(start, limit)
                    && end < min_end - EPSILON
                {
                    min_end
                } else {
                    end
                }
            });
            note(&mut run, strict_short);
            let end = match strict {
                Some(end) => end,
                None => {
                    run.violations += 1;
                    let (avoid, avoid_short) = Self::break_before_with_joins(&self.avoid_break, &self.avoid_joins, start, limit, Some(height));
                    let avoid = avoid.filter(holds_content);
                    note(&mut run, avoid_short);
                    match avoid {
                        Some(end) => end,
                        None => {
                            let (loose, loose_short) = Self::break_before(&self.loose, start, limit);
                            let loose = loose.filter(holds_content);
                            note(&mut run, loose_short);
                            // Taller than a column: cut where the column ends.
                            // pyro: but in columns of `column-height: 0` nothing fits a slice: what
                            // cannot break (a line, a monolithic box) is held whole and overflows its
                            // column (WPT css-multicol `column-height-023`). In any other column it is
                            // cut, as Chromium cuts monolithic content taller than its fragmentainer (WPT
                            // css-contain `contain-size-breaks-001`, `contain-size-multicol-004`), also in
                            // the 1px columns of a container with no height left
                            // (`multicol-span-all-children-height-003`).
                            loose.unwrap_or_else(|| match containing(&self.loose, limit) {
                                Some((a, b)) if no_height && a <= start + EPSILON => forced.map_or(b, |f| b.min(f)),
                                _ => match containing(&self.whole, limit) {
                                    Some((a, b)) if a <= start + EPSILON => forced.map_or(b, |f| b.min(f)),
                                    _ => limit,
                                },
                            })
                        }
                    }
                }
            };
            let (end, next) = self.break_at_with_height(end, height);
            run.columns.push((start, end.max(start)));
            if next >= to - EPSILON {
                // Nothing but margins left.
                return run;
            }
            start = if next > start + EPSILON { next } else { start + height };
        }
    }

    /// The balanced column height: the least that fits the strip in `count` columns, keeping
    /// together what `strict` keeps where it can, no more than `limit`.
    fn unexpanded_to(&self, from: f32, to: f32) -> f32 {
        let extra = self
            .definite_expansions
            .iter()
            .filter(|&&(origin, box_bottom, _)| origin >= from - EPSILON && box_bottom <= to + EPSILON)
            .map(|&(_, _, exp)| exp)
            .fold(0.0f32, f32::max);
        (to - extra).max(from)
    }

    fn balance(&self, count: usize, limit: Option<f32>) -> f32 {
        let to = if self.inflow_end > self.start + EPSILON { self.inflow_end } else { self.end };
        self.balance_range(self.start, self.unexpanded_to(self.start, to), count, limit)
    }

    /// pyro: [`Self::balance`] for the part `from..to` of the strip.
    fn balance_range(&self, from: f32, to: f32, count: usize, limit: Option<f32>) -> f32 {
        let total = to - from;
        if total <= EPSILON {
            return 0.0;
        }
        // pyro: forced breaks split the content into segments, each starting a column: when there
        // are as many as the columns or more, every column holds one segment (or one and the
        // overflow columns after the last), so they are as tall as the tallest (Chromium; WPT
        // css-multicol `multicol-fill-balance-002`, `-040`).
        let mut cuts: Vec<f32> = vec![from];
        cuts.extend(self.forced.iter().copied().filter(|&f| f > from + EPSILON && f < to - EPSILON));
        cuts.extend(self.balance_forced.iter().copied().filter(|&f| f > from + EPSILON && f < to - EPSILON));
        cuts.sort_by(f32::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
        cuts.push(to);
        let segments = cuts.len() - 1;
        let tallest_segment = cuts.windows(2).map(|w| w[1] - w[0]).fold(0.0, f32::max);
        // At most this many columns fit the content whatever their height.
        let fits = count.max(segments.min(MAX_COLUMNS));
        let mut height = if segments >= count { tallest_segment } else { total / count as f32 };
        if !self.forced_parallel_items.is_empty() && (from - self.start).abs() <= EPSILON {
            height = height.max(self.forced_lane_min_height);
        }
        if let Some(limit) = limit {
            height = height.min(limit);
        }
        for _ in 0..200 {
            let run = self.fill_range_with_forced(from, to, height, MAX_COLUMNS, true);
            if run.columns.len() <= fits && run.violations == 0 {
                break;
            }
            let Some(shortage) = run.shortage else {
                // Nothing in the way to grow past: the columns cut through what does not fit.
                if run.columns.len() <= fits {
                    break;
                }
                // pyro: the least height at which they fit (a column cut through empty space
                // moves its break by as much as it grows).
                let top = total.min(limit.unwrap_or(f32::INFINITY));
                let (mut lo, mut hi) = (height, top);
                if self.fill_range_with_forced(from, to, hi, MAX_COLUMNS, true).columns.len() > fits {
                    height = top;
                    break;
                }
                for _ in 0..40 {
                    if hi - lo <= EPSILON {
                        break;
                    }
                    let mid = (lo + hi) / 2.0;
                    if self.fill_range_with_forced(from, to, mid, MAX_COLUMNS, true).columns.len() <= fits { hi = mid } else { lo = mid }
                }
                height = hi;
                continue;
            };
            let next = height + shortage.max(EPSILON);
            match limit {
                Some(limit) if next >= limit => {
                    height = limit;
                    break;
                }
                _ => height = next,
            }
            if height >= total {
                height = total;
                break;
            }
        }
        // The tallest column's content, not more.
        let run = self.fill_range_with_forced(from, to, height, MAX_COLUMNS, true);
        let mut tallest = run.columns.iter().take(fits.max(1)).map(|&(a, b)| b - a).fold(0.0, f32::max);
        // When a suppressed gap inside a definite-height box sits between balanced columns,
        // keep the box's definite height distributed across the columns rather than shrinking it.
        if !self.definite_boxes.is_empty() && run.columns.len() <= fits && run.violations == 0 && tallest < height - EPSILON {
            let skipped_in_definite: f32 = run
                .columns
                .windows(2)
                .filter_map(|w| {
                    let (end, next) = (w[0].1, w[1].0);
                    (next > end + EPSILON
                        && self.definite_boxes.iter().any(|&(_, box_top, box_bottom)| {
                            box_top <= end + EPSILON && next <= box_bottom + EPSILON
                        }))
                    .then_some(next - end)
                })
                .sum();
            if skipped_in_definite > EPSILON {
                let sum_content: f32 = run.columns.iter().map(|&(a, b)| b - a).sum();
                let min_balanced = ((sum_content + skipped_in_definite) / run.columns.len().max(1) as f32).min(height);
                tallest = tallest.max(min_balanced);
            }
        }
        // pyro: (when what is kept together still breaks, the columns stay as tall as balancing
        // stretched them: Chromium; WPT css-multicol `multicol-nested-020`)
        let capped = if tallest <= height + EPSILON { tallest } else { height };
        if run.columns.len() <= fits && run.violations == 0 { capped.max(EPSILON) } else { height }
    }
}

/// The number and width of a container's columns (CSS Multi-column Layout 1 §3.4): the content
/// box width `available`, `column-gap` `gap`.
fn column_boxes(count: Option<u32>, width: Option<f32>, available: f32, gap: f32) -> (usize, f32) {
    // pyro: a column width under 1px counts as 1px (Chromium's `ResolveUsedColumnCount`; WPT
    // css-multicol `zero-column-width-layout`).
    let fitting = |width: f32| {
        let pitch = width.max(1.0) + gap;
        ((available + gap) / pitch).floor().max(1.0) as usize
    };
    let n = match (count, width) {
        (Some(count), None) => count as usize,
        (None, Some(width)) => fitting(width),
        (Some(count), Some(width)) => (count as usize).min(fitting(width)),
        (None, None) => 1,
    }
    .clamp(1, MAX_COLUMNS);
    let w = ((available - gap * (n - 1) as f32) / n as f32).max(0.0);
    (n, w)
}

/// A multi-column container's own properties.
struct Multicol {
    count: Option<u32>,
    width: Option<f32>,
    /// `column-gap`, resolved against the content box width when it is known.
    gap: style::values::computed::length::NonNegativeLengthPercentageOrNormal,
    font_size: f32,
    fill: ColumnFill,
    rtl: bool,
    /// pyro: `column-height` (css-multicol-2): the height of every column, unbalanced.
    height: Option<f32>,
    /// pyro: `column-wrap` (`auto` wraps when `column-height` is given): columns that do not
    /// fit a row go to a new row below, `row-gap` apart.
    wrap: bool,
    /// `row-gap` (`normal` is 0 here).
    row_gap: style::values::computed::length::NonNegativeLengthPercentageOrNormal,
    /// pyro: `continue: discard` discards overflow columns and subsequent spanners.
    discard_overflow: bool,
    /// pyro: `block-ellipsis` text when discarding overflow columns.
    block_ellipsis: String,
}

impl Multicol {
    fn of(style: &ComputedValues) -> Self {
        let column = style.get_column();
        let box_style = style.get_box();
        let block_ellipsis = {
            use style::values::computed::BlockEllipsisProp;
            match &style.get_inherited_box().block_ellipsis {
                BlockEllipsisProp::NoEllipsis => String::new(),
                BlockEllipsisProp::Ellipsis => "\u{2026}".to_owned(),
                BlockEllipsisProp::String(text) => text.to_string(),
            }
        };
        Self {
            count: match column.column_count {
                ColumnCount::Integer(n) => Some(n.0.max(1) as u32),
                ColumnCount::Auto => None,
            },
            width: match column.column_width {
                LengthPercentageOrAuto::LengthPercentage(width) => Some(width.0.px()),
                LengthPercentageOrAuto::Auto => None,
            },
            gap: style.get_position().column_gap.clone(),
            font_size: style.slow_clone_font_size().used_size().px(),
            fill: column.column_fill,
            rtl: stylo_taffy::WritingModeExt::direction(style.writing_mode) == taffy::Direction::Rtl,
            height: match column.column_height {
                LengthPercentageOrAuto::LengthPercentage(height) => Some(height.0.px()),
                LengthPercentageOrAuto::Auto => None,
            },
            wrap: match column.column_wrap {
                style::values::computed::ColumnWrap::Wrap => true,
                style::values::computed::ColumnWrap::Nowrap => false,
                style::values::computed::ColumnWrap::Auto => !matches!(column.column_height, LengthPercentageOrAuto::Auto),
            },
            row_gap: style.get_position().row_gap.clone(),
            discard_overflow: matches!(box_style.continue_, style::values::computed::Continue::Discard),
            block_ellipsis,
        }
    }

    /// pyro: the used row gap between rows of columns: `normal` is 0; a percentage resolves
    /// against `basis` (the content box height when known).
    fn row_gap(&self, basis: Option<f32>) -> f32 {
        match &self.row_gap {
            LengthPercentageOrNormal::Normal => 0.0,
            LengthPercentageOrNormal::LengthPercentage(lp) => lp.0.resolve(Length::new(basis.unwrap_or(0.0))).px(),
        }
        .max(0.0)
    }

    /// The used column gap: `normal` is 1em; a percentage of an unknown width is none.
    fn gap(&self, basis: Option<f32>) -> f32 {
        match &self.gap {
            LengthPercentageOrNormal::Normal => self.font_size,
            LengthPercentageOrNormal::LengthPercentage(lp) => lp.0.resolve(Length::new(basis.unwrap_or(0.0))).px(),
        }
        .max(0.0)
    }
}

impl LayoutPassState<'_> {
    fn clear_caches_up_to(&mut self, from: crate::NodeId, stop: crate::NodeId, note_table_cells: bool) {
        use taffy::CacheTree as _;
        let mut at = Some(from);
        while let Some(node) = at.filter(|&n| n != stop) {
            if note_table_cells {
                self.doc.note_changed_table_cell(node, true);
            }
            self.cache_clear(crate::taffy_node_id(node));
            at = self.nodes[node].layout_parent.get();
        }
    }

    fn apply_grid_fragment_gaps(
        &mut self,
        breaks: &Breaks,
        columns: &[(f32, f32)],
    ) -> bool {
        let mut changed = false;
        let is_row_subgrid_node = |doc: &BaseDocument, id: crate::NodeId| {
            doc.nodes[id].element_data().is_some_and(|el| {
                matches!(el.detailed_layout_info(), taffy::DetailedLayoutInfo::Grid(sub) if sub.rows.subgrid)
            })
        };
        for w in columns.windows(2) {
            let break_at = w[0].1;
            let next_start = w[1].0;
            if next_start > break_at + EPSILON
                || breaks.forced.iter().any(|&f| (f - break_at).abs() <= EPSILON)
            {
                continue;
            }
            for &(gid, _parent_gid, g_top, is_subgrid) in &breaks.grid_nodes {
                let g_height = self.doc.nodes[gid].unrounded_layout().size.height;
                let g_bottom = g_top + g_height;
                if !(g_top < break_at - EPSILON && g_bottom > break_at + EPSILON) {
                    continue;
                }
                let gap_info = self.doc.nodes[gid].element_data().and_then(|el| {
                    let taffy::DetailedLayoutInfo::Grid(info) = el.detailed_layout_info() else {
                        return None;
                    };
                    let mut prev: Option<(usize, f32)> = None;
                    for (i, pos) in info.rows.positions.iter().enumerate() {
                        if info.rows.collapsed_tracks.iter().any(|r| r.contains(&i)) {
                            continue;
                        }
                        if let Some((_pi, pe)) = prev {
                            let gs = g_top + pe;
                            let ge = g_top + pos.start;
                            if ge > gs + EPSILON && gs - EPSILON <= break_at && break_at < ge - EPSILON {
                                return Some((i, gs, ge, g_top + pos.end));
                            }
                        }
                        prev = Some((i, pos.end));
                    }
                    None
                });
                let Some((r_after, _gap_start, gap_end, r_after_end)) = gap_info else {
                    continue;
                };
                let delta = gap_end - break_at;
                if delta <= EPSILON {
                    continue;
                }
                let children: Vec<crate::NodeId> = self.doc.nodes[gid]
                    .layout_children
                    .borrow()
                    .as_deref()
                    .map(|c| c.to_vec())
                    .unwrap_or_default();
                let has_straddling_child = children.iter().any(|&cid| {
                    let c = &self.doc.nodes[cid];
                    if c.is_out_of_flow() || c.primary_styles().is_none_or(|s| s.get_box().display.is_none()) {
                        return false;
                    }
                    let ct = g_top + c.unrounded_layout().location.y;
                    let cb = ct + c.unrounded_layout().size.height;
                    ct < break_at - EPSILON && cb > gap_end - EPSILON
                });
                if is_subgrid && !has_straddling_child {
                    for &cid in &children {
                        let c = &self.doc.nodes[cid];
                        if c.is_out_of_flow() || c.primary_styles().is_none_or(|s| s.get_box().display.is_none()) {
                            continue;
                        }
                        let ct = g_top + c.unrounded_layout().location.y;
                        if ct >= gap_end - EPSILON {
                            self.doc.nodes[cid].update_unrounded_layout(|l| l.location.y -= delta);
                            self.doc.nodes[cid].final_layout_mut().location.y -= delta;
                        }
                    }
                    let has_subgrid_child = children.iter().any(|&cid| {
                        is_row_subgrid_node(&self.doc, cid)
                            && self.doc.nodes[cid].unrounded_layout().size.height > (w[0].1 - w[0].0) + EPSILON
                    });
                    if !has_subgrid_child {
                        self.doc.nodes[gid].update_unrounded_layout(|l| l.size.height = (l.size.height - delta).max(0.0));
                        let fl = self.doc.nodes[gid].final_layout_mut();
                        fl.size.height = (fl.size.height - delta).max(0.0);
                    }
                    if let Some(el) = self.doc.nodes[gid].element_data_mut()
                        && let Some(rare) = el.rare.as_deref_mut()
                        && let taffy::DetailedLayoutInfo::Grid(info) = &mut rare.detailed_layout_info
                    {
                        let last_idx = info.rows.positions.len();
                        for (idx, pos) in info.rows.positions[r_after..].iter_mut().enumerate() {
                            pos.start -= delta;
                            if !(has_subgrid_child && r_after + idx + 1 == last_idx) {
                                pos.end -= delta;
                            }
                        }
                    }
                    changed = true;
                } else {
                    let r_after_has_item = children.iter().any(|&oc| {
                        let c = &self.doc.nodes[oc];
                        if c.is_out_of_flow()
                            || c.primary_styles().is_none_or(|s| s.get_box().display.is_none())
                            || is_row_subgrid_node(&self.doc, oc)
                        {
                            return false;
                        }
                        let oct = g_top + c.unrounded_layout().location.y;
                        oct >= break_at - EPSILON && oct < r_after_end - EPSILON
                    });
                    let subgrid_above = !r_after_has_item && children.iter().any(|&cid| {
                        if !is_row_subgrid_node(&self.doc, cid) {
                            return false;
                        }
                        let ct = g_top + self.doc.nodes[cid].unrounded_layout().location.y;
                        let cb = ct + self.doc.nodes[cid].unrounded_layout().size.height;
                        ct < break_at - EPSILON
                            && cb > gap_end - EPSILON
                            && self.doc.nodes[cid].layout_children.borrow().as_deref().is_none_or(|ch| ch.is_empty())
                    });
                    for &cid in &children {
                        let c = &self.doc.nodes[cid];
                        if c.is_out_of_flow()
                            || c.primary_styles().is_none_or(|s| s.get_box().display.is_none())
                            || is_row_subgrid_node(&self.doc, cid)
                        {
                            continue;
                        }
                        let ct = g_top + c.unrounded_layout().location.y;
                        let cb = ct + c.unrounded_layout().size.height;
                        if ct >= break_at + EPSILON && ct < r_after_end - EPSILON && ct <= gap_end + EPSILON {
                            let shift = ct - break_at;
                            self.doc.nodes[cid].update_unrounded_layout(|l| {
                                l.location.y -= shift;
                                l.size.height += shift;
                            });
                            let fl = self.doc.nodes[cid].final_layout_mut();
                            fl.location.y -= shift;
                            fl.size.height += shift;
                            changed = true;
                        } else if subgrid_above
                            && ct >= r_after_end - EPSILON
                            && cb >= g_bottom - EPSILON
                            && c.primary_styles().is_some_and(|s| s.get_box().display.inside() != DisplayInside::Grid)
                        {
                            self.doc.nodes[cid].update_unrounded_layout(|l| {
                                l.location.y -= delta;
                                l.size.height += delta;
                            });
                            let fl = self.doc.nodes[cid].final_layout_mut();
                            fl.location.y -= delta;
                            fl.size.height += delta;
                            changed = true;
                        }
                    }
                    if let Some(el) = self.doc.nodes[gid].element_data_mut()
                        && let Some(rare) = el.rare.as_deref_mut()
                        && let taffy::DetailedLayoutInfo::Grid(info) = &mut rare.detailed_layout_info
                        && let Some(pos) = info.rows.positions.get_mut(r_after)
                    {
                        let new_start = break_at - g_top;
                        if pos.start > new_start + EPSILON {
                            pos.start = new_start;
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                return true;
            }
        }
        changed
    }

    /// Lays out the multi-column container `node_id`: its content in a strip one column wide
    /// (`inline_root`: an inline formatting context), broken into columns. The fragments are
    /// stored in its `LayoutData::columns` by a `PerformLayout` run.
    fn apply_parallel_inline_shifts(
        &mut self,
        dom_id: crate::NodeId,
        content_top: f32,
        height: f32,
        columns: Option<&[(f32, f32)]>,
        items: &[(crate::NodeId, bool, Vec<(f32, f32)>)],
    ) -> bool {
        let mut changed = false;
        for (id, allow_first, lines) in items {
            let mut shift = 0.0f32;
            let mut deltas = Vec::with_capacity(lines.len());
            let base_start = if !*allow_first
                && let Some(cols) = columns
                && let Some(&(lt0, _)) = lines.first()
            {
                let ci = cols.partition_point(|&(_, end)| end <= lt0 + EPSILON);
                cols.get(ci).map(|&(s, _)| s)
            } else {
                None
            };
            let (orphans, widows, avoid_inside) = {
                let node = &self.nodes[*id];
                let style = node.primary_styles().or_else(|| {
                    node.parent
                        .filter(|_| node.is_anonymous())
                        .and_then(|p| self.nodes[p].primary_styles())
                });
                let (o, w) = style.as_ref().map_or((2usize, 2usize), |s| {
                    let t = s.get_inherited_text();
                    (t.orphans.0.max(1) as usize, t.widows.0.max(1) as usize)
                });
                (o, w, style.as_ref().is_some_and(|s| avoids_column_break_inside(s)))
            };
            let total_h = lines.last().map_or(0.0, |&(_, b)| b) - lines[0].0;
            let n_lines = lines.len();
            let origin = base_start.unwrap_or(content_top);
            let mut push_whole_at: Option<f32> = None;
            for (idx, &(lt, lb)) in lines.iter().enumerate() {
                let t = lt + shift;
                let b = lb + shift;
                if (idx > 0 || *allow_first) && t >= content_top - EPSILON && b - t <= height + EPSILON {
                    let col_index = ((t - origin) / height + 1e-4).floor().max(0.0);
                    let col_start = origin + col_index * height;
                    let col_end = col_start + height;
                    if t > col_start + EPSILON && b > col_end + EPSILON {
                        if idx > 0 {
                            let max_break = n_lines.saturating_sub(widows);
                            let split_idx = idx.min(max_break);
                            if avoid_inside || split_idx < orphans || split_idx == 0 {
                                if *allow_first && lines[0].0 > origin + EPSILON && total_h <= height + EPSILON {
                                    let first_col_idx = ((lines[0].0 - origin) / height + 1e-4).floor().max(0.0);
                                    let first_col_start = origin + first_col_idx * height;
                                    let first_col_end = first_col_start + height;
                                    if lines[0].0 > first_col_start + EPSILON {
                                        push_whole_at = Some(first_col_end);
                                        break;
                                    }
                                }
                            } else if split_idx < idx {
                                let back_shift = col_end - (lines[split_idx].0 + shift);
                                if back_shift > EPSILON {
                                    for d in deltas.iter_mut().skip(split_idx) {
                                        *d += back_shift;
                                    }
                                    shift += back_shift;
                                }
                            }
                        }
                        if push_whole_at.is_none() {
                            shift += col_end - (lt + shift);
                        }
                    }
                }
                deltas.push(shift);
            }
            if let Some(target_col_end) = push_whole_at {
                let parent_abs_y = {
                    let mut y = 0.0f32;
                    let mut at = self.nodes[*id].layout_parent.get();
                    while let Some(n) = at.filter(|&n| n != dom_id) {
                        y += self.nodes[n].unrounded_layout().location.y;
                        at = self.nodes[n].layout_parent.get();
                    }
                    if at == Some(dom_id) { Some(y) } else { None }
                };
                if let Some(p_abs_y) = parent_abs_y {
                    let il = self.nodes[*id].unrounded_layout();
                    let old_bottom = p_abs_y + il.location.y + il.size.height;
                    let new_bottom = target_col_end + il.size.height;
                    let floor = target_col_end - p_abs_y;
                    if floor > il.location.y + EPSILON {
                        self.spanner_floors.insert(*id, floor);
                        self.push_grid_lanes_dense_overlap(dom_id, *id, old_bottom, new_bottom);
                        self.clear_caches_up_to(*id, dom_id, false);
                        changed = true;
                    }
                }
                continue;
            }
            if shift > EPSILON {
                if std::env::var_os("DEBUG_GRID").is_some() {
                    eprintln!("DEBUG_GRID shift id={:?} lines={:?} deltas={:?}", id, lines, deltas);
                }
                let entry = self.line_shifts.entry(*id).or_insert_with(|| vec![0.0; deltas.len()]);
                if entry.len() != deltas.len() {
                    entry.resize(deltas.len(), 0.0);
                }
                for (e, d) in entry.iter_mut().zip(deltas.iter()) {
                    *e += d;
                }
                if self.nodes[*id].primary_styles().is_some_and(|s| {
                    s.get_position().height.is_auto()
                        && taffy::CoreStyle::aspect_ratio(&stylo_taffy::TaffyStyloStyle::from(&**s)).is_some()
                }) {
                    let prev = self.column_expansion.get(id).copied().unwrap_or(0.0);
                    self.column_expansion.insert(*id, prev + shift);
                }
                if let Some(last_bottom) = lines.last().map(|&(_, b)| b) {
                    self.push_grid_lanes_dense_overlap(dom_id, *id, last_bottom, last_bottom + shift);
                }
                self.clear_caches_up_to(*id, dom_id, false);
                changed = true;
            }
        }
        changed
    }

    /// pyro: when a densely packed `grid-lanes` item grows/moves past `old_bottom` to `new_bottom`,
    /// push any subsequent overlapping sibling (such as a spanner) in the same container down so
    /// re-layout keeps the densely packed item above it.
    fn push_grid_lanes_dense_overlap(
        &mut self,
        container_limit: crate::NodeId,
        item_id: crate::NodeId,
        old_bottom: f32,
        new_bottom: f32,
    ) {
        if new_bottom <= old_bottom + EPSILON {
            return;
        }
        let Some(parent) = self.nodes[item_id].layout_parent.get() else { return };
        let is_dense = {
            let pnode = &self.nodes[parent];
            pnode.primary_styles().is_some_and(|s| s.clone_display().inside() == DisplayInside::GridLanes)
                && taffy::LayoutGridContainer::get_grid_container_style(self, crate::taffy_node_id(parent))
                    .grid_lanes()
                    .is_some_and(|gl| gl.dense)
        };
        if !is_dense {
            return;
        }
        let Some((p_abs_y, it_left, it_right)) = ({
            let mut y = 0.0f32;
            let mut at = Some(parent);
            while let Some(n) = at.filter(|&n| n != container_limit) {
                y += self.nodes[n].unrounded_layout().location.y;
                at = self.nodes[n].layout_parent.get();
            }
            if at != Some(container_limit) {
                None
            } else {
                let il = self.nodes[item_id].unrounded_layout();
                Some((y, il.location.x, il.location.x + il.size.width))
            }
        }) else {
            return;
        };
        let siblings: Vec<crate::NodeId> = self.nodes[parent]
            .layout_children
            .borrow()
            .as_deref()
            .map(|c| c.to_vec())
            .unwrap_or_default();
        for sib in siblings {
            if sib == item_id {
                break;
            }
            let snode = &self.nodes[sib];
            if snode.is_out_of_flow() {
                continue;
            }
            let sl = snode.unrounded_layout();
            let s_abs_top = p_abs_y + sl.location.y;
            if s_abs_top >= old_bottom - EPSILON
                && s_abs_top < new_bottom - EPSILON
                && sl.location.x < it_right - EPSILON
                && it_left < sl.location.x + sl.size.width - EPSILON
            {
                let floor = new_bottom - p_abs_y;
                if floor > sl.location.y + EPSILON {
                    self.spanner_floors.insert(sib, floor);
                    self.clear_caches_up_to(sib, container_limit, false);
                }
            }
        }
    }

    #[inline(never)]
    pub(crate) fn compute_multicol_layout(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        inline_root: bool,
    ) -> LayoutOutput {
        let dom_id = dom_node_id(node_id);
        let (multicol, padding, border, margin, size, min_size, max_size, clamps_block_size) = {
            let node = &self.nodes[dom_id];
            let Some(style) = node.primary_styles() else {
                return LayoutOutput::HIDDEN;
            };
            let multicol = Multicol::of(&style);
            // (In the container's own writing mode: its algorithm runs in its logical axes.)
            let ls = node.layout_style_in(self.layout_wm);
            let clamps_block_size = !ls.min_size().height.is_auto() || !ls.max_size().height.is_auto();
            let parent_width = inputs.parent_size.width;
            let padding = ls.padding().resolve_or_zero(parent_width, resolve_calc_value);
            let border = ls.border().resolve_or_zero(parent_width, resolve_calc_value);
            let margin = ls.margin().resolve_or_zero(parent_width, resolve_calc_value);
            let adjust = if ls.box_sizing() == taffy::BoxSizing::ContentBox {
                (padding + border).sum_axes()
            } else {
                Size::ZERO
            };
            let (size, min_size, max_size) = if inputs.sizing_mode == SizingMode::InherentSize {
                let parent = inputs.parent_size;
                (
                    ls.size().maybe_resolve(parent, resolve_calc_value).maybe_add(adjust),
                    ls.min_size().maybe_resolve(parent, resolve_calc_value).maybe_add(adjust),
                    ls.max_size().maybe_resolve(parent, resolve_calc_value).maybe_add(adjust),
                )
            } else {
                (Size::NONE, Size::NONE, Size::NONE)
            };
            (multicol, padding, border, margin, size, min_size, max_size, clamps_block_size)
        };
        // pyro: and its scrollbar gutters (classic scrollbars): its columns are in its content box,
        // which they make smaller (Chrome: a 200px `overflow-x: scroll` container's columns are
        // 185px tall, WPT css-overflow `scroll-markers/targeted-column-scroll-marker-selection-001`).
        let gutter = taffy::CoreStyle::scrollbar_gutter(&self.nodes[dom_id].layout_style_in(self.layout_wm));
        let pb = padding + border + gutter;
        let pb_sum = pb.sum_axes();

        // The border box's width.
        let width = match inputs.known_dimensions.width.or(size.width.maybe_clamp(min_size.width, max_size.width)) {
            Some(width) => width,
            None => {
                let (min, max) = self.multicol_content_widths(node_id, &inputs, inline_root, &multicol, pb_sum.width);
                let content = match inputs.available_space.width {
                    AvailableSpace::Definite(available) => max.min(min.max(available - pb_sum.width)),
                    AvailableSpace::MinContent => min,
                    AvailableSpace::MaxContent => max,
                };
                (content + pb_sum.width).maybe_clamp(min_size.width, max_size.width)
            }
        }
        .max(pb_sum.width);
        if inputs.run_mode == RunMode::ComputeSize {
            if inputs.axis == RequestedAxis::Horizontal {
                return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
            }
            if let Some(height) = inputs.known_dimensions.height {
                return LayoutOutput::from_outer_size(Size { width, height });
            }
        }

        let content_width = (width - pb_sum.width).max(0.0);
        let gap = multicol.gap(Some(content_width));
        let (count, column_width) = column_boxes(multicol.count, multicol.width, content_width, gap);

        // pyro: the content's percentage heights resolve against the column height, the
        // container's content box height when it is definite (its border box here).
        let is_cell = self.nodes[dom_id]
            .primary_styles()
            .is_some_and(|style| style.clone_display().inside() == DisplayInside::TableCell);
        // (A known height that is no percentage basis does not count: a table cell's, stretched
        // by its row, CSS 2.1 § 17.5.3.)
        let percent_height = inputs
            .known_dimensions
            .height
            .filter(|_| inputs.known_dimensions_are_definite.height || !is_cell)
            .or(size.height.maybe_clamp(min_size.height, max_size.height))
            .map(|height| height.max(pb_sum.height));

        // The strip: the content laid out one column wide, as tall as it is.
        let strip_inputs = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size { width: Some(column_width + pb_sum.width), height: None },
            known_dimensions_are_definite: Size { width: true, height: true },
            parent_size: inputs.parent_size,
            available_space: Size {
                width: AvailableSpace::Definite(column_width + pb_sum.width),
                // (An inline formatting context's atomic inlines resolve percentage heights
                // against its definite available height.)
                height: match (inline_root, percent_height) {
                    (true, Some(height)) => AvailableSpace::Definite(height),
                    _ => AvailableSpace::MaxContent,
                },
            },
            vertical_margins_are_collapsible: Line::FALSE,
            extra_padding: taffy::Rect::ZERO,
        };
        // Column spanners (`column-span: all` children) are laid out as wide as the container.
        let spanning = (!inline_root).then(|| (dom_id, content_width)).filter(|_| self.doc.has_column_spanners(dom_id));
        let outer_spanners = std::mem::replace(&mut self.column_spanners, spanning);
        let outer_percent_height = std::mem::replace(&mut self.multicol_percent_height, percent_height.map(|height| (dom_id, height)));
        let mut content_top = pb.top;
        // The column height.
        let definite_height = inputs
            .known_dimensions
            .height
            .or(size.height.maybe_clamp(min_size.height, max_size.height))
            .map(|h| (h - pb_sum.height).max(0.0));
        let limit = definite_height.or(max_size.height.map(|h| (h - pb_sum.height).max(0.0)));
        let fill_auto = matches!((multicol.fill, definite_height), (ColumnFill::Auto, Some(_)))
            && (size.height.is_some() || inputs.known_dimensions.height.is_some());
        let vertical = self.nodes[dom_id].primary_styles().is_some_and(|style| style.writing_mode.is_vertical());
        // pyro: the columns' height when it is known before the content is: what a multi-column
        // container nested in them is fragmented by (`nested_fragmentation`).
        let fragmentainer = spanning.is_none()
            .then(|| match multicol.height {
                Some(height) => Some(height),
                None => definite_height.filter(|_| fill_auto),
            })
            .flatten()
            .filter(|&height| height >= 0.0);
        // pyro: a balanced container fragments a nested one by its balanced column height, found
        // again on each pass.
        let balancing = spanning.is_none() && multicol.height.is_none() && !fill_auto;
        let wrapped_rows = multicol.height.filter(|&height| !vertical && multicol.wrap && height >= 1.0);
        let fragments_nested = fragmentainer.is_some() || balancing || wrapped_rows.is_some();
        let mut pass = 0;
        let mut spanner_targets: std::collections::HashMap<crate::NodeId, f32> = std::collections::HashMap::new();
        // pyro: the tops of nested containers to break before (`ColumnFragments::pushed`).
        let mut pushed_nested: std::collections::HashMap<crate::NodeId, f32> = std::collections::HashMap::new();
        let (strip, mut breaks) = loop {
            self.multicol_strip_depth += 1;
            let outer_active_frag = std::mem::replace(&mut self.active_multicol_fragmentainer, fragmentainer.map(|h| (dom_id, content_top, h)));
            let mut strip = if inline_root {
                self.compute_inline_layout(dom_id, strip_inputs, None)
            } else {
                compute_block_layout(self, node_id, strip_inputs, None)
            };
            self.active_multicol_fragmentainer = outer_active_frag;
            if !strip.oof_candidates.is_empty()
                && self.has_positioned_split_inline_child(dom_id)
                && let Some(area) = strip.oof_positioning_area
            {
                let mut original = taffy::OofCandidates::new();
                for &c in strip.oof_candidates.as_slice() {
                    original.push(c);
                }
                taffy::LayoutContainingBlock::clear_hoisted_children(self, node_id);
                let direction = taffy::LayoutPartialTree::get_core_container_style(self, node_id).direction();
                let mut pending = strip.oof_candidates.take();
                let mut passes = 0;
                while passes < 8 {
                    passes += 1;
                    let mut held = Vec::new();
                    let mut rest = taffy::OofCandidates::new();
                    for &mut candidate in pending.take().as_mut_slice() {
                        let mut candidate = candidate;
                        if candidate.containing_block.is_none()
                            && let Some(span) = self.split_inline_holding(dom_id, dom_node_id(candidate.node), candidate.position)
                            && let Some(cb) = self.split_inline_containing_block(dom_id, span)
                        {
                            candidate.containing_block = Some(cb);
                            held.push(candidate);
                        } else {
                            rest.push(candidate);
                        }
                    }
                    if held.is_empty() {
                        break;
                    }
                    let result = taffy::compute_oof_layout_for_area(
                        self,
                        node_id,
                        &held,
                        area,
                        direction,
                        taffy::ContainingBlockClaims::NONE,
                    );
                    taffy::LayoutContainingBlock::add_hoisted_children(self, node_id, &result.hoisted);
                    let mut unclaimed = result.unclaimed;
                    rest.append(&mut unclaimed);
                    pending = rest;
                }
                strip.oof_candidates = original;
            }
            self.multicol_strip_depth -= 1;
            // Taffy's block algorithm clamps the strip by the container's `min-height` and
            // `max-height` whatever the sizing mode: under either, the content's end is taken from
            // the laid-out content instead (empty space a `min-height` adds is no content to balance).
            // pyro: a fieldset's columns start below its rendered legend where that is taller than its
            // block-start border (block layout placed the legend over the border: taffy
            // `block_child_is_rendered_legend`).
            if let Some(legend) = self.doc.fieldset_rendered_legend(dom_id) {
                let layout = self.nodes[legend].unrounded_layout();
                let outer = layout.size.height + layout.margin.top + layout.margin.bottom;
                content_top += (outer - (pb.top - padding_top_of(&self.nodes[dom_id], inputs.parent_size.width))).max(0.0);
            }
            let strip_end = (inline_root || !clamps_block_size).then(|| (strip.size.height - pb.bottom).max(content_top));
            let nested_in_multicol = self.nested_fragmentation.contains_key(&dom_id);
            let mut breaks = self.doc.multicol_breaks(dom_id, content_top, strip_end, fragments_nested, fragmentainer.is_some(), nested_in_multicol, fragmentainer);
            for &(id, origin, box_bottom) in &breaks.definite_boxes {
                if let Some(&used) = self.column_space_used.get(&id)
                    && used < -EPSILON
                {
                    breaks.definite_expansions.push((origin, box_bottom, -used));
                }
            }
            breaks.promote_tall_parallel_whole(fragmentainer);
            if !pushed_nested.is_empty() {
                breaks.forced.extend(pushed_nested.values().copied().filter(|&y| y > breaks.start + EPSILON));
                breaks.forced.sort_by(f32::total_cmp);
                breaks.forced.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
            }
            pass += 1;
            if pass <= 5 && self.nested_pass_budget > 0
                && let Some(&(outer, offset, _, _)) = self.nested_fragmentation.get(&dom_id)
                && offset > EPSILON && outer > offset + EPSILON
            {
                let room = outer - offset;
                let slots = breaks.fill_range(breaks.start, breaks.end, room, count + 1).columns;
                let row_end = slots.iter().take(count).last().map_or(content_top, |slot| slot.1);
                let mut pending = Vec::new();
                let mut floats: Vec<(f32, f32, f32, f32)> = Vec::new();
                pending.extend(self.nodes[dom_id].layout_children.borrow().iter().flatten().rev().take(MAX_FRAGMENTS).map(|&id| (id, 0.0, 0.0)));
                let mut work = MAX_FRAGMENTS;
                let mut changed = false;
                while let Some((id, parent_x, parent_y)) = pending.pop() {
                    if work == 0 { break; }
                    work -= 1;
                    let child = &self.nodes[id];
                    if child.is_out_of_flow() { continue; }
                    let Some(style) = child.primary_styles() else { continue };
                    let layout = child.unrounded_layout();
                    let x = parent_x + layout.location.x;
                    let y = parent_y + layout.location.y;
                    if style.clone_float() != Float::None {
                        floats.push((x - layout.margin.left, x + layout.size.width + layout.margin.right,
                            y - layout.margin.top, (y + layout.size.height + layout.margin.bottom).min(row_end)));
                    } else if fragmentable(child, &style) && style.clone_display().inside() == DisplayInside::Flow {
                        let item = child.layout_style();
                        if item.contain().establishes_independent_formatting_context()
                            || taffy::BlockItemStyle::align_content(&item).keyword != taffy::AlignContentKeyword::Normal
                            || taffy::BlockItemStyle::establishes_independent_formatting_context(&item)
                            || taffy::LayoutBlockContainer::block_child_establishes_formatting_context(self, crate::taffy_node_id(id))
                        { continue; }
                        let left = work.saturating_sub(pending.len());
                        pending.extend(child.layout_children.borrow().iter().flatten().rev().take(left).map(|&id| (id, x, y)));
                    } else if !fragmentable(child, &style)
                        && y < row_end && layout.size.height <= outer + EPSILON
                    {
                        let index = slots.partition_point(|slot| slot.1 <= y + EPSILON);
                        let Some(&(start, _)) = slots.get(index).filter(|_| index < count) else { continue };
                        if layout.size.height <= room - (y - start).max(0.0) + EPSILON { continue; }
                        if floats.len() > work { break; }
                        work -= floats.len();
                        let floor = floats.iter().filter(|&&(left, right, top, bottom)| {
                            x < right - EPSILON && x + layout.size.width > left + EPSILON && y < bottom - EPSILON && y + layout.size.height > top + EPSILON
                        }).map(|rect| rect.3).fold(y, f32::max);
                        if floor > y + EPSILON {
                            drop(style);
                            self.spanner_floors.insert(id, floor - parent_y);
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                for (id, parent_top, top, bottom) in breaks
                    .parallel_items
                    .iter()
                    .filter(|&&(_, _, _, _, push_if_tall)| push_if_tall)
                    .map(|&(id, parent_top, top, bottom, _)| (id, parent_top, top, bottom))
                    .chain(breaks.parallel_row_avoid_items.iter().copied())
                {
                    if top < content_top - EPSILON || top >= row_end - EPSILON {
                        continue;
                    }
                    let item_h = bottom - top;
                    let ci = slots.partition_point(|&(_, end)| end <= top + EPSILON);
                    if let Some(&(s, e)) = slots.get(ci).filter(|_| ci < count)
                        && (top > s + EPSILON && bottom > e + EPSILON || (item_h > room + EPSILON && bottom > e + EPSILON))
                    {
                        let target = if item_h <= room + EPSILON && ci + 1 < count { e } else { row_end };
                        let floor = target - parent_top;
                        if floor > self.nodes[id].unrounded_layout().location.y + EPSILON {
                            self.spanner_floors.insert(id, floor);
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.nested_pass_budget -= 1;
                    continue;
                }
            }
            let space_frag = fragmentainer.or_else(|| {
                (balancing && limit.is_some())
                    .then(|| breaks.balance(count, limit))
                    .filter(|&h| h >= 1.0)
            });
            let bal_frag = if fragmentainer.is_none() && balancing && !breaks.forced_parallel_items.is_empty() {
                Some(breaks.balance(count, limit)).filter(|&h| h >= 1.0)
            } else {
                None
            };
            let space_items = fragmentainer.is_none() && limit.is_some() && !breaks.definite_boxes.is_empty();
            if let Some(height) = fragmentainer.or(bal_frag).or_else(|| space_items.then_some(space_frag).flatten())
                && pass <= 5
                && self.nested_pass_budget > 0
                && (!breaks.forced_parallel_items.is_empty()
                    || ((fragmentainer.is_some() || space_items)
                        && (!breaks.parallel_items.is_empty()
                            || !breaks.parallel_inline_items.is_empty()
                            || !breaks.parallel_monolithic_overflows.is_empty())))
            {
                let run = breaks.fill(height, MAX_COLUMNS);
                let eff_height = height.max(1.0);
                let col_of = |y: f32, for_forced: bool| -> (f32, f32) {
                    let col_index = ((y - content_top) / eff_height + 1e-4).floor().max(0.0);
                    let nom_start = content_top + col_index * eff_height;
                    let ci = run.columns.partition_point(|&(_, end)| end <= y + EPSILON);
                    if let Some(&(s, e)) = run.columns.get(ci)
                        && (ci > 0 || for_forced || height <= EPSILON)
                    {
                        (s, e.max(s + eff_height))
                    } else {
                        (nom_start, nom_start + eff_height)
                    }
                };
                let mut changed = false;
                for &(id, parent_top, top, prev_top) in &breaks.forced_parallel_items {
                    if top < content_top - EPSILON {
                        continue;
                    }
                    let (col_start, col_end) = col_of(top, true);
                    let same_col_as_prev = prev_top.is_some_and(|pt| (col_of(pt.max(content_top), true).0 - col_start).abs() <= EPSILON);
                    let ci = run.columns.partition_point(|&(_, end)| end <= top + EPSILON);
                    let already_at_forced_break = !same_col_as_prev
                        && ci > 0
                        && (run.columns[ci - 1].1 - top).abs() <= EPSILON
                        && self.nodes[id].unrounded_layout().location.y < top - EPSILON
                        && breaks.forced.iter().any(|&f| (f - top).abs() <= EPSILON);
                    let row_already_starts_at_col_end = top < parent_top + self.nodes[id].unrounded_layout().location.y - EPSILON
                        && breaks
                            .forced_parallel_items
                            .iter()
                            .filter(|&&(_oid, opt, otop, _)| opt == parent_top && (otop - top).abs() <= EPSILON)
                            .all(|&(oid, opt, _, _)| (opt + self.nodes[oid].unrounded_layout().location.y - col_end).abs() <= EPSILON);
                    if !already_at_forced_break && !row_already_starts_at_col_end && (top > col_start + EPSILON || same_col_as_prev) {
                        let prev_in_earlier_col = prev_top.is_some_and(|pt| {
                            let prev_end = col_of(pt.max(content_top), true).1;
                            prev_end <= col_start + EPSILON
                        });
                        let target = if prev_in_earlier_col
                            && let Some(s) = self.nodes[id].layout_parent.get().and_then(|pid| self.row_flex_stretch_slack(pid))
                        {
                            col_start + s
                        } else {
                            col_end
                        };
                        let floor = self.nodes[id].unrounded_layout().location.y + (target - top);
                        if floor > self.nodes[id].unrounded_layout().location.y + EPSILON {
                            self.spanner_floors.insert(id, floor);
                            if fragmentainer.is_some()
                                && let Some(parent) = self.nodes[id].layout_parent.get()
                            {
                                self.flex_line_lengths.remove(&parent);
                            }
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                for &(id, parent_top, top, bottom, push_if_tall) in breaks.parallel_items.iter().filter(|_| {
                    fragmentainer.is_some() || (limit.is_some() && !breaks.definite_boxes.is_empty())
                }) {
                    if let Some(&target) = spanner_targets.get(&id) {
                        let needed = (target - parent_top).max(0.0);
                        let existing = self.spanner_floors.get(&id).copied().unwrap_or(0.0);
                        if needed + EPSILON < existing {
                            if needed > EPSILON {
                                self.spanner_floors.insert(id, needed);
                            } else {
                                self.spanner_floors.remove(&id);
                                spanner_targets.remove(&id);
                            }
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                            continue;
                        }
                    }
                    if top < content_top - EPSILON || (!push_if_tall && height > EPSILON && bottom - top > eff_height + EPSILON) {
                        continue;
                    }
                    let (col_start, col_end) = col_of(top, false);
                    let col_held_whole = height <= EPSILON && breaks.whole.iter().any(|&(a, b)| a <= col_start + EPSILON && b >= col_end - EPSILON);
                    let limit_end = col_end.min(col_start + eff_height);
                    let target = if col_held_whole { col_end } else { limit_end };
                    if top > col_start + EPSILON && bottom > limit_end + EPSILON {
                        let floor = target - parent_top;
                        if floor > self.nodes[id].unrounded_layout().location.y + EPSILON {
                            spanner_targets.insert(id, target);
                            self.spanner_floors.insert(id, floor);
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                if self.apply_parallel_inline_shifts(dom_id, content_top, height, Some(&run.columns), &breaks.parallel_inline_items) {
                    changed = true;
                }
                for &(id, top, bottom) in &breaks.parallel_monolithic_overflows {
                    if height <= EPSILON || top < content_top - EPSILON {
                        continue;
                    }
                    let (_, col_end) = col_of(top, false);
                    let wanted = if bottom > col_end + EPSILON && bottom - top > height + EPSILON {
                        (bottom - col_end).max(0.0)
                    } else {
                        0.0
                    };
                    let prior = self.parallel_monolithic_trims.get(&id).copied().unwrap_or(0.0);
                    if (prior - wanted).abs() > EPSILON {
                        if wanted > EPSILON {
                            self.parallel_monolithic_trims.insert(id, wanted);
                        } else {
                            self.parallel_monolithic_trims.remove(&id);
                        }
                        self.clear_caches_up_to(id, dom_id, true);
                        changed = true;
                    }
                }
                if changed {
                    self.nested_pass_budget -= 1;
                    continue;
                }
            }
            let balance_definite_height = (space_frag.is_none() && balancing && spanning.is_none() && !breaks.definite_boxes.is_empty())
                .then(|| breaks.balance(count, limit))
                .filter(|&h| h >= 1.0);
            if let Some(height) = space_frag.or(balance_definite_height) && pass <= 5 && self.nested_pass_budget > 0 && (space_frag.is_none() || !breaks.parallel_floats.is_empty() || !breaks.overflow_parents.is_empty() || !breaks.definite_boxes.is_empty() || !breaks.parallel_inline_items.is_empty() || !breaks.column_flex_expandable.is_empty()) {
                let run = breaks.fill(height, MAX_COLUMNS);
                let mut changed = false;
                if space_frag.is_some() {
                for &(id, parent_top, top, bottom, m_top, tall_ok) in &breaks.parallel_floats {
                    let index = run.columns.partition_point(|&(s, end)| {
                        end < top - EPSILON
                            || (end <= top + EPSILON
                                && (end >= s + height - EPSILON
                                    || breaks.forced.iter().any(|&f| (f - top).abs() <= EPSILON)))
                    });
                    if let Some(&(start, end)) = run.columns.get(index)
                        && top > start + EPSILON
                        && bottom > end + EPSILON
                        && (tall_ok || bottom - top <= height + EPSILON)
                        && let Some(&(next, _)) = run.columns.get(index + 1)
                    {
                        // Only skip past an unforced `end < start + height` on initial placement when
                        // the float itself caused that early break rather than another range in `loose`.
                        let other_crosses_at_end = breaks.loose.iter().any(|&(a, b)| {
                            a <= end + EPSILON && b > start + height + EPSILON && (a < top - EPSILON || b < bottom - EPSILON)
                        });
                        let target = if (end - top).abs() <= EPSILON
                            && !self.spanner_floors.contains_key(&id)
                            && !other_crosses_at_end
                        {
                            start + height
                        } else {
                            next
                        };
                        let floor = target - parent_top + m_top;
                        if floor > self.nodes[id].unrounded_layout().location.y + EPSILON {
                            self.spanner_floors.insert(id, floor);
                            if fragmentainer.is_some()
                                && let Some(parent) = self.nodes[id].layout_parent.get()
                            {
                                self.flex_line_lengths.remove(&parent);
                            }
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                }
                let mut parents = std::collections::BTreeMap::new();
                if space_frag.is_some() {
                for token in &breaks.overflow_parents {
                    let start = token.origin + token.consumed;
                    let entry = parents.entry(token.owner).or_insert((token.origin, start));
                    entry.1 = entry.1.min(start);
                }
                }
                for &(id, origin, _) in &breaks.definite_boxes {
                    parents.entry(id).or_insert((origin, origin));
                }
                for (id, (origin, parallel_start)) in parents {
                    let bottom = origin + self.nodes[id].unrounded_layout().size.height;
                    let prior = self.column_space_used.get(&id).copied().unwrap_or(0.0);
                    let is_definite = breaks.definite_boxes.iter().any(|&(did, _, _)| did == id);
                    let mut used = 0.0;
                    let short = &run.columns[..run.columns.len().saturating_sub(1)];
                    let first = short.partition_point(|&(_, end)| end <= parallel_start);
                    for i in first..short.len() {
                        let (start, end) = run.columns[i];
                        let next = run.columns[i + 1].0;
                        let left = bottom + prior - used - end;
                        if left <= EPSILON { break; }
                        let content_h = (height - breaks.clone_room(start, height)).max(0.0);
                        let mut col_used = (content_h - (end - start)).clamp(0.0, left);
                        if is_definite && next > end + EPSILON && end <= start + content_h + EPSILON {
                            col_used -= next - end;
                        }
                        if space_frag.is_some() || col_used < -EPSILON {
                            used += col_used;
                        }
                    }
                    if (prior - used).abs() > EPSILON {
                        self.column_space_used.insert(id, used);
                        self.clear_caches_up_to(id, dom_id, true);
                        changed = true;
                    }
                }
                if space_frag.is_some() {
                for &(id, item_top, item_bottom, overflow_bottom) in &breaks.column_flex_expandable {
                    let crosses = run
                        .columns
                        .iter()
                        .take(run.columns.len().saturating_sub(1))
                        .any(|&(_, end)| end > item_top + EPSILON && end < overflow_bottom - EPSILON);
                    if crosses && overflow_bottom > item_bottom + EPSILON {
                        let prior = self.column_flex_expansion.get(&id).copied().unwrap_or(0.0);
                        let wanted = (overflow_bottom - item_bottom) + prior;
                        if (prior - wanted).abs() > EPSILON {
                            self.column_flex_expansion.insert(id, wanted);
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                if self.apply_parallel_inline_shifts(dom_id, content_top, height, Some(&run.columns), &breaks.parallel_inline_items) {
                    changed = true;
                }
                }
                if changed {
                    self.nested_pass_budget -= 1;
                    continue;
                }
            }
            if pass <= 5 && self.nested_pass_budget > 0 && !breaks.overflow_breaks.is_empty() {
                let slot_height = self.nested_fragmentation.get(&dom_id).map(|ctx| ctx.0).or(fragmentainer);
                let height = slot_height.unwrap_or_else(|| breaks.balance(count, limit));
                let run = breaks.fill(height, MAX_COLUMNS);
                let mut changed = false;
                for token in &breaks.overflow_breaks {
                    let id = token.resume;
                    if let Some(boundary) = token.next_start(&run, slot_height) {
                        let floor = boundary - token.origin;
                        if floor > self.nodes[id].unrounded_layout().location.y + EPSILON {
                            self.spanner_floors.insert(id, floor);
                            if fragmentainer.is_some()
                                && let Some(parent) = self.nodes[id].layout_parent.get()
                            {
                                self.flex_line_lengths.remove(&parent);
                            }
                            self.clear_caches_up_to(id, dom_id, false);
                            changed = true;
                        }
                    }
                }
                if self.apply_parallel_inline_shifts(dom_id, content_top, height, Some(&run.columns), &breaks.parallel_inline_items) {
                    changed = true;
                }
                if changed {
                    self.nested_pass_budget -= 1;
                    continue;
                }
            }
            // pyro: a column spanner comes after the content before it, also what overflows the
            // boxes before it (Chromium lays that content out in the row of columns the spanner
            // ends; WPT css-multicol `multicol-span-all-children-height-013`): it is pushed below
            // it (`block_child_min_top`) and the strip laid out again.
            let floors_changed = spanning.is_some()
                && pass <= 5
                && self.nested_pass_budget > 0
                && self.update_spanner_floors(dom_id);
            if floors_changed {
                self.nested_pass_budget -= 1;
                continue;
            }
            if breaks.nested.is_empty() || pass > 5 || self.nested_pass_budget == 0 {
                if fragmentainer.is_none() && !balancing && !breaks.balance_forced.is_empty() {
                    breaks.forced.append(&mut breaks.balance_forced);
                    breaks.forced.sort_by(f32::total_cmp);
                    breaks.forced.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
                }
                break (strip, breaks);
            }
            // pyro: a multi-column container nested in these columns is fragmented by them: it is
            // told the column height and where in its column it starts, and the strip is laid out
            // again until that holds (a nested container's rows end where these columns do).
            let fragmentainer =
                fragmentainer.or_else(|| balancing.then(|| breaks.balance(count, limit)).filter(|&height| height >= 1.0));
            let columns = fragmentainer.map(|height| breaks.fill(height, MAX_COLUMNS).columns);
            let tail = fragmentainer.zip(columns.as_ref()).and_then(|(height, columns)| {
                if !multicol.wrap || !matches!(multicol.fill, ColumnFill::Balance | ColumnFill::BalanceAll) || columns.is_empty() { return None; }
                let index = (columns.len() - 1) / count * count;
                let start = columns[index].0;
                let balanced = breaks.balance_range(start, breaks.end, count, Some(height)).min(height).max(1.0);
                let pieces = breaks.fill_range(start, breaks.end, balanced, count + 1).columns;
                (pieces.len() <= count).then_some((index, start, balanced, pieces))
            });
            let mut planned = Vec::new();
            if let Some(height) = wrapped_rows.filter(|_| spanning.is_some()) {
                let rows = RowSlots { origin: content_top, height, stride: height + multicol.row_gap(definite_height) };
                let spans = self.doc.column_spanner_ranges(dom_id);
                let leads = self.doc.column_spanner_leads(dom_id);
                let ids = self.doc.column_spanners_of(dom_id);
                let mut start = content_top;
                let mut top = content_top;
                for part in 0..=spans.len() {
                    let lift = ids.get(part).map_or(0.0, |(id, _)| (-self.nodes[*id].unrounded_layout().margin.top).max(0.0));
                    let end = spans.get(part).map_or(breaks.end, |span| span.0 + lift);
                    if end > start + EPSILON {
                        let pieces = rows.plan(Part { breaks: &breaks, start, end }, top, count, MAX_COLUMNS.saturating_sub(planned.len()), matches!(multicol.fill, ColumnFill::Balance | ColumnFill::BalanceAll));
                        if let Some(last) = pieces.last() {
                            top = last.2 + last.3;
                            let tail = pieces.partition_point(|piece| piece.2 < last.2);
                            for (index, piece) in pieces.iter().enumerate() {
                                planned.push((piece.0, piece.1, piece.3, tail.saturating_sub(index), last.3));
                            }
                        }
                    }
                    if planned.len() >= MAX_COLUMNS { break; }
                    if let Some(&(before, after, _)) = spans.get(part) {
                        top = rows.spanner_top(top, after - before) - lift + after - before;
                        start = after - leads.get(part).copied().unwrap_or(0.0);
                    }
                }
            }
            let mut changed = false;
            for &(id, y) in &breaks.nested {
                let slot = planned.partition_point(|piece| piece.0 <= y + EPSILON).checked_sub(1).and_then(|index| planned.get(index)).filter(|piece| y < piece.1 + EPSILON);
                let wanted = slot.map(|&(start, _, height, left, tail)| (height, (y - start).clamp(0.0, height), left, tail)).or_else(|| fragmentainer.zip(columns.as_ref()).map(|(height, columns)| {
                    let index = columns.partition_point(|c| c.0 <= y + EPSILON).saturating_sub(1);
                    let start = columns.get(index).map_or(breaks.start, |c| c.0);
                    if let Some((tail_index, tail_start, balanced, pieces)) = &tail {
                        if y >= *tail_start - EPSILON {
                            let index = pieces.partition_point(|piece| piece.0 <= y + EPSILON).saturating_sub(1);
                            let start = pieces.get(index).map_or(*tail_start, |piece| piece.0);
                            return (*balanced, (y - start).clamp(0.0, *balanced), 0, *balanced);
                        }
                        return (height, (y - start).clamp(0.0, height), tail_index.saturating_sub(index), *balanced);
                    }
                    (height, (y - start).clamp(0.0, height), usize::MAX, height)
                }));
                let laid_out = self.nodes[id].element_data().and_then(|e| e.layout_data.as_deref()).and_then(|l| l.columns.as_deref());
                let used = laid_out.and_then(|c| c.nested);
                // (Before its top margin: the margin is truncated at the break.)
                let margin_top = y - self.nodes[id].unrounded_layout().margin.top.max(0.0);
                // (Not past `break-before: avoid`, which outweighs what the row breaks.)
                let avoided = self.nodes[id].primary_styles().is_some_and(|style| {
                    use style::values::computed::BreakBetween as B;
                    matches!(style.get_box().break_before, B::Avoid | B::AvoidColumn)
                });
                if laid_out.is_some_and(|c| c.pushed)
                    && !avoided
                    && used.is_some()
                    && !pushed_nested.contains_key(&id)
                {
                    pushed_nested.insert(id, margin_top);
                    changed = true;
                }
                match wanted {
                    Some(wanted) => self.nested_fragmentation.insert(id, wanted),
                    None => self.nested_fragmentation.remove(&id),
                };
                let same = match (used, wanted) {
                    (None, None) => true,
                    (Some(a), Some(b)) => (a.0 - b.0).abs() <= EPSILON && (a.1 - b.1).abs() <= EPSILON && a.2 == b.2 && a.3 == b.3,
                    _ => false,
                };
                if !same {
                    changed = true;
                    self.clear_caches_up_to(id, dom_id, false);
                }
            }
            if !changed {
                break (strip, breaks);
            }
            self.nested_pass_budget -= 1;
        };
        self.multicol_percent_height = outer_percent_height;
        self.column_spanners = outer_spanners;
        if inputs.run_mode == RunMode::ComputeSize {
            // The strip wrote its boxes' layouts at this width: a cached final layout of the
            // container at another width would leave them there.
            use taffy::CacheTree as _;
            self.cache_clear(node_id);
        }
        // pyro: so does a container of no definite height (a size-contained one): Chrome lays out no
        // run of 1px overflow columns (scrollWidth 752, not 8242: WPT css-contain
        // `contain-size-multicol-002`, where classic scrollbars show the overflow). Classic
        // scrollbars only, so that overlay mode keeps its results.
        breaks.whole_in_empty_columns = multicol.height.is_some_and(|height| height <= EPSILON);
        // (Not an authored `height: 0`: Chrome makes overflow columns there, css-multicol
        // `multicol-zero-height-001`.)
        breaks.one_column_when_empty = multicol.height.is_none()
            && size.height.is_none()
            && definite_height.is_some_and(|h| h <= EPSILON);
        // The strip's parts: runs of columns, and the spanners between them (strip ranges).
        let spanners = match spanning {
            Some(_) => self.doc.column_spanner_ranges(dom_id),
            None => Vec::new(),
        };
        let spanner_leads = match spanning {
            Some(_) => self.doc.column_spanner_leads(dom_id),
            None => Vec::new(),
        };
        // pyro: how far each spanner's negative top margin pulls its row up over the row before
        // it (that row still ends where its content does: Chromium; WPT css-multicol
        // `multicol-span-all-children-height-010`).
        let spanner_lifts: Vec<f32> = match spanning {
            Some(_) => self.doc.column_spanners_of(dom_id).into_iter().map(|(id, _)| (-self.nodes[id].unrounded_layout().margin.top).max(0.0)).collect(),
            None => Vec::new(),
        };
        let lift = |part: usize| spanner_lifts.get(part).copied().unwrap_or(0.0);
        // pyro: the outer fragmentation this container is nested in (see `fragmentainer`).
        let nested_ctx = (spanners.is_empty() && multicol.height.is_none())
            .then(|| self.nested_fragmentation.get(&dom_id).copied())
            .flatten();
        // pyro: so nested, with column spanners.
        let nested_span_ctx = (!spanners.is_empty() && (multicol.height.is_none() || multicol.wrap))
            .then(|| self.nested_fragmentation.get(&dom_id).copied())
            .flatten();
        // pyro: so nested with an explicit `column-height` and wrapping rows (css-multicol-2).
        let nested_rows_ctx = (spanners.is_empty() && multicol.height.is_some() && multicol.wrap)
            .then(|| self.nested_fragmentation.get(&dom_id).copied())
            .flatten();

        // The fragments, row by row: as many columns as each run of content needs, past the
        // container's end if it must.
        let scale = self.doc.viewport.scale();
        let snap = |v: f32| (v * scale).round() / scale;
        let mut row_top = content_top;
        let mut run_start = content_top;
        let column_x = |i: usize| {
            let step = i as f32 * (column_width + gap);
            snap(if multicol.rtl { pb.left + content_width - column_width - step } else { pb.left + step })
        };
        // pyro: an explicit `column-height` with wrapping columns lays the rows out on a grid
        // (`RowSlots`), which the spanners take part in.
        let slotted = multicol.height.filter(|_| multicol.wrap && !spanners.is_empty()).map(|height| {
            let height = height.max(0.0);
            RowSlots { origin: content_top, height, stride: height + multicol.row_gap(definite_height) }
        });
        // pyro: nested in another container's columns (`nested_ctx`), the columns make a row in
        // each outer column the box reaches: the first as tall as what is left of its outer
        // column, the others as tall as an outer column, each filled in turn; the row the content
        // ends in is balanced (unless `column-fill: auto`). A definite height ends the rows.
        // pyro: the fragments this container makes, within its cap and the pass's budget (the only
        // place they are added: `FragmentSink::push`).
        // (A run that only measures takes its fragments from the measure budget too.)
        let measuring = inputs.run_mode != RunMode::PerformLayout;
        let start_budget = if measuring {
            self.column_fragment_budget.min(self.column_measure_budget)
        } else {
            self.column_fragment_budget
        };
        // pyro: CSS Break 3 § 5.2 — truncate collapsed top margins that cross an unforced column
        // break while an earlier sibling's overflow runs in parallel across that break (WPT
        // css-break `margin-at-break-001`..`-005`).
        if !vertical
            && spanners.is_empty()
            && (!breaks.parallel_margins.is_empty()
                || !breaks.parallel_lane_gaps.is_empty()
                || (inputs.run_mode == RunMode::PerformLayout && !breaks.grid_nodes.is_empty()))
            && let Some(height) = fragmentainer
            && height > EPSILON
        {
            for _ in 0..4 {
                if breaks.parallel_margins.is_empty()
                    && breaks.parallel_lane_gaps.is_empty()
                    && (inputs.run_mode != RunMode::PerformLayout || breaks.grid_nodes.is_empty())
                {
                    break;
                }
                let run = breaks.fill(height, MAX_COLUMNS);
                let mut shifted = false;
                let mut seen_parents = std::collections::HashSet::new();
                for &(parent_id, child_index, gap_start, child_top) in &breaks.parallel_margins {
                    if !seen_parents.insert((parent_id, child_index)) {
                        continue;
                    }
                    let break_at = run
                        .columns
                        .iter()
                        .take(run.columns.len().saturating_sub(1))
                        .map(|&(_, end)| end)
                        .find(|&col_end| {
                            gap_start - EPSILON <= col_end
                                && col_end < child_top - EPSILON
                                && !breaks.forced.iter().any(|&f| (f - col_end).abs() <= EPSILON)
                        });
                    let Some(col_end) = break_at else {
                        continue;
                    };
                    let delta = child_top - col_end;
                    if delta <= EPSILON {
                        continue;
                    }
                    let siblings: Vec<crate::NodeId> = self.doc.nodes[parent_id]
                        .layout_children
                        .borrow()
                        .as_deref()
                        .map(|c| c[child_index..].to_vec())
                        .unwrap_or_default();
                    for sid in siblings {
                        if self.doc.nodes[sid].is_out_of_flow() {
                            continue;
                        }
                        self.doc.nodes[sid].update_unrounded_layout(|l| l.location.y -= delta);
                        self.doc.nodes[sid].final_layout_mut().location.y -= delta;
                    }
                    // Shrink auto-height ancestor wrappers up to `dom_id` and shift their
                    // following siblings up by the same delta.
                    let mut cur = parent_id;
                    while cur != dom_id {
                        let auto_h = self.doc.nodes[cur].primary_styles().is_some_and(|s| {
                            s.get_position().height == style::values::computed::Size::Auto
                        });
                        if auto_h {
                            self.doc.nodes[cur].update_unrounded_layout(|l| {
                                l.size.height = (l.size.height - delta).max(0.0);
                            });
                            let fl = self.doc.nodes[cur].final_layout_mut();
                            fl.size.height = (fl.size.height - delta).max(0.0);
                        }
                        let Some(anc) = self.doc.nodes[cur].layout_parent.get() else {
                            break;
                        };
                        if auto_h {
                            let following: Vec<crate::NodeId> = self.doc.nodes[anc]
                                .layout_children
                                .borrow()
                                .as_deref()
                                .and_then(|c| c.iter().position(|&id| id == cur).map(|i| c[i + 1..].to_vec()))
                                .unwrap_or_default();
                            for fid in following {
                                if self.doc.nodes[fid].is_out_of_flow() {
                                    continue;
                                }
                                self.doc.nodes[fid].update_unrounded_layout(|l| l.location.y -= delta);
                                self.doc.nodes[fid].final_layout_mut().location.y -= delta;
                            }
                        } else {
                            break;
                        }
                        cur = anc;
                    }
                    shifted = true;
                }
                for (lane_items, gap_start, gap_end) in &breaks.parallel_lane_gaps {
                    let break_at = run
                        .columns
                        .iter()
                        .take(run.columns.len().saturating_sub(1))
                        .map(|&(_, end)| end)
                        .find(|&col_end| {
                            *gap_start - EPSILON <= col_end
                                && col_end < *gap_end - EPSILON
                                && !breaks.forced.iter().any(|&f| (f - col_end).abs() <= EPSILON)
                        });
                    let Some(col_end) = break_at else {
                        continue;
                    };
                    let delta = *gap_end - col_end;
                    if delta <= EPSILON {
                        continue;
                    }
                    for &nid in lane_items {
                        self.doc.nodes[nid].update_unrounded_layout(|l| l.location.y -= delta);
                        self.doc.nodes[nid].final_layout_mut().location.y -= delta;
                    }
                    shifted = true;
                }
                if inputs.run_mode == RunMode::PerformLayout
                    && !breaks.grid_nodes.is_empty()
                    && self.apply_grid_fragment_gaps(&breaks, &run.columns)
                {
                    shifted = true;
                }
                if !shifted {
                    break;
                }
                let nested_in_multicol = self.nested_fragmentation.contains_key(&dom_id);
                breaks = self.doc.multicol_breaks(dom_id, content_top, None, fragments_nested, fragmentainer.is_some(), nested_in_multicol, fragmentainer);
                breaks.promote_tall_parallel_whole(fragmentainer);
            }
        }
        let mut sink = FragmentSink::new(start_budget, breaks.end, column_x(0), column_width, pb.left);
        let mut pushed = false;
        // pyro: the rows a nested container of `box-decoration-break: clone` adds after its first,
        // each with its borders and padding repeated (`nested_ctx` below; its height grows by them).
        let mut clone_rows = 0usize;
        let mut clone_insets = 0.0f32;
        if let Some((outer_height, offset, mut full_slots, tail_height)) = nested_ctx {
            let box_end_of_content = definite_height.map(|height| content_top + height);
            // pyro: of `box-decoration-break: clone`, each row (each outer fragment of the box)
            // ends with the box's block-end border and padding, and each after the first starts
            // with its block-start ones: the rows are that much shorter, and end when the content
            // height is used up, not where the box's own height ends (Chromium; WPT css-multicol
            // `multicol-breaking-004`).
            let clone = self.nodes[dom_id]
                .primary_styles()
                .is_some_and(|style| style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone);
            let (clone_top, clone_bottom) = if clone { (pb.top, pb.bottom) } else { (0.0, 0.0) };
            clone_insets = clone_top + clone_bottom;
            // (As many fragments as its content height needs, rows of it or not: the first as
            // much as is left of its outer column, the others a whole one, less the decorations.)
            if let (true, Some(height)) = (clone, definite_height) {
                let first_left = outer_height - offset - content_top;
                let first_room = (if first_left >= 1.0 { first_left } else { outer_height }) - clone_bottom;
                let room = outer_height - clone_top - clone_bottom;
                if first_room >= 1.0 && room >= 1.0 && height > first_room + EPSILON {
                    clone_rows = (((height - first_room) / room - EPSILON).ceil() as usize).min(MAX_FRAGMENTS);
                }
            }
            let mut consumed = 0.0f32;
            let first = outer_height - offset - content_top;
            let (mut top, mut available) = if first >= 1.0 { (content_top, first) } else { (content_top, outer_height) };
            let mut start = breaks.start;
            let end = breaks.end;
            let mut placed: Vec<(f32, f32, f32, f32)> = Vec::new(); // (start, end, row top, row height)
            let mut last_row_extended = (f32::NAN, 0.0f32);
            loop {
                let box_end = box_end_of_content.map(|end| if clone { top + (end - content_top - consumed) } else { end });
                // (What the row may hold: its outer column's room less the repeated decorations.)
                let room = (available - clone_bottom - if !placed.is_empty() { clone_top } else { 0.0 }).max(1.0);
                let row_height = box_end.map_or(room, |end| room.min(end - top).max(1.0));
                if !breaks.repeats.is_empty() {
                    breaks.repeats.retain(|r| {
                        !(r.top >= start - EPSILON && r.top < start + available - EPSILON && !r.allows(available))
                    });
                }
                full_slots = full_slots.saturating_sub(1);
                let next_height = if full_slots == 0 { tail_height } else { outer_height };
                // (Past the fragment cap, what is left goes to one last column.)
                if placed.len() + count + 1 >= sink.room() {
                    placed.push((start, end, top, row_height));
                    row_top = top + row_height;
                    break;
                }
                let last_box_row = box_end.is_some_and(|end| top + room >= end - EPSILON);
                let run = breaks.fill_range(start, end, row_height, count + 1);
                if placed.is_empty() && offset > EPSILON && first >= 1.0 {
                    let violates = |a: f32| containing(&breaks.strict, a + row_height).is_some_and(|(s, _)| s <= a + EPSILON);
                    pushed = run.columns.first().is_some_and(|&(a, b)| violates(a) || b - a > row_height + EPSILON);
                    // A later column of this row, partway down its outer column, that would break
                    // what is kept together is left empty: what it would hold starts the next
                    // row, a whole outer column tall (WPT css-multicol `multicol-nested-013`).
                    // (Not once the row's first column breaks something itself: then the row
                    // takes lesser breaks too, as Chromium weighs them.)
                    if !last_box_row
                        && run.columns.first().is_some_and(|c| !violates(c.0))
                        && let Some(i) = (1..count.min(run.columns.len())).find(|&i| violates(run.columns[i].0))
                    {
                        placed.extend(run.columns.iter().take(i).map(|&(a, b)| (a, b, top, row_height)));
                        // (Its columns from there are empty: a box broken there fills them, as
                        // Chromium shows it; WPT css-multicol `multicol-nested-016`.)
                        let at = run.columns[i].0;
                        placed.extend((i..count).map(|_| (at, at, top, row_height)));
                        start = at;
                        consumed += row_height;
                        top += row_height + clone_bottom + clone_top;
                        available = next_height;
                        continue;
                    }
                }
                if run.columns.len() <= count || last_box_row {
                    let sequential = matches!(multicol.fill, ColumnFill::Auto) && !fill_auto;
                    let height = if (matches!(multicol.fill, ColumnFill::Balance | ColumnFill::BalanceAll) || !fill_auto) && !sequential {
                        breaks.balance_range(start, end, count, Some(row_height)).min(row_height)
                    } else {
                        row_height
                    };
                    let columns = breaks.fill_range(start, end, height, sink.room().saturating_sub(placed.len()).max(1)).columns;
                    let content = columns.iter().map(|&(a, b)| b - a).fold(0.0f32, f32::max).min(row_height);
                    let height = if sequential && columns.len() == 1 { content } else { height };
                    let shown = if box_end.is_some() { row_height } else { height };
                    placed.extend(columns.into_iter().map(|(a, b)| (a, b, top, shown)));
                    // (The row reaches past its balanced columns to the end of the box.)
                    last_row_extended = (top, shown - height);
                    row_top = top + shown;
                    break;
                }
                placed.extend(run.columns.iter().take(count).map(|&(a, b)| (a, b, top, row_height)));
                start = run.columns[count].0;
                consumed += row_height;
                top += row_height + clone_bottom + clone_top;
                available = next_height;
            }
            let mut index = 0;
            let mut previous_top = f32::NAN;
            for (start, end, row, height) in placed {
                let extended = if row == last_row_extended.0 { last_row_extended.1.max(0.0) } else { 0.0 };
                index = if row == previous_top { index + 1 } else { 0 };
                previous_top = row;
                let x = column_x(index);
                let start = snap(start);
                // (Not snapped: the rows meet the outer columns' breaks exactly.)
                sink.push(ColumnFragment {
                    start,
                    end: snap(end),
                    strip_end: end,
                    x,
                    width: column_width,
                    top: row,
                    height,
                    offset: Point { x: x - pb.left, y: row - start },
                    spanner: false,
                    extended,
                    exact_x: f32::NAN,
                    block_rounding_error: 0.0,
                });
            }
        }
        // pyro: nested in another container's columns with rows of an explicit `column-height`
        // (`nested_rows_ctx`): rows that height, `row-gap` apart, each filled in turn; a row that
        // does not fit what is left of its outer column starts the next one, the gap before it
        // truncated (Chromium; WPT css-multicol `column-height-027`, `-028`).
        if let (Some((outer_height, offset, _, _)), Some(row_height)) = (nested_rows_ctx, multicol.height) {
            let row_height = row_height.max(1.0);
            let row_gap = multicol.row_gap(definite_height);
            let end = breaks.end;
            let mut start = breaks.start;
            let mut top = content_top;
            let mut placed = 0usize;
            // What is left of the current row (a row taller than an outer column is cut there and
            // goes on at the top of the next, its pieces filled in turn: `column-height-025`).
            let mut row_left = row_height;
            // Where the outer column that holds `y` ends (`y` at a boundary: the one it starts).
            let boundary = |y: f32| ((offset + y) / outer_height + 1e-4).floor() * outer_height + outer_height - offset;
            loop {
                // (A new row after a gap: the outer column the gap starts in; a gap that reaches
                // past its end is truncated there.)
                let fresh = row_left == row_height;
                let mut column_end = boundary(if fresh && placed > 0 { (top - row_gap - 0.5).max(content_top) } else { top });
                if top >= column_end - EPSILON {
                    top = column_end;
                    column_end = boundary(top);
                }
                let at_column_start = (top - (column_end - outer_height)).abs() <= EPSILON;
                if fresh && placed > 0 && top + row_height > column_end + EPSILON && !at_column_start {
                    // A row that does not fit what is left of its outer column starts the next.
                    top = column_end;
                    continue;
                }
                let piece = row_left.min(column_end - top).max(1.0);
                let last = count + 1 >= sink.room();
                let run = breaks.fill_range(start, end, piece, if last { 1 } else { count + 1 });
                for (index, &(a, b)) in run.columns.iter().take(count).enumerate() {
                    let x = column_x(index);
                    let a = snap(a);
                    sink.push(ColumnFragment {
                        start: a,
                        end: snap(b),
                        strip_end: b,
                        x,
                        width: column_width,
                        top,
                        height: piece,
                        offset: Point { x: x - pb.left, y: top - a },
                        spanner: false,
                        extended: 0.0,
                        exact_x: f32::NAN,
                        block_rounding_error: 0.0,
                    });
                    placed += 1;
                }
                row_top = top + piece;
                match run.columns.get(count) {
                    Some(&(next, _)) if !last && next < end - EPSILON => {
                        start = next;
                        if piece < row_left - EPSILON {
                            // The row goes on in the next outer column.
                            row_left -= piece;
                            top = row_top;
                        } else {
                            row_left = row_height;
                            top = row_top + row_gap;
                        }
                    }
                    _ => break,
                }
            }
        }
        // pyro: nested in another container's columns, with spanners (`nested_span_ctx`): its
        // parts in turn from the top, each run of columns in rows that end where the outer
        // columns do (the run's last row balanced), each spanner after the run before it, cut
        // where the outer columns end (Chromium; WPT css-multicol `spanner-fragmentation-*`).
        if let Some((outer_height, offset, _, _)) = nested_span_ctx {
            let boundary = |y: f32| ((offset + y) / outer_height + 1e-4).floor() * outer_height + outer_height - offset;
            // (Where `y` is not at the top of an outer column, the next one's top.)
            let next_column = |y: f32| {
                let end = boundary(y);
                if (y - (end - outer_height)).abs() <= EPSILON { y } else { end }
            };
            // pyro: a spanner's forced breaks are breaks of the outer columns, where it is
            // (Chromium; WPT css-multicol `spanner-fragmentation-010`, `-012`).
            let forced: Vec<(bool, bool, bool)> = self
                .doc
                .column_spanners_of(dom_id)
                .into_iter()
                .map(|(id, _)| {
                    self.nodes[id].primary_styles().map_or((false, false, false), |style| {
                        use style::values::computed::BreakBetween as B;
                        let forces = |b: B| matches!(b, B::Column | B::Always);
                        let unbreakable = avoids_column_break_inside(&style) || !fragmentable(&self.nodes[id], &style);
                        (forces(style.get_box().break_before), forces(style.get_box().break_after), unbreakable)
                    })
                })
                .collect();
            let mut top = content_top;
            let mut run_start = breaks.start;
            let slots_at = |y: f32| slotted.map(|rows| RowSlots { origin: content_top.max(boundary(y) - outer_height), ..rows });
            let fresh_row = |y: f32, rows: RowSlots| {
                let end = boundary(y);
                if y + rows.height > end + EPSILON && y > end - outer_height + EPSILON { end } else { y }
            };
            'parts: for part in 0..=spanners.len() {
                if sink.closed() {
                    break;
                }
                let run_end = spanners.get(part).map_or(breaks.end, |s| s.0 + lift(part));
                let mut start = run_start;
                while run_end > start + EPSILON {
                    if sink.closed() {
                        break 'parts;
                    }
                    let mut available = boundary(top) - top;
                    if let Some(rows) = slots_at(top) {
                        let (next, room) = rows.content_start(top);
                        top = if room == rows.height { fresh_row(next.min(boundary(top)), rows) } else { next };
                        available = room.min(boundary(top) - top);
                    }
                    if slotted.is_none() && available + EPSILON < outer_height
                        && containing(&breaks.loose, start + available).is_some_and(|(a, b)| a <= start + EPSILON && b - start <= outer_height)
                    {
                        top = boundary(top);
                        available = outer_height;
                    }
                    let available = available.max(1.0);
                    let run = breaks.fill_range(start, run_end, available, count + 1);
                    let (columns, height, next) = if run.columns.len() <= count {
                        let height = if part == spanners.len() && matches!(multicol.fill, ColumnFill::Auto) && top > content_top + EPSILON {
                            run.columns.iter().map(|(a, b)| b - a).fold(0.0, f32::max).min(available)
                        } else {
                            breaks.balance_range(start, run_end, count, Some(available)).min(available)
                        };
                        (breaks.fill_range(start, run_end, height, count).columns, height, None)
                    } else {
                        (run.columns[..count].to_vec(), available, Some(run.columns[count].0))
                    };
                    for (index, (a, b)) in columns.into_iter().enumerate() {
                        let x = column_x(index);
                        let a = snap(a);
                        sink.push(ColumnFragment {
                            start: a,
                            end: snap(b),
                            strip_end: b,
                            x,
                            width: column_width,
                            top,
                            height,
                            offset: Point { x: x - pb.left, y: top - a },
                            spanner: false,
                            extended: 0.0,
                            exact_x: f32::NAN,
                            block_rounding_error: 0.0,
                        });
                    }
                    top += height;
                    match next {
                        Some(next) => start = next,
                        None => break,
                    }
                }
                if let Some(&(start, end, indent)) = spanners.get(part) {
                    let strip_end = end;
                    let (start, end) = (snap(start), snap(end));
                    let (before, after, unbreakable) = forced.get(part).copied().unwrap_or((false, false, false));
                    if before && top > content_top + EPSILON {
                        top = next_column(top);
                    } else if unbreakable
                        && top > content_top + EPSILON
                        && end - start <= outer_height + EPSILON
                        && top + (end - start) > boundary(top) + EPSILON
                    {
                        top = next_column(top);
                    }
                    if let Some(rows) = slots_at(top) {
                        let next = rows.spanner_top(top, end - start);
                        if next > top + EPSILON {
                            top = fresh_row(next.min(boundary(top)), rows);
                        }
                    }
                    let spanner_top = top - lift(part);
                    sink.push(ColumnFragment {
                        start,
                        end,
                        strip_end,
                        x: pb.left,
                        width: content_width,
                        top: spanner_top,
                        height: end - start,
                        offset: Point { x: pb.left - indent, y: spanner_top - start },
                        spanner: true,
                        extended: 0.0,
                        exact_x: f32::NAN,
                        block_rounding_error: 0.0,
                    });
                    top = spanner_top + (end - start);
                    // (After the last of its content the break is after the container, the outer
                    // container's to make.)
                    let last = part + 1 == spanners.len() && breaks.end <= spanners[part].1 + EPSILON;
                    if after && !last {
                        top = next_column(top);
                    }
                    run_start = spanners[part].1 - spanner_leads.get(part).copied().unwrap_or(0.0);
                }
            }
            row_top = top;
        }
        let mut discarded_at: Option<f32> = None;
        for part in 0..=spanners.len() {
            if nested_ctx.is_some() || nested_rows_ctx.is_some() || nested_span_ctx.is_some() {
                break;
            }
            // pyro: once the cap is reached the rest of the strip, spanners and all, is in the
            // last fragment (`FragmentSink`).
            if sink.closed() {
                break;
            }
            let run_end = spanners.get(part).map_or(breaks.end, |s| s.0 + lift(part));
            if run_end > run_start + EPSILON || (part == spanners.len() && sink.fragments.is_empty()) {
                // (The part `run_start..run_end` of the strip: no copy of the breaks per part.)
                let run = Part { breaks: &breaks, start: run_start, end: run_end };
                // (What is left of the container's fragment cap: one cap for all its parts.)
                let left = sink.room().max(1);
                // pyro: rows of an explicit `column-height` (`slotted`, below).
                if let Some(rows) = slotted {
                    let placed = rows.plan(run, row_top, count, left, part < spanners.len() || matches!(multicol.fill, ColumnFill::Balance | ColumnFill::BalanceAll));
                    let (top, _) = rows.content_start(row_top);
                    let last_height = placed.last().map_or(0.0, |piece| piece.3);
                    let mut index = 0;
                    let mut previous_top = f32::NAN;
                    let last_top = placed.last().map_or(top, |p| p.2);
                    for (start, end, row_top_of, height) in placed {
                        index = if row_top_of == previous_top { index + 1 } else { 0 };
                        previous_top = row_top_of;
                        let x = column_x(index);
                        let top = snap(row_top_of);
                        let start = snap(start);
                        sink.push(ColumnFragment {
                            start,
                            end: snap(end),
                            strip_end: end,
                            x,
                            width: column_width,
                            top,
                            height: if row_top_of == last_top { last_height } else { height },
                            offset: Point { x: x - pb.left, y: snap(top - start) },
                            spanner: false,
                            extended: 0.0,
                            exact_x: f32::NAN,
                            block_rounding_error: 0.0,
                        });
                    }
                    row_top = last_top + last_height;
                    if let Some(&(start, end, indent)) = spanners.get(part) {
                        let strip_end = end;
                        let (start, end) = (snap(start), snap(end));
                        let top = rows.spanner_top(row_top, end - start) - lift(part);
                        sink.push(ColumnFragment {
                            start,
                            end,
                            strip_end,
                            x: pb.left,
                            width: content_width,
                            top,
                            height: end - start,
                            offset: Point { x: pb.left - indent, y: snap(top - start) },
                            spanner: true,
                            extended: 0.0,
                            exact_x: f32::NAN,
                            block_rounding_error: 0.0,
                        });
                        row_top = top + (end - start);
                        // (Where the spanner ends in the strip, unsnapped: what follows it starts there.)
                        run_start = spanners[part].1 - spanner_leads.get(part).copied().unwrap_or(0.0);
                    }
                    continue;
                }
                // pyro: `column-wrap: wrap` with `column-height: auto` wraps columns as tall as
                // the container's definite height.
                let fixed_height = multicol.height.or(definite_height.filter(|_| multicol.wrap));
                // pyro: `column-wrap: wrap` with nothing to size the columns (no `column-height`,
                // no definite height) still wraps where forced breaks fill a row: each column holds
                // a run up to a forced break, each `count` of them a row as tall as its tallest
                // column, `row-gap` apart (Chromium; WPT css-multicol
                // `column-wrap-no-constraints-002`).
                if multicol.wrap && fixed_height.is_none() && !breaks.forced.is_empty() {
                    let unbounded = (run_end - run_start).max(1.0) + 1.0;
                    let columns = run.fill(unbounded, left).columns;
                    let row_gap = multicol.row_gap(definite_height);
                    let per_row = count.max(1);
                    let rows = columns.len().div_ceil(per_row);
                    for (r, row) in columns.chunks(per_row).enumerate() {
                        let height = row.iter().map(|&(a, b)| b - a).fold(0.0f32, f32::max);
                        let top = snap(row_top);
                        for (index, &(start, end)) in row.iter().enumerate() {
                            let x = column_x(index);
                            let start = snap(start);
                            sink.push(ColumnFragment {
                                start,
                                end: snap(end),
                                strip_end: end,
                                x,
                                width: column_width,
                                top,
                                height,
                                offset: Point { x: x - pb.left, y: snap(top - start) },
                                spanner: false,
                                extended: 0.0,
                                exact_x: f32::NAN,
                                block_rounding_error: 0.0,
                            });
                        }
                        row_top += height + if r + 1 < rows { row_gap } else { 0.0 };
                    }
                } else {
                let column_height = if let Some(height) = fixed_height {
                    height.max(0.0)
                } else if spanners.is_empty() && fill_auto {
                    definite_height.unwrap_or(0.0)
                } else if let Some(max) = limit.filter(|_| spanners.is_empty() && matches!(multicol.fill, ColumnFill::Auto)) {
                    // pyro: `column-fill: auto` under a `max-height` fills the columns in turn up
                    // to it (Chromium; WPT css-multicol `columnfill-auto-max-height-*`).
                    max.min((breaks.end - breaks.start).max(0.0))
                } else if matches!(multicol.fill, ColumnFill::Auto) && part == spanners.len() && limit.is_some() {
                    // pyro: `column-fill: auto` fills the columns after the last spanner to the
                    // end of the container's height, unbalanced (only content followed by a
                    // spanner is balanced; WPT css-multicol `no-balancing-after-column-span`).
                    limit.map_or(0.0, |height| (height - (row_top - content_top)).max(0.0))
                } else if matches!(multicol.fill, ColumnFill::Auto) && part == spanners.len() && limit.is_none() && self.multicol_strip_depth == 0 {
                    // pyro: `column-fill: auto` with unconstrained height fills sequentially, so
                    // without a forced break all content stays in one column (WPT css-break
                    // `widows-orphans-017`).
                    (run_end - run_start).max(0.0)
                } else {
                    // pyro: a run between or after spanners balances within what is left of a
                    // definite height (css-multicol-1 § 7.2: the columns after a spanner fit
                    // the rest of the container; overflow makes more columns).
                    let left = definite_height.map(|height| (height - (row_top - content_top)).max(0.0));
                    run.balance(count, if spanners.is_empty() { limit } else { left })
                };
                // pyro: `column-wrap: wrap`: each `count` columns make a row (css-multicol-2).
                let per_row = if fixed_height.is_some() && multicol.wrap { count.max(1) } else { usize::MAX };
                let row_gap = multicol.row_gap(definite_height);
                if !breaks.repeats.is_empty() {
                    breaks.repeats.retain(|r| {
                        !(r.top >= run_start - EPSILON && r.top < run_end - EPSILON && !r.allows(column_height))
                    });
                }
                let run = Part { breaks: &breaks, start: run_start, end: run_end };
                let mut columns = run.fill(column_height, left).columns;
                let part_discarded = if multicol.discard_overflow && !multicol.wrap && columns.len() > count {
                    columns.truncate(count);
                    columns.last().map(|&(_, end)| end).or(Some(run_start))
                } else {
                    None
                };
                let rows = columns.len().div_ceil(per_row).max(1);
                // pyro: wrapping at the container's height (`column-height: auto`), `column-fill:
                // balance` balances the last row (of at most `count` columns), that height its
                // limit; an explicit `column-height` keeps every row at it.
                let last_row = (rows - 1).saturating_mul(per_row.min(columns.len().max(1)));
                let mut last_height = if (part_discarded.is_some() && fixed_height.is_none())
                    || (matches!(multicol.fill, ColumnFill::Auto) && part == spanners.len() && limit.is_none() && self.multicol_strip_depth == 0)
                {
                    columns.iter().map(|&(a, b)| b - a).fold(0.0f32, f32::max)
                } else {
                    column_height
                };
                if fixed_height.is_some()
                    && (multicol.height.is_none() || multicol.wrap)
                    && matches!(multicol.fill, ColumnFill::Balance | ColumnFill::BalanceAll)
                    && columns.len() - last_row.min(columns.len()) <= count
                    && let Some(&(tail_start, _)) = columns.get(last_row)
                {
                    let tail = Part { breaks: &breaks, start: tail_start, end: run_end };
                    let height = tail.balance(count, Some(column_height)).min(column_height);
                    let refilled = tail.fill(height, left).columns;
                    if refilled.len() <= count {
                        columns.truncate(last_row);
                        columns.extend(refilled);
                        last_height = height;
                    }
                }
                for (i, (start, end)) in columns.into_iter().enumerate() {
                    let (row, index) = if per_row == usize::MAX { (0, i) } else { (i / per_row, i % per_row) };
                    let x = column_x(index);
                    let top = row_top + row as f32 * (column_height + row_gap);
                    sink.push(ColumnFragment {
                        start,
                        end,
                        strip_end: end,
                        x,
                        width: column_width,
                        top,
                        height: if row + 1 == rows { last_height } else { column_height },
                        offset: Point { x: x - pb.left, y: top - start },
                        spanner: false,
                        extended: 0.0,
                        exact_x: f32::NAN,
                        block_rounding_error: 0.0,
                    });
                }
                let last_slot = if multicol.height.is_some() { column_height } else { last_height };
                row_top += (rows - 1) as f32 * (column_height + row_gap) + last_slot;
                if let Some(end) = part_discarded {
                    discarded_at = Some(end);
                    break;
                }
                }
            }
            if let Some(&(start, end, indent)) = spanners.get(part) {
                // pyro: in rows of an explicit `column-height` a spanner has its place in the
                // rows' grid (`RowSlots::spanner_top`).
                if let Some(rows) = slotted {
                    row_top = rows.spanner_top(row_top, end - start);
                }
                row_top -= lift(part);
                sink.push(ColumnFragment {
                    start,
                    end,
                    strip_end: end,
                    x: pb.left,
                    width: content_width,
                    top: row_top,
                    height: end - start,
                    // pyro: a spanner below a child of the container is as far in as that box
                    // (its padding, border and margin): its row starts at the container's edge.
                    offset: Point { x: pb.left - indent, y: row_top - start },
                    spanner: true,
                    extended: 0.0,
                    exact_x: f32::NAN,
                    block_rounding_error: 0.0,
                });
                row_top += end - start;
                // (Where the spanner ends in the strip, unsnapped: what follows it starts there.)
                run_start = spanners[part].1 - spanner_leads.get(part).copied().unwrap_or(0.0);
            }
        }
        let (mut fragments, budget_left, capped) = sink.finish();
        if !measuring && let Some(end) = discarded_at {
            self.set_multicol_discard_ellipsis(dom_node_id(node_id), end, &multicol.block_ellipsis);
        }
        if measuring {
            let made = start_budget - budget_left;
            self.column_measure_budget = self.column_measure_budget.saturating_sub(made);
            #[cfg(test)]
            MEASURED_FRAGMENTS.with(|m| m.set(m.get() + made));
        }
        if capped {
            // (The rest of the strip is in the last fragment; with none, the strip is shown as it is.)
            row_top = fragments.last().map_or(content_top + (breaks.end - breaks.start).max(0.0), |f| f.top + f.height);
        }
        // pyro: in a box of a definite height the last row of columns (after the last spanner)
        // reaches the end of its content box, however short balancing made the content: the
        // column boxes and their rules (Chromium; WPT css-multicol
        // `multicol-rule-nested-balancing-001`, `multicol-span-all-rule-001`).
        if let Some(height) = definite_height
            && nested_ctx.is_none()
            && multicol.height.is_none()
            && !multicol.wrap
            && fragments.last().is_some_and(|f| !f.spanner)
        {
            let end = pb.top + height;
            let last_top = fragments.last().map_or(0.0, |f| f.top);
            for fragment in fragments.iter_mut().rev().take_while(|f| !f.spanner && f.top == last_top) {
                let height = fragment.height.max(end - fragment.top);
                fragment.extended = height - fragment.height;
                fragment.height = height;
            }
        }
        let mut repeated: Vec<ColumnFragment> = Vec::new();
        // pyro: a column that starts inside a box of `box-decoration-break: clone` shows the box's
        // block-start border and padding again first (`Breaks::clones`).
        if !breaks.clones.is_empty() || !breaks.repeats.is_empty() {
            for fragment in fragments.iter_mut().filter(|f| !f.spanner) {
                // (And the header group of a table it starts inside, which `repeated` below shows.)
                let header = if vertical { None } else { breaks.header_repeated(fragment.start, fragment.height - fragment.extended) };
                let lead: f32 = header.map_or(0.0, |(a, b)| b - a) + breaks
                    .clones
                    .iter()
                    .filter(|&&(top, bottom, _, _)| fragment.start > top + EPSILON && fragment.start < bottom - EPSILON)
                    .map(|&(_, _, inset, _)| inset)
                    .sum::<f32>();
                fragment.offset.y += lead;
            }
        }
        // pyro: the columns' unsnapped left edges (`ColumnFragment::exact_x`).
        let pitch = column_width + gap;
        for fragment in &mut fragments {
            fragment.exact_x = if fragment.spanner || pitch <= EPSILON {
                fragment.x
            } else if multicol.rtl {
                let start = pb.left + content_width - column_width;
                start - ((start - fragment.x) / pitch).round() * pitch
            } else {
                pb.left + ((fragment.x - pb.left) / pitch).round() * pitch
            };
        }
        // pyro: the header and footer groups of a table a column goes on in or breaks in, shown
        // again at the column's top and bottom (`Breaks::repeats`, `ColumnFragments::repeated`).
        if !breaks.repeats.is_empty() && !vertical {
            for fragment in fragments.iter().filter(|f| !f.spanner) {
                let own_height = fragment.height - fragment.extended;
                let section = |(a, b): (f32, f32), top: f32| ColumnFragment {
                    start: a,
                    end: b,
                    strip_end: b,
                    height: b - a,
                    top,
                    offset: Point { x: fragment.offset.x, y: snap(top - a) },
                    extended: 0.0,
                    ..*fragment
                };
                if let Some(header) = breaks.header_repeated(fragment.start, own_height) {
                    // (Just above the content the column starts with, under any clone box's edge.)
                    repeated.push(section(header, fragment.start + fragment.offset.y - (header.1 - header.0)));
                }
                if let Some(footer) = breaks.footer_repeated(fragment.end, own_height) {
                    let footer_h = footer.1 - footer.0;
                    let forced_row_end = breaks.forced_row_ends.iter().any(|&f| (f - fragment.end).abs() <= EPSILON);
                    let footer_top = if forced_row_end && (fragment.end - fragment.start) < own_height - footer_h - EPSILON {
                        fragment.top + (fragment.end - fragment.start)
                    } else {
                        fragment.top + own_height - footer_h
                    };
                    repeated.push(section(footer, footer_top));
                }
            }
        }
        let inflow_row_top = if breaks.inflow_end <= breaks.start + EPSILON {
            content_top
        } else if breaks.inflow_end < breaks.end - EPSILON {
            fragments
                .iter()
                .filter(|f| f.spanner || f.start < breaks.inflow_end - EPSILON)
                .map(|f| f.top + f.height - f.extended)
                .fold(content_top, f32::max)
        } else {
            row_top
        };
        // The first shows what lies above the strip, the last what lies below.
        if let Some(first) = fragments.first_mut() {
            first.start = f32::NEG_INFINITY;
        }
        if discarded_at.is_none()
            && let Some(last) = fragments.last_mut()
        {
            let truncated_gap = breaks
                .gaps
                .iter()
                .any(|&(gs, ge)| (gs - last.end).abs() <= EPSILON && ge >= breaks.end - EPSILON);
            if !truncated_gap {
                last.end = f32::INFINITY;
                last.strip_end = f32::INFINITY;
            }
        }
        let columns_height = inflow_row_top - content_top;
        // pyro: what a fieldset's rendered legend adds above its content box (see `content_top`).
        let legend_extra = (content_top - pb.top).max(0.0);

        let height = inputs
            .known_dimensions
            .height
            .unwrap_or_else(|| {
                size.height
                    .unwrap_or(columns_height + pb_sum.height + legend_extra)
                    .maybe_clamp(min_size.height, max_size.height)
            })
            .max(pb_sum.height + legend_extra)
            + clone_rows as f32 * clone_insets;

        // pyro: a table cell's `vertical-align` (as `align-content`) moves its columns down in a
        // taller cell (`stylo_taffy::convert::table_cell_vertical_align`).
        let free = height - pb_sum.height - columns_height;
        // pyro: `align-content` on the container itself aligns all its column rows (spanners
        // included) as one unit in its content box (css-align-3 § 5.1 "Block containers",
        // distribution-multicol; WPT css-align `multicol/align-content-multicol`).
        let own_align = {
            let item = self.nodes[dom_id].layout_style();
            taffy::BlockContainerStyle::align_content(&item)
        };
        let is_cell = self.nodes[dom_id].primary_styles().is_some_and(|style| style.clone_display().inside() == DisplayInside::TableCell);
        if let Some(shift) = (own_align.keyword != taffy::AlignContentKeyword::Normal && !vertical && !is_cell)
            .then(|| taffy::compute_block_align_content_offset(own_align, free))
            .filter(|shift| shift.abs() > EPSILON)
        {
            let shift = snap(shift);
            for fragment in &mut fragments {
                fragment.offset.y += shift;
            }
        }
        if free > EPSILON
            && let Some(style) = self.nodes[dom_id].primary_styles()
            && style.clone_display().inside() == DisplayInside::TableCell
            && let Some(align) = stylo_taffy::convert::table_cell_vertical_align(&style)
        {
            let shift = match align.keyword {
                taffy::AlignContentKeyword::Center => snap(free / 2.0),
                taffy::AlignContentKeyword::End | taffy::AlignContentKeyword::FlexEnd => snap(free),
                _ => 0.0,
            };
            // (The content moves; the column boxes, and their rules, stay the cell's.)
            for fragment in &mut fragments {
                fragment.offset.y += shift;
            }
        }
        if !vertical {
            for fragment in &mut fragments {
                let painted = snap(fragment.offset.y);
                fragment.block_rounding_error = fragment.offset.y - painted;
                fragment.offset.y = painted;
                if fragment.start.is_finite() {
                    fragment.start = snap(fragment.start);
                }
                if fragment.end.is_finite() {
                    fragment.end = snap(fragment.end);
                }
            }
        }
        let right = fragments.iter().map(|f| f.x + f.width).fold(width - border.right, f32::max);
        let left = fragments.iter().map(|f| f.x).fold(border.left, f32::min);
        // pyro: and what overflows its spanners below, shown under their rows (their rows paint
        // them unclipped; WPT css-multicol `spanner-fragmentation-004`).
        let spanner_overflow = if spanners.is_empty() {
            f32::NEG_INFINITY
        } else {
            let rows: Vec<&ColumnFragment> = fragments.iter().filter(|f| f.spanner).collect();
            self.doc
                .column_spanners_of(dom_id)
                .into_iter()
                .zip(rows)
                .map(|((id, offset), row)| {
                    let layout = self.nodes[id].unrounded_layout();
                    let y = offset.y + layout.location.y;
                    y + layout.size.height.max(layout.scrollable_overflow_rect.bottom().abs()) + row.offset.y
                })
                .fold(f32::NEG_INFINITY, f32::max)
        };
        let bottom = row_top.max(height - border.bottom).max(spanner_overflow);
        let overflow = ScrollableOverflow::new(
            Rect {
                left: (left - border.left).min(0.0),
                top: 0.0,
                right: (right - border.left).max(0.0),
                bottom: (bottom - border.top).max(0.0),
            },
            Point { x: multicol.rtl, y: false },
        );

        // pyro: an out-of-flow box placed by its static position (in the strip) is placed where
        // that position is shown: in its column (Chromium places it in the fragment its static
        // position falls in).
        let mut oof_candidates = strip.oof_candidates;
        // pyro: the baselines are where their lines are shown, in their columns (Chromium takes
        // the first baseline from the first column with a line; WPT css-multicol `baseline-001`).
        let mut baselines = strip.baselines;
        let mut first_after_spanner = std::collections::BTreeMap::new();
        let mut run_wrappers = std::collections::BTreeSet::new();
        let mut wrapper_initial_consumption = std::collections::HashMap::new();
        if !spanners.is_empty() {
            let mut owners = std::collections::HashMap::new();
            let mut paths = std::collections::HashSet::new();
            for ((id, _), (index, _)) in self.doc.column_spanners_of(dom_id).into_iter().zip(fragments.iter().enumerate().filter(|(_, f)| f.spanner)) {
                owners.insert(id, index + 1);
                let mut at = self.nodes[id].layout_parent.get();
                while let Some(parent) = at.filter(|&p| p != dom_id && paths.insert(p)) { at = self.nodes[parent].layout_parent.get(); }
            }
            let mut next = None;
            let mut pending = vec![(dom_id, 0.0)];
            while let Some((id, parent_y)) = pending.pop() {
                let child = &self.nodes[id];
                let y = if id == dom_id { 0.0 } else { parent_y + child.unrounded_layout().location.y };
                if let Some(&index) = owners.get(&id) {
                    next = Some(index);
                    let mut parent = child.layout_parent.get();
                    let mut owner_top = parent_y;
                    while let Some(owner) = parent.filter(|&p| p != dom_id && !wrapper_initial_consumption.contains_key(&p)) {
                        wrapper_initial_consumption.insert(owner, (fragments[index - 1].start - owner_top).max(0.0));
                        owner_top -= self.nodes[owner].unrounded_layout().location.y;
                        parent = self.nodes[owner].layout_parent.get();
                    }
                } else if id == dom_id || paths.contains(&id) {
                    if let Some(children) = child.layout_children.borrow().as_ref() {
                        pending.extend(children.iter().rev().map(|&child| (child, y)));
                    }
                } else if let Some(index) = next && let Some(first) = fragments.get(index) && !first.spanner {
                    if !child.is_out_of_flow() && y < first.start - EPSILON {
                        first_after_spanner.insert(id, index);
                        let mut at = child.layout_parent.get();
                        while let Some(parent) = at.filter(|&p| p != dom_id && run_wrappers.insert(p)) { at = self.nodes[parent].layout_parent.get(); }
                    }
                }
            }
        }
        for token in &breaks.overlapping_starts {
            let consumed = token.origin + token.consumed;
            let index = fragments.partition_point(|f| f.end < consumed - EPSILON);
            if let Some(first) = fragments.get(index) && !first.spanner && consumed > first.start + EPSILON
                && token.origin + self.nodes[token.resume].unrounded_layout().location.y < first.start - EPSILON {
                first_after_spanner.entry(token.resume).or_insert(index);
                let mut at = Some(token.owner);
                while let Some(parent) = at.filter(|&p| p != dom_id && run_wrappers.insert(p)) { at = self.nodes[parent].layout_parent.get(); }
            }
        }
        let mut continuation_ends = breaks.overflow_continuations;
        for token in &breaks.overflow_breaks {
            let layout = self.nodes[token.resume].unrounded_layout();
            let end = token.origin + layout.location.y + layout.size.height;
            let entry = continuation_ends.entry(token.owner).or_insert(end);
            *entry = entry.max(end);
        }
        let mut consumed_by_owner = std::collections::HashMap::<_, f32>::new();
        if fragmentainer.is_some() {
            for token in &breaks.overflow_parents {
                let start = token.origin + token.consumed;
                let earliest = consumed_by_owner.entry(token.owner).or_insert(start);
                *earliest = earliest.min(start);
            }
        }
        let mut fragment_inline_rects = std::collections::HashMap::new();
        if !self.parallel_bfc_inline_rects.is_empty() {
            for (&cid, rel_rects) in &self.parallel_bfc_inline_rects {
                let mut strip_y = 0.0f32;
                let mut cur = Some(cid);
                let mut inside = false;
                while let Some(id) = cur {
                    if id == dom_id {
                        inside = true;
                        break;
                    }
                    strip_y += self.nodes[id].unrounded_layout().location.y;
                    cur = self.nodes[id].layout_parent.get();
                }
                if inside {
                    fragment_inline_rects.insert(
                        cid,
                        rel_rects.iter().map(|&(y0, y1, dx, w)| (strip_y + y0, strip_y + y1, dx, w)).collect(),
                    );
                }
            }
        }
        let columns = ColumnFragments { fragments, repeated, first_after_spanner, run_wrappers, wrapper_initial_consumption, continuation_ends, consumed_by_owner, fragment_inline_rects, nested: nested_ctx.or(nested_rows_ctx).or(nested_span_ctx), pushed, strip_end: breaks.end };
        if columns.fragments.len() > 1 && !vertical {
            let has_split_inline_cb = self.has_positioned_split_inline_child(dom_id);
            for candidate in oof_candidates.as_mut_slice() {
                if candidate.containing_block.is_some()
                    || (has_split_inline_cb
                        && self.split_inline_holding(dom_id, dom_node_id(candidate.node), candidate.position).is_some())
                {
                    continue;
                }
                let area = candidate.static_position.y.area;
                let (y, bias_earlier) = match candidate.static_position.y.align.keyword {
                    taffy::AxisStaticEdge::Start => (area.start, false),
                    taffy::AxisStaticEdge::Center => {
                        let mid = (area.start + area.end) * 0.5;
                        (mid, mid > area.start + EPSILON)
                    }
                    taffy::AxisStaticEdge::End => (area.end, area.end > area.start + EPSILON),
                };
                let gap_start = if !bias_earlier {
                    breaks
                        .gaps
                        .iter()
                        .find(|&&(a, b)| (b - y).abs() <= EPSILON && a < b - EPSILON)
                        .map(|&(a, _)| a)
                } else {
                    None
                };
                let check_y = gap_start.unwrap_or(y);
                let ends_early = !bias_earlier
                    && columns.fragments.iter().any(|f| {
                        !f.spanner
                            && f.end.is_finite()
                            && (f.end - check_y).abs() <= EPSILON
                            && f.end + f.offset.y < f.top + f.height - f.extended - EPSILON
                    });
                let (dx, dy) = columns.shift_at(
                    if bias_earlier || ends_early || columns.fragment_at(y).is_some_and(|f| f.spanner && f.start == y) {
                        check_y - EPSILON
                    } else {
                        y
                    },
                );
                let position = &mut candidate.static_position;
                position.x.area.start += dx;
                position.x.area.end += dx;
                position.y.area.start += dy;
                position.y.area.end += dy;
            }
        }

        if columns.fragments.len() > 1 {
            // pyro: a baseline is shown in the column its line box is in (by the line's middle: one on a column's
            // bottom edge belongs to that column, not the next), WPT css-flexbox `flex-align-baseline-multicol-001..003`.
            let line_of = |y: f32, last: bool| {
                let mut lines = breaks.baselines.iter().filter(|&&(baseline, _, _)| (baseline - y).abs() <= EPSILON);
                (if last { lines.last() } else { lines.next() }).map_or(y, |&(_, _, middle)| middle)
            };
            let dominant_line_of = |y: f32, last: bool| {
                let mut lines = breaks
                    .baselines
                    .iter()
                    .filter(|&&(_, dom, _)| dom.is_some_and(|d| (d - y).abs() <= EPSILON));
                (if last { lines.last() } else { lines.next() }).map_or(y, |&(_, _, middle)| middle)
            };
            let orig_first_in_breaks = baselines
                .first
                .is_some_and(|y| breaks.baselines.iter().any(|&(b, _, _)| (b - y).abs() <= EPSILON));
            baselines.first = baselines.first.map(|y| y + columns.shift_at(line_of(y, false)).1);
            baselines.last = baselines.last.map(|y| y + columns.shift_at(line_of(y, true)).1);
            baselines.inline_last = baselines.inline_last.map(|y| y + columns.shift_at(line_of(y, true)).1);
            baselines.dominant_first = baselines.dominant_first.map(|y| y + columns.shift_at(dominant_line_of(y, false)).1);
            baselines.dominant_last = baselines.dominant_last.map(|y| y + columns.shift_at(dominant_line_of(y, true)).1);
            let row_baselines = |row_top: f32, take_last: bool| {
                let mut per_col: std::collections::BTreeMap<usize, (f32, Option<f32>)> = std::collections::BTreeMap::new();
                for &(y, dom, middle) in &breaks.baselines {
                    let idx = columns.fragments.partition_point(|f| f.end <= middle + EPSILON);
                    let Some(fragment) = columns.fragments.get(idx).filter(|f| !f.spanner && f.top == row_top) else {
                        continue;
                    };
                    let val = (y + fragment.offset.y, dom.map(|d| d + fragment.offset.y));
                    if take_last {
                        per_col.insert(idx, val);
                    } else {
                        per_col.entry(idx).or_insert(val);
                    }
                }
                per_col
            };
            // pyro: the first baseline is the highest of the first line shown in each column of
            // the first row (Chromium; `baseline-002`, `column-grid-lanes-container-baseline-008`),
            // unless the first row is a spanner's.
            if !columns.fragments[0].spanner {
                let first_cols = row_baselines(columns.fragments[0].top, false);
                if !first_cols.is_empty() {
                    let first = first_cols.values().map(|&(y, _)| y).fold(f32::INFINITY, f32::min);
                    baselines.first = Some(if orig_first_in_breaks {
                        first
                    } else {
                        baselines.first.map_or(first, |prev| prev.min(first))
                    });
                    if let Some(d) = first_cols
                        .values()
                        .filter_map(|&(_, d)| d)
                        .fold(None, |acc: Option<f32>, d| Some(acc.map_or(d, |prev| prev.min(d))))
                    {
                        baselines.dominant_first = Some(if orig_first_in_breaks {
                            d
                        } else {
                            baselines.dominant_first.map_or(d, |prev| prev.min(d))
                        });
                    }
                }
            }
            // pyro: and the last is the lowest of the last line shown in each column of the last
            // row (Chromium; `flex-align-baseline-multicol-001..003`, `column-grid-lanes-container-baseline-003c`,
            // `-008`), unless the last row is a spanner's.
            if let Some(last_top) = columns.fragments.last().filter(|f| !f.spanner).map(|f| f.top) {
                let last_cols = row_baselines(last_top, true);
                if !last_cols.is_empty() {
                    let last = last_cols.values().map(|&(y, _)| y).fold(f32::NEG_INFINITY, f32::max);
                    baselines.last = Some(last);
                    if baselines.inline_last.is_some() {
                        baselines.inline_last = Some(last);
                    }
                    if let Some(d) = last_cols
                        .values()
                        .filter_map(|&(_, d)| d)
                        .fold(None, |acc: Option<f32>, d| Some(acc.map_or(d, |prev| prev.max(d))))
                    {
                        baselines.dominant_last = Some(d);
                    }
                }
            }
        }
        if inputs.run_mode == RunMode::PerformLayout {
            // (Debited as they were made: `FragmentSink::push`.)
            self.column_fragment_budget = budget_left;
            self.doc.has_multicol = true;
            // (None made, the pass's budget spent: its strip is shown as it is.)
            self.nodes[dom_id].layout_data_mut().columns = (!columns.fragments.is_empty()).then(|| Box::new(columns));
        }

        let size = Size { width, height };
        LayoutOutput {
            size,
            scrollable_overflow_rect: overflow,
            baselines,
            top_margin: CollapsibleMarginSet::from_margin(margin.top),
            bottom_margin: CollapsibleMarginSet::from_margin(margin.bottom),
            margins_can_collapse_through: false,
            oof_candidates,
            oof_positioning_area: Some(OofPositioningArea {
                size: size - border.sum_axes(),
                offset: Point { x: border.left, y: border.top },
            }),
        }
    }

    /// The min-content and max-content widths of a multi-column container's content box, as
    /// Chromium's `ColumnLayoutAlgorithm::ComputeMinMaxSizes` computes them from its content's:
    /// `column-width` lowers the min-content width and raises the max-content width, and the
    /// column count multiplies them (not the min-content width when `column-width` is given).
    fn multicol_content_widths(
        &mut self,
        node_id: NodeId,
        inputs: &LayoutInput,
        inline_root: bool,
        multicol: &Multicol,
        pb_width: f32,
    ) -> (f32, f32) {
        let measure = |this: &mut Self, available: AvailableSpace| {
            let input = LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Horizontal,
                known_dimensions: Size::NONE,
                known_dimensions_are_definite: Size { width: true, height: true },
                parent_size: inputs.parent_size,
                available_space: Size { width: available, height: AvailableSpace::MaxContent },
                vertical_margins_are_collapsible: Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            };
            let output = if inline_root {
                this.compute_inline_layout(dom_node_id(node_id), input, None)
            } else {
                compute_block_layout(this, node_id, input, None)
            };
            (output.size.width - pb_width).max(0.0)
        };
        // pyro: the columns are measured without the spanners (as wide as nothing), which are
        // measured on their own: a spanner's widths are the container's at least, not
        // multiplied by the column count (Chromium; WPT css-multicol `intrinsic-size-002`).
        let dom_id = dom_node_id(node_id);
        let mut spanners: Vec<crate::NodeId> =
            if inline_root { Vec::new() } else { self.doc.column_spanners_of(dom_id).into_iter().map(|(id, _)| id).collect() };
        // pyro: a fieldset's rendered legend is measured on its own too: it is in no column (WPT
        // css-overflow `scroll-markers/column-scroll-marker-004`).
        if let Some(legend) = self.doc.fieldset_rendered_legend(dom_id).filter(|legend| !spanners.contains(legend)) {
            spanners.push(legend);
        }
        let outer_spanners = std::mem::replace(&mut self.column_spanners, (!spanners.is_empty()).then_some((dom_id, -1.0)));
        let mut min = measure(self, AvailableSpace::MinContent);
        let mut max = measure(self, AvailableSpace::MaxContent);
        self.column_spanners = outer_spanners;
        let (mut spanner_min, mut spanner_max) = (0.0f32, 0.0f32);
        for id in spanners {
            let child = crate::taffy_node_id(id);
            let margins = {
                let ls = self.nodes[id].layout_style();
                let margin = ls.margin().resolve_or_zero(None, resolve_calc_value);
                margin.left + margin.right
            };
            for (available, slot) in [(AvailableSpace::MinContent, &mut spanner_min), (AvailableSpace::MaxContent, &mut spanner_max)] {
                let input = LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::InherentSize,
                    axis: RequestedAxis::Horizontal,
                    known_dimensions: Size::NONE,
                    known_dimensions_are_definite: Size { width: true, height: true },
                    parent_size: inputs.parent_size,
                    available_space: Size { width: available, height: AvailableSpace::MaxContent },
                    vertical_margins_are_collapsible: Line::FALSE,
                    extra_padding: taffy::Rect::ZERO,
                };
                use taffy::LayoutPartialTree as _;
                let width = self.compute_child_layout(child, input).size.width + margins;
                *slot = slot.max(width);
            }
        }
        if let Some(width) = multicol.width {
            min = min.min(width);
            // pyro: with `column-count: auto` the container is one column of `column-width`
            // when sized to its max-content width, whatever its content's (Chromium; WPT
            // css-multicol `multicol-width-005` case 1); with a count, the wider of the two.
            max = if multicol.count.is_none() { width } else { max.max(width) }.max(min);
        }
        let count = multicol.count.unwrap_or(1) as f32;
        let gaps = multicol.gap(None) * (count - 1.0);
        if multicol.width.is_none() {
            min = min * count + gaps;
        }
        max = max * count + gaps;
        (min.max(spanner_min), max.max(spanner_max).max(min.max(spanner_min)))
    }
}

/// Whether `style` makes its box a column spanner when it is an in-flow block child of a
/// multi-column container: `column-span: all` on a block-level box that is not floated.
#[inline]
fn is_spanner_style(style: &ComputedValues) -> bool {
    style.get_column().column_span == ColumnSpan::All
        && style.clone_display().outside() == DisplayOutside::Block
        && style.clone_float() == Float::None
}

impl LayoutPassState<'_> {
    /// pyro: pushes each column spanner of `container` below what the boxes before it hold,
    /// overflow included (`spanner_floors`), clearing the layouts that must be redone. Whether a
    /// floor changed.
    fn update_spanner_floors(&mut self, container: crate::NodeId) -> bool {
        let mut changed = false;
        let mut cleared = std::collections::HashSet::new();
        for (id, parent_y, before, _) in self.doc.spanner_neighbors(container) {
            let layout = *self.nodes[id].unrounded_layout();
            // (A negative top margin pulls it back up over that content: Chromium; WPT
            // css-multicol `multicol-span-all-children-height-010`.)
            let current_top = parent_y + layout.location.y - layout.margin.top;
            let existing = self.spanner_floors.get(&id).copied();
            // The least top of its border box in its parent's coordinates.
            let wanted = (before > current_top + 0.5 || existing.is_some())
                .then(|| before + layout.margin.top - parent_y)
                .filter(|&floor| floor > layout.location.y - 0.5 || existing.is_some());
            let same = match (existing, wanted) {
                (None, None) => true,
                (Some(a), Some(b)) => (a - b).abs() <= 0.5,
                _ => false,
            };
            if same {
                continue;
            }
            match wanted {
                Some(floor) => self.spanner_floors.insert(id, floor),
                None => self.spanner_floors.remove(&id),
            };
            changed = true;
            use taffy::CacheTree as _;
            let mut at = Some(id);
            while let Some(node) = at.filter(|&n| n != container && cleared.insert(n)) {
                self.cache_clear(crate::taffy_node_id(node));
                at = self.nodes[node].layout_parent.get();
            }
        }
        changed
    }

    /// pyro: applies `spanner_floors` to flex/grid items after taffy lays out the container,
    /// propagating shifts to subsequent items/rows and growing auto-height containers.
    pub(crate) fn apply_multicol_flex_or_grid_floors(
        &mut self,
        dom_id: crate::NodeId,
        inputs: taffy::tree::LayoutInput,
        output: &mut taffy::tree::LayoutOutput,
        is_flex: bool,
    ) {
        use style::computed_values::flex_direction::T as FlexDirection;
        use taffy::LayoutPartialTree as _;

        let child_ids: Vec<crate::NodeId> = {
            let children = self.nodes[dom_id].layout_children.borrow();
            let Some(children) = children.as_deref() else { return };
            children
                .iter()
                .copied()
                .filter(|&cid| {
                    let c = &self.nodes[cid];
                    !c.is_out_of_flow() && c.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
                })
                .collect()
        };
        if child_ids.is_empty() || !child_ids.iter().any(|cid| self.spanner_floors.contains_key(cid)) {
            return;
        }

        let is_column_flex = is_flex
            && self.nodes[dom_id].primary_styles().is_some_and(|s| {
                matches!(s.get_position().flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse)
            });

        let mut old_max_bottom = 0.0f32;
        let mut new_max_bottom = 0.0f32;

        if is_column_flex {
            let mut items: Vec<(crate::NodeId, f32, f32, f32, f32)> = child_ids
                .iter()
                .map(|&cid| {
                    let l = self.nodes[cid].unrounded_layout();
                    old_max_bottom = old_max_bottom.max(l.location.y + l.size.height);
                    (cid, l.location.y, l.location.y + l.size.height, l.location.x, l.location.x + l.size.width)
                })
                .collect();
            items.sort_by(|a, b| a.3.total_cmp(&b.3).then_with(|| a.1.total_cmp(&b.1)));
            let mut cols: Vec<Vec<(crate::NodeId, f32, f32)>> = Vec::new();
            let mut col_right = f32::NEG_INFINITY;
            for (cid, top, bottom, left, right) in items {
                if cols.is_empty() || left >= col_right - EPSILON {
                    cols.push(vec![(cid, top, bottom)]);
                    col_right = right;
                } else {
                    cols.last_mut().unwrap().push((cid, top, bottom));
                    col_right = col_right.max(right);
                }
            }
            for col in &mut cols {
                col.sort_by(|a, b| a.1.total_cmp(&b.1));
                let mut shift = 0.0f32;
                for &(cid, old_y, old_bottom) in col.iter() {
                    let shifted_y = old_y + shift;
                    let floor = self.spanner_floors.get(&cid).copied().unwrap_or(f32::NEG_INFINITY);
                    let new_y = shifted_y.max(floor);
                    if new_y > shifted_y + EPSILON {
                        shift += new_y - shifted_y;
                    }
                    if (new_y - old_y).abs() > EPSILON {
                        let mut l = *self.nodes[cid].unrounded_layout();
                        l.location.y = new_y;
                        self.set_unrounded_layout(crate::taffy_node_id(cid), &l);
                    }
                    new_max_bottom = new_max_bottom.max(new_y + (old_bottom - old_y));
                }
            }
        } else {
            let mut items: Vec<(crate::NodeId, f32, f32)> = child_ids
                .iter()
                .map(|&cid| {
                    let l = self.nodes[cid].unrounded_layout();
                    old_max_bottom = old_max_bottom.max(l.location.y + l.size.height);
                    (cid, l.location.y, l.location.y + l.size.height)
                })
                .collect();
            items.sort_by(|a, b| a.1.total_cmp(&b.1));
            let mut rows: Vec<(f32, f32, Vec<(crate::NodeId, f32, f32)>)> = Vec::new();
            for (cid, top, bottom) in items {
                match rows.last_mut() {
                    Some(row) if top < row.1 - EPSILON || (bottom - top <= EPSILON && top <= row.1 + EPSILON) => {
                        row.0 = row.0.min(top);
                        row.1 = row.1.max(bottom);
                        row.2.push((cid, top, bottom));
                    }
                    _ => rows.push((top, bottom, vec![(cid, top, bottom)])),
                }
            }
            let is_regular_grid = !is_flex
                && self.nodes[dom_id]
                    .primary_styles()
                    .is_some_and(|s| s.clone_display().inside() == DisplayInside::Grid);
            let mut shift = 0.0f32;
            let mut row_deltas: Vec<(f32, f32, f32)> = Vec::new();
            for (row_top, row_bottom, row_items) in rows {
                let mut new_row_bottom = row_bottom + shift;
                let mut row_min_delta = f32::INFINITY;
                let row_floor = if is_regular_grid {
                    row_items
                        .iter()
                        .filter_map(|&(cid, _, _)| self.spanner_floors.get(&cid).copied())
                        .fold(f32::NEG_INFINITY, f32::max)
                } else {
                    f32::NEG_INFINITY
                };
                for (cid, old_y, old_bottom) in row_items {
                    let shifted_y = old_y + shift;
                    let floor = if is_regular_grid {
                        row_floor
                    } else {
                        self.spanner_floors.get(&cid).copied().unwrap_or(f32::NEG_INFINITY)
                    };
                    let new_y = shifted_y.max(floor);
                    row_min_delta = row_min_delta.min(new_y - old_y);
                    if (new_y - old_y).abs() > EPSILON {
                        let mut l = *self.nodes[cid].unrounded_layout();
                        l.location.y = new_y;
                        self.set_unrounded_layout(crate::taffy_node_id(cid), &l);
                    }
                    new_row_bottom = new_row_bottom.max(new_y + (old_bottom - old_y));
                }
                if is_regular_grid && row_min_delta.is_finite() && row_min_delta.abs() > EPSILON {
                    row_deltas.push((row_top, row_bottom, row_min_delta));
                }
                if new_row_bottom > row_bottom + shift + EPSILON {
                    shift += new_row_bottom - (row_bottom + shift);
                }
                new_max_bottom = new_max_bottom.max(new_row_bottom);
            }
            if is_regular_grid
                && !row_deltas.is_empty()
                && let Some(el) = self.nodes[dom_id].element_data_mut()
                && let Some(rare) = el.rare.as_deref_mut()
                && let taffy::DetailedLayoutInfo::Grid(info) = &mut rare.detailed_layout_info
            {
                for pos in &mut info.rows.positions {
                    if let Some(&(_, _, d)) = row_deltas
                        .iter()
                        .rfind(|&&(rt, _, _)| rt <= pos.start + EPSILON)
                    {
                        pos.start += d;
                        pos.end += d;
                    }
                }
            }
        }

        if inputs.known_dimensions.height.is_none() {
            let extra = (new_max_bottom - old_max_bottom).max(0.0);
            if extra > EPSILON {
                output.size.height += extra;
            }
        }
        if new_max_bottom > old_max_bottom + EPSILON
            && let Some(style) = self.nodes[dom_id].primary_styles()
        {
            let b = style.get_box();
            let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
            let contained = b.used_containment().intersects(
                style::values::specified::box_::Contain::LAYOUT | style::values::specified::box_::Contain::PAINT,
            );
            if !contained && !scrolls(b.overflow_x) && !scrolls(b.overflow_y) && b.overflow_y == Overflow::Visible {
                let mut rect = output.scrollable_overflow_rect.rect();
                if new_max_bottom > rect.bottom + EPSILON {
                    let rev = output.scrollable_overflow_rect.is_reversed();
                    rect.bottom = new_max_bottom;
                    output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(rect, rev);
                }
            }
        }
    }

    /// pyro: the margin-box heights of the column spanners inside box `node_id` of the strip being
    /// laid out (`column_spanners`), when it has a `known_height` (its own: spanners take none of
    /// it) and carries spanners. `None` when there are none.
    pub(crate) fn spanner_extent_in(&self, node_id: crate::NodeId, known_height: Option<f32>) -> Option<(f32, f32)> {
        let (container, width) = self.column_spanners?;
        let height = known_height?;
        if width < 0.0 || node_id == container || !self.doc.carries_spanners(node_id) {
            return None;
        }
        // The spanners inside it: their margin boxes in its coordinates.
        let mut spans: Vec<(f32, f32)> = Vec::new();
        for (id, _) in self.doc.column_spanners_of(container) {
            let layout = self.nodes[id].unrounded_layout();
            let mut y = layout.location.y;
            let mut at = self.nodes[id].layout_parent.get();
            while let Some(parent) = at.filter(|&p| p != container) {
                if parent == node_id {
                    spans.push((y - layout.margin.top.max(0.0), y + layout.size.height + layout.margin.bottom.max(0.0)));
                    break;
                }
                y += self.nodes[parent].unrounded_layout().location.y;
                at = self.nodes[parent].layout_parent.get();
            }
        }
        let &(last_start, last_end) = spans.last()?;
        let total: f32 = spans.iter().map(|&(a, b)| b - a).sum();
        // What of its height the content before the last spanner takes (spanners take none),
        // and what is left after it: the box goes on that far below the last spanner, at least
        // its height and the spanners' (content before a spanner that overflows the box puts the
        // spanner lower: Chromium; WPT css-multicol `multicol-span-all-children-height-012`).
        let before = (last_start - (total - (last_end - last_start))).max(0.0);
        let needed = (height + total).max(last_end + (height - before.min(height)));
        let mut border_end = height;
        for (start, end) in spans {
            if start >= border_end { break; }
            border_end += end - start;
        }
        (needed - height > EPSILON).then_some((needed, border_end))
    }


    /// pyro: whether `node_id` is a column spanner of the multi-column container whose strip is
    /// being laid out (`column_spanners`).
    /// pyro: whether `id` is the rendered legend of the fieldset `container` (measured on its
    /// own while its columns are: `multicol_content_widths`).
    pub(crate) fn is_measured_rendered_legend(&self, container: crate::NodeId, id: crate::NodeId) -> bool {
        self.nodes[id].layout_parent.get() == Some(container) && self.doc.is_rendered_legend(container, id)
    }

    pub(crate) fn is_current_column_spanner(&self, node_id: crate::NodeId) -> bool {
        let Some((container, _)) = self.column_spanners else { return false };
        let node = &self.nodes[node_id];
        !node.is_out_of_flow()
            && node.primary_styles().is_some_and(|style| is_spanner_style(&style))
            && self.spans_columns_of(container, node_id)
    }

    /// pyro: `inputs` for laying out `node_id` as a column spanner of the multi-column container
    /// whose strip is being laid out (`column_spanners`): as wide as the container's content box,
    /// less its margins, unless its width is not `auto`.
    #[inline(never)]
    pub(crate) fn column_spanner_inputs(&self, node_id: crate::NodeId, mut inputs: LayoutInput) -> LayoutInput {
        let Some((container, width)) = self.column_spanners else {
            return inputs;
        };
        let node = &self.nodes[node_id];
        if node.is_out_of_flow() {
            return inputs;
        }
        let Some(style) = node.primary_styles() else {
            return inputs;
        };
        if !is_spanner_style(&style) || !self.spans_columns_of(container, node_id) {
            return inputs;
        }
        // pyro: a negative width: the columns are being measured without the spanners
        // (`multicol_content_widths`), which are as wide as nothing then.
        if width < 0.0 {
            inputs.parent_size.width = Some(0.0);
            inputs.available_space.width = AvailableSpace::Definite(0.0);
            inputs.known_dimensions.width = Some(0.0);
            return inputs;
        }
        let ls = node.layout_style();
        let margin = ls.margin().resolve_or_zero(Some(width), resolve_calc_value);
        inputs.parent_size.width = Some(width);
        inputs.available_space.width = AvailableSpace::Definite(width);
        // (A table is as wide as its content needs in that width, not stretched: Chromium; WPT
        // css-multicol `multicol-span-all-005`.)
        let replaced = node.element_data().is_some_and(super::replaced::is_replaced);
        // (Nor a replaced element: its `auto` width is its own, Chromium; WPT css-multicol
        // `replaced-content-spanner-auto-width`.)
        // (Nor one of an orthogonal writing mode: its width is its block size, from its content;
        // WPT css-multicol `orthogonal-writing-mode-spanner`.)
        let orthogonal = self.nodes[container]
            .primary_styles()
            .is_some_and(|outer| outer.writing_mode.is_vertical() != style.writing_mode.is_vertical());
        if ls.size().width.is_auto() && !node.flags.is_table_root() && !replaced && !orthogonal {
            inputs.known_dimensions.width = Some((width - margin.left - margin.right).max(0.0));
        }
        inputs
    }
}

/// Whether `node`'s style makes it a multi-column container (see [`is_multicol_style`]).
#[inline]
pub(crate) fn is_multicol_node(node: &Node) -> bool {
    node.primary_styles().is_some_and(|style| is_multicol_style(&style))
        && !uses_anonymous_content_box(node)
}

pub(crate) fn uses_anonymous_content_box(node: &Node) -> bool {
    !node.is_anonymous() && node.data.downcast_element().is_some_and(|element| element.name == crate::qual_name!("button", html))
}

pub(crate) fn has_multicol_content_box(node: &Node) -> bool {
    uses_anonymous_content_box(node) && node.primary_styles().is_some_and(|style| {
        style.get_column().is_multicol() && !matches!(style.clone_display().inside(), DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes | DisplayInside::None | DisplayInside::Contents)
    })
}

impl Node {
    /// pyro: relative block-axis offset applied to `id` itself (in `wm`), resolved against `cb_opt`.
    fn node_relative_y(
        tree: &crate::NodeTree,
        id: crate::NodeId,
        cb_opt: Option<crate::NodeId>,
        wm: stylo_taffy::WritingMode,
    ) -> f32 {
        let Some(node) = tree.get(id) else { return 0.0 };
        let Some(style) = node.primary_styles() else { return 0.0 };
        if style.get_box().position != style::computed_values::position::T::Relative {
            return 0.0;
        }
        let cb_node = cb_opt.and_then(|c| tree.get(c));
        let cb_size = cb_node.map_or(taffy::Size::ZERO, |n| n.unrounded_layout().size);
        let cb_rtl = cb_node.and_then(|n| n.primary_styles()).is_some_and(|s| s.clone_direction() == style::computed_values::direction::T::Rtl);
        super::inline::relative::relative_offset_in_wm(&style, cb_size, wm, cb_rtl).y
    }

    /// pyro: relative block-axis offset baked into an OOF `child_id` from a `position: relative`
    /// split-inline containing block inside `cb`.
    fn split_inline_cb_relative_y(
        tree: &crate::NodeTree,
        cb: crate::NodeId,
        child_id: crate::NodeId,
        pos: taffy::Position,
        wm: stylo_taffy::WritingMode,
    ) -> f32 {
        let Some(span) = super::inline::split_inline_holding_in(tree, cb, child_id, pos) else {
            return 0.0;
        };
        Self::node_relative_y(tree, span, tree.get(span).and_then(|n| n.layout_parent.get()), wm)
    }

    /// pyro: the multi-column container (horizontal, no transform between) below this box that
    /// `child_id`, a box this one paints (a stacking context hoisted here, past the container's
    /// columns), is in: the container, its border box's offset from this box's (CSS px), and the
    /// child's border box range in its strip (its overflow below included). Paint shows such a
    /// child in each column it is in (blitz-paint `draw_hoisted_children`), at its strip position
    /// (`hoisted_child_strip_position`), and hit testing finds it there (`Node::hit_inner`).
    pub fn multicol_between(&self, child_id: crate::NodeId) -> Option<(crate::NodeId, Point<f32>, f32, f32)> {
        let tree = self.tree();
        let child = tree.get(child_id)?;
        let layout = child.final_layout();
        let horiz = stylo_taffy::WritingMode::empty();
        let mut top = layout.location.y - if child.is_out_of_flow() {
            child.containing_block().map_or(0.0, |cb| Self::split_inline_cb_relative_y(tree, cb, child_id, child.taffy_position(), horiz))
        } else {
            Self::node_relative_y(tree, child_id, child.layout_parent.get(), horiz)
        };
        let mut bottom = top + layout.size.height.max(layout.scrollable_overflow_rect.bottom().abs());
        if child.is_split_inline()
            && let Some(paint_ch) = child.paint_children.borrow().as_deref()
        {
            for &pc in paint_ch {
                if let Some(pn) = tree.get(pc)
                    && pn.is_out_of_flow()
                    && let Some(pcb) = pn.containing_block()
                    && let Some(span) = super::inline::split_inline_holding_in(tree, pcb, pc, pn.taffy_position())
                    && span == child_id
                {
                    let pl = pn.final_layout();
                    let rel = Self::node_relative_y(tree, span, tree.get(span).and_then(|n| n.layout_parent.get()), horiz);
                    let ptop = pl.location.y - rel - top;
                    let _ = ptop;
                    let oof_top = pl.location.y - rel;
                    let oof_bottom = oof_top + pl.size.height.max(pl.scrollable_overflow_rect.bottom().abs());
                    top = top.min(oof_top);
                    bottom = bottom.max(oof_bottom);
                }
            }
        }
        let bottom_extent = (bottom - top).max(0.0);
        let transformed = |n: &Node| n.primary_styles().is_some_and(|s| !s.get_box().transform.0.is_empty());
        let cb_inside = |mc: crate::NodeId| -> bool {
            if !child.is_out_of_flow() {
                return true;
            }
            let Some(cb) = child.containing_block() else {
                return false;
            };
            if cb == mc {
                return super::inline::split_inline_holding_in(tree, mc, child_id, child.taffy_position()).is_some();
            }
            let mut up = Some(cb);
            for _ in 0..64 {
                let Some(node) = up else { break };
                if node == mc {
                    return true;
                }
                let n = &tree[node];
                up = if n.is_out_of_flow() { n.containing_block() } else { n.layout_parent.get() };
            }
            false
        };
        let mut at = if child.is_out_of_flow() { child.containing_block() } else { child.layout_parent.get() };
        let mut container = None;
        let mut steps = 0;
        while let Some(node) = at {
            steps += 1;
            if steps > 64 || node == self.id {
                break;
            }
            let n = tree.get(node)?;
            if transformed(n) && child.containing_block() != Some(node) {
                return None;
            }
            if n.column_fragments().is_some() && cb_inside(node) {
                container = Some(node);
                break;
            }
            let n_rel = if n.is_out_of_flow() {
                n.containing_block().map_or(0.0, |ncb| Self::split_inline_cb_relative_y(tree, ncb, node, n.taffy_position(), horiz))
            } else {
                Self::node_relative_y(tree, node, n.layout_parent.get(), horiz)
            };
            top += n.final_layout().location.y - n_rel;
            at = if n.is_out_of_flow() { n.containing_block() } else { n.layout_parent.get() };
        }
        let container = container?;
        // Its offset from this box, through boxes with no transform.
        let mut origin = Point { x: 0.0f32, y: 0.0 };
        let mut at = Some(container);
        while let Some(node) = at.filter(|&n| n != self.id) {
            let n = tree.get(node)?;
            if transformed(n) {
                return None;
            }
            let location = n.final_layout().location;
            origin.x += location.x;
            origin.y += location.y;
            at = n.layout_parent.get();
        }
        at?;
        Some((container, origin, top, top + bottom_extent))
    }

    /// pyro: the points (in the space `hoisted_child`, a stacking context hoisted to this box, is
    /// hit in) to hit it at for the point `x`, `y` (CSS px, this box's), in order. One shown in each
    /// column of a multi-column container below that it is in (`multicol_between`) is hit through
    /// each column paint shows it in (`ColumnFragments::hoisted_columns`), the last painted first,
    /// at its place in the strip, where the point is in that column's range; nowhere else.
    pub(crate) fn hoisted_hit_points(&self, hoisted_child: &crate::HoistedPaintChild, x: f32, y: f32) -> Vec<(f32, f32)> {
        let tree = self.tree();
        let in_columns = self.multicol_between(hoisted_child.node_id).and_then(|(container, origin, top, bottom)| {
            let columns = tree.get(container)?.column_fragments()?;
            (columns.fragments.len() > 1).then_some((container, origin, top, bottom, columns))
        });
        match in_columns {
            Some((container, origin, top, bottom, columns)) => {
                let pos = super::paint_tree::hoisted_child_strip_position(tree, self.id, hoisted_child.node_id, container);
                columns
                    .hoisted_columns(top, bottom)
                    .rev()
                    .filter_map(|fragment| {
                        // The point in the container's strip, as this column shows it.
                        let strip_x = x - origin.x - fragment.offset.x;
                        let strip_y = y - origin.y - fragment.offset.y;
                        (strip_y >= fragment.start && strip_y < fragment.end)
                            .then(|| (strip_x + origin.x - pos.x, strip_y + origin.y - pos.y))
                    })
                    .collect()
            }
            None => {
                let pos = hoisted_child.position(tree, self.id);
                vec![(x - pos.x, y - pos.y)]
            }
        }
    }

    /// The columns of this multi-column container (`None` for any other box, or a box whose
    /// style no longer makes it one).
    #[inline]
    pub fn column_fragments(&self) -> Option<&ColumnFragments> {
        let columns = self.element_data()?.layout_data.as_deref()?.columns.as_deref()?;
        let style = self.primary_styles()?;
        (is_multicol_style(&style) && !style.writing_mode.is_vertical()).then_some(columns)
    }

    /// pyro: the columns of this multi-column container of a vertical writing mode, in its logical
    /// axes (inline = x, block = y), and whether its block axis runs right to left: paint shows
    /// them (see [`is_multicol_style`]).
    pub fn vertical_column_fragments(&self) -> Option<(&ColumnFragments, bool)> {
        let columns = self.element_data()?.layout_data.as_deref()?.columns.as_deref()?;
        let style = self.primary_styles()?;
        let wm = style.writing_mode;
        (is_multicol_style(&style) && wm.is_vertical()).then_some((columns, !wm.is_vertical_lr()))
    }

    pub fn columns_with_axes(&self) -> Option<(&ColumnFragments, kurbo::Affine)> {
        if let Some(columns) = self.column_fragments() { return Some((columns, kurbo::Affine::IDENTITY)); }
        let (columns, rtl) = self.vertical_column_fragments()?;
        let (sign, origin) = if rtl { (-1.0, f64::from(self.final_layout().size.width)) } else { (1.0, 0.0) };
        Some((columns, kurbo::Affine::new([0.0, 1.0, sign, 0.0, origin, 0.0])))
    }

    /// `(x, y)` in this box's coordinates, moved from its columns into its strip when it is a
    /// multi-column container (hit testing).
    #[inline]
    pub(crate) fn columns_to_strip(&self, x: f32, y: f32) -> (f32, f32) {
        match self.column_fragments() {
            Some(columns) => {
                let p = columns.columns_to_strip(Point { x, y });
                (p.x, p.y)
            }
            None => (x, y),
        }
    }

    /// `point` in this box's coordinates, moved from its strip into its columns when it is a
    /// multi-column container (geometry queries).
    #[inline]
    pub(crate) fn strip_to_columns(&self, point: crate::util::Point<f32>) -> crate::util::Point<f32> {
        match self.column_fragments() {
            Some(columns) => {
                let p = columns.strip_to_columns(Point { x: point.x, y: point.y });
                crate::util::Point { x: p.x, y: p.y }
            }
            None => point,
        }
    }
}

impl BaseDocument {
    /// pyro: whether a forced break before the first in-flow descendants of box `id` (no border
    /// pyro: whether a forced break before the first in-flow descendants of box `id` (no border
    /// or padding between) goes before it.
    fn first_descendant_forces_break(&self, id: crate::NodeId) -> bool {
        self.descendant_break_matches(id, true, true, 0)
    }

    /// pyro: whether a forced break after the last in-flow descendants of box `id` (no border or
    /// padding between) goes after it.
    fn last_descendant_forces_break_after(&self, id: crate::NodeId) -> bool {
        self.descendant_break_matches(id, false, true, 0)
    }

    /// pyro: whether `break-before: avoid`/`avoid-column` on the first in-flow descendant (or
    /// first flex/grid/table row) propagates to box `id`.
    fn first_descendant_avoids_break(&self, id: crate::NodeId) -> bool {
        self.descendant_break_matches(id, true, false, 0)
    }

    /// pyro: whether `break-after: avoid`/`avoid-column` on the last in-flow descendant (or
    /// last flex/grid/table row) propagates to box `id`.
    fn last_descendant_avoids_break_after(&self, id: crate::NodeId) -> bool {
        self.descendant_break_matches(id, false, false, 0)
    }

    fn descendant_break_matches(&self, id: crate::NodeId, first: bool, forced: bool, depth: usize) -> bool {
        use style::values::computed::BreakBetween as B;
        if depth >= 8 {
            return false;
        }
        let node = &self.nodes[id];
        if node.primary_styles().is_some_and(|s| {
            s.get_box()
                .used_containment()
                .contains(style::values::specified::box_::Contain::SIZE)
        }) {
            return false;
        }
        if depth > 0 {
            let layout = node.unrounded_layout();
            if first && (layout.border.top > 0.0 || layout.padding.top > 0.0) {
                return false;
            }
            if !first && (layout.border.bottom > 0.0 || layout.padding.bottom > 0.0) {
                return false;
            }
            if node.primary_styles().is_some_and(|s| {
                s.get_box()
                    .used_containment()
                    .contains(style::values::specified::box_::Contain::LAYOUT)
            }) {
                return false;
            }
        }
        let matches_break = |b: B| {
            if forced {
                matches!(b, B::Column | B::Always)
            } else {
                matches!(b, B::Avoid | B::AvoidColumn)
            }
        };
        let display_inside = node.primary_styles().map(|s| s.clone_display().inside());
        let is_flex_or_grid = matches!(display_inside, Some(DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes));
        let children_ref = node.layout_children.borrow();
        let Some(children) = children_ref.as_deref() else { return false };
        if is_flex_or_grid {
            // Collect in-flow items and pick those on the visually first/last band.
            let mut in_flow: Vec<(crate::NodeId, f32, f32)> = Vec::new();
            for &c in children {
                let cn = &self.nodes[c];
                if cn.is_out_of_flow() || cn.primary_styles().is_none_or(|s| s.get_box().display.is_none()) {
                    continue;
                }
                let cl = cn.unrounded_layout();
                in_flow.push((c, cl.location.y, cl.location.y + cl.size.height));
            }
            drop(children_ref);
            if in_flow.is_empty() {
                return false;
            }
            let edge = if first {
                in_flow.iter().map(|i| i.1).fold(f32::INFINITY, f32::min)
            } else {
                in_flow.iter().map(|i| i.2).fold(f32::NEG_INFINITY, f32::max)
            };
            for (c, c_top, c_bot) in in_flow {
                let on_edge = if first {
                    (c_top - edge).abs() <= EPSILON
                } else {
                    (c_bot - edge).abs() <= EPSILON
                };
                if !on_edge {
                    continue;
                }
                let Some(style) = self.nodes[c].primary_styles() else { continue };
                let prop = if first { style.get_box().break_before } else { style.get_box().break_after };
                if matches_break(prop) {
                    return true;
                }
                drop(style);
                if self.descendant_break_matches(c, first, forced, depth + 1) {
                    return true;
                }
            }
            return false;
        }
        let target = if first {
            children.iter().find(|&&c| {
                let n = &self.nodes[c];
                !n.is_out_of_flow() && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
            })
        } else {
            children.iter().rev().find(|&&c| {
                let n = &self.nodes[c];
                !n.is_out_of_flow() && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
            })
        }
        .copied();
        drop(children_ref);
        let Some(target) = target else { return false };
        let Some(style) = self.nodes[target].primary_styles() else { return false };
        let prop = if first { style.get_box().break_before } else { style.get_box().break_after };
        if matches_break(prop) {
            return true;
        }
        drop(style);
        self.descendant_break_matches(target, first, forced, depth + 1)
    }

    fn spanner_neighbors(&self, container: crate::NodeId) -> Vec<(crate::NodeId, f32, f32, f32)> {
        fn visit(doc: &BaseDocument, parent: crate::NodeId, top: f32, mut bottom: f32, depth: usize, out: &mut Vec<(crate::NodeId, f32, f32, f32)>) {
            let mut previous: Option<usize> = None;
            for &id in doc.nodes[parent].layout_children.borrow().iter().flatten() {
                #[cfg(test)]
                SPANNER_VISITS.with(|work| work.set(work.get() + 1));
                let node = &doc.nodes[id];
                if node.is_out_of_flow() { continue; }
                let Some(style) = node.primary_styles() else { continue };
                if style.get_box().display.is_none() { continue; }
                let spanner = is_spanner_style(&style);
                let layout = node.unrounded_layout();
                if let Some(index) = previous.take() {
                    if !spanner {
                        let margin = doc.nodes[out[index].0].unrounded_layout().margin.bottom;
                        out[index].3 = margin.max(0.0).min(layout.margin.top.max(0.0));
                    }
                }
                let child_top = top + layout.location.y;
                if spanner {
                    previous = Some(out.len());
                    out.push((id, top, bottom, 0.0));
                } else if depth < 64 && doc.column_span_styles && doc.carries_spanners(id) {
                    visit(doc, id, child_top, bottom, depth + 1, out);
                }
                let overflow = if spanner { 0.0 } else { layout.scrollable_overflow_rect.bottom().abs() };
                bottom = bottom.max(child_top + (layout.size.height + layout.margin.bottom.min(0.0)).max(overflow));
            }
        }
        let mut out = Vec::new();
        visit(self, container, 0.0, f32::NEG_INFINITY, 0, &mut out);
        out
    }

    /// pyro: whether box `id` carries spanners of multi-column container `container` (it is below
    /// it through boxes that carry spanners, and carries them itself): a spanner's row is no part
    /// of its box (its background and borders are not painted there).
    pub fn carries_spanners_of(&self, container: crate::NodeId, id: crate::NodeId) -> bool {
        if id == container || !self.carries_spanners(id) || !self.spans_columns_of(container, id) {
            return false;
        }
        // (Not the spanner itself, nor a box inside one: those are the row's content.)
        let mut at = Some(id);
        while let Some(node) = at.filter(|&n| n != container) {
            if self.nodes[node].primary_styles().is_some_and(|style| is_spanner_style(&style)) {
                return false;
            }
            at = self.nodes[node].layout_parent.get();
        }
        true
    }

    /// pyro: the column spanners of `container`, in the order of their rows.
    pub fn column_spanners_in_order(&self, container: crate::NodeId) -> Vec<crate::NodeId> {
        self.column_spanners_of(container).into_iter().map(|(id, _)| id).collect()
    }

    /// pyro: whether `id` is a column spanner of multi-column container `container` (painted in
    /// its own row, not in a column).
    pub fn is_column_spanner_of(&self, container: crate::NodeId, id: crate::NodeId) -> bool {
        let node = &self.nodes[id];
        !node.is_out_of_flow()
            && node.primary_styles().is_some_and(|style| is_spanner_style(&style))
            && self.spans_columns_of(container, id)
    }

    /// The columns of multi-column container `node_id` (see [`Node::column_fragments`]).
    #[inline]
    pub fn column_fragments(&self, node_id: crate::NodeId) -> Option<&ColumnFragments> {
        self.nodes.get(node_id)?.column_fragments()
    }

    /// `rect` (device px, `node_id`'s coordinates), shown in `node_id`'s columns when it is a
    /// multi-column container: its scrollable overflow and hit bound.
    /// pyro: `rect` (device px) of a vertical writing mode's multi-column container's strip,
    /// shown in its columns as paint shows them (`draw_columns`): its scrollable overflow (Chrome:
    /// WPT css-overflow `no-scrollable-overflow-vertical-rl`). `None`: no such container.
    pub(crate) fn vertical_columns_rect(&self, node_id: crate::NodeId, child: crate::NodeId, rect: kurbo::Rect, scale: f64) -> Option<kurbo::Rect> {
        let (columns, axes) = self.nodes.get(node_id)?.columns_with_axes()?;
        let device_axes = kurbo::Affine::scale(scale) * axes;
        let logical = device_axes.inverse().transform_rect_bbox(rect);
        Some(device_axes.transform_rect_bbox(columns.map_child_rect(Some(child), logical, 1.0)))
    }

    pub(crate) fn columns_rect(&self, node_id: crate::NodeId, rect: kurbo::Rect, scale: f64) -> kurbo::Rect {
        match self.column_fragments(node_id) {
            Some(columns) => columns.map_rect(rect, scale),
            None => rect,
        }
    }

    /// pyro: whether a spanner inside `id` spans the columns of the container above it: `id` is an
    /// in-flow block box that makes no formatting context of its own (a spanner is in the
    /// container's block formatting context, css-multicol-1 § 6) and that a break may go into.
    fn carries_spanners(&self, id: crate::NodeId) -> bool {
        let node = &self.nodes[id];
        if node.is_out_of_flow() {
            return false;
        }
        node.primary_styles().is_some_and(|style| {
            use style::values::specified::box_::Contain;
            let b = style.get_box();
            // (A box that is the containing block of fixed descendants keeps its content to
            // itself: a transform, a filter, layout or paint containment; WPT css-multicol
            // `multicol-span-all-010`, `-017`.)
            let contained = !b.transform.0.is_empty()
                || b.slow_clone_perspective() != style::values::computed::Perspective::None
                || b.used_containment().intersects(Contain::LAYOUT | Contain::PAINT)
                || !style.get_effects().filter.0.is_empty();
            // pyro: an inline split by block-level boxes (block-in-inline) carries them too
            // (WPT css-multicol `spanner-in-child-after-parallel-flow-003`).
            let split_inline = node.is_split_inline() || node.is_inline_with_only_block_children();
            !contained
                && style.clone_float() == Float::None
                && (split_inline
                    || (style.clone_display().inside() == DisplayInside::Flow
                        && style.clone_display().outside() == DisplayOutside::Block
                        && fragmentable(node, &style)))
        })
    }

    /// pyro: whether `id` (of spanner style) is a spanner of `container`: its child, or below it
    /// through boxes that carry spanners.
    fn spans_columns_of(&self, container: crate::NodeId, id: crate::NodeId) -> bool {
        let mut at = self.nodes[id].layout_parent.get();
        // (Deep trees: a spanner's chain to its container is short, or it is none.)
        for _ in 0..64 {
            match at {
                Some(parent) if parent == container => return true,
                Some(parent) if self.carries_spanners(parent) => at = self.nodes[parent].layout_parent.get(),
                _ => return false,
            }
        }
        false
    }

    /// The column spanners of `container` in order: its in-flow block children with
    /// `column-span: all`, and those below its children through boxes that carry spanners
    /// (`carries_spanners`). With each, the offset of its parent's box from the container's
    /// (laid-out positions: zero while the strip is not laid out).
    pub(crate) fn column_spanners_of(&self, container: crate::NodeId) -> Vec<(crate::NodeId, Point<f32>)> {
        let mut found = Vec::new();
        self.collect_column_spanners(container, Point::ZERO, 0, &mut found);
        found
    }

    fn collect_column_spanners(
        &self,
        parent: crate::NodeId,
        offset: Point<f32>,
        depth: usize,
        found: &mut Vec<(crate::NodeId, Point<f32>)>,
    ) {
        let children = self.nodes[parent].layout_children.borrow();
        for id in children.iter().flatten().copied() {
            let node = &self.nodes[id];
            if node.is_out_of_flow() {
                continue;
            }
            // pyro: a fieldset's rendered legend is no spanner: block layout places it over the
            // fieldset's block-start border, outside the columns of its content box (taffy
            // `block_child_is_rendered_legend`), and it paints unfragmented (blitz-paint `multicol_skips`).
            if node.primary_styles().is_some_and(|s| is_spanner_style(&s)) {
                found.push((id, offset));
            } else if self.column_span_styles && depth < 64 && self.carries_spanners(id) {
                let location = node.unrounded_layout().location;
                let below = Point { x: offset.x + location.x, y: offset.y + location.y };
                self.collect_column_spanners(id, below, depth + 1, found);
            }
        }
    }

    /// pyro: whether `id` is the rendered legend of fieldset `container` (its first `<legend>`
    /// child, in flow and not floated): it is not part of the fieldset's columns, which are its
    /// anonymous content box's, but a row of its own above them, as a spanner is (Chromium; WPT
    /// css-multicol `multicol-span-all-fieldset-001`).
    fn is_rendered_legend(&self, container: crate::NodeId, id: crate::NodeId) -> bool {
        let is = |id: crate::NodeId, name: &str| self.nodes[id].element_data().is_some_and(|e| &*e.name.local == name);
        if !is(container, "fieldset") || !is(id, "legend") {
            return false;
        }
        let node = &self.nodes[id];
        if node.is_out_of_flow() || node.primary_styles().is_none_or(|s| s.clone_float() != Float::None) {
            return false;
        }
        let children = self.nodes[container].layout_children.borrow();
        children.iter().flatten().copied().find(|&c| is(c, "legend")) == Some(id)
    }

    /// Whether `container` has column spanners (see [`Self::column_spanners_of`]).
    fn has_column_spanners(&self, container: crate::NodeId) -> bool {
        !self.column_spanners_of(container).is_empty()
    }

    /// The strip ranges of `container`'s column spanners, their margins included, in order, and
    /// where each spanner's margin box starts (the container's coordinates).
    fn column_spanner_ranges(&self, container: crate::NodeId) -> Vec<(f32, f32, f32)> {
        let mut ranges: Vec<(f32, f32, f32)> = Vec::new();
        // The previous spanner's border-box bottom and parent.
        let mut previous_border_end = f32::NEG_INFINITY;
        let mut previous_parent = None;
        for (id, offset) in self.column_spanners_of(container) {
            let layout = self.nodes[id].unrounded_layout();
            let y = offset.y + layout.location.y;
            let start = y - layout.margin.top.max(0.0);
            let end = y + layout.size.height + layout.margin.bottom.max(0.0);
            // pyro: a spanner's row keeps its whole top margin, though the strip collapsed it with
            // the bottom margin of a spanner right before it in another box (the margins of
            // spanners in different boxes do not collapse: Chromium; WPT css-multicol
            // `multicol-span-all-margin-nested-001`; siblings' do, `multicol-span-all-margin-001`);
            // a row starts after the one before when content lies between them.
            let parent = self.nodes[id].layout_parent.get();
            let start = match ranges.last() {
                Some(&(_, previous, _)) if start < previous => {
                    if parent != previous_parent && start >= previous_border_end - EPSILON { start } else { previous }
                }
                _ => start,
            };
            previous_border_end = y + layout.size.height;
            previous_parent = parent;
            // (Where its margin box starts in the strip, inside the boxes that carry it.)
            ranges.push((start, end.max(start), offset.x + layout.location.x - layout.margin.left));
        }
        ranges
    }


    /// pyro: for each of `container`'s spanners, how much of its bottom margin is the top margin
    /// of the in-flow box after it (collapsed with it in the strip): the columns after the
    /// spanner show it, as margins do not collapse across a spanner's row (Chromium; WPT
    /// css-multicol `multicol-span-all-margin-bottom-001`).
    fn column_spanner_leads(&self, container: crate::NodeId) -> Vec<f32> {
        self.spanner_neighbors(container).into_iter().map(|(_, _, _, lead)| lead).collect()
    }

    /// Where the strip of the multi-column container `container` may break, from its laid-out
    /// content: `start..end` its content (`start` its content box's top; `end` the strip's
    /// content end, or `None` to take it from the content: its last in-flow child's bottom
    /// margin edge, its floats' margin edges).
    /// pyro: `nested_breakable`: the multi-column containers nested in the strip's flow are
    /// fragmented by its columns (`Breaks::nested`), not monolithic.
    fn multicol_breaks(&self, container: crate::NodeId, start: f32, end: Option<f32>, nested_breakable: bool, fixed_columns: bool, nested_in_multicol: bool, fragmentainer_height: Option<f32>) -> Breaks {
        let mut found = Found { nested_breakable, fixed_columns, nested_in_multicol, fragmentainer_height, container: Some(container), parallel_end: f32::NEG_INFINITY, ..Found::default() };
        let trims = self.nodes[container]
            .primary_styles()
            .map_or((false, false), |style| super::text_box::fragment_trims(&style));
        self.collect_breaks(container, 0.0, &mut found, Some(start), trims);
        let end = end.unwrap_or(found.flow_end).max(start);
        // Margins only: a float reaching into the space between two blocks (the second one
        // cleared it) is content there.
        let floats = merge(found.floats);
        found.gaps.retain(|&(a, b)| {
            let index = floats.partition_point(|&(_, end)| end <= a + EPSILON);
            floats.get(index).is_none_or(|&(start, _)| start >= b - EPSILON)
        });
        found.gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.alignment_gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.interior_gaps.retain(|&(a, b)| {
            let index = floats.partition_point(|&(_, end)| end <= a + EPSILON);
            floats.get(index).is_none_or(|&(start, _)| start >= b - EPSILON)
        });
        found.interior_gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
        // What overflows a box of a fixed height is content of the strip too.
        let inflow_end = end.max(found.bottom);
        let end = inflow_end.max(found.oof_bottom);
        found.trims.sort_by(|a, b| a.0.total_cmp(&b.0));
        let forced_at_start = found.forced_at_start && end > start + EPSILON;
        found.forced.append(&mut found.forced_after);
        found.forced.sort_by(f32::total_cmp);
        found.forced.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
        found.balance_forced.sort_by(f32::total_cmp);
        found.balance_forced.dedup_by(|a, b| (*a - *b).abs() <= EPSILON);
        let mut all_strict = found.strict.clone();
        all_strict.extend_from_slice(&found.widows_orphans);
        Breaks {
            start,
            end,
            inflow_end,
            strict: merge(all_strict),
            avoid_break: merge(found.strict),
            avoid_joins: found.avoid_joins,
            parallel_monolithic_overflows: found.parallel_monolithic_overflows,
            loose: merge(found.loose),
            whole_in_empty_columns: false,
            one_column_when_empty: false,
            suppress_whole_flag: found.suppress_whole,
            whole: merge(found.whole),
            constrained_whole: found.constrained_whole,
            gaps: found.gaps,
            alignment_gaps: found.alignment_gaps,
            interior_gaps: found.interior_gaps,
            trims: found.trims,
            forced: found.forced,
            balance_forced: found.balance_forced,
            forced_at_start,
            forced_row_ends: found.forced_row_ends,
            overflow_breaks: found.overflow_breaks,
            overlapping_starts: found.overlapping_starts,
            overflow_parents: found.overflow_parents,
            definite_boxes: found.definite_boxes,
            definite_expansions: Vec::new(),
            column_flex_expandable: found.column_flex_expandable,
            overflow_continuations: found.overflow_continuations,
            parallel_floats: found.parallel_floats,
            parallel_items: found.parallel_items,
            parallel_row_avoid_items: found.parallel_row_avoid_items,
            parallel_inline_items: found.parallel_inline_items,
            forced_parallel_items: found.forced_parallel_items,
            deferred_whole: found.deferred_whole,
            forced_lane_min_height: found.forced_lane_min_height,
            parallel_margins: found.parallel_margins,
            parallel_lane_gaps: found.parallel_lane_gaps,
            grid_nodes: found.grid_nodes,
            nested: found.nested,
            baselines: found.baselines,
            orphan_groups: found.orphan_groups,
            clones: found.clones,
            repeats: found.repeats,
        }
    }

    /// pyro: the floats among inline root `parent`'s layout children (its border box at strip
    /// position `top`), into `found` as `collect_breaks` takes a block's floats.
    fn collect_inline_floats(&self, parent: crate::NodeId, top: f32, found: &mut Found) {
        let parent_node = &self.nodes[parent];
        let parent_layout = parent_node.unrounded_layout();
        let parent_cw = (parent_layout.size.width
            - parent_layout.padding.left
            - parent_layout.padding.right
            - parent_layout.border.left
            - parent_layout.border.right)
            .max(0.0);
        let parent_ch = (parent_layout.size.height
            - parent_layout.padding.top
            - parent_layout.padding.bottom
            - parent_layout.border.top
            - parent_layout.border.bottom)
            .max(0.0);
        let parent_styles = parent_node.primary_styles();
        let parent_rtl = parent_styles
            .as_ref()
            .is_some_and(|s| s.clone_direction() == style::computed_values::direction::T::Rtl);
        let parent_definite_h = parent_styles
            .as_ref()
            .is_some_and(|s| !s.get_position().height.is_auto());
        drop(parent_styles);
        let children = parent_node.layout_children.borrow();
        let Some(children) = children.as_deref() else { return };
        for &child_id in children {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else { continue };
            if style.clone_float() == Float::None || style.get_box().display.is_none() || child.is_out_of_flow() {
                continue;
            }
            let layout = child.unrounded_layout();
            let span_y = child.parent.map_or(0.0, |p| {
                super::inline::inline_span_flow_offset(
                    &self.nodes,
                    p,
                    parent,
                    taffy::Size { width: parent_cw, height: 0.0 },
                )
                .y
            });
            let own_y = if style.get_box().position == style::computed_values::position::T::Relative {
                let mut own = super::inline::relative::relative_offset(
                    &style,
                    taffy::Size { width: parent_cw, height: parent_ch },
                    parent_rtl,
                );
                let pos = style.get_position();
                let y_inset = if !matches!(pos.top, style::values::computed::Inset::Auto) { &pos.top } else { &pos.bottom };
                if !parent_definite_h
                    && matches!(y_inset, style::values::computed::Inset::LengthPercentage(lp) if lp.has_percentage())
                {
                    own.y = 0.0;
                }
                own.y
            } else {
                0.0
            };
            let child_top = top + layout.location.y - span_y - own_y;
            let child_bottom = child_top + layout.size.height;
            let m_top = layout.margin.top.max(0.0);
            let m_bot = layout.margin.bottom.max(0.0);
            found.bottom = found.bottom.max(child_bottom);
            found.floats.push((child_top, child_bottom));
            if (found.parallel || found.parallel_tail) && avoids_column_break_inside(&style) {
                found.parallel_floats.push((child_id, top, child_top - m_top, child_bottom + m_bot, m_top, true));
                continue;
            }
            if fragmentable(child, &style) {
                let single_parallel = if avoids_column_break_inside(&style) {
                    let tall_ok = parent_layout.size.width >= layout.size.width - EPSILON;
                    found.parallel_floats.push((child_id, top, child_top - m_top, child_bottom + m_bot, m_top, tall_ok));
                    found.strict.push((child_top - m_top, child_bottom + m_bot));
                    false
                } else {
                    let unit_end = self.first_unit_bottom(child_id, child_top);
                    if unit_end > child_top + EPSILON {
                        let first_whole = self.first_unit_is_held_whole(child_id);
                        found.parallel_floats.push((child_id, top, child_top - m_top, unit_end, m_top, first_whole));
                        (found.parallel || found.parallel_tail) && first_whole && unit_end >= child_bottom - EPSILON
                    } else {
                        false
                    }
                };
                if !single_parallel {
                    crate::util::ensure_stack(|| self.collect_breaks(child_id, child_top, found, None, (false, false)));
                }
            } else {
                let margin_box = (child_top - m_top, child_bottom + m_bot);
                let tall_ok = layout.size.width >= parent_cw - EPSILON;
                found.parallel_floats.push((child_id, top, margin_box.0, margin_box.1, m_top, tall_ok));
                if !found.parallel && !found.parallel_tail {
                    found.strict.push(margin_box);
                    found.loose.push(margin_box);
                    if held_whole(child, &style) && !found.suppress_whole {
                        found.whole.push((child_top, child_bottom));
                        if let Some(anc_end) = found.constrained_end
                            && child_top < anc_end - EPSILON
                            && child_bottom > anc_end + EPSILON
                        {
                            found.constrained_whole.push((child_top, child_bottom, anc_end));
                        }
                    }
                }
            }
        }
    }

    /// pyro: the multi-column table cells in table box `id` (whose border box starts at strip
    /// position `top`) and their tops, through its internal boxes.
    fn multicol_cells(&self, id: crate::NodeId, top: f32, depth: usize, out: &mut Vec<(crate::NodeId, f32)>) {
        let children = self.nodes[id].layout_children.borrow();
        let Some(children) = children.as_deref() else { return };
        for &child_id in children {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else { continue };
            let child_top = top + child.unrounded_layout().location.y;
            if style.clone_display().inside() == DisplayInside::TableCell {
                if is_multicol_style(&style) && !style.writing_mode.is_vertical() {
                    out.push((child_id, child_top));
                }
            } else if depth < 3 && !child.is_out_of_flow() {
                self.multicol_cells(child_id, child_top, depth + 1, out);
            }
        }
    }

    /// pyro: the cells of table `id` (its border box at strip position `top`) as `(cell, border box
    /// top, whole)`: `whole` for a cell the columns do not look into (see `collect_breaks`), as one
    /// in a row or row group that avoids breaks inside is. (A table's row groups and rows are no
    /// boxes: its layout children are its cells, `layout::table`.)
    fn table_cell_cuts(&self, id: crate::NodeId, top: f32, container_vertical: bool) -> Vec<(crate::NodeId, f32, bool, bool)> {
        let mut out = Vec::new();
        let children = self.nodes[id].layout_children.borrow();
        let Some(children) = children.as_deref() else { return out };
        for &child_id in children {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else { continue };
            if child.is_out_of_flow() || style.clone_display().inside() != DisplayInside::TableCell {
                continue;
            }
            let parts = self.table_cell_parts(child_id).unwrap_or([None, None]);
            let in_avoiding_part = parts
                .iter()
                .flatten()
                .any(|&part| self.nodes[part].primary_styles().is_some_and(|part_style| avoids_column_break_inside(&part_style)));
            let whole = in_avoiding_part
                || avoids_column_break_inside(&style)
                || is_multicol_style(&style)
                || style.writing_mode.is_vertical() != container_vertical
                || child.element_data().is_none()
                || held_whole(child, &style);
            let rel_y = self.table_cell_relative_offset_of(child_id).y;
            out.push((child_id, top + child.unrounded_layout().location.y - rel_y, whole, !whole && self.holds_monolithic_box(child_id)));
        }
        out
    }

    /// pyro: whether a box among `id`'s descendants (a bounded search) is one a column holds whole:
    /// replaced content, a form control, a scroll container, size containment (`held_whole`). A
    /// row with such a cell is not split through the cells of its row: the box's strict range
    /// cannot sit in parallel with the other cells' content in the strip, which the row's one
    /// range keeps from breaking (WPT css-break `table/monolithic-overflow-005`).
    fn holds_monolithic_box(&self, id: crate::NodeId) -> bool {
        let mut stack = vec![id];
        let mut seen = 0;
        while let Some(at) = stack.pop() {
            seen += 1;
            if seen > 256 {
                return true;
            }
            let node = &self.nodes[at];
            if at != id && node.primary_styles().is_some_and(|style| held_whole(node, &style)) {
                return true;
            }
            if let Some(children) = node.layout_children.borrow().as_deref() {
                stack.extend(children.iter().copied());
            }
        }
        false
    }

    /// pyro: the header and footer row groups of table `id` (its border box at strip position
    /// `top`) that repeat in each fragment it is split in: the first of each kind, when it has
    /// `break-inside: avoid` (a section that may break is not repeated: Chromium, measured on Chrome
    /// 158; the CSS Tables 3 draft leaves repeating to the UA). Its rows' block range is that of
    /// their cells. `None` when it has neither.
    fn table_repeated_sections(&self, id: crate::NodeId, top: f32, container: Option<crate::NodeId>) -> Option<Repeat> {
        let node = &self.nodes[id];
        // pyro: not in a box that clips its overflow (`overflow: clip`, `hidden`, a scroll container)
        // between it and the container: that clip is of the box's strip rectangle, and a repeated
        // section lies outside it (Chromium clips each fragment of the box, the section in it: WPT
        // css-break `table/repeated-section/repeated-section-in-clipped-overflow-002`).
        let mut at = node.layout_parent.get();
        for _ in 0..64 {
            let Some(parent) = at.filter(|&p| Some(p) != container) else { break };
            let clips = self.nodes[parent].primary_styles().is_some_and(|style| {
                let b = style.get_box();
                !matches!(b.overflow_x, Overflow::Visible) || !matches!(b.overflow_y, Overflow::Visible)
            });
            if clips {
                return None;
            }
            at = self.nodes[parent].layout_parent.get();
        }
        let children = node.layout_children.borrow();
        let children = children.as_deref()?;
        // (The first group of a kind and the range of the cells in it.)
        let mut header: Option<(crate::NodeId, f32, f32)> = None;
        let mut footer: Option<(crate::NodeId, f32, f32)> = None;
        for &child_id in children {
            let child = &self.nodes[child_id];
            if child.is_out_of_flow() {
                continue;
            }
            let Some(group_id) = self.table_cell_parts(child_id).and_then(|parts| parts[0]) else { continue };
            let Some(group_style) = self.nodes[group_id].primary_styles() else { continue };
            let slot = match group_style.clone_display().inside() {
                DisplayInside::TableHeaderGroup => &mut header,
                DisplayInside::TableFooterGroup => &mut footer,
                _ => continue,
            };
            if !avoids_column_break_inside(&group_style) {
                continue;
            }
            let layout = child.unrounded_layout();
            let rel_y = self.table_cell_relative_offset_of(child_id).y;
            let (cell_top, cell_bottom) = (top + layout.location.y - rel_y, top + layout.location.y - rel_y + layout.size.height);
            match slot.as_mut() {
                // (A later group of the same kind is a row group.)
                Some(entry) if entry.0 == group_id => {
                    entry.1 = entry.1.min(cell_top);
                    entry.2 = entry.2.max(cell_bottom);
                }
                Some(_) => {}
                None => *slot = Some((group_id, cell_top, cell_bottom)),
            }
        }
        let range = |section: Option<(crate::NodeId, f32, f32)>| section.map(|(_, from, to)| (from, to)).filter(|&(from, to)| to - from > EPSILON);
        let (mut header, footer) = (range(header), range(footer));
        let own = node.unrounded_layout();
        let table_bottom = top + own.size.height;
        // pyro: a repeated header in a `border-collapse: separate` table carries its trailing
        // vertical `border-spacing` into each continuation fragment (WPT css-break
        // `table/repeated-section/repeated-header-border-spacing.tentative`).
        if let Some((_, ref mut to)) = header
            && let Some(style) = node.primary_styles()
            && style.get_inherited_table().border_collapse == style::computed_values::border_collapse::T::Separate
        {
            let spacing_y = style.get_inherited_table().border_spacing.vertical().to_f32_px();
            if spacing_y > EPSILON && *to + spacing_y < table_bottom - EPSILON {
                *to += spacing_y;
            }
        }
        (header.is_some() || footer.is_some()).then_some(Repeat { top, bottom: table_bottom, header, footer })
    }

    /// pyro: the block ranges of table `id`'s rows (its border box at strip position `top`): its
    /// cells' ranges, those that overlap (row spans) merged.
    fn table_row_bands(&self, id: crate::NodeId, top: f32) -> Vec<(f32, f32)> {
        fn cells(doc: &BaseDocument, id: crate::NodeId, top: f32, depth: usize, out: &mut Vec<(f32, f32)>) {
            let children = doc.nodes[id].layout_children.borrow();
            let Some(children) = children.as_deref() else { return };
            for &child_id in children {
                let child = &doc.nodes[child_id];
                let Some(style) = child.primary_styles() else { continue };
                let layout = child.unrounded_layout();
                let child_top = top + layout.location.y;
                if style.clone_display().inside() == DisplayInside::TableCell {
                    out.push((child_top, child_top + layout.size.height));
                } else if depth < 3 && !child.is_out_of_flow() {
                    cells(doc, child_id, child_top, depth + 1, out);
                }
            }
        }
        let mut ranges = Vec::new();
        cells(self, id, top, 0, &mut ranges);
        merge(ranges)
    }

    /// pyro: whether anonymous block `id` comes right after, and right before, a split inline's
    /// block-level box among its parent's layout children.
    fn split_inline_neighbours(&self, id: crate::NodeId) -> (bool, bool) {
        let node = &self.nodes[id];
        if !node.is_anonymous() {
            return (false, false);
        }
        let Some(parent) = node.layout_parent.get() else { return (false, false) };
        let children = self.nodes[parent].layout_children.borrow();
        let Some(children) = children.as_deref() else { return (false, false) };
        let Some(at) = children.iter().position(|&c| c == id) else { return (false, false) };
        let split = |i: Option<usize>| i.and_then(|i| children.get(i)).is_some_and(|&c| self.nodes[c].is_split_inline());
        (split(at.checked_sub(1)), split(Some(at + 1)))
    }

    /// Adds what `parent`'s content keeps from breaks, and the margins between its blocks, to
    /// `found`: `parent`'s border box starts at strip position `top`. `container_content_top`:
    /// `parent` is the container, its content box's top at that (its own layout is written by its
    /// parent after its columns are made: what it holds now is a previous layout's or none).
    /// `trims`: whether lines here trim their block-start and block-end sides at column breaks.
    fn collect_breaks(
        &self,
        parent: crate::NodeId,
        top: f32,
        found: &mut Found,
        container_content_top: Option<f32>,
        trims: (bool, bool),
    ) {
        let node = &self.nodes[parent];
        let trims = match (container_content_top, node.primary_styles()) {
            (None, Some(style)) => super::text_box::fragment_trims_within(&style, trims),
            _ => trims,
        };
        if node.flags.is_inline_root() {
            // pyro: the floats of the inline formatting context are kept from breaks as those
            // of a block's (WPT css-multicol `multicol-fill-balance-032`, `-034`..`-036`).
            self.collect_inline_floats(parent, top, found);
            let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) else {
                return;
            };
            let content_top = container_content_top.unwrap_or_else(|| {
                let layout = node.unrounded_layout();
                layout.padding.top + layout.border.top
            });
            let origin = top + content_top + text.block_offset;
            let scale = text.layout.scale();
            let wm = node.writing_mode();
            let central_dominant = wm.is_vertical() && !wm.is_sideways();
            let inline_level = node
                .primary_styles()
                .is_some_and(|style| style.clone_display().outside() == style::values::specified::box_::DisplayOutside::Inline);
            // Lines with text or an atomic inline (a line of boxes alone has an empty text
            // range); parley's empty line after a trailing `<br>` has neither.
            let mut lines: Vec<(f32, f32)> = text
                .layout
                .lines()
                .filter(|line| {
                    !line.text_range().is_empty()
                        || line.items().any(|item| match item {
                            parley::layout::PositionedLayoutItem::GlyphRun(_) => true,
                            parley::layout::PositionedLayoutItem::InlineBox(b) => {
                                matches!(b.kind, parley::InlineBoxKind::InFlow)
                            }
                        })
                })
                .map(|line| {
                    let m = line.metrics();
                    let dominant = central_dominant.then(|| {
                        let ascent = ((m.baseline - m.content_block_min_coord) / scale).round();
                        let descent = ((m.content_block_max_coord - m.baseline) / scale).round();
                        let half = (ascent + descent) / 2.0;
                        let atomic = line
                            .items()
                            .any(|item| matches!(item, parley::layout::PositionedLayoutItem::InlineBox(_)));
                        let central = m.content_block_min_coord / scale + if atomic || inline_level { half } else { half.ceil() };
                        let central = if wm.intersects(stylo_taffy::WritingMode::LINE_INVERTED) {
                            (m.block_min_coord + m.block_max_coord) / scale - central
                        } else {
                            central
                        };
                        origin + central
                    });
                    found.baselines.push((
                        origin + m.baseline / scale,
                        dominant,
                        origin + (m.block_min_coord + m.block_max_coord) / 2.0 / scale,
                    ));
                    (origin + m.block_min_coord / scale, origin + m.block_max_coord / scale)
                })
                .collect();
            // pyro: a line box is whole layout units tall where the block's height adds up the
            // unrounded ones (`line-height: 1.6` at 16px: lines 26px tall in a 25.59px box):
            // a line ends where the next starts, and the last no lower than the content box
            // where it passes it by less than a pixel (that rounding, not content overflowing a
            // box of a set height or a multicol container's), so that the lines of consecutive
            // blocks do not overlap into one that cannot break.
            {
                let layout = node.unrounded_layout();
                let content_bottom = top + layout.size.height - layout.padding.bottom - layout.border.bottom;
                let trim_end = if container_content_top.is_none() && trims.1 {
                    node.primary_styles()
                        .or_else(|| node.parent.filter(|_| node.is_anonymous()).and_then(|p| self.nodes[p].primary_styles()))
                        .and_then(|style| {
                            text.layout
                                .lines()
                                .filter(|l| !(l.text_range().is_empty() && l.items().next().is_none()))
                                .last()
                                .map(|line| super::text_box::fragment_line_trim(&line, &style, false) / scale)
                        })
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                let n = lines.len();
                for index in 0..n {
                    let end = match index + 1 < n {
                        true => lines[index + 1].0,
                        false if lines[index].1 - content_bottom < 1.0 + trim_end => content_bottom,
                        false => continue,
                    };
                    if end > lines[index].0 + EPSILON {
                        lines[index].1 = lines[index].1.min(end);
                    }
                }
            }
            let Some(&(_, last_bottom)) = lines.last() else {
                return;
            };
            found.bottom = found.bottom.max(last_bottom);
            if (trims.0 || trims.1)
                && let Some(style) = node.primary_styles()
            {
                for line in text.layout.lines() {
                    if line.text_range().is_empty() && line.items().next().is_none() {
                        continue;
                    }
                    let m = line.metrics();
                    let trim = |start: bool| {
                        let on = if start { trims.0 } else { trims.1 };
                        if on { super::text_box::fragment_line_trim(&line, &style, start) / scale } else { 0.0 }
                    };
                    found.trims.push((
                        origin + m.block_min_coord / scale,
                        origin + m.block_max_coord / scale,
                        trim(true),
                        trim(false),
                    ));
                }
            }
            if found.in_oof && !found.parallel_lanes {
                Self::collect_inline_root_lines(node, parent, top, node.unrounded_layout(), true, &mut found.parallel_inline_items);
            }
            if !found.parallel_lanes {
                found.loose.extend_from_slice(&lines);
                found.strict.extend_from_slice(&lines);
                // pyro: a line taller than a column overflows it whole, as in Chromium.
                found.whole.extend_from_slice(&lines);
            }
            if found.parallel || found.parallel_tail { return; }
            let (orphans, widows) = node
                .primary_styles()
                .or_else(|| {
                    node.parent
                        .filter(|_| node.is_anonymous())
                        .and_then(|p| self.nodes[p].primary_styles())
                })
                .map_or((2, 2), |s| {
                    let text = s.get_inherited_text();
                    (text.orphans.0.max(1) as usize, text.widows.0.max(1) as usize)
                });
            let n = lines.len();
            // The anonymous blocks around an inline split by block-level content hold lines of one
            // inline formatting context with the block between them, a line of it too (Chromium's
            // block-in-inline): orphans and widows count across them (WPT css-position
            // `position-absolute-in-inline-007b`, `-008b`).
            let (after_split, before_split) = self.split_inline_neighbours(parent);
            if !after_split {
                found.widows_orphans.push((lines[0].0, lines[orphans.min(n) - 1].1));
            }
            if !before_split && !(found.in_grid_item && (n <= widows || n - widows < orphans)) {
                found.widows_orphans.push((lines[n - widows.min(n)].0, lines[n - 1].1));
            }
            if orphans > 1 && n >= orphans {
                found.orphan_groups.push((lines, orphans));
            }
            // Also visit any fragmented OOF children whose containing block is inside this
            // multicol container (e.g. `position: relative` inline root with `position: absolute`
            // child: WPT css-break `out-of-flow-in-multicolumn-064`).
            if let Some(children) = node.layout_children.borrow().as_deref() {
                for &child_id in children {
                    if self.nodes[child_id].is_out_of_flow() {
                        self.collect_oof_break(child_id, found, trims);
                    }
                }
            }
            return;
        }
        let children = node.layout_children.borrow();
        let Some(children) = children.as_deref() else {
            return;
        };
        let (first_spanner, last_spanner) = if container_content_top.is_some() && found.container == Some(parent) {
            (
                children.iter().position(|&id| self.is_column_spanner_of(parent, id)),
                children.iter().rposition(|&id| self.is_column_spanner_of(parent, id)),
            )
        } else {
            (None, None)
        };
        // The previous in-flow block's border-box bottom and bottom margin.
        let mut previous: Option<(f32, f32)> = None;
        // pyro: the previous in-flow block has `break-after: avoid`; where a break avoided after it
        // would go instead: its top when it has no content to break between (an empty box,
        // breakable anywhere through its space, is kept whole then), else its bottom.
        let mut avoid_after = false;
        let mut next_parallel_break = false;
        let mut previous_unit_top: f32 = 0.0;
        let mut parallel_ends = Vec::new();
        if children.iter().any(|&id| {
            let layout = self.nodes[id].unrounded_layout();
            layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON
        }) {
            let mut end = f32::NEG_INFINITY;
            for &id in children.iter().rev() {
                parallel_ends.push(end);
                let sibling = &self.nodes[id];
                if !sibling.is_out_of_flow() && let Some(style) = sibling.primary_styles() && !style.get_box().display.is_none() {
                    let layout = sibling.unrounded_layout();
                    if is_spanner_style(&style) || (self.column_span_styles && self.carries_spanners(id) && self.has_column_spanners(id)) {
                        end = f32::NEG_INFINITY;
                    } else {
                        end = end.max(top + layout.location.y + layout.size.height);
                    }
                }
            }
            parallel_ends.reverse();
        }
        for (child_index, &child_id) in children.iter().enumerate() {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else {
                continue;
            };
            if style.get_box().display.is_none() {
                continue;
            }
            if child.is_out_of_flow() {
                self.collect_oof_break(child_id, found, trims);
                continue;
            }
            let layout = child.unrounded_layout();
            // pyro: breaks go by the flow: a relatively positioned box is fragmented where it would
            // be, then moved (Blink).
            let relative = match style.get_box().position {
                style::computed_values::position::T::Relative => {
                    super::inline::relative::relative_offset(&style, node.unrounded_layout().size, false).y
                }
                _ => 0.0,
            };
            let child_top = top + layout.location.y - relative;
            let child_bottom = child_top + layout.size.height;
            let parent_bottom = top + node.unrounded_layout().size.height;
            let parallel_tail = found.container != Some(parent)
                && layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON
                && parent_bottom > child_bottom + EPSILON;
            if parallel_tail {
                found.overflow_parents.push(FlowContinuation { owner: parent, resume: child_id, origin: top, consumed: child_bottom - top });
            }
            let prev_found_bottom = found.bottom;
            found.bottom = found.bottom.max(child_bottom);
            if container_content_top.is_some() {
                // The content's end: margin edges (the strip is a formatting context root).
                found.flow_end = found.flow_end.max(child_bottom + layout.margin.bottom.max(0.0));
            }
            if style.clone_float() == Float::None {
                if layout.margin.top < 0.0 && !is_spanner_style(&style) && let Some((bottom, _)) = previous && child_top < bottom - EPSILON {
                    found.overlapping_starts.push(FlowContinuation { owner: parent, resume: child_id, origin: top, consumed: bottom - top });
                }
                if std::mem::take(&mut next_parallel_break) {
                    found.overflow_breaks.push(FlowContinuation { owner: parent, resume: child_id, origin: top, consumed: previous.map_or(child_top, |(end, _)| end) - top });
                }
                // pyro: forced breaks between in-flow siblings (margins after them kept).
                let forces = |b: style::values::computed::BreakBetween| {
                    use style::values::computed::BreakBetween as B;
                    // (In columns: `page`, `left` and `right` force page breaks only, which print
                    // pagination takes; CSS Fragmentation 3 § 3.1.)
                    matches!(b, B::Column | B::Always)
                };
                // pyro: and its first descendants', which a box that the columns do not look into
                // (a nested multi-column container) takes as its own (CSS Fragmentation 3 § 3.1;
                // WPT css-multicol `spanner-fragmentation-009`).
                // (Not through layout containment: its forced breaks do not propagate, CSS Contain 2
                // § 3.3.)
                let contains_layout = style
                    .get_box()
                    .used_containment()
                    .contains(style::values::specified::box_::Contain::LAYOUT);
                // (A first child's `break-before` is its parent's, CSS Fragmentation 3 § 3.1, except
                // that it does not leave a box of layout containment: then none, CSS Contain 2
                // § 3.3; WPT css-contain `contain-layout-breaks-002`.)
                let first_in_contained = previous.is_none()
                    && node.primary_styles().is_some_and(|parent| {
                        parent
                            .get_box()
                            .used_containment()
                            .contains(style::values::specified::box_::Contain::LAYOUT)
                    });
                let parent_definite = found.definite_boxes.iter().any(|&(id, _, _)| id == parent)
                    || node.primary_styles().is_some_and(|ps| !ps.get_position().height.is_auto());
                if (forces(style.get_box().break_before) && !first_in_contained)
                    || (!fragmentable(child, &style)
                        && !fragmentable_flex_or_grid(child, &style)
                        && !contains_layout
                        && self.first_descendant_forces_break(child_id))
                {
                    let boundary = child_top - layout.margin.top.max(0.0);
                    if found.parallel && previous.is_some() {
                        found.forced_parallel_items.push((child_id, top, boundary, None));
                    } else if found.container != Some(parent)
                        && previous.is_some()
                        && ((parent_definite && boundary < parent_bottom - EPSILON)
                            || (boundary >= parent_bottom - EPSILON
                                && (found.fixed_columns || boundary < found.parallel_end)))
                    {
                        if parent_definite && boundary < parent_bottom - EPSILON {
                            found.forced_parallel_items.push((child_id, top, boundary, None));
                        } else {
                            found.overflow_breaks.push(FlowContinuation { owner: parent, resume: child_id, origin: top, consumed: previous.unwrap().0 - top });
                        }
                    } else {
                        found.forced.push(boundary);
                    }
                }
                // pyro: and its last descendants', which a box the columns do not look into takes
                // as its own (WPT css-multicol `spanner-fragmentation-011`).
                if forces(style.get_box().break_after)
                    || (!fragmentable(child, &style) && self.last_descendant_forces_break_after(child_id))
                {
                    let boundary = child_bottom + layout.margin.bottom.max(0.0);
                    if found.container != Some(parent) && boundary >= parent_bottom - EPSILON && (found.fixed_columns || boundary < found.parallel_end) {
                        next_parallel_break = true;
                        found.parallel_break_after = true;
                    } else {
                        if found.container == Some(parent) && child_index + 1 < children.len() && (boundary - top).abs() <= EPSILON {
                            found.forced_at_start = true;
                        }
                        found.forced_after.push(boundary);
                    }
                }
                // pyro: `break-before: avoid` (and the previous sibling's `break-after: avoid`)
                // keeps the break between them away where the columns can help it.
                let avoids = |b: style::values::computed::BreakBetween| {
                    use style::values::computed::BreakBetween as B;
                    matches!(b, B::Avoid | B::AvoidColumn)
                };
                let leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                    && !child.flags.is_inline_root();
                let child_avoids_before = avoids(style.get_box().break_before)
                    || (!contains_layout && self.first_descendant_avoids_break(child_id));
                if let Some((bottom, _)) = previous
                    && (child_avoids_before || avoid_after)
                {
                    let end = if leaf { child_bottom } else { self.first_unit_bottom(child_id, child_top) };
                    found.avoid_joins.push((
                        previous_unit_top.min(bottom.min(child_top) - 2.0 * EPSILON),
                        end.max(child_top + 2.0 * EPSILON),
                        child_top,
                    ));
                }
                avoid_after = avoids(style.get_box().break_after)
                    || (!contains_layout && self.last_descendant_avoids_break_after(child_id));
                previous_unit_top = if leaf { child_top } else { self.last_unit_top(child_id, child_top, child_bottom) };
                if let Some((bottom, margin)) = previous.filter(|&(b, _)| child_top >= b) {
                    // The collapsed margin, no more (clearance is no margin).
                    let collapsed_top = self.first_in_flow_collapsed_margin_top(child_id);
                    let margin = margin.max(layout.margin.top).max(collapsed_top).max(0.0);
                    let gap_start = (child_top - margin).max(bottom);
                    if child_top > gap_start + EPSILON {
                        if prev_found_bottom > gap_start + EPSILON {
                            found.parallel_margins.push((parent, child_index, gap_start, child_top));
                        } else {
                            found.gaps.push((gap_start, child_top));
                        }
                    }
                } else if previous.is_none() && layout.margin.top > 0.0 && container_content_top.is_some() {
                    // pyro: the first child's own top margin, which a break before it truncates too
                    // (a column with nothing but it before the break holds no content: `fill_range`).
                    // (The container's first child only: in a box further down, its top is a break
                    // between it and the box before, which is taken; a break before its first child
                    // would leave the box's top shown nowhere.)
                    found.gaps.push(((child_top - layout.margin.top).max(top), child_top));
                }
                previous = Some(match previous {
                    Some((bottom, _)) if bottom > child_bottom => (bottom, 0.0),
                    _ => (child_bottom, layout.margin.bottom),
                });
            } else {
                found.floats.push((child_top, child_bottom));
                // pyro: a float is not separated from its margins (Chromium does not truncate a
                // float's margins at a break; WPT css-multicol `multicol-fill-balance-037`,
                // css-break `float-013`, `float-014.tentative`, `float-015.tentative`).
                let m_top = layout.margin.top.max(0.0);
                let m_bot = layout.margin.bottom.max(0.0);
                if !fragmentable(child, &style) {
                    let margin_box = (child_top - m_top, child_bottom + m_bot);
                    if top + node.unrounded_layout().size.height > child_top + EPSILON
                        || children[child_index + 1..].iter().any(|&id| !self.nodes[id].is_out_of_flow())
                    {
                        found.parallel_floats.push((child_id, top, margin_box.0, margin_box.1, m_top, true));
                    }
                    found.strict.push(margin_box);
                    found.loose.push(margin_box);
                } else if avoids_column_break_inside(&style) {
                    if top + node.unrounded_layout().size.height > child_top + EPSILON
                        || children[child_index + 1..].iter().any(|&id| !self.nodes[id].is_out_of_flow())
                    {
                        found.parallel_floats.push((child_id, top, child_top - m_top, child_bottom + m_bot, m_top, true));
                    } else {
                        found.strict.push((child_top - m_top, child_bottom + m_bot));
                    }
                } else if child.flags.is_inline_root()
                    && child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                    && child.element_data().is_some_and(|e| {
                        e.inline_layout_data.as_deref().is_some_and(|t| {
                            t.layout.lines().filter(|l| !l.text_range().is_empty() || l.items().next().is_some()).count() <= 1
                        })
                    })
                    && found.container != Some(parent)
                    && top + node.unrounded_layout().size.height > child_top + EPSILON
                {
                    found.parallel_floats.push((child_id, top, child_top, child_bottom, m_top, false));
                } else {
                    let unit_end = self.first_unit_bottom(child_id, child_top);
                    if unit_end > child_top + EPSILON
                        && (found.parallel
                            || top + node.unrounded_layout().size.height > child_top + EPSILON
                            || children[child_index + 1..].iter().any(|&id| !self.nodes[id].is_out_of_flow()))
                    {
                        let first_whole = self.first_unit_is_held_whole(child_id);
                        found.parallel_floats.push((child_id, top, child_top - m_top, unit_end, m_top, first_whole));
                    }
                    if m_bot > EPSILON {
                        let leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                            && !child.flags.is_inline_root();
                        let unit_top = if leaf { child_top } else { self.last_unit_top(child_id, child_top, child_bottom) };
                        found.strict.push((unit_top, child_bottom + m_bot));
                    }
                }
            }
            let nested = is_multicol_style(&style);
            let mut cells = Vec::new();
            if found.nested_breakable && child.flags.is_table_root() && style.clone_float() == Float::None {
                self.multicol_cells(child_id, child_top, 0, &mut cells);
            }
            if nested && found.nested_breakable && style.clone_float() == Float::None && fragmentable_but_multicol(child, &style) {
                // (What overflows it is content of these columns too.)
                found.bottom = found.bottom.max(child_top + layout.scrollable_overflow_rect.bottom().abs());
                // pyro: fragmented by the columns (`Breaks::nested`): breakable through, unless
                // it avoids breaks inside.
                found.nested.push((child_id, child_top));
                if avoids_column_break_inside(&style) {
                    if !found.suppress_whole {
                        found.strict.push((child_top, child_bottom));
                    }
                }
                self.record_nested_multicol_head_tail(child_id, &style, layout, child_top, child_bottom, found);
                // pyro: what a column of it holds past its row's end (a line or a monolithic box
                // taller than the row, held whole) stays in the outer column the row is in, which
                // holds it whole too: the next outer column does not show it again (Chromium; WPT
                // css-multicol `nested-with-too-tall-line`, `multicol-nested-011`). (From its last
                // layout: the passes make it hold.)
                if let Some(columns) = child.column_fragments().filter(|c| c.nested.is_none()) {
                    // Record row gaps between consecutive non-spanner column rows so outer
                    // fragmentainer breaks suppress row gaps (CSSWG #11520).
                    let mut prev_row: Option<(f32, f32)> = None;
                    for fragment in &columns.fragments {
                        if fragment.spanner {
                            prev_row = None;
                            continue;
                        }
                        let row_top = fragment.top;
                        let row_bottom = fragment.top + fragment.height;
                        if let Some((pt, pb)) = prev_row {
                            if (row_top - pt).abs() <= 0.5 {
                                prev_row = Some((pt, pb.max(row_bottom)));
                            } else {
                                if row_top > pb + EPSILON {
                                    found.gaps.push((child_top + pb, child_top + row_top));
                                }
                                prev_row = Some((row_top, row_bottom));
                            }
                        } else {
                            prev_row = Some((row_top, row_bottom));
                        }
                    }
                }
                if let Some(columns) = child.column_fragments().filter(|c| c.nested.is_some()) {
                    // pyro: and no break goes through its lines or monolithic boxes where its
                    // columns show them (from its last layout): the outer columns break between
                    // its rows of lines and respect monolithic children even when balanced into a
                    // single column (Chromium; WPT css-multicol `multicol-nested-margin-004`,
                    // `-005`, `multicol-fill-balance-022`).
                    if !columns.fragments.is_empty() {
                        let mut inner = Found { container: Some(child_id), ..Found::default() };
                        let inner_top = layout.border.top + layout.padding.top;
                        crate::util::ensure_stack(|| self.collect_breaks(child_id, 0.0, &mut inner, Some(inner_top), (false, false)));
                        for &(a, b) in inner.loose.iter().take(4096) {
                            if let Some(fragment) = columns.fragment_at(a).filter(|f| !f.spanner) {
                                let range = (child_top + a + fragment.offset.y, child_top + b + fragment.offset.y);
                                if range.1 > range.0 + EPSILON {
                                    found.strict.push(range);
                                    found.loose.push(range);
                                }
                            }
                        }
                    }
                    for fragment in columns.fragments.iter().filter(|f| !f.spanner) {
                        let start = fragment.top - fragment.offset.y;
                        let end = if fragment.end.is_finite() { fragment.end } else { columns.strip_end };
                        let held = end - start;
                        if fragment.height >= 1.0 && held > fragment.height + 0.5 && held.is_finite() {
                            let range = (child_top + fragment.top, child_top + fragment.top + held);
                            found.bottom = found.bottom.max(range.1);
                            found.strict.push(range);
                            found.loose.push(range);
                            found.whole.push(range);
                        }
                    }
                }
            } else if !cells.is_empty() {
                // pyro: a table with multi-column cells is fragmented with them (Chromium
                // fragments tables): breakable through, unless it avoids breaks inside.
                found.nested.append(&mut cells);
                if avoids_column_break_inside(&style) {
                    if !found.suppress_whole {
                        found.strict.push((child_top, child_bottom));
                    }
                }
                self.record_nested_multicol_head_tail(child_id, &style, layout, child_top, child_bottom, found);
            } else if fragmentable(child, &style) && !self.is_rendered_legend(parent, child_id) {
                if layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON {
                    found.overflow_continuations.insert(child_id, child_top + layout.scrollable_overflow_rect.bottom());
                }
                let is_parallel_float = style.clone_float() != Float::None
                    && avoids_column_break_inside(&style)
                    && found.container != Some(parent)
                    && top + node.unrounded_layout().size.height > child_top + EPSILON;
                if !is_parallel_float {
                    self.record_fragmentable_decorations(child_id, &style, layout, child_top, child_bottom, found);
                    if found.in_oof
                        && avoids_column_break_inside(&style)
                        && found.constrained_end.is_some_and(|anc| child_top >= anc - EPSILON)
                    {
                        found.parallel_items.push((child_id, top, child_top, child_bottom, false));
                    }
                }
                // pyro: not into a column spanner: it is a row of its own, and what overflows it
                // is no content of the columns after it (WPT css-multicol
                // `spanner-fragmentation-005`).
                if !found.container.is_some_and(|container| self.is_column_spanner_of(container, child_id)) {
                    let clips_y = style.get_box().overflow_y == Overflow::Clip;
                    if clips_y
                        && (!style.get_position().height.is_auto()
                            || !matches!(style.get_position().max_height, style::values::computed::MaxSize::None))
                    {
                        found.definite_boxes.push((child_id, child_top, child_bottom));
                    }
                    let clip_mark = clips_y.then(|| (
                        found.bottom,
                        found.strict.len(),
                        found.widows_orphans.len(),
                        found.loose.len(),
                        found.whole.len(),
                        found.gaps.len(),
                        found.forced.len(),
                        found.forced_after.len(),
                    ));
                    let previous_parallel = found.parallel;
                    let previous_parallel_tail = found.parallel_tail;
                    let previous_end = found.parallel_end;
                    let previous_constrained = found.constrained_end;
                    let previous_after = std::mem::take(&mut found.parallel_break_after);
                    let has_following_parallel = parallel_ends.get(child_index).is_some_and(|&end| end > child_bottom + EPSILON);
                    found.parallel_end = found.parallel_end.max(parallel_ends.get(child_index).copied().unwrap_or(f32::NEG_INFINITY));
                    let zero_height_overflow = layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON
                        && found.fixed_columns
                        && layout.size.height <= EPSILON;
                    found.parallel |= has_following_parallel && zero_height_overflow;
                    found.parallel_tail |= parallel_tail && zero_height_overflow;
                    if style.clone_float() != Float::None && child_top >= found.parallel_end - EPSILON {
                        found.parallel = false;
                        found.parallel_tail = false;
                    }
                    if layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON && layout.size.height > EPSILON {
                        found.constrained_end = Some(found.constrained_end.map_or(child_bottom, |e| e.min(child_bottom)));
                    } else if found.parallel && style.clone_float() != Float::None {
                        found.constrained_end = None;
                    }
                    let child_trims = (
                        trims.0 && first_spanner.is_none_or(|s| child_index < s),
                        trims.1 && last_spanner.is_none_or(|s| child_index > s),
                    );
                    crate::util::ensure_stack(|| self.collect_breaks(child_id, child_top, found, None, child_trims));
                    if found.parallel_break_after {
                        if parallel_ends.get(child_index).is_some_and(|&end| end > child_bottom + EPSILON) {
                            next_parallel_break = true;
                            found.parallel_break_after = false;
                        } else if found.container == Some(parent) {
                            found.forced_after.push(child_bottom + layout.margin.bottom.max(0.0));
                            found.parallel_break_after = false;
                        }
                    }
                    found.parallel_break_after |= previous_after;
                    found.parallel = previous_parallel;
                    found.parallel_tail = previous_parallel_tail;
                    found.parallel_end = previous_end;
                    found.constrained_end = previous_constrained;
                    if let Some((prev_bottom, s0, wo0, l0, w0, g0, f0, fa0)) = clip_mark {
                        Self::clamp_clipped_breaks(found, child_bottom, prev_bottom, s0, wo0, l0, w0, g0, f0, fa0);
                    }
                }
            } else if fragmentable_flex_or_grid(child, &style) {
                let is_parallel_float = style.clone_float() != Float::None
                    && avoids_column_break_inside(&style)
                    && found.container != Some(parent)
                    && top + node.unrounded_layout().size.height > child_top + EPSILON;
                if !is_parallel_float {
                    self.record_fragmentable_decorations(child_id, &style, layout, child_top, child_bottom, found);
                    if found.in_oof
                        && avoids_column_break_inside(&style)
                        && found.constrained_end.is_some_and(|anc| child_top >= anc - EPSILON)
                    {
                        found.parallel_items.push((child_id, top, child_top, child_bottom, false));
                    }
                }
                let clips_y = style.get_box().overflow_y == Overflow::Clip;
                let clip_mark = clips_y.then(|| (
                    found.bottom,
                    found.strict.len(),
                    found.widows_orphans.len(),
                    found.loose.len(),
                    found.whole.len(),
                    found.gaps.len(),
                    found.forced.len(),
                    found.forced_after.len(),
                ));
                let previous_constrained = found.constrained_end;
                if found.fixed_columns && layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON && layout.size.height > EPSILON {
                    found.constrained_end = Some(found.constrained_end.map_or(child_bottom, |e| e.min(child_bottom)));
                }
                if style.clone_display().inside() == DisplayInside::Flex {
                    crate::util::ensure_stack(|| self.collect_flex_breaks(child_id, child_top, child_bottom, &style, layout, found, trims));
                } else {
                    crate::util::ensure_stack(|| self.collect_grid_breaks(child_id, child_top, child_bottom, &style, layout, found, trims));
                }
                found.constrained_end = previous_constrained;
                if let Some((prev_bottom, s0, wo0, l0, w0, g0, f0, fa0)) = clip_mark {
                    Self::clamp_clipped_breaks(found, child_bottom, prev_bottom, s0, wo0, l0, w0, g0, f0, fa0);
                }
            } else if child.flags.is_table_root() && !avoids_column_break_inside(&style) {
                self.collect_table_breaks(child_id, child_top, child_bottom, &style, layout, found, trims);
            } else {
                let handled_parallel = found.fixed_columns
                    && found.parallel_items.iter().any(|&(pid, _, _, _, _)| pid == child_id);
                if handled_parallel {
                    if found.suppress_whole {
                        if held_whole(child, &style) {
                            found.parallel_monolithic_overflows.push((child_id, child_top, child_bottom));
                        }
                    } else {
                        found.deferred_whole.push((child_id, child_top, child_bottom, held_whole(child, &style)));
                    }
                }
                if !found.parallel && !found.in_parallel_flex_row && !handled_parallel {
                    if !found.suppress_whole {
                        found.strict.push((child_top, child_bottom));
                    }
                    found.loose.push((child_top, child_bottom));
                    if (self.is_rendered_legend(parent, child_id)
                        && child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                        && !child.flags.is_inline_root())
                        || held_whole(child, &style)
                    {
                        if found.suppress_whole {
                            found.parallel_monolithic_overflows.push((child_id, child_top, child_bottom));
                        } else {
                            found.whole.push((child_top, child_bottom));
                            if let Some(anc_end) = found.constrained_end
                                && child_top < anc_end - EPSILON
                                && child_bottom > anc_end + EPSILON
                            {
                                found.constrained_whole.push((child_top, child_bottom, anc_end));
                            }
                        }
                    } else if !found.suppress_whole
                        && let Some(anc_end) = found.constrained_end
                        && child_top < anc_end - EPSILON
                        && child_bottom > anc_end + EPSILON
                    {
                        found.constrained_whole.push((child_top, child_bottom, anc_end));
                    }
                } else if !found.suppress_whole
                    && held_whole(child, &style)
                    && let Some(anc_end) = found.constrained_end
                    && child_bottom > anc_end + EPSILON
                {
                    found.constrained_whole.push((child_top, child_bottom, anc_end));
                }
                if nested {
                    found.nested.push((child_id, child_top));
                }
            }
        }
        // pyro: an out-of-flow box inside a nested multi-column container whose containing block
        // is an outer box inside this container (`found.container`) was skipped when the nested
        // container's own breaks were collected: include it from its containing block's hoisted list.
        let hoisted = node.hoisted_children.borrow();
        if !hoisted.is_empty() && found.container.is_some_and(|c| c != parent) {
            for &hid in hoisted.iter() {
                if !self.nodes[hid].is_out_of_flow() {
                    continue;
                }
                let mut via_nested_mc = false;
                let mut cur = self.nodes[hid].layout_parent.get();
                while let Some(a) = cur {
                    if a == parent {
                        break;
                    }
                    if is_multicol_node(&self.nodes[a]) {
                        via_nested_mc = true;
                        break;
                    }
                    cur = self.nodes[a].layout_parent.get();
                }
                if via_nested_mc {
                    self.collect_oof_break(hid, found, trims);
                }
            }
        }
        drop(hoisted);
        // pyro: CSS Break 3 § 5.2 — a trailing child's bottom margin contained by an auto-height
        // non-collapsing block container (e.g. `flow-root`, `fieldset`) is truncated when an
        // unforced break falls within it (WPT css-break `trailing-child-margin-000`, `-002`).
        if !found.parallel
            && let Some((last_bottom, last_margin)) = previous
            && last_margin > EPSILON
            && node.primary_styles().is_some_and(|s| {
                s.get_position().height == style::values::computed::Size::Auto
                    && s.get_position().min_height.is_auto()
            })
        {
            if found.container == Some(parent) {
                if (found.bottom - last_bottom).abs() <= EPSILON
                    && found.flow_end > last_bottom + EPSILON
                    && (found.flow_end - (last_bottom + last_margin)).abs() <= 0.5
                {
                    found.gaps.push((last_bottom, found.flow_end));
                }
            } else {
                let parent_layout = node.unrounded_layout();
                let content_bottom = top + parent_layout.size.height - parent_layout.border.bottom - parent_layout.padding.bottom;
                let gap_end = (last_bottom + last_margin).min(content_bottom);
                if gap_end > last_bottom + EPSILON
                    && (content_bottom - gap_end).abs() <= 0.5
                    && parent_layout.border.bottom + parent_layout.padding.bottom <= EPSILON
                    && parent_layout.scrollable_overflow_rect.bottom() <= parent_layout.size.height + EPSILON
                {
                    found.gaps.push((last_bottom, content_bottom));
                }
            }
        }
    }

    /// pyro: collects breaks for a fragmented out-of-flow box whose containing block is strictly
    /// inside `found.container` (including inline-root CBs and ancestor CBs such as a transformed
    /// block containing a `position: fixed` descendant; WPT `out-of-flow-in-multicolumn-064`, `-065`).
    fn collect_oof_break(&self, child_id: crate::NodeId, found: &mut Found, trims: (bool, bool)) {
        let Some(container) = found.container else {
            return;
        };
        let child = &self.nodes[child_id];
        let Some(cb) = child.containing_block() else {
            return;
        };
        let mut cb_top = 0.0f32;
        let mut inside = false;
        let mut chain: Vec<(crate::NodeId, f32)> = Vec::new();
        if cb == container {
            if self.split_inline_holding(container, child_id, child.taffy_position()).is_some() {
                inside = true;
            } else {
                return;
            }
        } else {
            // Walk from `cb` up to `container` to verify `cb` is inside `container` and compute its
            // strip block-start offset (following `containing_block` for nested OOF CBs).
            let wm = self.nodes[container].layout_data().writing_mode;
            let mut cur = cb;
            for _ in 0..64 {
                let n = &self.nodes[cur];
                let parent = if n.is_out_of_flow() { n.containing_block() } else { n.layout_parent.get() };
                let n_rel = if n.is_out_of_flow() {
                    parent.map_or(0.0, |ncb| crate::Node::split_inline_cb_relative_y(&self.nodes, ncb, cur, n.taffy_position(), wm))
                } else {
                    crate::Node::node_relative_y(&self.nodes, cur, parent, wm)
                };
                let dy = n.unrounded_layout().location.y - n_rel;
                chain.push((cur, cb_top));
                cb_top += dy;
                match parent {
                    Some(p) if p == container => {
                        inside = true;
                        break;
                    }
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
        if !inside {
            return;
        }
        let Some(style) = child.primary_styles() else {
            return;
        };
        let is_frag = fragmentable(child, &style);
        if !is_frag && found.fixed_columns {
            return;
        }
        let mut clip_end = f32::INFINITY;
        for &(anc_id, below_offset) in &chain {
            let anc = &self.nodes[anc_id];
            if anc.primary_styles().is_some_and(|s| {
                let b = s.get_box();
                !matches!(b.overflow_y, style::values::computed::Overflow::Visible)
                    || b.used_containment().contains(style::values::specified::box_::Contain::PAINT)
            }) {
                let anc_top = cb_top - below_offset - anc.unrounded_layout().location.y;
                clip_end = clip_end.min(anc_top + anc.unrounded_layout().size.height);
            }
        }
        let wm = self.nodes[container].layout_data().writing_mode;
        let rel = crate::Node::split_inline_cb_relative_y(&self.nodes, cb, child_id, child.taffy_position(), wm);
        let layout = child.unrounded_layout();
        let child_top = cb_top + layout.location.y - rel;
        let child_bottom = (child_top + layout.size.height).min(clip_end);
        let overflow_bottom = (child_top + layout.scrollable_overflow_rect.bottom().abs()).min(clip_end);
        let oof_max = child_bottom.max(overflow_bottom);
        found.oof_bottom = found.oof_bottom.max(oof_max);
        if !found.nested_in_multicol {
            found.bottom = found.bottom.max(oof_max);
        }
        if is_frag {
            let previous_bottom = found.bottom;
            let previous_in_oof = found.in_oof;
            let previous_constrained = found.constrained_end;
            if found.fixed_columns || cb != container {
                found.in_oof = true;
            }
            if layout.scrollable_overflow_rect.bottom() > layout.size.height + EPSILON && layout.size.height > EPSILON {
                found.constrained_end = Some(found.constrained_end.map_or(child_bottom, |e| e.min(child_bottom)));
            }
            let strict_len = found.strict.len();
            let loose_len = found.loose.len();
            let whole_len = found.whole.len();
            crate::util::ensure_stack(|| self.collect_breaks(child_id, child_top, found, None, trims));
            if cb != container {
                let clamp_above_cb = |ranges: &mut Vec<(f32, f32)>, from: usize| {
                    let mut out = from;
                    for i in from..ranges.len() {
                        let (mut a, b) = ranges[i];
                        if a < cb_top {
                            a = cb_top;
                        }
                        if b > a + EPSILON {
                            ranges[out] = (a, b);
                            out += 1;
                        }
                    }
                    ranges.truncate(out);
                };
                clamp_above_cb(&mut found.strict, strict_len);
                clamp_above_cb(&mut found.loose, loose_len);
                clamp_above_cb(&mut found.whole, whole_len);
            }
            found.oof_bottom = found.oof_bottom.max(found.bottom.min(clip_end));
            if found.nested_in_multicol {
                found.bottom = previous_bottom;
            }
            found.in_oof = previous_in_oof;
            found.constrained_end = previous_constrained;
        } else {
            let keep_top = if cb != container { child_top.max(cb_top) } else { child_top };
            if child_bottom > keep_top + EPSILON {
                found.strict.push((keep_top, child_bottom));
                found.loose.push((keep_top, child_bottom));
            }
        }
    }

    /// pyro: extends a multi-column container's overflow column fragments when out-of-flow boxes
    /// claimed from split-inline children after `compute_multicol_layout` extend past the last
    /// column (`085`, `087`, `090`).
    pub(crate) fn extend_multicol_for_split_inline_oofs(&mut self, dom_id: crate::NodeId) {
        let hoisted = self.nodes[dom_id].hoisted_children.borrow().clone();
        if hoisted.is_empty() {
            return;
        }
        let mut found = Found { container: Some(dom_id), ..Default::default() };
        for cid in hoisted {
            let pos = self.nodes[cid].taffy_position();
            if super::inline::split_inline_holding_in(&self.nodes, dom_id, cid, pos).is_some() {
                self.collect_oof_break(cid, &mut found, (false, false));
            }
        }
        let oof_bottom = found.oof_bottom;
        if oof_bottom <= EPSILON {
            return;
        }
        let layout = *self.nodes[dom_id].unrounded_layout();
        let pb_left = layout.border.left + layout.padding.left;
        let content_top = layout.border.top + layout.padding.top;
        let content_width = (layout.size.width - pb_left - layout.border.right - layout.padding.right).max(0.0);
        let content_height = (layout.size.height - content_top - layout.border.bottom - layout.padding.bottom).max(0.0);
        let (gap, rtl) = {
            let Some(style) = self.nodes[dom_id].primary_styles() else { return };
            let mc = Multicol::of(&style);
            (mc.gap(Some(content_width)), mc.rtl)
        };
        let Some(columns) = self.nodes[dom_id].element_data_mut().and_then(|e| e.layout_data.as_deref_mut()).and_then(|d| d.columns.as_deref_mut()) else { return };
        if columns.nested.is_some() || columns.fragments.is_empty() {
            return;
        }
        let last_idx = columns.fragments.len() - 1;
        let last = columns.fragments[last_idx];
        if last.spanner {
            return;
        }
        let row_h = if last.height >= 1.0 { last.height } else { content_height };
        if row_h < 1.0 {
            return;
        }
        let first_start = last.start.max(content_top);
        let cur_cap = first_start + row_h;
        columns.strip_end = columns.strip_end.max(oof_bottom);
        if oof_bottom <= cur_cap + EPSILON {
            return;
        }
        let step = if last_idx >= 1 && !columns.fragments[last_idx - 1].spanner && (last.top - columns.fragments[last_idx - 1].top).abs() < 0.5 {
            (last.x - columns.fragments[last_idx - 1].x).abs()
        } else {
            last.width + gap
        };
        columns.fragments[last_idx].height = row_h;
        columns.fragments[last_idx].end = cur_cap;
        columns.fragments[last_idx].strip_end = cur_cap;
        let mut start = cur_cap;
        let mut n = 1usize;
        while start < oof_bottom - EPSILON && columns.fragments.len() < MAX_FRAGMENTS {
            let x = if rtl { last.x - step * n as f32 } else { last.x + step * n as f32 };
            let next = start + row_h;
            let is_last = next >= oof_bottom - EPSILON || columns.fragments.len() + 1 >= MAX_FRAGMENTS;
            columns.fragments.push(ColumnFragment {
                start,
                end: if is_last { f32::INFINITY } else { next },
                strip_end: if is_last { f32::INFINITY } else { next },
                x,
                width: last.width,
                top: last.top,
                height: if is_last { (oof_bottom - start).max(0.0).min(row_h) } else { row_h },
                offset: Point { x: x - pb_left, y: last.top - start },
                spanner: false,
                extended: 0.0,
                exact_x: x,
                block_rounding_error: 0.0,
            });
            start = next;
            n += 1;
        }
    }

    /// pyro: maximum positive `margin-top` of `id` and its leading in-flow non-BFC descendants
    /// that can collapse with `id`'s own top margin (CSS 2 § 8.3.1).
    fn first_in_flow_collapsed_margin_top(&self, id: crate::NodeId) -> f32 {
        let mut cur = id;
        let mut max_m = 0.0f32;
        for _ in 0..16 {
            let node = &self.nodes[cur];
            let layout = node.unrounded_layout();
            max_m = max_m.max(layout.margin.top.max(0.0));
            if layout.border.top > EPSILON || layout.padding.top > EPSILON || node.flags.is_inline_root() {
                break;
            }
            if let Some(style) = node.primary_styles() {
                let d = style.clone_display();
                let b = style.get_box();
                let is_bfc = d.inside() != DisplayInside::Flow
                    || b.overflow_x != Overflow::Visible
                    || b.overflow_y != Overflow::Visible
                    || b.used_containment().contains(style::values::specified::box_::Contain::LAYOUT)
                    || style.clone_float() != Float::None;
                if is_bfc {
                    break;
                }
            }
            let first = node
                .layout_children
                .borrow()
                .as_deref()
                .and_then(|children| {
                    children.iter().copied().find(|&c| {
                        let n = &self.nodes[c];
                        !n.is_out_of_flow()
                            && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none() && s.clone_float() == Float::None)
                    })
                });
            let Some(first) = first else {
                break;
            };
            if self.nodes[first].unrounded_layout().location.y.abs() > EPSILON {
                break;
            }
            cur = first;
        }
        max_m
    }

    /// pyro: records `break-inside: avoid`, block-start/end border+padding unbreakable ranges,
    /// and `box-decoration-break: clone` insets for any fragmentable container (block, flex, grid).
    fn record_fragmentable_decorations(
        &self,
        node_id: crate::NodeId,
        style: &ComputedValues,
        layout: &taffy::Layout,
        child_top: f32,
        child_bottom: f32,
        found: &mut Found,
    ) {
        let handled_parallel = found.fixed_columns
            && found.parallel_items.iter().any(|&(pid, _, _, _, _)| pid == node_id);
        if avoids_column_break_inside(style)
            && !(found.in_parallel_table_cell || (found.parallel && found.fixed_columns) || handled_parallel)
            && !(found.in_oof && found.constrained_end.is_some_and(|anc| child_top >= anc - EPSILON))
        {
            found.strict.push((child_top, child_bottom));
        } else if avoids_column_break_inside(style) && handled_parallel {
            found.deferred_whole.push((node_id, child_top, child_bottom, false));
        }
        // pyro: no break goes through a box's block-start border and padding: a column
        // holds them whole, as Chromium does (WPT css-contain `contain-size-breaks-001`).
        // A grid container's block-start padding can itself fragment across fragmentainers
        // (WPT css-gaps `grid-gap-decorations-fragmentation-041`).
        let head_extent = if style.clone_display().inside() == DisplayInside::Grid {
            layout.border.top
        } else {
            layout.border.top + layout.padding.top
        };
        let head_end = child_top + head_extent;
        let has_float_before_inflow = if head_extent > EPSILON {
            let node = &self.nodes[node_id];
            let has_float_at_head = node.layout_children.borrow().as_deref().is_some_and(|kids| {
                kids.iter().any(|&cid| {
                    let c = &self.nodes[cid];
                    !c.is_out_of_flow()
                        && c.primary_styles().is_some_and(|s| s.clone_float() != Float::None)
                        && child_top + c.unrounded_layout().location.y <= head_end + EPSILON
                })
            });
            let has_inflow_at_head = if node.flags.is_inline_root() {
                node.element_data()
                    .and_then(|e| e.inline_layout_data.as_deref())
                    .and_then(|t| {
                        let content_top = layout.padding.top + layout.border.top;
                        let origin = child_top + content_top + t.block_offset;
                        let scale = t.layout.scale();
                        t.layout
                            .lines()
                            .filter(|line| !line.text_range().is_empty() || line.items().next().is_some())
                            .map(|line| origin + line.metrics().block_min_coord / scale)
                            .next()
                    })
                    .is_some_and(|line_top| line_top <= head_end + EPSILON)
            } else {
                node.layout_children.borrow().as_deref().is_some_and(|kids| {
                    kids.iter().any(|&cid| {
                        let c = &self.nodes[cid];
                        !c.is_out_of_flow()
                            && c.primary_styles().is_some_and(|s| s.clone_float() == Float::None && !s.get_box().display.is_none())
                            && child_top + c.unrounded_layout().location.y <= head_end + EPSILON
                    })
                })
            };
            has_float_at_head && !has_inflow_at_head
        } else {
            false
        };
        let editable_line = (!has_float_before_inflow
            && self.nodes[node_id].layout_children.borrow().as_deref().is_none_or(|kids| {
                kids.iter().all(|&cid| self.nodes[cid].is_out_of_flow())
            }))
            .then(|| self.editable_empty_line_height(node_id, None))
            .flatten()
            .map(|filled| {
                let edges = layout.border.top + layout.padding.top + layout.border.bottom + layout.padding.bottom;
                (filled - edges).max(0.0)
            })
            .filter(|&line| line > EPSILON);
        let head = (child_top, if has_float_before_inflow { head_end } else { head_end + 2.0 * EPSILON });
        if head.1 > head.0 + EPSILON {
            found.strict.push(head);
            found.loose.push(head);
            found.whole.push(head);
        }
        if let Some(line) = editable_line {
            let line_range = (head_end, head_end + line);
            found.strict.push(line_range);
            found.loose.push(line_range);
            found.whole.push(line_range);
        }
        // pyro: likewise its block-end border and padding, with the content before them.
        let tail_start = if editable_line.is_some() {
            child_bottom - layout.border.bottom - layout.padding.bottom
        } else {
            child_bottom - layout.border.bottom - layout.padding.bottom - 2.0 * EPSILON
        };
        let tail = (tail_start, child_bottom);
        if tail.1 > tail.0 + EPSILON {
            found.strict.push(tail);
            found.loose.push(tail);
            found.whole.push(tail);
        }
        // pyro: a box of `box-decoration-break: clone` repeats its borders and padding in
        // each fragment. Skip only when overflow comes solely from out-of-flow descendants
        // with no in-flow children (WPT `box-decoration-break-clone-005.tentative`).
        let has_in_flow_child = self.nodes[node_id].layout_children.borrow().as_deref().is_some_and(|kids| {
            kids.iter().any(|&cid| !self.nodes[cid].is_out_of_flow())
        });
        let holds_content = layout.scrollable_overflow_rect.bottom() <= layout.size.height + EPSILON || has_in_flow_child;
        if style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone && holds_content {
            let css_border_top = if style.get_border().border_top_style.none_or_hidden() {
                0.0
            } else {
                style.get_border().border_top_width.0.to_f32_px()
            };
            let top_inset = css_border_top.min(layout.border.top) + layout.padding.top;
            let bottom_inset = layout.border.bottom + layout.padding.bottom;
            let content = (layout.size.height - top_inset - bottom_inset).max(0.0);
            let step = content.min(1.0);
            for range in [(child_top, child_top + top_inset + step), (child_bottom - bottom_inset - step, child_bottom)] {
                if range.1 > range.0 + EPSILON {
                    found.strict.push(range);
                    found.loose.push(range);
                    found.whole.push(range);
                }
            }
            let border_box = style.get_position().box_sizing == style::computed_values::box_sizing::T::BorderBox;
            if (top_inset > EPSILON || bottom_inset > EPSILON) && !border_box {
                found.clones.push((child_top, child_bottom, top_inset, bottom_inset));
            }
        }
    }

    /// pyro: a nested multi-column container's block-start and block-end borders/padding stay
    /// attached to its adjacent content (WPT css-multicol `multicol-fill-balance-022`), without
    /// duplicating `found.clones` which nested containers manage in `nested_ctx`.
    fn record_nested_multicol_head_tail(
        &self,
        _node_id: crate::NodeId,
        _style: &ComputedValues,
        layout: &taffy::Layout,
        child_top: f32,
        child_bottom: f32,
        found: &mut Found,
    ) {
        let head_extent = layout.border.top + layout.padding.top;
        if head_extent > EPSILON {
            let head = (child_top, child_top + head_extent + 2.0 * EPSILON);
            found.strict.push(head);
            found.loose.push(head);
            found.whole.push(head);
        }
        let tail_extent = layout.border.bottom + layout.padding.bottom;
        if tail_extent > EPSILON {
            let tail = (child_bottom - tail_extent - 2.0 * EPSILON, child_bottom);
            found.strict.push(tail);
            found.loose.push(tail);
            found.whole.push(tail);
        }
    }

    /// pyro: clamps breaks collected inside an `overflow-y: clip` box to `clip_bottom` so
    /// clipped overflow does not generate additional fragmentainers (CSS Overflow 3 / CSS Break 3).
    #[allow(clippy::too_many_arguments)]
    fn clamp_clipped_breaks(
        found: &mut Found,
        clip_bottom: f32,
        prev_bottom: f32,
        s0: usize,
        wo0: usize,
        l0: usize,
        w0: usize,
        g0: usize,
        f0: usize,
        fa0: usize,
    ) {
        found.bottom = prev_bottom.max(found.bottom.min(clip_bottom));
        let clamp_ranges = |vec: &mut Vec<(f32, f32)>, from: usize| {
            let mut i = from;
            while i < vec.len() {
                if vec[i].0 >= clip_bottom - EPSILON {
                    vec.swap_remove(i);
                } else {
                    vec[i].1 = vec[i].1.min(clip_bottom);
                    if vec[i].1 <= vec[i].0 + EPSILON {
                        vec.swap_remove(i);
                    } else {
                        i += 1;
                    }
                }
            }
        };
        clamp_ranges(&mut found.strict, s0);
        clamp_ranges(&mut found.widows_orphans, wo0);
        clamp_ranges(&mut found.loose, l0);
        clamp_ranges(&mut found.whole, w0);
        clamp_ranges(&mut found.gaps, g0);
        let clamp_forced = |vec: &mut Vec<f32>, from: usize| {
            let mut i = from;
            while i < vec.len() {
                if vec[i] > clip_bottom + EPSILON {
                    vec.swap_remove(i);
                } else {
                    i += 1;
                }
            }
        };
        clamp_forced(&mut found.forced, f0);
        clamp_forced(&mut found.forced_after, fa0);
    }

    /// pyro: recursively collects breaks for a single flex or grid item `item_id` whose
    /// border box starts at strip position `item_top`.
    fn collect_item_breaks(
        &self,
        item_id: crate::NodeId,
        item_top: f32,
        item_bottom: f32,
        item_style: &ComputedValues,
        item_layout: &taffy::Layout,
        found: &mut Found,
        trims: (bool, bool),
    ) {
        let item = &self.nodes[item_id];
        let nested = is_multicol_style(item_style);
        if nested && found.nested_breakable && fragmentable_but_multicol(item, item_style) {
            found.bottom = found.bottom.max(item_top + item_layout.scrollable_overflow_rect.bottom().abs());
            found.nested.push((item_id, item_top));
            if avoids_column_break_inside(item_style) {
                found.strict.push((item_top, item_bottom));
            }
        } else if fragmentable(item, item_style) {
            if (!found.in_grid_item && !found.parallel_lanes || item_style.get_box().overflow_y == Overflow::Clip)
                && !item_style.get_position().height.is_auto()
                && !matches!(item_style.get_position().flex_basis, style::values::generics::flex::FlexBasis::Content)
            {
                found.definite_boxes.push((item_id, item_top, item_bottom));
            }
            self.record_fragmentable_decorations(item_id, item_style, item_layout, item_top, item_bottom, found);
            if found.in_oof
                && avoids_column_break_inside(item_style)
                && found.constrained_end.is_some_and(|anc| item_top >= anc - EPSILON)
            {
                found.parallel_items.push((item_id, item_top - item_layout.location.y, item_top, item_bottom, false));
            }
            let clips_y = item_style.get_box().overflow_y == Overflow::Clip;
            let clip_mark = clips_y.then(|| (
                found.bottom,
                found.strict.len(),
                found.widows_orphans.len(),
                found.loose.len(),
                found.whole.len(),
                found.gaps.len(),
                found.forced.len(),
                found.forced_after.len(),
            ));
            let previous_constrained = found.constrained_end;
            if item_layout.scrollable_overflow_rect.bottom() > item_layout.size.height + EPSILON && item_layout.size.height > EPSILON {
                found.constrained_end = Some(found.constrained_end.map_or(item_bottom, |e| e.min(item_bottom)));
            }
            crate::util::ensure_stack(|| self.collect_breaks(item_id, item_top, found, None, trims));
            found.constrained_end = previous_constrained;
            if let Some((prev_bottom, s0, wo0, l0, w0, g0, f0, fa0)) = clip_mark {
                Self::clamp_clipped_breaks(found, item_bottom, prev_bottom, s0, wo0, l0, w0, g0, f0, fa0);
            }
        } else if fragmentable_flex_or_grid(item, item_style) {
            if (!found.in_grid_item && !found.parallel_lanes || item_style.get_box().overflow_y == Overflow::Clip)
                && !item_style.get_position().height.is_auto()
                && !matches!(item_style.get_position().flex_basis, style::values::generics::flex::FlexBasis::Content)
            {
                found.definite_boxes.push((item_id, item_top, item_bottom));
            }
            self.record_fragmentable_decorations(item_id, item_style, item_layout, item_top, item_bottom, found);
            let clips_y = item_style.get_box().overflow_y == Overflow::Clip;
            let clip_mark = clips_y.then(|| (
                found.bottom,
                found.strict.len(),
                found.widows_orphans.len(),
                found.loose.len(),
                found.whole.len(),
                found.gaps.len(),
                found.forced.len(),
                found.forced_after.len(),
            ));
            let previous_constrained = found.constrained_end;
            if item_layout.scrollable_overflow_rect.bottom() > item_layout.size.height + EPSILON && item_layout.size.height > EPSILON {
                found.constrained_end = Some(found.constrained_end.map_or(item_bottom, |e| e.min(item_bottom)));
            }
            if item_style.clone_display().inside() == DisplayInside::Flex {
                crate::util::ensure_stack(|| self.collect_flex_breaks(item_id, item_top, item_bottom, item_style, item_layout, found, trims));
            } else {
                crate::util::ensure_stack(|| self.collect_grid_breaks(item_id, item_top, item_bottom, item_style, item_layout, found, trims));
            }
            found.constrained_end = previous_constrained;
            if let Some((prev_bottom, s0, wo0, l0, w0, g0, f0, fa0)) = clip_mark {
                Self::clamp_clipped_breaks(found, item_bottom, prev_bottom, s0, wo0, l0, w0, g0, f0, fa0);
            }
        } else if item.flags.is_table_root() && !avoids_column_break_inside(item_style) {
            self.collect_table_breaks(item_id, item_top, item_bottom, item_style, item_layout, found, trims);
        } else {
            let handled_parallel = found.fixed_columns
                && found.parallel_items.iter().any(|&(pid, _, _, _, _)| pid == item_id);
            if handled_parallel {
                if found.suppress_whole {
                    if held_whole(item, item_style) {
                        found.parallel_monolithic_overflows.push((item_id, item_top, item_bottom));
                    }
                } else {
                    found.deferred_whole.push((item_id, item_top, item_bottom, held_whole(item, item_style)));
                }
            }
            let overflowing_parallel_mono = found.in_parallel_breaking_flex_row
                && held_whole(item, item_style)
                && !avoids_column_break_inside(item_style)
                && found.fragmentainer_height.is_some_and(|h| h > EPSILON && item_bottom - item_top > h + EPSILON);
            if (!found.parallel || held_whole(item, item_style)) && !handled_parallel {
                found.strict.push((item_top, item_bottom));
                found.loose.push((item_top, item_bottom));
            }
            if held_whole(item, item_style) && !overflowing_parallel_mono && !handled_parallel {
                if found.suppress_whole {
                    if !found.parallel {
                        found.parallel_monolithic_overflows.push((item_id, item_top, item_bottom));
                    }
                } else {
                    found.whole.push((item_top, item_bottom));
                    if let Some(anc_end) = found.constrained_end
                        && item_top < anc_end - EPSILON
                        && item_bottom > anc_end + EPSILON
                    {
                        found.constrained_whole.push((item_top, item_bottom, anc_end));
                    }
                }
            } else if !found.suppress_whole
                && held_whole(item, item_style)
                && let Some(anc_end) = found.constrained_end
                && item_bottom > anc_end + EPSILON
            {
                found.constrained_whole.push((item_top, item_bottom, anc_end));
            }
            if nested {
                found.nested.push((item_id, item_top));
            }
        }
    }

    /// pyro: collects breaks inside a flex container (CSS Flexbox 1 § 12).
    #[allow(clippy::too_many_arguments)]
    fn collect_flex_breaks(
        &self,
        flex_id: crate::NodeId,
        top: f32,
        bottom: f32,
        flex_style: &ComputedValues,
        flex_layout: &taffy::Layout,
        found: &mut Found,
        trims: (bool, bool),
    ) {
        use style::computed_values::flex_direction::T as FlexDirection;
        use style::values::computed::BreakBetween as B;

        let node = &self.nodes[flex_id];
        if found.container != Some(flex_id)
            && !flex_style.get_position().height.is_auto()
            && !matches!(
                flex_style.get_position().align_content.primary(),
                style::values::specified::align::AlignFlags::SPACE_AROUND
                    | style::values::specified::align::AlignFlags::SPACE_EVENLY
                    | style::values::specified::align::AlignFlags::CENTER
                    | style::values::specified::align::AlignFlags::END
                    | style::values::specified::align::AlignFlags::FLEX_END
            )
        {
            found.definite_boxes.push((flex_id, top, bottom));
        }
        let children = node.layout_children.borrow();
        let Some(children) = children.as_deref() else { return };

        let forces = |b: B| matches!(b, B::Column | B::Always);
        let avoids = |b: B| matches!(b, B::Avoid | B::AvoidColumn);
        let contains_layout = flex_style
            .get_box()
            .used_containment()
            .contains(style::values::specified::box_::Contain::LAYOUT);
        let is_column = matches!(
            flex_style.get_position().flex_direction,
            FlexDirection::Column | FlexDirection::ColumnReverse
        );
        let is_nowrap = !flex_style
            .get_position()
            .flex_wrap
            .intersects(style::values::computed::FlexWrap::WRAP | style::values::computed::FlexWrap::WRAP_REVERSE);

        struct FlexItem {
            id: crate::NodeId,
            top: f32,
            bottom: f32,
            left: f32,
            right: f32,
            margin_top: f32,
            margin_bottom: f32,
            force_before: bool,
            force_after: bool,
            avoid_before: bool,
            avoid_after: bool,
            leaf: bool,
        }

        let mut items: Vec<FlexItem> = Vec::new();
        for &child_id in children {
            let child = &self.nodes[child_id];
            let Some(style) = child.primary_styles() else { continue };
            if style.get_box().display.is_none() {
                continue;
            }
            if child.is_out_of_flow() {
                if child.containing_block() == Some(flex_id)
                    && found.container.is_some_and(|c| c != flex_id)
                    && fragmentable(child, &style)
                {
                    let layout = child.unrounded_layout();
                    let child_top = top + layout.location.y;
                    found.bottom = found.bottom.max(child_top + layout.size.height);
                    crate::util::ensure_stack(|| self.collect_breaks(child_id, child_top, found, None, trims));
                }
                continue;
            }
            let layout = child.unrounded_layout();
            let relative = match style.get_box().position {
                style::computed_values::position::T::Relative => {
                    super::inline::relative::relative_offset(&style, flex_layout.size, false).y
                }
                _ => 0.0,
            };
            let item_top = top + layout.location.y - relative;
            let item_bottom = item_top + layout.size.height;
            found.bottom = found.bottom.max(item_bottom);
            let item_contains_layout = style
                .get_box()
                .used_containment()
                .contains(style::values::specified::box_::Contain::LAYOUT);
            let force_before = forces(style.get_box().break_before)
                || (!item_contains_layout && self.first_descendant_forces_break(child_id));
            let force_after = forces(style.get_box().break_after)
                || (!item_contains_layout && self.last_descendant_forces_break_after(child_id));
            let avoid_before = avoids(style.get_box().break_before)
                || (!item_contains_layout && self.first_descendant_avoids_break(child_id));
            let avoid_after = avoids(style.get_box().break_after)
                || (!item_contains_layout && self.last_descendant_avoids_break_after(child_id));
            let leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                && !child.flags.is_inline_root();
            items.push(FlexItem {
                id: child_id,
                top: item_top,
                bottom: item_bottom,
                left: layout.location.x,
                right: layout.location.x + layout.size.width,
                margin_top: layout.margin.top,
                margin_bottom: layout.margin.bottom,
                force_before,
                force_after,
                avoid_before,
                avoid_after,
                leaf,
            });
        }

        if items.is_empty() {
            return;
        }

        if is_column {
            // Group into vertical flex columns by inline range (1 column when nowrap).
            let mut columns: Vec<Vec<usize>> = Vec::new();
            if is_nowrap {
                let mut col: Vec<usize> = (0..items.len()).collect();
                col.sort_by(|&a, &b| items[a].top.total_cmp(&items[b].top));
                columns.push(col);
            } else {
                let mut order: Vec<usize> = (0..items.len()).collect();
                order.sort_by(|&a, &b| items[a].left.total_cmp(&items[b].left).then_with(|| items[a].top.total_cmp(&items[b].top)));
                let mut col_right = f32::NEG_INFINITY;
                for idx in order {
                    let it = &items[idx];
                    if columns.is_empty() || it.left >= col_right - EPSILON {
                        columns.push(vec![idx]);
                        col_right = it.right;
                    } else {
                        columns.last_mut().unwrap().push(idx);
                        col_right = col_right.max(it.right);
                    }
                }
                for col in &mut columns {
                    col.sort_by(|&a, &b| items[a].top.total_cmp(&items[b].top));
                }
            }
            let single_col = columns.len() == 1;
            let is_aligned_col = !flex_style.get_position().height.is_auto()
                && matches!(
                    flex_style.get_position().justify_content.primary(),
                    style::values::specified::align::AlignFlags::SPACE_BETWEEN
                        | style::values::specified::align::AlignFlags::SPACE_AROUND
                        | style::values::specified::align::AlignFlags::SPACE_EVENLY
                        | style::values::specified::align::AlignFlags::CENTER
                        | style::values::specified::align::AlignFlags::END
                        | style::values::specified::align::AlignFlags::FLEX_END
                );
            if !single_col {
                let prev_parallel = found.parallel;
                let prev_parallel_lanes = found.parallel_lanes;
                found.parallel = true;
                found.parallel_lanes = true;
                for col in &columns {
                    let mut prev: Option<(crate::NodeId, f32, f32, bool, bool, f32)> = None;
                    let mut seg_start: Option<f32> = None;
                    let mut seg_end = f32::NEG_INFINITY;
                    let mut had_forced = false;
                    let mut lane_segments = 1usize;
                    let mut lane_max_seg = 0.0f32;
                    for (pos, &idx) in col.iter().enumerate() {
                        let it = &items[idx];
                        let item_overflow_end = (it.top + self.nodes[it.id].unrounded_layout().scrollable_overflow_rect.bottom()).max(it.bottom);
                        let is_forced = it.force_before || prev.is_some_and(|p| p.3);
                        if pos == 0 {
                            seg_start = Some(it.top);
                            seg_end = item_overflow_end;
                        } else if is_forced {
                            if let Some(ss) = seg_start {
                                lane_max_seg = lane_max_seg.max(seg_end - ss);
                            }
                            had_forced = true;
                            lane_segments += 1;
                            seg_start = Some(it.top - it.margin_top.max(0.0));
                            seg_end = item_overflow_end;
                        } else {
                            seg_end = seg_end.max(item_overflow_end);
                        }
                        if let Some((_, _, prev_bottom, _, _, prev_margin_bottom)) = prev {
                            let gap_start = prev_bottom + prev_margin_bottom.max(0.0);
                            let gap_end = it.top - it.margin_top.max(0.0);
                            if gap_end > gap_start + EPSILON {
                                if items
                                    .iter()
                                    .any(|other| other.top < gap_end - EPSILON && other.bottom > gap_start + EPSILON)
                                {
                                    found.parallel_lane_gaps.push((
                                        col[pos..].iter().map(|&i| items[i].id).collect(),
                                        gap_start,
                                        gap_end,
                                    ));
                                } else if is_aligned_col {
                                    found.alignment_gaps.push((gap_start, gap_end));
                                } else {
                                    found.interior_gaps.push((gap_start, gap_end));
                                }
                            }
                        }
                        if let Some(style) = self.nodes[it.id].primary_styles()
                            && style.get_position().height.is_auto()
                            && !avoids_column_break_inside(&style)
                            && (fragmentable(&self.nodes[it.id], &style) || fragmentable_flex_or_grid(&self.nodes[it.id], &style))
                        {
                            let layout = self.nodes[it.id].unrounded_layout();
                            let overflow_bottom = it.top + layout.scrollable_overflow_rect.bottom();
                            if overflow_bottom > it.bottom + EPSILON {
                                found.column_flex_expandable.push((it.id, it.top, it.bottom, overflow_bottom));
                            }
                        }
                        self.collect_parallel_lane_item(
                            flex_id,
                            it.id,
                            it.top,
                            it.bottom,
                            it.margin_top,
                            it.force_before,
                            it.avoid_before,
                            prev.map(|(id, t, b, fa, aa, _)| (id, t, b, fa, aa)),
                            top,
                            top - flex_layout.margin.top.max(0.0),
                            contains_layout,
                            found,
                            trims,
                        );
                        prev = Some((it.id, it.top, it.bottom, it.force_after, it.avoid_after, it.margin_bottom));
                    }
                    if had_forced && let Some(ss) = seg_start {
                        lane_max_seg = lane_max_seg.max(seg_end - ss);
                        if lane_segments >= 2 {
                            found.forced_lane_min_height = found.forced_lane_min_height.max(lane_max_seg);
                        }
                    }
                }
                found.parallel = prev_parallel;
                found.parallel_lanes = prev_parallel_lanes;
                return;
            }
            for col in &columns {
                let mut prev: Option<(f32, f32, f32, bool, bool)> = None; // (bottom, margin_bottom, unit_top, avoid_after, force_after)
                let mut prev_overflow_end = top;
                for (pos, &idx) in col.iter().enumerate() {
                    let it = &items[idx];
                    if it.force_before {
                        if pos == 0 {
                            if !contains_layout {
                                let boundary = top - flex_layout.margin.top.max(0.0);
                                if found.container.is_some() && self.nodes[flex_id].layout_parent.get() == found.container {
                                    found.balance_forced.push(boundary);
                                    found.forced_parallel_items.push((flex_id, top - flex_layout.location.y, boundary, None));
                                } else {
                                    found.forced.push(boundary);
                                }
                            }
                        } else {
                            let mbox_top = it.top - it.margin_top;
                            let boundary = prev.map_or(
                                it.top - it.margin_top.max(0.0),
                                |(pb, pmb, _, _, _)| (it.top - it.margin_top.max(0.0)).max(pb + pmb.max(0.0)),
                            );
                            let forced_top = prev.map_or(
                                mbox_top,
                                |(pb, pmb, _, _, _)| mbox_top.max(pb + pmb.max(0.0)),
                            );
                            found.balance_forced.push(boundary);
                            found.forced_parallel_items.push((it.id, top, forced_top, None));
                        }
                    }
                    if it.margin_top < 0.0
                        && let Some((pb, _, _, _, _)) = prev
                        && it.top < pb - EPSILON
                    {
                        let mbox_top = (it.top - it.margin_top).max(pb);
                        found.bottom = found.bottom.max(mbox_top + 0.1);
                        found.overlapping_starts.push(FlowContinuation {
                            owner: flex_id,
                            resume: it.id,
                            origin: top,
                            consumed: (mbox_top - top) + 2.0 * EPSILON,
                        });
                    }
                    if it.force_after {
                        if pos + 1 == col.len() {
                            if !contains_layout {
                                found.forced_after.push(bottom + flex_layout.margin.bottom.max(0.0));
                            }
                        } else {
                            found.forced.push(it.bottom + it.margin_bottom.max(0.0));
                        }
                    }
                    if let Some((prev_bottom, prev_margin_bottom, prev_unit_top, prev_avoid_after, prev_force_after)) = prev {
                        if (it.avoid_before || prev_avoid_after) && !it.force_before && !prev_force_after {
                            let end = if it.leaf {
                                it.bottom
                            } else {
                                self.first_unit_bottom(it.id, it.top)
                            };
                            found.strict.push((
                                prev_unit_top.min(prev_bottom.min(it.top) - 2.0 * EPSILON),
                                end.max(it.top + 2.0 * EPSILON),
                            ));
                        }
                        // Only suppress the flex row-gap, never flex item margins or alignment space (CSS Flexbox 1 § 12).
                        let gap_start = prev_bottom + prev_margin_bottom.max(0.0);
                        let gap_end = it.top - it.margin_top.max(0.0);
                        if gap_end > gap_start + EPSILON
                            && (single_col
                                || !items
                                    .iter()
                                    .any(|other| other.top < gap_end - EPSILON && other.bottom > gap_start + EPSILON))
                        {
                            if is_aligned_col {
                                found.alignment_gaps.push((gap_start, gap_end));
                            } else {
                                found.gaps.push((gap_start, gap_end));
                            }
                        }
                    }
                    let unit_top = if it.leaf {
                        if pos == 0 && it.top <= top + flex_layout.border.top + flex_layout.padding.top + EPSILON {
                            top
                        } else {
                            it.top
                        }
                    } else {
                        let lut = self.last_unit_top(it.id, it.top, it.bottom);
                        if pos == 0 && lut <= top + flex_layout.border.top + flex_layout.padding.top + EPSILON {
                            top
                        } else {
                            lut
                        }
                    };
                    prev = Some((it.bottom, it.margin_bottom, unit_top, it.avoid_after, it.force_after));

                    self.collect_parallel_item_monolithics(it.id, it.top, found, false);
                    let child = &self.nodes[it.id];
                    if let Some(style) = child.primary_styles() {
                        let avoid_inside = avoids_column_break_inside(&style);
                        let has_prev_overflow = prev_overflow_end > it.top + EPSILON;
                        let overflowing_constrained = !avoid_inside
                            && bottom > top + EPSILON
                            && it.top < bottom - EPSILON
                            && it.bottom > bottom + EPSILON;
                        let is_monolithic_item = (!fragmentable(child, &style)
                            && !fragmentable_flex_or_grid(child, &style)
                            && !child.flags.is_table_root())
                            || avoid_inside;
                        if !overflowing_constrained
                            && (flex_style.get_box().overflow_y == Overflow::Clip
                                || !flex_style.get_position().height.is_auto()
                                || has_prev_overflow)
                        {
                            if is_monolithic_item {
                                found.parallel_items.push((it.id, top, it.top, it.bottom, avoid_inside || flex_style.get_box().overflow_y == Overflow::Clip));
                            } else {
                                let fub = self.first_unit_bottom(it.id, it.top);
                                if fub > it.top + EPSILON && (bottom <= top + EPSILON || fub <= bottom + EPSILON) {
                                    found.parallel_items.push((it.id, top, it.top, fub, false));
                                }
                            }
                        }
                        let layout = child.unrounded_layout();
                        if style.get_position().height.is_auto()
                            && !avoid_inside
                            && (fragmentable(child, &style) || fragmentable_flex_or_grid(child, &style))
                        {
                            let overflow_bottom = it.top + layout.scrollable_overflow_rect.bottom();
                            if overflow_bottom > it.bottom + EPSILON {
                                found.column_flex_expandable.push((it.id, it.top, it.bottom, overflow_bottom));
                            }
                        }
                        prev_overflow_end = prev_overflow_end.max(it.top + layout.scrollable_overflow_rect.bottom());
                        let following_end = col[pos + 1..]
                            .iter()
                            .map(|&ni| items[ni].bottom)
                            .fold(f32::NEG_INFINITY, f32::max);
                        let item_parallel_overflow = it.top + layout.scrollable_overflow_rect.bottom() > it.bottom + EPSILON
                            && following_end > it.bottom + EPSILON;
                        let prev_parallel = found.parallel;
                        let prev_parallel_end = found.parallel_end;
                        if item_parallel_overflow {
                            found.parallel = true;
                            found.parallel_end = found.parallel_end.max(following_end);
                        }
                        self.collect_item_breaks(it.id, it.top, it.bottom, &style, layout, found, trims);
                        found.parallel = prev_parallel;
                        found.parallel_end = prev_parallel_end;
                    }
                }
            }
        } else {
            // Row flex container: group items into horizontal flex lines (rows).
            let mut rows: Vec<(f32, f32, Vec<usize>)> = Vec::new();
            if is_nowrap {
                let row_top = items.iter().map(|i| i.top).fold(f32::INFINITY, f32::min);
                let row_bottom = items.iter().map(|i| i.bottom).fold(f32::NEG_INFINITY, f32::max);
                rows.push((row_top, row_bottom, (0..items.len()).collect()));
            } else {
                let mut order: Vec<usize> = (0..items.len()).collect();
                order.sort_by(|&a, &b| items[a].top.total_cmp(&items[b].top));
                for idx in order {
                    let it = &items[idx];
                    match rows.last_mut() {
                        Some(row)
                            if !row.2.iter().any(|&p| items[p].left < it.right - EPSILON && it.left < items[p].right - EPSILON)
                                && (it.top < row.1 - EPSILON || (it.bottom - it.top <= EPSILON && it.top <= row.1 + EPSILON)) =>
                        {
                            row.0 = row.0.min(it.top);
                            row.1 = row.1.max(it.bottom);
                            row.2.push(idx);
                        }
                        _ => rows.push((it.top, it.bottom, vec![idx])),
                    }
                }
            }
            let mut prev_row: Option<(f32, f32, f32, bool, bool, f32)> = None; // (row_bottom, row_margin_bottom, prev_unit_top, avoid_after, force_after, row_mbox_top)
            for (r_idx, &(row_top, row_bottom, ref row_items)) in rows.iter().enumerate() {
                let row_force_before = row_items.iter().any(|&i| items[i].force_before);
                let row_force_after = row_items.iter().any(|&i| items[i].force_after);
                let row_avoid_before = row_items.iter().any(|&i| items[i].avoid_before);
                let row_avoid_after = row_items.iter().any(|&i| items[i].avoid_after);
                let row_leaf = row_items.iter().all(|&i| items[i].leaf);
                let row_m_top = row_items.iter().map(|&i| items[i].margin_top.max(0.0)).fold(0.0f32, f32::max);
                let row_m_bot = row_items.iter().map(|&i| items[i].margin_bottom.max(0.0)).fold(0.0f32, f32::max);
                let row_mbox_top = row_items.iter().map(|&i| items[i].top - items[i].margin_top).fold(f32::INFINITY, f32::min);
                if row_force_before {
                    if r_idx == 0 {
                        if !contains_layout {
                            let boundary = top - flex_layout.margin.top.max(0.0);
                            if found.container.is_some() && self.nodes[flex_id].layout_parent.get() == found.container {
                                found.balance_forced.push(boundary);
                                found.forced_parallel_items.push((flex_id, top - flex_layout.location.y, boundary, None));
                            } else {
                                found.forced.push(boundary);
                            }
                        }
                    } else {
                        let boundary = prev_row.map_or(row_top - row_m_top, |(pb, pmb, _, _, _, _)| (row_top - row_m_top).max(pb + pmb));
                        let forced_top = prev_row.map_or(row_mbox_top, |(pb, pmb, _, _, _, _)| row_mbox_top.max(pb + pmb));
                        let prev_mbox = prev_row.map(|(_, _, _, _, _, pmbox)| pmbox);
                        found.balance_forced.push(boundary);
                        for &idx in row_items {
                            found.forced_parallel_items.push((items[idx].id, top, forced_top, prev_mbox));
                        }
                    }
                }
                if row_items.iter().any(|&i| items[i].margin_top < 0.0)
                    && let Some((pb, _, _, _, _, _)) = prev_row
                    && (row_top < pb - EPSILON || row_top < row_mbox_top - EPSILON)
                {
                    let mbox_top = row_mbox_top.max(pb);
                    found.bottom = found.bottom.max(mbox_top + 0.1);
                    for &idx in row_items {
                        found.overlapping_starts.push(FlowContinuation {
                            owner: flex_id,
                            resume: items[idx].id,
                            origin: top,
                            consumed: (mbox_top - top) + 2.0 * EPSILON,
                        });
                    }
                }
                if row_force_after {
                    if r_idx + 1 == rows.len() {
                        if !contains_layout {
                            found.forced_after.push(bottom + flex_layout.margin.bottom.max(0.0));
                        }
                    } else {
                        found.forced.push(row_bottom + row_m_bot);
                    }
                }
                if let Some((prev_bottom, prev_m_bot, prev_unit_top, prev_avoid_after, prev_force_after, _)) = prev_row {
                    if (row_avoid_before || prev_avoid_after) && !row_force_before && !prev_force_after {
                        let end = if row_leaf {
                            row_bottom
                        } else {
                            row_items
                                .iter()
                                .map(|&i| self.first_unit_bottom(items[i].id, items[i].top))
                                .fold(row_top, f32::max)
                        };
                        found.strict.push((
                            prev_unit_top.min(prev_bottom.min(row_top) - 2.0 * EPSILON),
                            end.max(row_top + 2.0 * EPSILON),
                        ));
                    }
                    let slack = self.row_flex_stretch_slack(flex_id).unwrap_or(0.0);
                    let line_prev_end = (slack > EPSILON).then_some(prev_bottom + prev_m_bot + slack);
                    let gap_start = (prev_bottom + prev_m_bot).max(line_prev_end.unwrap_or(f32::NEG_INFINITY));
                    let gap_end = if row_items.iter().any(|&i| items[i].margin_top < 0.0) {
                        row_top - row_m_top
                    } else {
                        row_mbox_top
                    };
                    let stretched_forced = row_force_before
                        && line_prev_end.is_some_and(|le| le > prev_bottom + prev_m_bot + EPSILON);
                    let is_aligned_row = !flex_style.get_position().height.is_auto()
                        && matches!(
                            flex_style.get_position().align_content.primary(),
                            style::values::specified::align::AlignFlags::SPACE_BETWEEN
                                | style::values::specified::align::AlignFlags::SPACE_AROUND
                                | style::values::specified::align::AlignFlags::SPACE_EVENLY
                                | style::values::specified::align::AlignFlags::CENTER
                                | style::values::specified::align::AlignFlags::END
                                | style::values::specified::align::AlignFlags::FLEX_END
                        );
                    if gap_end > gap_start + EPSILON && !stretched_forced {
                        if is_aligned_row {
                            found.alignment_gaps.push((gap_start, gap_end));
                        } else {
                            found.gaps.push((gap_start, gap_end));
                        }
                    }
                }
                let unit_top = if row_leaf {
                    if r_idx == 0 && row_top <= top + flex_layout.border.top + flex_layout.padding.top + EPSILON {
                        top
                    } else {
                        row_top
                    }
                } else {
                    row_items
                        .iter()
                        .map(|&i| self.last_unit_top(items[i].id, items[i].top, items[i].bottom))
                        .fold(row_bottom, f32::min)
                };
                prev_row = Some((row_bottom, row_m_bot, unit_top, row_avoid_after, row_force_after, row_mbox_top));

                let row_non_empty = row_items.iter().filter(|&&i| {
                    let c = &self.nodes[items[i].id];
                    c.flags.is_inline_root()
                        || c.layout_children.borrow().as_deref().is_some_and(|ch| !ch.is_empty())
                        || c.element_data().is_some_and(super::replaced::is_replaced)
                        || c.primary_styles().is_some_and(|s| !s.get_position().height.is_auto())
                }).count();
                let row_all_unbreakable = row_items.iter().all(|&i| {
                    let c = &self.nodes[items[i].id];
                    c.primary_styles().is_some_and(|s| {
                        let avoid = avoids_column_break_inside(&s);
                        avoid || (!fragmentable(c, &s) && !fragmentable_flex_or_grid(c, &s) && !c.flags.is_table_root())
                    })
                });
                for &idx in row_items {
                    let it = &items[idx];
                    if row_items.len() > 1 {
                        self.collect_parallel_item_monolithics(it.id, it.top, found, false);
                        if it.top <= row_top + EPSILON
                            && let Some(grandkids) = self.nodes[it.id].layout_children.borrow().as_deref()
                            && let Some(&cid) = grandkids.iter().find(|&&cid| {
                                let c = &self.nodes[cid];
                                !c.is_out_of_flow()
                                    && c.primary_styles().is_some_and(|cs| !cs.get_box().display.is_none() && cs.clone_float() == Float::None)
                            })
                        {
                            let c = &self.nodes[cid];
                            if let Some(cs) = c.primary_styles() {
                                let avoid = avoids_column_break_inside(&cs);
                                let mono = !fragmentable(c, &cs) && !fragmentable_flex_or_grid(c, &cs) && !c.flags.is_table_root();
                                if avoid || mono {
                                    let cl = c.unrounded_layout();
                                    let ct = it.top + cl.location.y;
                                    let cb = ct + cl.size.height;
                                    if ct <= row_top + EPSILON && cb > ct + EPSILON {
                                        for &r_idx in row_items {
                                            found.parallel_items.push((items[r_idx].id, top, row_top, cb, avoid));
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(grandkids) = self.nodes[it.id].layout_children.borrow().as_deref() {
                        for &cid in grandkids {
                            let c = &self.nodes[cid];
                            if !c.is_out_of_flow()
                                && let Some(cs) = c.primary_styles()
                                && !cs.get_box().display.is_none()
                                && cs.clone_float() == Float::None
                            {
                                let avoid = avoids_column_break_inside(&cs);
                                let mono = !fragmentable(c, &cs) && !fragmentable_flex_or_grid(c, &cs) && !c.flags.is_table_root();
                                if avoid || mono {
                                    let cl = c.unrounded_layout();
                                    let ct = it.top + cl.location.y;
                                    let cb = ct + cl.size.height;
                                    if cb > ct + EPSILON && (avoid || ct > it.top + EPSILON) {
                                        found.parallel_items.push((cid, it.top, ct, cb, avoid));
                                    }
                                }
                            }
                        }
                    }
                    let child = &self.nodes[it.id];
                    if let Some(style) = child.primary_styles() {
                        let avoid_inside = avoids_column_break_inside(&style);
                        let is_monolithic = !fragmentable(child, &style)
                            && !fragmentable_flex_or_grid(child, &style)
                            && !(child.flags.is_table_root() && !avoid_inside)
                            && !(is_multicol_style(&style) && fragmentable_but_multicol(child, &style));
                        let overflowing_constrained = !avoid_inside
                            && bottom > top + EPSILON
                            && it.top < bottom - EPSILON
                            && it.bottom > bottom + EPSILON;
                        if !overflowing_constrained && (is_monolithic || avoid_inside) {
                            if row_items.len() == 1 || row_all_unbreakable || it.top > row_top + EPSILON {
                                found.parallel_items.push((it.id, top, it.top, it.bottom, avoid_inside || flex_style.get_box().overflow_y == Overflow::Clip));
                            } else if avoid_inside {
                                found.parallel_row_avoid_items.push((it.id, top, it.top, it.bottom));
                            }
                        }
                        let layout = child.unrounded_layout();
                        let prev_flex_row = found.in_parallel_flex_row;
                        let prev_breaking_flex_row = found.in_parallel_breaking_flex_row;
                        if row_non_empty > 1 && !row_all_unbreakable {
                            found.in_parallel_flex_row = true;
                        }
                        if found.fragmentainer_height.is_some_and(|fh| {
                            fh > EPSILON
                                && row_items.iter().any(|&j| {
                                    j != idx
                                        && items[j].bottom - row_top > fh + EPSILON
                                        && self.nodes[items[j].id].primary_styles().is_some_and(|sj| {
                                            !avoids_column_break_inside(&sj)
                                                && (fragmentable(&self.nodes[items[j].id], &sj)
                                                    || fragmentable_flex_or_grid(&self.nodes[items[j].id], &sj)
                                                    || self.nodes[items[j].id].flags.is_table_root())
                                        })
                                })
                        }) {
                            found.in_parallel_breaking_flex_row = true;
                        }
                        self.collect_item_breaks(it.id, it.top, it.bottom, &style, layout, found, trims);
                        found.in_parallel_flex_row = prev_flex_row;
                        found.in_parallel_breaking_flex_row = prev_breaking_flex_row;
                    }
                }
            }
            // pyro: CSS Break 3 § 5.2 — trailing bottom margin of the last flex line inside an
            // auto-height flex container is truncated when an unforced break falls within it
            // (WPT css-break `flexbox/single-line-row-flex-fragmentation-040`).
            if let Some((last_bottom, last_m_bot, _, _, _, _)) = prev_row
                && last_m_bot > EPSILON
            {
                let content_bottom = bottom - flex_layout.border.bottom - flex_layout.padding.bottom;
                let gap_end = (last_bottom + last_m_bot).min(content_bottom);
                if gap_end > last_bottom + EPSILON
                    && (content_bottom - gap_end).abs() <= 0.5
                    && flex_layout.border.bottom + flex_layout.padding.bottom <= EPSILON
                    && flex_layout.scrollable_overflow_rect.bottom() <= flex_layout.size.height + EPSILON
                    && flex_style.get_position().height == style::values::computed::Size::Auto
                    && flex_style.get_position().min_height.is_auto()
                {
                    found.gaps.push((last_bottom, content_bottom));
                }
            }
        }
    }

    /// pyro: collects breaks inside a grid container (CSS Grid 1 § 14).
    #[allow(clippy::too_many_arguments)]
    fn collect_grid_breaks(
        &self,
        grid_id: crate::NodeId,
        top: f32,
        bottom: f32,
        grid_style: &ComputedValues,
        grid_layout: &taffy::Layout,
        found: &mut Found,
        trims: (bool, bool),
    ) {
        use style::values::computed::BreakBetween as B;

        if found.container != Some(grid_id) && !grid_style.get_position().height.is_auto() {
            found.definite_boxes.push((grid_id, top, bottom));
        }

        let forces = |b: B| matches!(b, B::Column | B::Always);
        let avoids = |b: B| matches!(b, B::Avoid | B::AvoidColumn);
        let contains_layout = grid_style
            .get_box()
            .used_containment()
            .contains(style::values::specified::box_::Contain::LAYOUT);

        struct GridItem {
            id: crate::NodeId,
            parent_id: crate::NodeId,
            parent_top: f32,
            top: f32,
            bottom: f32,
            left: f32,
            right: f32,
            margin_top: f32,
            margin_bottom: f32,
            force_before: bool,
            force_after: bool,
            avoid_before: bool,
            avoid_after: bool,
            leaf: bool,
        }

        let mut items: Vec<GridItem> = Vec::new();
        let mut subgrid_ranges: Vec<(f32, f32)> = Vec::new();
        let mut stack: Vec<(crate::NodeId, f32, Size<f32>)> = vec![(grid_id, top, grid_layout.size)];
        let mut subgrid_nodes: Vec<(crate::NodeId, f32)> = Vec::new();
        while let Some((cur_id, cur_top, cur_size)) = stack.pop() {
            let children_ref = self.nodes[cur_id].layout_children.borrow();
            let Some(cur_children) = children_ref.as_deref() else { continue };
            for &child_id in cur_children {
                let child = &self.nodes[child_id];
                let Some(style) = child.primary_styles() else { continue };
                if style.get_box().display.is_none() {
                    continue;
                }
                if child.is_out_of_flow() {
                    if child.containing_block() == Some(cur_id)
                        && found.container.is_some_and(|c| c != cur_id)
                        && fragmentable(child, &style)
                    {
                        let layout = child.unrounded_layout();
                        let child_top = cur_top + layout.location.y;
                        found.bottom = found.bottom.max(child_top + layout.size.height);
                        crate::util::ensure_stack(|| self.collect_breaks(child_id, child_top, found, None, trims));
                    }
                    continue;
                }
                let layout = child.unrounded_layout();
                let relative = match style.get_box().position {
                    style::computed_values::position::T::Relative => {
                        super::inline::relative::relative_offset(&style, cur_size, false).y
                    }
                    _ => 0.0,
                };
                let item_top = cur_top + layout.location.y - relative;
                let item_bottom = item_top + layout.size.height;
                found.bottom = found.bottom.max(item_bottom);
                // Subgrids in the row axis share the parent's row tracks and do not collapse
                // the parent's row gaps (css-gaps-1).
                let is_row_subgrid = child.element_data().is_some_and(|el| {
                    matches!(el.detailed_layout_info(), taffy::DetailedLayoutInfo::Grid(sub) if sub.rows.subgrid)
                });
                if is_row_subgrid && fragmentable_flex_or_grid(child, &style) {
                    let item_contains_layout = style
                        .get_box()
                        .used_containment()
                        .contains(style::values::specified::box_::Contain::LAYOUT);
                    let force_before = forces(style.get_box().break_before)
                        || (!item_contains_layout && self.first_descendant_forces_break(child_id));
                    if force_before {
                        if item_top <= top + grid_layout.border.top + grid_layout.padding.top + EPSILON {
                            if !contains_layout {
                                found.forced.push(top - grid_layout.margin.top.max(0.0));
                            }
                        } else {
                            found.forced_parallel_items.push((child_id, top, item_top - layout.margin.top.max(0.0), None));
                        }
                    }
                    subgrid_ranges.push((item_top, item_bottom));
                    found.grid_nodes.push((child_id, Some(cur_id), item_top, true));
                    subgrid_nodes.push((child_id, item_top));
                    self.record_fragmentable_decorations(child_id, &style, layout, item_top, item_bottom, found);
                    stack.push((child_id, item_top, layout.size));
                    continue;
                }
                let item_contains_layout = style
                    .get_box()
                    .used_containment()
                    .contains(style::values::specified::box_::Contain::LAYOUT);
                let force_before = forces(style.get_box().break_before)
                    || (!item_contains_layout && self.first_descendant_forces_break(child_id));
                let force_after = forces(style.get_box().break_after)
                    || (!item_contains_layout && self.last_descendant_forces_break_after(child_id));
                let avoid_before = avoids(style.get_box().break_before)
                    || (!item_contains_layout && self.first_descendant_avoids_break(child_id));
                let avoid_after = avoids(style.get_box().break_after)
                    || (!item_contains_layout && self.last_descendant_avoids_break_after(child_id));
                let leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                    && !child.flags.is_inline_root();
                items.push(GridItem {
                    id: child_id,
                    parent_id: cur_id,
                    parent_top: cur_top,
                    top: item_top,
                    bottom: item_bottom,
                    left: layout.location.x,
                    right: layout.location.x + layout.size.width,
                    margin_top: layout.margin.top,
                    margin_bottom: layout.margin.bottom,
                    force_before,
                    force_after,
                    avoid_before,
                    avoid_after,
                    leaf,
                });
            }
        }

        // Record row gaps from the grid's own row track positions so sparse grids and
        // grids containing empty/sparse row-subgrids still suppress row gaps at breaks
        // (CSS Grid 1 / CSSWG #11520).
        let mut record_grid_gaps = |gid: crate::NodeId, g_top: f32, is_root: bool| {
            let Some(el) = self.nodes[gid].element_data() else { return };
            let taffy::DetailedLayoutInfo::Grid(info) = el.detailed_layout_info() else { return };
            if is_root {
                found.grid_nodes.push((gid, None, g_top, false));
            }
            let mut prev_end: Option<f32> = None;
            for (i, pos) in info.rows.positions.iter().enumerate() {
                if info.rows.collapsed_tracks.iter().any(|r| r.contains(&i)) {
                    continue;
                }
                if let Some(pe) = prev_end {
                    let gap_start = g_top + pe;
                    let gap_end = g_top + pos.start;
                    let already = !is_root
                        && (found.gaps.iter().chain(found.interior_gaps.iter()).any(|&(gs, ge)| {
                            (gs - gap_start).abs() <= EPSILON && (ge - gap_end).abs() <= EPSILON
                        }));
                    if gap_end > gap_start + EPSILON
                        && !already
                        && !items.iter().any(|it| it.top < gap_end - EPSILON && it.bottom > gap_start + EPSILON)
                    {
                        let overlapping_sub = subgrid_ranges
                            .iter()
                            .find(|&&(st, sb)| st < gap_end - EPSILON && sb > gap_start + EPSILON)
                            .copied();
                        let subgrid_has_items_before = overlapping_sub.is_some_and(|(st, _)| {
                            items.iter().any(|it| it.bottom <= gap_start + EPSILON && it.top >= st - EPSILON)
                        });
                        let fills_col = found.fragmentainer_height.is_some_and(|fh| g_top + pos.end - gap_end >= fh - EPSILON);
                        if (!fills_col || !subgrid_has_items_before) && overlapping_sub.is_some() {
                            found.interior_gaps.push((gap_start, gap_end));
                        } else {
                            found.gaps.push((gap_start, gap_end));
                        }
                    }
                }
                prev_end = Some(pos.end);
            }
        };
        record_grid_gaps(grid_id, top, true);
        for &(sub_id, sub_top) in &subgrid_nodes {
            let has_inner_subgrid = self.nodes[sub_id].layout_children.borrow().as_deref().is_some_and(|ch| {
                ch.iter().any(|&cid| {
                    self.nodes[cid].element_data().is_some_and(|el| {
                        matches!(el.detailed_layout_info(), taffy::DetailedLayoutInfo::Grid(sub) if sub.rows.subgrid)
                    })
                })
            });
            if has_inner_subgrid {
                record_grid_gaps(sub_id, sub_top, false);
            }
        }

        if items.is_empty() {
            return;
        }
        if found.container != Some(grid_id) && !grid_style.get_position().height.is_auto() {
            for it in &items {
                if it.bottom >= bottom - EPSILON {
                    found.definite_boxes.push((it.id, it.top, it.bottom));
                }
            }
        }

        // pyro: column grid-lanes stack items independently in each vertical lane.
        if grid_style.clone_display().inside() == DisplayInside::GridLanes
            && stylo_taffy::TaffyStyloStyle::from(grid_style)
                .grid_lanes()
                .is_some_and(|gl| gl.stacking_axis == taffy::AbsoluteAxis::Vertical)
        {
            let has_parallel = items.iter().enumerate().any(|(i, a)| {
                items[i + 1..].iter().any(|b| {
                    a.top < b.bottom - EPSILON
                        && b.top < a.bottom - EPSILON
                        && (a.right <= b.left + EPSILON || b.right <= a.left + EPSILON)
                })
            });
            if has_parallel {
                let mut order: Vec<usize> = (0..items.len()).collect();
                order.sort_by(|&a, &b| items[a].top.total_cmp(&items[b].top).then_with(|| items[a].left.total_cmp(&items[b].left)));
                let prev_parallel = found.parallel;
                let prev_parallel_lanes = found.parallel_lanes;
                found.parallel = true;
                found.parallel_lanes = true;
                for (pos, &idx) in order.iter().enumerate() {
                    let it = &items[idx];
                    let prev = order[..pos]
                        .iter()
                        .rev()
                        .map(|&p| &items[p])
                        .find(|p| p.left < it.right - EPSILON && it.left < p.right - EPSILON && p.bottom <= it.top + EPSILON)
                        .map(|p| (p.id, p.top, p.bottom, p.force_after, p.avoid_after));
                    self.collect_parallel_lane_item(
                        grid_id,
                        it.id,
                        it.top,
                        it.bottom,
                        it.margin_top,
                        it.force_before,
                        it.avoid_before,
                        prev,
                        top,
                        top - grid_layout.margin.top.max(0.0),
                        contains_layout,
                        found,
                        trims,
                    );
                }
                found.parallel = prev_parallel;
                found.parallel_lanes = prev_parallel_lanes;
                return;
            }
        }

        // Group items into row bands by grid row track (when available) or overlapping block ranges.
        let track_starts: Vec<f32> = self.nodes[grid_id]
            .element_data()
            .and_then(|el| match el.detailed_layout_info() {
                taffy::DetailedLayoutInfo::Grid(info) => Some(
                    info.rows
                        .positions
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !info.rows.collapsed_tracks.iter().any(|r| r.contains(i)))
                        .map(|(_, p)| top + p.start)
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        let track_of = |y: f32| -> Option<usize> {
            if track_starts.len() <= 1 {
                return None;
            }
            let pos = track_starts.partition_point(|&s| s <= y + EPSILON);
            Some(pos.saturating_sub(1))
        };
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by(|&a, &b| {
            let ta = items[a].top - items[a].margin_top.min(0.0);
            let tb = items[b].top - items[b].margin_top.min(0.0);
            ta.total_cmp(&tb).then_with(|| items[a].top.total_cmp(&items[b].top))
        });
        let mut rows: Vec<(f32, f32, Option<usize>, Vec<usize>)> = Vec::new();
        for idx in order {
            let it = &items[idx];
            let it_track = track_of(it.top - it.margin_top.min(0.0));
            if let Some(t) = it_track
                && let Some(&track_start) = track_starts.get(t)
                && it.top < track_start - EPSILON
            {
                found.overlapping_starts.push(FlowContinuation {
                    owner: it.parent_id,
                    resume: it.id,
                    origin: it.parent_top,
                    consumed: (track_start - it.parent_top) + 2.0 * EPSILON,
                });
            }
            match rows.last_mut() {
                Some(row)
                    if (it.top < row.1 - EPSILON || it_track.is_some_and(|t| row.2 == Some(t)))
                        && match (row.2, it_track) {
                            (Some(rt), Some(it_t)) => it_t <= rt,
                            _ => true,
                        } =>
                {
                    row.0 = row.0.min(it.top);
                    row.1 = row.1.max(it.bottom);
                    row.3.push(idx);
                }
                _ => rows.push((it.top, it.bottom, it_track, vec![idx])),
            }
        }

        let mut prev_row: Option<(f32, f32, f32, bool, bool)> = None;
        for (r_idx, &(row_top, row_bottom, _, ref row_items)) in rows.iter().enumerate() {
            let row_force_before = row_items.iter().any(|&i| items[i].force_before);
            let row_force_after = row_items.iter().any(|&i| items[i].force_after);
            let row_avoid_before = row_items.iter().any(|&i| items[i].avoid_before);
            let row_avoid_after = row_items.iter().any(|&i| items[i].avoid_after);
            let row_leaf = row_items.iter().all(|&i| items[i].leaf);
            let row_m_top = row_items.iter().map(|&i| items[i].margin_top.max(0.0)).fold(0.0f32, f32::max);
            let row_m_bot = row_items.iter().map(|&i| items[i].margin_bottom.max(0.0)).fold(0.0f32, f32::max);
            if row_force_before {
                if r_idx == 0 && row_top <= top + grid_layout.border.top + grid_layout.padding.top + EPSILON {
                    if !contains_layout {
                        found.forced.push(top - grid_layout.margin.top.max(0.0));
                    }
                } else if row_items.iter().any(|&i| items[i].parent_id == grid_id && items[i].force_before)
                    && let Some(&first_idx) = row_items.first()
                {
                    found.forced_parallel_items.push((items[first_idx].id, top, row_top - row_m_top, None));
                } else {
                    let mut pushed_parents = std::collections::HashSet::new();
                    for &i in row_items {
                        let pid = items[i].parent_id;
                        if pid != grid_id
                            && pushed_parents.insert(pid)
                            && row_items.iter().any(|&j| items[j].parent_id == pid && items[j].force_before)
                        {
                            found.forced_parallel_items.push((items[i].id, items[i].parent_top, row_top - row_m_top, None));
                        }
                    }
                }
            }
            if row_force_after {
                if r_idx + 1 == rows.len() {
                    if !contains_layout {
                        found.forced_after.push(bottom + grid_layout.margin.bottom.max(0.0));
                    }
                } else {
                    found.forced.push(row_bottom + row_m_bot);
                }
            }
            if let Some((prev_bottom, prev_m_bot, prev_unit_top, prev_avoid_after, prev_force_after)) = prev_row {
                if (row_avoid_before || prev_avoid_after) && !row_force_before && !prev_force_after {
                    let end = if row_leaf {
                        row_bottom
                    } else {
                        row_items
                            .iter()
                            .map(|&i| self.first_unit_bottom(items[i].id, items[i].top))
                            .fold(row_top, f32::max)
                    };
                    found.avoid_joins.push((
                        prev_unit_top.min(prev_bottom.min(row_top) - 2.0 * EPSILON),
                        end.max(row_top + 2.0 * EPSILON),
                        row_top,
                    ));
                }
                if track_starts.len() <= 1 {
                    let gap_start = prev_bottom + prev_m_bot;
                    let gap_end = row_top - row_m_top;
                    if gap_end > gap_start + EPSILON
                        && !items.iter().any(|it| it.top < gap_end - EPSILON && it.bottom > gap_start + EPSILON)
                    {
                        if subgrid_ranges.iter().any(|&(st, sb)| st < gap_end - EPSILON && sb > gap_start + EPSILON) {
                            found.interior_gaps.push((gap_start, gap_end));
                        } else {
                            found.gaps.push((gap_start, gap_end));
                        }
                    }
                }
            }
            let unit_top = if row_leaf {
                row_top
            } else {
                row_items
                    .iter()
                    .map(|&i| self.last_unit_top(items[i].id, items[i].top, items[i].bottom))
                    .fold(row_bottom, f32::min)
            };
            prev_row = Some((row_bottom, row_m_bot, unit_top, row_avoid_after, row_force_after));

            let row_parallel = row_items.len() > 1
                && row_items.iter().enumerate().any(|(ai, &i)| {
                    row_items[ai + 1..].iter().any(|&j| {
                        items[i].right <= items[j].left + EPSILON || items[j].right <= items[i].left + EPSILON
                    })
                });
            let prev_in_grid = found.in_grid_item;
            let prev_suppress_whole = found.suppress_whole;
            found.in_grid_item = true;
            found.suppress_whole |= row_parallel;
            for &idx in row_items {
                let it = &items[idx];
                self.collect_parallel_item_monolithics(it.id, it.top, found, false);
                let child = &self.nodes[it.id];
                if let Some(style) = child.primary_styles() {
                    let layout = child.unrounded_layout();
                    let avoid_inside = avoids_column_break_inside(&style);
                    if (r_idx > 0 || it.top > top + grid_layout.border.top + grid_layout.padding.top + EPSILON)
                        && ((!fragmentable(child, &style)
                            && !fragmentable_flex_or_grid(child, &style)
                            && !(child.flags.is_table_root() && !avoid_inside))
                            || avoid_inside)
                    {
                        found.parallel_items.push((it.id, top, it.top, it.bottom, !fragmentable(child, &style)));
                    }
                    if child.flags.is_inline_root() && style.get_position().height.is_auto() {
                        Self::collect_inline_root_lines(child, it.id, it.top, layout, false, &mut found.parallel_inline_items);
                    }
                    self.collect_item_breaks(it.id, it.top, it.bottom, &style, layout, found, trims);
                }
            }
            found.in_grid_item = prev_in_grid;
            found.suppress_whole = prev_suppress_whole;
        }
        // pyro: CSS Break 3 § 5.2 — trailing bottom margin of the last row inside an auto-height
        // grid/grid-lanes container is truncated when an unforced break falls within it.
        if let Some((last_bottom, last_m_bot, _, _, _)) = prev_row
            && last_m_bot > EPSILON
        {
            let content_bottom = bottom - grid_layout.border.bottom - grid_layout.padding.bottom;
            let gap_end = (last_bottom + last_m_bot).min(content_bottom);
            if gap_end > last_bottom + EPSILON
                && (content_bottom - gap_end).abs() <= 0.5
                && grid_layout.border.bottom + grid_layout.padding.bottom <= EPSILON
                && grid_style.get_position().height == style::values::computed::Size::Auto
                && grid_style.get_position().min_height.is_auto()
                && !items.iter().any(|it| it.top < content_bottom - EPSILON && it.bottom > last_bottom + EPSILON)
            {
                found.gaps.push((last_bottom, content_bottom));
            }
        }
    }

    /// pyro: collects breaks for one item in a parallel vertical flex column or grid-lanes lane.
    #[allow(clippy::too_many_arguments)]
    fn collect_parallel_lane_item(
        &self,
        owner_id: crate::NodeId,
        id: crate::NodeId,
        item_top: f32,
        item_bottom: f32,
        margin_top: f32,
        force_before: bool,
        avoid_before: bool,
        prev: Option<(crate::NodeId, f32, f32, bool, bool)>,
        parent_top: f32,
        first_forced_boundary: f32,
        contains_layout: bool,
        found: &mut Found,
        trims: (bool, bool),
    ) {
        if force_before || prev.is_some_and(|p| p.3) {
            if let Some((_, _, prev_bottom, _, _)) = prev {
                found.forced_parallel_items.push((id, parent_top, (item_top - margin_top).max(prev_bottom), None));
            } else if !contains_layout {
                found.forced.push(first_forced_boundary);
            }
        }
        if margin_top < 0.0
            && let Some((_, _, prev_bottom, _, _)) = prev
            && item_top < prev_bottom - EPSILON
        {
            let mbox_top = (item_top - margin_top).max(prev_bottom);
            found.bottom = found.bottom.max(mbox_top + EPSILON);
            found.overlapping_starts.push(FlowContinuation {
                owner: owner_id,
                resume: id,
                origin: parent_top,
                consumed: (mbox_top - parent_top) + 2.0 * EPSILON,
            });
        }
        if let Some((prev_id, prev_top, _, _, prev_avoid_after)) = prev
            && (avoid_before || prev_avoid_after)
        {
            found.parallel_items.push((prev_id, parent_top, prev_top, item_bottom, true));
        }
        let child = &self.nodes[id];
        if let Some(style) = child.primary_styles() {
            let layout = child.unrounded_layout();
            let avoid_inside = avoids_column_break_inside(&style);
            if (!fragmentable(child, &style)
                && !fragmentable_flex_or_grid(child, &style)
                && !(child.flags.is_table_root() && !avoid_inside))
                || avoid_inside
            {
                found.parallel_items.push((id, parent_top, item_top, item_bottom, avoid_inside));
            } else {
                let fub = self.first_unit_bottom(id, item_top);
                if fub > item_top + EPSILON && fub <= item_bottom + EPSILON {
                    found.parallel_items.push((id, parent_top, item_top, fub, false));
                }
            }
            self.collect_parallel_item_monolithics(id, item_top, found, false);
            self.collect_item_breaks(id, item_top, item_bottom, &style, layout, found, trims);
        }
    }

    fn collect_inline_root_lines(
        item: &crate::Node,
        item_id: crate::NodeId,
        item_top: f32,
        layout: &taffy::Layout,
        allow_first: bool,
        out: &mut Vec<(crate::NodeId, bool, Vec<(f32, f32)>)>,
    ) {
        if let Some(text) = item.element_data().and_then(|e| e.inline_layout_data.as_deref()) {
            let origin = item_top + layout.padding.top + layout.border.top + text.block_offset;
            let scale = text.layout.scale();
            let lines: Vec<(f32, f32)> = text
                .layout
                .lines()
                .filter(|line| !line.text_range().is_empty() || line.items().next().is_some())
                .map(|line| {
                    let m = line.metrics();
                    (origin + m.block_min_coord / scale, origin + m.block_max_coord / scale)
                })
                .collect();
            if lines.len() > 1 || (allow_first && !lines.is_empty()) {
                out.push((item_id, allow_first, lines));
            }
        }
    }

    /// pyro: collects monolithic direct block children of a side-by-side flex/grid item so
    /// `compute_multicol_layout` can push them to the next column boundary via `spanner_floors`.
    fn collect_parallel_item_monolithics(&self, item_id: crate::NodeId, item_top: f32, found: &mut Found, push_overflow: bool) {
        let item = &self.nodes[item_id];
        if item.flags.is_inline_root() {
            if found.parallel_lanes
                && item.primary_styles().is_some_and(|s| s.get_position().height.is_auto())
            {
                Self::collect_inline_root_lines(item, item_id, item_top, item.unrounded_layout(), true, &mut found.parallel_inline_items);
            }
            return;
        }
        let children = item.layout_children.borrow();
        let Some(children) = children.as_deref() else { return };
        for &child_id in children {
            let child = &self.nodes[child_id];
            if child.is_out_of_flow() {
                continue;
            }
            let Some(style) = child.primary_styles() else { continue };
            if style.get_box().display.is_none() || style.clone_float() != Float::None {
                continue;
            }
            let avoid_inside = avoids_column_break_inside(&style);
            if (!fragmentable(child, &style)
                && !fragmentable_flex_or_grid(child, &style)
                && !(child.flags.is_table_root() && !avoid_inside))
                || avoid_inside
            {
                let layout = child.unrounded_layout();
                let child_top = item_top + layout.location.y;
                let child_bottom = child_top + layout.size.height;
                let item_bottom = item_top + item.unrounded_layout().size.height;
                let overflowing_constrained = !avoid_inside
                    && item_bottom > item_top + EPSILON
                    && child_top < item_bottom - EPSILON
                    && child_bottom > item_bottom + EPSILON;
                if child_bottom > child_top + EPSILON && !overflowing_constrained {
                    found.parallel_items.push((child_id, item_top, child_top, child_bottom, avoid_inside));
                }
                if push_overflow && !avoid_inside && !fragmentable(child, &style) && held_whole(child, &style) && child_bottom > child_top + EPSILON {
                    found.parallel_monolithic_overflows.push((child_id, child_top, child_bottom));
                }
            }
        }
    }

    /// pyro: bottom of the first breakable unit inside box `id` (whose border box starts at `top`),
    /// used when `break-before: avoid` propagates out of a container box.
    /// pyro: per-line stretch slack `(content_h - total_unstretched_h) / rows.len()` for a
    /// definite-height row-flex container with `align-content: normal | stretch`.
    fn row_flex_stretch_slack(&self, flex_id: crate::NodeId) -> Option<f32> {
        use style::computed_values::flex_direction::T as FlexDirection;
        use style::values::computed::FlexWrap;
        use style::values::specified::align::AlignFlags;
        let node = &self.nodes[flex_id];
        let style = node.primary_styles()?;
        if style.clone_display().inside() != DisplayInside::Flex {
            return None;
        }
        let pos = style.get_position();
        if pos.height.is_auto()
            || !matches!(pos.flex_direction, FlexDirection::Row | FlexDirection::RowReverse)
            || !pos.flex_wrap.intersects(FlexWrap::WRAP | FlexWrap::WRAP_REVERSE)
            || !matches!(pos.align_content.primary(), AlignFlags::NORMAL | AlignFlags::STRETCH)
        {
            return None;
        }
        let layout = node.unrounded_layout();
        let content_h = (layout.size.height - layout.border.top - layout.border.bottom - layout.padding.top - layout.padding.bottom).max(0.0);
        let row_gap = match &pos.row_gap {
            LengthPercentageOrNormal::Normal => 0.0,
            LengthPercentageOrNormal::LengthPercentage(lp) => lp.0.resolve(Length::new(content_h)).px().max(0.0),
        };
        let children = node.layout_children.borrow();
        let mut items: Vec<(f32, f32, f32, f32)> = children
            .as_deref()?
            .iter()
            .filter_map(|&cid| {
                let c = &self.nodes[cid];
                if c.is_out_of_flow() || c.primary_styles().is_none_or(|s| s.get_box().display.is_none()) {
                    return None;
                }
                let l = c.unrounded_layout();
                Some((l.location.y - l.margin.top, l.location.y + l.size.height + l.margin.bottom, l.location.x, l.location.x + l.size.width))
            })
            .collect();
        items.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut rows: Vec<(f32, f32, Vec<(f32, f32)>)> = Vec::new();
        for (top, bottom, left, right) in items {
            match rows.last_mut() {
                Some(row)
                    if !row.2.iter().any(|&(pl, pr)| pl < right - EPSILON && left < pr - EPSILON)
                        && (top < row.1 - EPSILON || (bottom - top <= EPSILON && top <= row.1 + EPSILON)) =>
                {
                    row.0 = row.0.min(top);
                    row.1 = row.1.max(bottom);
                    row.2.push((left, right));
                }
                _ => rows.push((top, bottom, vec![(left, right)])),
            }
        }
        if rows.len() <= 1 {
            return None;
        }
        let unstretched_h: f32 = rows.iter().map(|r| r.1 - r.0).sum::<f32>() + row_gap * (rows.len() - 1) as f32;
        let slack = (content_h - unstretched_h) / rows.len() as f32;
        (slack > EPSILON).then_some(slack)
    }

    fn first_unit_bottom(&self, id: crate::NodeId, top: f32) -> f32 {
        let mut at = id;
        let mut cur_top = top;
        for _ in 0..8 {
            let node = &self.nodes[at];
            if node.flags.is_inline_root() {
                if let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) {
                    let layout = node.unrounded_layout();
                    let origin = cur_top + layout.border.top + layout.padding.top;
                    let scale = self.viewport.scale();
                    if let Some(line) = text.layout.lines().find(|line| !line.text_range().is_empty() || line.items().next().is_some()) {
                        return (origin + line.metrics().block_max_coord / scale).max(cur_top);
                    }
                }
                return cur_top;
            }
            let children_ref = node.layout_children.borrow();
            let Some(children) = children_ref.as_deref() else { return cur_top };
            let first = children
                .iter()
                .filter(|&&c| {
                    let n = &self.nodes[c];
                    !n.is_out_of_flow() && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
                })
                .min_by(|&&a, &&b| {
                    self.nodes[a].unrounded_layout().location.y.total_cmp(&self.nodes[b].unrounded_layout().location.y)
                })
                .copied();
            drop(children_ref);
            let Some(first) = first else { return cur_top };
            let child = &self.nodes[first];
            let layout = child.unrounded_layout();
            let child_top = cur_top + layout.location.y;
            let child_bottom = child_top + layout.size.height;
            let is_leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                && !child.flags.is_inline_root();
            if is_leaf {
                return child_bottom;
            }
            at = first;
            cur_top = child_top;
        }
        cur_top
    }

    fn first_unit_is_held_whole(&self, id: crate::NodeId) -> bool {
        let mut at = id;
        for _ in 0..8 {
            let node = &self.nodes[at];
            if node.flags.is_inline_root() {
                return false;
            }
            let children_ref = node.layout_children.borrow();
            let Some(children) = children_ref.as_deref() else { return false };
            let first = children
                .iter()
                .filter(|&&c| {
                    let n = &self.nodes[c];
                    !n.is_out_of_flow() && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
                })
                .min_by(|&&a, &&b| {
                    self.nodes[a].unrounded_layout().location.y.total_cmp(&self.nodes[b].unrounded_layout().location.y)
                })
                .copied();
            drop(children_ref);
            let Some(first) = first else { return false };
            let child = &self.nodes[first];
            if let Some(style) = child.primary_styles()
                && held_whole(child, &style)
            {
                return true;
            }
            let is_leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                && !child.flags.is_inline_root();
            if is_leaf {
                return false;
            }
            at = first;
        }
        false
    }

    /// pyro: top of the last breakable unit inside box `id` (whose border box is `top..bottom`),
    /// used when `break-after: avoid` propagates out of a container box.
    fn last_unit_top(&self, id: crate::NodeId, top: f32, bottom: f32) -> f32 {
        let mut at = id;
        let mut cur_top = top;
        for _ in 0..8 {
            let node = &self.nodes[at];
            if node.flags.is_inline_root() {
                if let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_deref()) {
                    let layout = node.unrounded_layout();
                    let origin = cur_top + layout.border.top + layout.padding.top;
                    let scale = self.viewport.scale();
                    if let Some(line) = text.layout.lines().last() {
                        return (origin + line.metrics().block_min_coord / scale).min(bottom);
                    }
                }
                return bottom;
            }
            let children_ref = node.layout_children.borrow();
            let Some(children) = children_ref.as_deref() else { return bottom };
            let last = children
                .iter()
                .filter(|&&c| {
                    let n = &self.nodes[c];
                    !n.is_out_of_flow() && n.primary_styles().is_some_and(|s| !s.get_box().display.is_none())
                })
                .max_by(|&&a, &&b| {
                    let la = self.nodes[a].unrounded_layout();
                    let lb = self.nodes[b].unrounded_layout();
                    (la.location.y + la.size.height).total_cmp(&(lb.location.y + lb.size.height))
                })
                .copied();
            drop(children_ref);
            let Some(last) = last else { return bottom };
            let child = &self.nodes[last];
            let layout = child.unrounded_layout();
            let child_top = cur_top + layout.location.y;
            let is_leaf = child.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                && !child.flags.is_inline_root();
            if is_leaf {
                return child_top;
            }
            at = last;
            cur_top = child_top;
        }
        bottom
    }

    /// pyro: collects breaks inside a table box (CSS Tables 3 § 4.1).
    #[allow(clippy::too_many_arguments)]
    fn collect_table_breaks(
        &self,
        child_id: crate::NodeId,
        child_top: f32,
        child_bottom: f32,
        style: &ComputedValues,
        layout: &taffy::Layout,
        found: &mut Found,
        trims: (bool, bool),
    ) {
        use style::values::computed::BreakBetween as B;
        if style.get_border().box_decoration_break == style::values::computed::BoxDecorationBreak::Clone {
            self.record_fragmentable_decorations(child_id, style, layout, child_top, child_bottom, found);
        }
        let mut has_captions = false;
        let mut caption_ranges: Vec<(f32, f32, f32, f32)> = Vec::new();
        let mut prev_cap: Option<(f32, f32, f32, bool)> = None;
        let forces = |b: B| matches!(b, B::Column | B::Always);
        let avoids = |b: B| matches!(b, B::Avoid | B::AvoidColumn);
        let table_children = self.nodes[child_id].layout_children.borrow().clone();
        if let Some(table_children) = table_children {
            for cap_id in table_children {
                let cap = &self.nodes[cap_id];
                if cap.is_out_of_flow() {
                    continue;
                }
                let Some(cap_style) = cap.primary_styles() else { continue };
                if cap_style.clone_display().outside() != DisplayOutside::TableCaption {
                    continue;
                }
                has_captions = true;
                let cap_layout = cap.unrounded_layout();
                let cap_top = child_top + cap_layout.location.y;
                let cap_bottom = cap_top + cap_layout.size.height;
                caption_ranges.push((cap_top, cap_bottom, cap_layout.margin.top.max(0.0), cap_layout.margin.bottom.max(0.0)));
                let cb = cap_style.get_box();
                let cap_leaf = cap.layout_children.borrow().as_deref().is_none_or(|c| c.is_empty())
                    && !cap.flags.is_inline_root();
                if let Some((prev_bottom, prev_margin, prev_unit_top, prev_avoid_after)) = prev_cap {
                    if forces(cb.break_before) {
                        found.forced.push(cap_top - cap_layout.margin.top.max(0.0));
                    }
                    if (avoids(cb.break_before) || prev_avoid_after) && cap_top >= prev_bottom - EPSILON {
                        let end = if cap_leaf { cap_bottom } else { self.first_unit_bottom(cap_id, cap_top) };
                        found.strict.push((
                            prev_unit_top.min(prev_bottom.min(cap_top) - 2.0 * EPSILON),
                            end.max(cap_top + 2.0 * EPSILON),
                        ));
                    }
                    if cap_top >= prev_bottom {
                        let margin = prev_margin.max(cap_layout.margin.top).max(0.0);
                        let gap_start = (cap_top - margin).max(prev_bottom);
                        if cap_top > gap_start + EPSILON {
                            found.gaps.push((gap_start, cap_top));
                        }
                    }
                }
                let cap_unit_top = if cap_leaf { cap_top } else { self.last_unit_top(cap_id, cap_top, cap_bottom) };
                prev_cap = Some((cap_bottom, cap_layout.margin.bottom, cap_unit_top, avoids(cb.break_after)));
                found.bottom = found.bottom.max(cap_bottom);
                if fragmentable(cap, &cap_style) {
                    self.record_fragmentable_decorations(cap_id, &cap_style, cap_layout, cap_top, cap_bottom, found);
                    crate::util::ensure_stack(|| self.collect_breaks(cap_id, cap_top, found, None, trims));
                } else {
                    found.strict.push((cap_top, cap_bottom));
                    found.loose.push((cap_top, cap_bottom));
                    if held_whole(cap, &cap_style) {
                        found.whole.push((cap_top, cap_bottom));
                    }
                }
            }
        }
        let bands = self.table_row_bands(child_id, child_top);
        if bands.is_empty() {
            if !has_captions {
                found.strict.push((child_top, child_bottom));
                found.loose.push((child_top, child_bottom));
            }
            return;
        }
        let mut table_box_top = child_top;
        let mut table_box_bottom = child_bottom;
        let last_band_end = bands[bands.len() - 1].1;
        for &(cap_top, cap_bottom, cap_m_top, cap_m_bot) in &caption_ranges {
            if cap_bottom <= bands[0].0 + EPSILON {
                table_box_top = table_box_top.max((cap_bottom + cap_m_bot).min(bands[0].0));
            }
            if cap_top >= last_band_end - EPSILON {
                table_box_bottom = table_box_bottom.min((cap_top - cap_m_top).max(last_band_end));
            }
        }
        let contains_layout = style
            .get_box()
            .used_containment()
            .contains(style::values::specified::box_::Contain::LAYOUT);

        let container_vertical = found
            .container
            .and_then(|c| self.nodes[c].primary_styles())
            .is_some_and(|s| s.writing_mode.is_vertical());
        let mut parts = if style.writing_mode.is_vertical() != container_vertical {
            Vec::new()
        } else {
            self.table_cell_cuts(child_id, child_top, container_vertical)
        };
        let band_of = |top: f32| bands.iter().position(|b| top >= b.0 - EPSILON && top < b.1 - EPSILON);
        let mut band_cells = vec![0usize; bands.len()];
        for &(_, cell_top, _, _) in &parts {
            if let Some(band) = band_of(cell_top) {
                band_cells[band] += 1;
            }
        }
        let mut whole_bands = vec![false; bands.len()];
        for &(_, cell_top, whole, mono) in &parts {
            if let Some(band) = band_of(cell_top)
                && (whole || (mono && band_cells[band] > 1))
            {
                whole_bands[band] = true;
            }
        }
        for part in parts.iter_mut() {
            part.2 |= band_of(part.1).is_some_and(|band| whole_bands[band]);
        }

        // Collect per-band break-before / break-after from cells, rows, and row groups.
        let mut band_force_before = vec![false; bands.len()];
        let mut band_force_after = vec![false; bands.len()];
        let mut band_avoid_before = vec![false; bands.len()];
        let mut band_avoid_after = vec![false; bands.len()];
        let mut group_range: std::collections::HashMap<crate::NodeId, (usize, usize)> = std::collections::HashMap::new();
        for &(cell_id, cell_top, _, _) in &parts {
            let Some(band) = band_of(cell_top) else { continue };
            let cell = &self.nodes[cell_id];
            if let Some(cs) = cell.primary_styles() {
                let b = cs.get_box();
                let cl = b.used_containment().contains(style::values::specified::box_::Contain::LAYOUT);
                if forces(b.break_before) || (!cl && self.first_descendant_forces_break(cell_id)) {
                    band_force_before[band] = true;
                }
                if forces(b.break_after) || (!cl && self.last_descendant_forces_break_after(cell_id)) {
                    band_force_after[band] = true;
                }
                if avoids(b.break_before) || (!cl && self.first_descendant_avoids_break(cell_id)) {
                    band_avoid_before[band] = true;
                }
                if avoids(b.break_after) || (!cl && self.last_descendant_avoids_break_after(cell_id)) {
                    band_avoid_after[band] = true;
                }
            }
            if let Some(cell_parts) = self.table_cell_parts(cell_id) {
                if let Some(row_id) = cell_parts[1]
                    && let Some(rs) = self.nodes[row_id].primary_styles()
                {
                    let b = rs.get_box();
                    if forces(b.break_before) { band_force_before[band] = true; }
                    if forces(b.break_after) { band_force_after[band] = true; }
                    if avoids(b.break_before) { band_avoid_before[band] = true; }
                    if avoids(b.break_after) { band_avoid_after[band] = true; }
                }
                if let Some(group_id) = cell_parts[0] {
                    group_range
                        .entry(group_id)
                        .and_modify(|r| { r.0 = r.0.min(band); r.1 = r.1.max(band); })
                        .or_insert((band, band));
                }
            }
        }
        for (group_id, (first_band, last_band)) in group_range {
            if let Some(gs) = self.nodes[group_id].primary_styles() {
                let b = gs.get_box();
                if forces(b.break_before) { band_force_before[first_band] = true; }
                if forces(b.break_after) { band_force_after[last_band] = true; }
                if avoids(b.break_before) { band_avoid_before[first_band] = true; }
                if avoids(b.break_after) { band_avoid_after[last_band] = true; }
            }
        }
        for b in 0..bands.len() {
            if band_force_before[b] {
                if b == 0 {
                    if !contains_layout {
                        found.forced.push(child_top - layout.margin.top.max(0.0));
                    }
                } else {
                    found.forced.push(bands[b].0);
                }
            }
            if band_force_after[b] {
                if b + 1 == bands.len() {
                    if !contains_layout {
                        found.forced_after.push(child_bottom + layout.margin.bottom.max(0.0));
                    }
                } else {
                    found.forced.push(bands[b].1);
                    found.forced_row_ends.push(bands[b].1);
                }
            }
            if b > 0 {
                if band_avoid_before[b] || band_avoid_after[b - 1] {
                    let from = if whole_bands[b - 1] { bands[b - 1].0 } else { bands[b - 1].1 - 2.0 * EPSILON };
                    let to = if whole_bands[b] { bands[b].1 } else { bands[b].0 + 2.0 * EPSILON };
                    found.strict.push((from.min(bands[b - 1].1 - 2.0 * EPSILON), to.max(bands[b].0 + 2.0 * EPSILON)));
                }
                if bands[b].0 > bands[b - 1].1 + EPSILON {
                    found.gaps.push((bands[b - 1].1, bands[b].0));
                }
            }
        }

        let spacing_y = if style.get_inherited_table().border_collapse
            == style::computed_values::border_collapse::T::Separate
        {
            style.get_inherited_table().border_spacing.vertical().to_f32_px()
        } else {
            0.0
        };
        let trailing_spacing_only = spacing_y > EPSILON
            && layout.border.bottom + layout.padding.bottom <= EPSILON
            && table_box_bottom > bands[bands.len() - 1].1 + EPSILON
            && table_box_bottom - bands[bands.len() - 1].1 <= spacing_y + 1.0;
        if trailing_spacing_only {
            found.gaps.push((bands[bands.len() - 1].1, table_box_bottom));
        }

        if parts.is_empty() {
            for &band in &bands {
                found.strict.push(band);
                found.loose.push(band);
            }
            found.strict.push((table_box_top, bands[0].1));
            if !trailing_spacing_only {
                found.strict.push((bands[bands.len() - 1].0, table_box_bottom));
            }
        } else {
            for &(cell_id, cell_top, whole, _) in &parts {
                let cell_layout = self.nodes[cell_id].unrounded_layout();
                let cell_bottom = cell_top + cell_layout.size.height;
                let cell_parallel = band_of(cell_top).is_some_and(|band| band_cells[band] > 1);
                if cell_parallel {
                    self.collect_parallel_item_monolithics(cell_id, cell_top, found, true);
                }
                if whole {
                    found.strict.push((cell_top, cell_bottom));
                    found.loose.push((cell_top, cell_bottom));
                    continue;
                }
                let head = (cell_top, cell_top + cell_layout.border.top + cell_layout.padding.top + 2.0 * EPSILON);
                let tail = (cell_bottom - cell_layout.border.bottom - cell_layout.padding.bottom - 2.0 * EPSILON, cell_bottom);
                for range in [head, tail] {
                    if range.1 > range.0 + 3.0 * EPSILON {
                        found.strict.push(range);
                        found.loose.push(range);
                        found.whole.push(range);
                    }
                }
                let prev_parallel = found.parallel;
                let prev_parallel_cell = found.in_parallel_table_cell;
                let prev_parallel_end = found.parallel_end;
                if cell_parallel {
                    found.parallel = true;
                    found.in_parallel_table_cell = true;
                    found.parallel_end = found.parallel_end.max(cell_bottom);
                }
                crate::util::ensure_stack(|| self.collect_breaks(cell_id, cell_top, found, None, trims));
                found.parallel = prev_parallel;
                found.in_parallel_table_cell = prev_parallel_cell;
                found.parallel_end = prev_parallel_end;
            }
            let last = bands.len() - 1;
            let leading_row_gap = bands[0].0 - table_box_top > layout.border.top + layout.padding.top + spacing_y + 1.0;
            if !leading_row_gap {
                found.strict.push((table_box_top, if whole_bands[0] { bands[0].1 } else { bands[0].0 + 2.0 * EPSILON }));
            }
            if !trailing_spacing_only {
                found.strict.push((if whole_bands[last] { bands[last].0 } else { bands[last].1 - 2.0 * EPSILON }, table_box_bottom));
            }
        }
        if let Some(mut repeat) = self.table_repeated_sections(child_id, child_top, found.container) {
            repeat.top = table_box_top;
            repeat.bottom = table_box_bottom;
            found.repeats.push(repeat);
        }
    }
}

/// What [`BaseDocument::collect_breaks`] finds in a strip (see [`Breaks`]).
#[derive(Default)]
struct Found {
    parallel_end: f32,
    fixed_columns: bool,
    nested_in_multicol: bool,
    in_oof: bool,
    in_parallel_flex_row: bool,
    in_parallel_breaking_flex_row: bool,
    in_parallel_table_cell: bool,
    parallel: bool,
    /// Zero-height overflowing tail with no following parallel sibling (`overflow_parents`).
    parallel_tail: bool,
    parallel_lanes: bool,
    in_grid_item: bool,
    suppress_whole: bool,
    parallel_floats: Vec<(crate::NodeId, f32, f32, f32, f32, bool)>,
    parallel_items: Vec<(crate::NodeId, f32, f32, f32, bool)>,
    parallel_row_avoid_items: Vec<(crate::NodeId, f32, f32, f32)>,
    parallel_monolithic_overflows: Vec<(crate::NodeId, f32, f32)>,
    parallel_inline_items: Vec<(crate::NodeId, bool, Vec<(f32, f32)>)>,
    forced_parallel_items: Vec<(crate::NodeId, f32, f32, Option<f32>)>,
    deferred_whole: Vec<(crate::NodeId, f32, f32, bool)>,
    forced_lane_min_height: f32,
    strict: Vec<(f32, f32)>,
    avoid_joins: Vec<(f32, f32, f32)>,
    widows_orphans: Vec<(f32, f32)>,
    /// pyro: see [`Breaks::whole`].
    whole: Vec<(f32, f32)>,
    /// pyro: see [`Breaks::constrained_whole`].
    constrained_end: Option<f32>,
    constrained_whole: Vec<(f32, f32, f32)>,
    /// pyro: see [`Breaks::nested`].
    nested: Vec<(crate::NodeId, f32)>,
    /// pyro: see [`BaseDocument::multicol_breaks`].
    nested_breakable: bool,
    /// pyro: the multi-column container whose strip this is.
    container: Option<crate::NodeId>,
    loose: Vec<(f32, f32)>,
    gaps: Vec<(f32, f32)>,
    alignment_gaps: Vec<(f32, f32)>,
    interior_gaps: Vec<(f32, f32)>,
    /// pyro: see [`Breaks::trims`].
    trims: Vec<(f32, f32, f32, f32)>,
    /// pyro: see [`Breaks::forced`]; `forced_after` from `break-after` (dropped after the last child).
    forced: Vec<f32>,
    balance_forced: Vec<f32>,
    forced_after: Vec<f32>,
    forced_at_start: bool,
    forced_row_ends: Vec<f32>,
    parallel_break_after: bool,
    overlapping_starts: Vec<FlowContinuation>,
    overflow_breaks: Vec<FlowContinuation>,
    overflow_parents: Vec<FlowContinuation>,
    definite_boxes: Vec<(crate::NodeId, f32, f32)>,
    column_flex_expandable: Vec<(crate::NodeId, f32, f32, f32)>,
    overflow_continuations: std::collections::HashMap<crate::NodeId, f32>,
    parallel_margins: Vec<(crate::NodeId, usize, f32, f32)>,
    parallel_lane_gaps: Vec<(Vec<crate::NodeId>, f32, f32)>,
    grid_nodes: Vec<(crate::NodeId, Option<crate::NodeId>, f32, bool)>,
    fragmentainer_height: Option<f32>,
    /// The floats' block ranges.
    floats: Vec<(f32, f32)>,
    /// pyro: see [`Breaks::baselines`].
    baselines: Vec<(f32, Option<f32>, f32)>,
    orphan_groups: Vec<(Vec<(f32, f32)>, usize)>,
    /// pyro: see [`Breaks::clones`].
    clones: Vec<(f32, f32, f32, f32)>,
    /// pyro: see [`Breaks::repeats`].
    repeats: Vec<Repeat>,
    /// The furthest bottom of a box or line.
    bottom: f32,
    /// The furthest bottom of an out-of-flow box (never extends auto-height containers).
    oof_bottom: f32,
    /// The furthest bottom margin edge of the container's children.
    flow_end: f32,
}

/// pyro: whether `style`'s `break-inside` avoids column breaks (`avoid`, `avoid-column`; not
/// `avoid-page`, which is for pages only: CSS Fragmentation 3 § 3.2).
pub(crate) fn avoids_column_break_inside(style: &ComputedValues) -> bool {
    matches!(style.get_box().break_inside, BreakWithin::Avoid | BreakWithin::AvoidColumn)
}

/// pyro: whether multi-column container `node` would be fragmentable if it were no multi-column
/// container (see [`fragmentable`]).
fn fragmentable_but_multicol(node: &crate::Node, style: &ComputedValues) -> bool {
    fragmentable_as(node, style, true)
}

/// Whether a break may go through `node`'s box (a block container that is no scroll container,
/// replaced element, form control or nested multi-column container); others are monolithic.
pub(super) fn fragmentable(node: &crate::Node, style: &ComputedValues) -> bool {
    fragmentable_as(node, style, false)
}

fn fragmentable_as(node: &crate::Node, style: &ComputedValues, multicol_ok: bool) -> bool {
    let Some(element) = node.element_data() else {
        return false;
    };
    if super::replaced::is_replaced(element) || element.text_input_data().is_some() || node.flags.is_table_root() {
        return false;
    }
    if matches!(&*element.name.local, "button" | "select" | "input" | "textarea") {
        return false;
    }
    let box_style = style.get_box();
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    if scrolls(box_style.overflow_x) || scrolls(box_style.overflow_y) || (!multicol_ok && is_multicol_style(style)) {
        return false;
    }
    // pyro: a box of size containment is monolithic (CSS Contain 2 § 3.1).
    if box_style.used_containment().contains(style::values::specified::box_::Contain::SIZE) {
        return false;
    }
    // pyro: so is one of a writing mode orthogonal to its parent's (an orthogonal flow is not
    // fragmented in its parent's block axis: CSS Writing Modes 3 § 7.3; Chromium; WPT css-multicol
    // `column-fill-balance-orthog-block-001`).
    let parent_vertical = node
        .layout_parent
        .get()
        .and_then(|parent| node.tree().get(parent))
        .and_then(|parent| parent.primary_styles().map(|s| s.writing_mode.is_vertical()));
    if parent_vertical.is_some_and(|vertical| vertical != style.writing_mode.is_vertical()) {
        return false;
    }
    matches!(style.clone_display().inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
}

/// pyro: whether `node` is a flex or grid container that may fragment across columns.
pub(super) fn fragmentable_flex_or_grid(node: &crate::Node, style: &ComputedValues) -> bool {
    let Some(element) = node.element_data() else {
        return false;
    };
    if super::replaced::is_replaced(element) || element.text_input_data().is_some() {
        return false;
    }
    let box_style = style.get_box();
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    if scrolls(box_style.overflow_x) || scrolls(box_style.overflow_y) || is_multicol_style(style) {
        return false;
    }
    if box_style.used_containment().contains(style::values::specified::box_::Contain::SIZE) {
        return false;
    }
    let parent_vertical = node
        .layout_parent
        .get()
        .and_then(|parent| node.tree().get(parent))
        .and_then(|parent| parent.primary_styles().map(|s| s.writing_mode.is_vertical()));
    if parent_vertical.is_some_and(|vertical| vertical != style.writing_mode.is_vertical()) {
        return false;
    }
    matches!(style.clone_display().inside(), DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes)
}

/// pyro: whether monolithic `node` is held whole by a column it is taller than: a scroll
/// container, a replaced element, a form control or a box of size containment, which Chromium
/// never slices in a multi-column container (WPT css-multicol `overflow-unsplittable-*`). The
/// other boxes pyro keeps from breaks (tables, flex and grid containers, nested multi-column
/// containers) are fragmented by Chromium, which a cut at the column's end comes closer to.
fn held_whole(node: &crate::Node, style: &ComputedValues) -> bool {
    let Some(element) = node.element_data() else {
        return false;
    };
    if super::replaced::is_replaced(element)
        || element.text_input_data().is_some()
        || matches!(&*element.name.local, "button" | "select" | "input" | "textarea")
    {
        return true;
    }
    let box_style = style.get_box();
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    scrolls(box_style.overflow_x)
        || scrolls(box_style.overflow_y)
        || box_style.used_containment().contains(style::values::specified::box_::Contain::SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attribute, DocumentConfig, DocumentMutator, qual_name};
    use blitz_traits::shell::{ColorScheme, Viewport};

    /// A `<div>` with the `style` attribute `.0` and the children `.1`.
    struct Div(String, Vec<Div>);

    fn div(css: &str, children: Vec<Div>) -> Div {
        Div(css.to_string(), children)
    }

    /// A document of these `<div>`s in its body (no margin), laid out in an 800 by 600 viewport.
    fn laid_out(body: Vec<Div>) -> BaseDocument {
        fn build(m: &mut DocumentMutator<'_>, d: Div) -> crate::NodeId {
            let id = m.create_element(qual_name!("div", html), vec![Attribute { name: qual_name!("style"), value: d.0 }]);
            let children: Vec<crate::NodeId> = d.1.into_iter().map(|c| build(m, c)).collect();
            m.append_children(id, &children);
            id
        }
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root = doc.root_node().id;
        let mut m = doc.mutate();
        let html = m.create_element(qual_name!("html", html), vec![]);
        let body_id = m.create_element(qual_name!("body", html), vec![Attribute { name: qual_name!("style"), value: "margin:0".into() }]);
        let children: Vec<crate::NodeId> = body.into_iter().map(|d| build(&mut m, d)).collect();
        m.append_children(body_id, &children);
        m.append_children(html, &[body_id]);
        m.append_children(root, &[html]);
        drop(m);
        doc.resolve(0.0);
        doc
    }

    /// How many column fragments each multi-column container of `doc` has (none: not listed).
    fn fragment_counts(doc: &BaseDocument) -> Vec<usize> {
        doc.nodes.iter().filter_map(|(_, node)| node.column_fragments().map(|c| c.fragments.len())).collect()
    }

    fn spanners(n: usize) -> Vec<Div> {
        (0..n).map(|_| div("column-span:all;height:1px", vec![])).collect()
    }

    #[test]
    fn spanner_neighbor_work_scales_with_siblings() {
        let work = |count, columns, heading_first| {
            let children = (0..count * 2).map(|index| if (index % 2 == 0) == heading_first {
                div("column-span:all;height:1px", vec![])
            } else { div("height:10px", vec![]) }).collect();
            SPANNER_VISITS.with(|visits| visits.set(0));
            let doc = laid_out(vec![div(&format!("width:120px;columns:{columns};gap:0"), children)]);
            assert!(!fragment_counts(&doc).is_empty());
            SPANNER_VISITS.with(|visits| visits.get())
        };
        for (columns, first) in [(2, false), (3, false), (2, true)] {
            let small = work(1000, columns, first);
            let large = work(4000, columns, first);
            assert!(small >= 2000 && large >= 8000 && large <= small * 4 + 16, "{small} -> {large}");
        }
    }

    /// pyro: a stacking context hoisted out of a multi-column container that is none (a `z-index`
    /// box a break goes through) is hit in each column that shows a piece of it, as it is painted
    /// there, and nowhere else.
    #[test]
    fn a_hoisted_box_in_columns_is_hit_where_it_is_painted() {
        // Columns 75px tall: the box is 50..150 in the strip, 50..75 of the first column (the
        // bottom of it) and the whole of the second.
        let mut doc = laid_out(vec![div(
            "columns:2;column-gap:0;width:200px",
            vec![div("height:50px", vec![]), div("position:relative;z-index:1;height:100px", vec![])],
        )]);
        let ids: Vec<crate::NodeId> = doc.nodes.iter().map(|(id, _)| id).collect();
        let z = *ids.last().unwrap();
        let hit = |doc: &mut BaseDocument, x: f32, y: f32| doc.hit(x, y).map(|h| h.node_id);
        assert_eq!(hit(&mut doc, 50.0, 60.0), Some(z), "its piece in the first column");
        assert_eq!(hit(&mut doc, 150.0, 30.0), Some(z), "its piece in the second column");
        assert_ne!(hit(&mut doc, 50.0, 120.0), Some(z), "not below the container, where the strip has it");
    }

    /// pyro: (hit order, with this module's document helpers) a positioned sibling after a flex
    /// container in one paint layer paints over the container's overflowing item, at the positioned
    /// level after the inline content the item paints with: it takes the hit there, the item's
    /// pre-pass (`Node::items_in_phases`) goes after it. Review cycle 3, finding 4.
    #[test]
    fn a_positioned_sibling_over_an_overflowing_flex_item_is_hit() {
        let mut doc = laid_out(vec![div(
            "overflow:hidden",
            vec![
                div("display:flex;height:50px", vec![div("width:100px;height:120px;align-self:flex-start", vec![])]),
                div("position:relative;height:100px", vec![]),
            ],
        )]);
        let ids: Vec<crate::NodeId> = doc.nodes.iter().map(|(id, _)| id).collect();
        let (item, next) = (ids[ids.len() - 2], ids[ids.len() - 1]);
        let hit = |doc: &mut BaseDocument, x: f32, y: f32| doc.hit(x, y).map(|h| h.node_id);
        assert_eq!(hit(&mut doc, 50.0, 90.0), Some(next), "the positioned sibling over the item");
        assert_eq!(hit(&mut doc, 50.0, 30.0), Some(item), "the item above the sibling");
    }

    /// pyro: (hit order) a miss through nested positioned wrappers, each beside a flex container
    /// whose items are hit in a pre-pass, tests each wrapper once: the pre-pass and the ordinary pass
    /// visited the positioned children both, 2^depth tests in all. Review cycle 4, finding 1.
    #[test]
    fn a_miss_through_nested_positioned_wrappers_beside_flex_items_is_linear() {
        fn nest(depth: usize) -> Div {
            let flex = div("display:flex;height:10px", vec![div("width:10px;height:10px", vec![])]);
            let inner = if depth == 0 { vec![flex] } else { vec![nest(depth - 1), flex] };
            div("position:relative;pointer-events:none;width:400px", inner)
        }
        let mut doc = laid_out(vec![div("overflow:hidden;pointer-events:none", vec![nest(18)])]);
        let boxes = doc.nodes.len();
        crate::util::HIT_CALLS.with(|calls| calls.set(0));
        let _ = doc.hit(200.0, 5.0);
        let calls = crate::util::HIT_CALLS.with(|calls| calls.get());
        assert!(calls <= 2 * boxes, "{calls} box tests for {boxes} boxes");
    }

    /// pyro: (hit order) a miss through flex containers nested in each other's items tests each
    /// box a bounded number of times (the item pre-pass and the ordinary pass must not each walk the
    /// whole nest). Review cycle 4, finding 1.
    #[test]
    fn a_miss_through_nested_flex_items_is_linear() {
        fn nest(depth: usize) -> Div {
            let inner = if depth == 0 { vec![] } else { vec![nest(depth - 1)] };
            div("display:flex;pointer-events:none;width:400px;min-height:10px", vec![div("width:400px;min-height:10px", inner)])
        }
        let mut doc = laid_out(vec![div("pointer-events:none", vec![nest(18)])]);
        let boxes = doc.nodes.len();
        crate::util::HIT_CALLS.with(|calls| calls.set(0));
        let _ = doc.hit(200.0, 5.0);
        let calls = crate::util::HIT_CALLS.with(|calls| calls.get());
        assert!(calls <= 3 * boxes, "{calls} box tests for {boxes} boxes");
    }

    /// pyro: (paint tree) many sibling inline opacity groups each keeping an absolutely positioned
    /// box are restored to their owners and their context in work linear in the boxes: tree order is
    /// numbered once, not searched in sibling lists per comparison. Review cycle 4, finding 2.
    #[test]
    fn many_inline_owners_restore_in_linear_tree_order_work() {
        let groups: Vec<Div> =
            (0..2000).map(|_| div("display:inline;opacity:.9", vec![div("position:absolute;width:1px;height:1px", vec![])])).collect();
        crate::util::TREE_ORDER_COMPARISONS.with(|calls| calls.set(0));
        crate::util::TREE_ORDER_WALKS.with(|walks| walks.set(0));
        let doc = laid_out(vec![div("width:390px", groups)]);
        let boxes = doc.nodes.len();
        let comparisons = crate::util::TREE_ORDER_COMPARISONS.with(|calls| calls.get());
        let walks = crate::util::TREE_ORDER_WALKS.with(|walks| walks.get());
        assert!(comparisons <= 8 * boxes, "{comparisons} sibling-list entries searched for {boxes} boxes");
        assert!(walks <= 8 * boxes, "{walks} nodes numbered for {boxes} boxes");
    }

    /// pyro: (hit order) a miss in a wide flex container whose items are hit in a pre-pass (all
    /// `pointer-events: none`) takes child-list steps linear in its items: its second visit, for its
    /// own box, skipped its items by searching the item list for each. Review cycle 5, finding 2.
    #[test]
    fn a_miss_in_a_wide_flex_container_takes_linear_steps() {
        let items: Vec<Div> = (0..3000).map(|_| div("width:1px;height:10px;pointer-events:none", vec![])).collect();
        let mut doc = laid_out(vec![div("pointer-events:none", vec![div("display:flex;flex-wrap:wrap;width:400px;pointer-events:none", items)])]);
        let boxes = doc.nodes.len();
        crate::util::HIT_STEPS.with(|steps| steps.set(0));
        let _ = doc.hit(200.0, 5.0);
        let steps = crate::util::HIT_STEPS.with(|steps| steps.get());
        assert!(steps > 0 && steps <= 8 * boxes, "{steps} child-list steps for {boxes} boxes");
    }

    /// pyro: (hit order) text over a `z-index: -1` box behind it takes the hit: the negative
    /// z-index boxes paint under the inline content (CSS 2.1 Appendix E steps 3 and 7) and are hit
    /// after it. They were hit before the root's text. Review cycle 5, finding 3.
    #[test]
    fn text_over_a_negative_z_index_box_takes_the_hit() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root = doc.root_node().id;
        let mut m = doc.mutate();
        let html = m.create_element(qual_name!("html", html), vec![]);
        let body = m.create_element(qual_name!("body", html), vec![Attribute { name: qual_name!("style"), value: "margin:0".into() }]);
        let para = m.create_element(
            qual_name!("div", html),
            vec![Attribute { name: qual_name!("style"), value: "font:20px/20px monospace;width:400px;position:relative;z-index:0".into() }],
        );
        let text = m.create_text_node("XXXXXXXXXX");
        let behind = m.create_element(
            qual_name!("div", html),
            vec![Attribute { name: qual_name!("style"), value: "position:absolute;z-index:-1;left:0;top:0;width:400px;height:20px".into() }],
        );
        m.append_children(para, &[text, behind]);
        m.append_children(body, &[para]);
        m.append_children(html, &[body]);
        m.append_children(root, &[html]);
        drop(m);
        doc.resolve(0.0);
        let hit = doc.hit(10.0, 10.0).map(|h| h.node_id);
        assert!(hit.is_some_and(|hit| hit == text || hit == para), "the text (or its block), not the box behind it ({behind:?}): {hit:?}");
    }

    /// pyro: (inline effects) deeply nested faded inline boxes under a box that paints find which of them
    /// paint at their own entry in one walk up from the content: each faded box walked up to the root
    /// again (depth^2). Review cycle 5, finding 5.
    #[test]
    fn nested_faded_inlines_find_their_entries_in_one_walk() {
        fn nest(depth: usize) -> Div {
            let inner = if depth == 0 { vec![div("display:inline-block;width:10px;height:10px", vec![])] } else { vec![nest(depth - 1)] };
            div("display:inline;opacity:.9", inner)
        }
        // (One box that paints, at the top: each faded box below found it by walking all the way up.)
        let doc = laid_out(vec![div("width:400px", vec![div("display:inline;background:yellow", vec![nest(199)])])]);
        let leaf = doc.nodes.iter().map(|(id, _)| id).last().unwrap();
        let parent = doc.nodes[leaf].parent.unwrap();
        let root = doc.nodes.iter().map(|(id, _)| id).find(|&id| doc.nodes[id].flags.is_inline_root()).unwrap();
        crate::util::CHAIN_STEPS.with(|steps| steps.set(0));
        let chain = doc.inline_span_positioned_chain(parent, root);
        let steps = crate::util::CHAIN_STEPS.with(|steps| steps.get());
        assert_eq!(chain.len(), 200, "the faded boxes under a painted one");
        assert!(steps <= 2 * 205, "{steps} ancestor steps for 201 nested boxes");
    }

    /// pyro: a hoisted box is hit only where paint shows it: in the columns its strip range
    /// reaches, not in a spanner's row (paint leaves those out), even where it reaches into one.
    #[test]
    fn a_hoisted_box_is_not_hit_in_a_spanners_row() {
        // Two columns of 50px, then the spanner's row (50..80), then two columns of 25px: the box
        // runs from the first columns through the spanner into the last ones.
        let mut doc = laid_out(vec![div(
            "columns:2;column-gap:0;width:200px",
            vec![div(
                "position:relative;z-index:1",
                vec![div("height:100px", vec![]), div("column-span:all;height:30px", vec![]), div("height:50px", vec![])],
            )],
        )]);
        let ids: Vec<crate::NodeId> = doc.nodes.iter().map(|(id, _)| id).collect();
        let z = ids[ids.len() - 4];
        let inside: Vec<crate::NodeId> = ids[ids.len() - 4..].to_vec();
        let hit = |doc: &mut BaseDocument, x: f32, y: f32| doc.hit(x, y).map(|h| h.node_id);
        assert!(hit(&mut doc, 150.0, 25.0).is_some_and(|h| inside.contains(&h)), "its second column");
        assert!(hit(&mut doc, 150.0, 95.0).is_some_and(|h| inside.contains(&h)), "its last row's second column");
        let over_spanner = hit(&mut doc, 150.0, 65.0);
        assert!(!over_spanner.is_some_and(|h| inside.contains(&h)), "not over the spanner's row, where it is not painted: {over_spanner:?} (box {z:?})");
    }

    /// pyro: the runs that only measure containers make no more than `MEASURE_FRAGMENT_BUDGET`
    /// fragments in all, however often each is measured (grid items of a thousand columns each,
    /// measured for their tracks).
    #[test]
    fn measure_runs_are_held_to_their_budget() {
        // (Each measured twice: 1.2 million fragments unbounded.)
        let items: Vec<Div> = (0..600)
            .map(|_| div("column-count:1000;column-gap:0", vec![div("height:100000px", vec![])]))
            .collect();
        MEASURED_FRAGMENTS.with(|m| m.set(0));
        let doc = laid_out(vec![div("display:grid;grid-template-columns:repeat(6, auto);width:600px", items)]);
        let measured = MEASURED_FRAGMENTS.with(|m| m.get());
        assert!(measured > 0 && measured <= MEASURE_FRAGMENT_BUDGET, "{measured} fragments measured");
        assert!(fragment_counts(&doc).iter().sum::<usize>() <= COLUMN_FRAGMENT_BUDGET);
    }

    /// pyro: mapping a container's boxes into its columns (its scrollable overflow) visits the
    /// fragments each box reaches, not all of them per box: a short scroller with a box per
    /// column costs boxes, not boxes times columns.
    #[test]
    fn mapping_boxes_into_columns_visits_the_columns_they_reach() {
        let boxes: Vec<Div> = (0..2_000).map(|_| div("height:10px", vec![])).collect();
        MAPPED_FRAGMENTS.with(|m| m.set(0));
        let doc = laid_out(vec![div("columns:2;column-fill:auto;column-gap:0;height:10px;width:200px;overflow:auto", boxes)]);
        let mapped = MAPPED_FRAGMENTS.with(|m| m.get());
        assert!(fragment_counts(&doc).iter().any(|&c| c >= 2_000), "a column per box: {:?}", fragment_counts(&doc));
        assert!(mapped <= 20_000, "{mapped} fragments visited for 2000 boxes");
    }

    /// pyro: a hoisted box inside an `overflow: clip` box broken across the columns is hit in
    /// each column within that box's clip, as Chromium hits it and paint shows it (blitz-paint
    /// `draw_hoisted_children`, `hoisted_child_clips_to`), and not past the clip.
    #[test]
    fn a_hoisted_box_in_a_clipping_box_is_hit_within_the_clip() {
        let mut doc = laid_out(vec![div(
            "columns:2;column-gap:0;width:200px",
            vec![
                div("height:50px", vec![]),
                div("overflow:clip;height:100px", vec![div("position:relative;z-index:1;height:100px;width:150px", vec![])]),
            ],
        )]);
        let ids: Vec<crate::NodeId> = doc.nodes.iter().map(|(id, _)| id).collect();
        let z = *ids.last().unwrap();
        let hit = |doc: &mut BaseDocument, x: f32, y: f32| doc.hit(x, y).map(|h| h.node_id);
        assert_eq!(hit(&mut doc, 50.0, 60.0), Some(z), "its piece in the first column");
        assert_eq!(hit(&mut doc, 190.0, 30.0), Some(z), "its piece in the second column, inside the clip");
        assert_ne!(hit(&mut doc, 240.0, 30.0), Some(z), "not past the clip");
    }

    /// pyro: no more than `MAX_FRAGMENTS` per container, however its fragments are made.
    #[test]
    fn adjacent_spanners_are_held_to_the_fragment_cap() {
        let alone = laid_out(vec![div("columns:2;column-gap:0;width:400px", spanners(12_000))]);
        assert_eq!(fragment_counts(&alone), vec![MAX_FRAGMENTS], "a container of its own");
        // (Nested, of an auto height, in outer columns of a definite height: `nested_span_ctx`.)
        let nested = laid_out(vec![div(
            "columns:2;column-fill:auto;height:100px;width:400px",
            vec![div("columns:2;column-gap:0", spanners(12_000))],
        )]);
        let counts = fragment_counts(&nested);
        assert!(counts.iter().all(|&c| c <= MAX_FRAGMENTS), "{counts:?}");
        assert!(counts.contains(&MAX_FRAGMENTS), "the inner one reaches the cap: {counts:?}");
    }

    #[test]
    fn alternating_spanners_are_held_to_the_fragment_cap() {
        let sections = || -> Vec<Div> {
            (0..6_000).flat_map(|_| [div("height:20px", vec![]), div("column-span:all;height:1px", vec![])]).collect()
        };
        let alone = laid_out(vec![div("columns:2;column-gap:0;height:10px;width:400px", sections())]);
        assert_eq!(fragment_counts(&alone), vec![MAX_FRAGMENTS], "a container of its own");
        let nested = laid_out(vec![div(
            "columns:2;column-fill:auto;height:100px;width:400px",
            vec![div("columns:2;column-gap:0", sections())],
        )]);
        let counts = fragment_counts(&nested);
        assert!(counts.iter().all(|&c| c <= MAX_FRAGMENTS), "{counts:?}");
        assert!(counts.contains(&MAX_FRAGMENTS), "the inner one reaches the cap: {counts:?}");
    }

    #[test]
    fn nested_containers_are_held_to_the_fragment_cap() {
        // A thousand columns in each outer column, a pixel tall: rows without end (`nested_ctx`),
        // and rows of an explicit `column-height` (`nested_rows_ctx`).
        for inner in ["column-count:1000;column-gap:0", "column-count:1000;column-gap:0;column-height:1px;column-wrap:wrap"] {
            let doc = laid_out(vec![div(
                "columns:2;column-fill:auto;height:1px;width:400px",
                vec![div(inner, vec![div("height:100000000px", vec![])]), div(inner, vec![div("height:100000000px", vec![])])],
            )]);
            let counts = fragment_counts(&doc);
            assert!(counts.iter().all(|&c| c <= MAX_FRAGMENTS), "{inner}: {counts:?}");
            assert!(counts.iter().sum::<usize>() <= COLUMN_FRAGMENT_BUDGET, "{inner}: {counts:?}");
            // (A row of a thousand short of the cap stops there: the rest is its last column.)
            assert!(counts.iter().any(|&c| c > MAX_FRAGMENTS - 1000), "{inner}: an inner one reaches the cap: {counts:?}");
        }
    }

    /// pyro: no more than `COLUMN_FRAGMENT_BUDGET` in all, and none past it (no minimum each).
    #[test]
    fn many_containers_are_held_to_the_document_budget() {
        let containers: Vec<Div> = (0..30)
            .map(|_| div("columns:1;column-fill:auto;height:1px;width:10px", vec![div("height:100000px", vec![])]))
            .collect();
        let doc = laid_out(containers);
        let counts = fragment_counts(&doc);
        assert_eq!(counts.iter().sum::<usize>(), COLUMN_FRAGMENT_BUDGET, "{counts:?}");
        assert!(counts.iter().all(|&c| c <= MAX_FRAGMENTS), "{counts:?}");
        // (The containers past the budget have no fragments: not listed.)
        assert_eq!(counts.len(), COLUMN_FRAGMENT_BUDGET / MAX_FRAGMENTS, "{counts:?}");
    }

    fn breaks(strict: Vec<(f32, f32)>, loose: Vec<(f32, f32)>, end: f32) -> Breaks {
        Breaks {
            start: 0.0,
            end,
            inflow_end: end,
            strict: merge(strict.clone()),
            avoid_break: merge(strict),
            avoid_joins: Vec::new(),
            parallel_monolithic_overflows: Vec::new(),
            loose: merge(loose),
            whole_in_empty_columns: false,
            one_column_when_empty: false,
            suppress_whole_flag: false,
            whole: Vec::new(),
            constrained_whole: Vec::new(),
            gaps: Vec::new(),
            alignment_gaps: Vec::new(),
            interior_gaps: Vec::new(),
            trims: Vec::new(),
            forced: Vec::new(),
            balance_forced: Vec::new(),
            forced_at_start: false,
            forced_row_ends: Vec::new(),
            overflow_breaks: Vec::new(),
            overlapping_starts: Vec::new(),
            overflow_parents: Vec::new(),
            definite_boxes: Vec::new(),
            column_flex_expandable: Vec::new(),
            overflow_continuations: Default::default(),
            parallel_floats: Vec::new(),
            parallel_items: Vec::new(),
            parallel_row_avoid_items: Vec::new(),
            parallel_inline_items: Vec::new(),
            forced_parallel_items: Vec::new(),
            deferred_whole: Vec::new(),
            forced_lane_min_height: 0.0,
            parallel_margins: Vec::new(),
            parallel_lane_gaps: Vec::new(),
            grid_nodes: Vec::new(),
            fragmentainer_height: None,
            nested: Vec::new(),
            baselines: Vec::new(),
            orphan_groups: Vec::new(),
            clones: Vec::new(),
            repeats: Vec::new(),
        }
    }

    #[test]
    fn column_count_and_width() {
        // column-count: 3 in 340px with a 20px gap.
        assert_eq!(column_boxes(Some(3), None, 340.0, 20.0), (3, 100.0));
        // column-width: 100px in 300px, no gap: three.
        assert_eq!(column_boxes(None, Some(100.0), 300.0, 0.0), (3, 100.0));
        // column-width wider than the box: one column, the box's width.
        assert_eq!(column_boxes(None, Some(500.0), 300.0, 16.0), (1, 300.0));
        // Both: the count is a maximum.
        assert_eq!(column_boxes(Some(5), Some(100.0), 300.0, 0.0), (3, 100.0));
    }

    #[test]
    fn clone_box_columns_keep_room_for_repeated_edges() {
        // A box of `box-decoration-break: clone` over 0..170 with 15px of border and padding at
        // each end, in 100px columns: the first column ends 15px early (the box's repeated block-end
        // edge takes them), the second starts inside the box (15px of repeated block-start edge)
        // and holds the rest, which ends the box (WPT css-break `box-decoration-break-clone-001`).
        let mut b = breaks(vec![], vec![], 170.0);
        b.clones.push((0.0, 170.0, 15.0, 15.0));
        let run = b.fill(100.0, MAX_COLUMNS);
        assert_eq!(run.columns, vec![(0.0, 85.0), (85.0, 170.0)]);
        // No clone box in the strip: columns of the full height, as before.
        let plain = breaks(vec![], vec![], 170.0).fill(100.0, MAX_COLUMNS);
        assert_eq!(plain.columns, vec![(0.0, 100.0), (100.0, 170.0)]);
    }

    #[test]
    fn repeated_header_and_footer_take_room_in_each_column() {
        // A table over 0..280 with a header at 0..20 and a footer at 260..280 (both repeating), in
        // 100px columns: each column but the first starts under the header, each but the last ends
        // above the footer, which the real one is in the last (WPT css-break
        // `table/repeated-section/header-footer`).
        let mut b = breaks(vec![], vec![], 280.0);
        b.repeats.push(Repeat { top: 0.0, bottom: 280.0, header: Some((0.0, 20.0)), footer: Some((260.0, 280.0)) });
        let run = b.fill(100.0, MAX_COLUMNS);
        assert_eq!(run.columns, vec![(0.0, 80.0), (80.0, 140.0), (140.0, 200.0), (200.0, 280.0)]);
        // A column with no room for a row beside them repeats neither.
        assert_eq!(b.clone_room(100.0, 30.0), 0.0);
    }

    #[test]
    fn empty_box_balances_evenly() {
        // A 100px empty block in two columns: 50px each, cut in the middle.
        let b = breaks(vec![], vec![], 100.0);
        assert_eq!(b.balance(2, Some(100.0)), 50.0);
        let run = b.fill(50.0, MAX_COLUMNS);
        assert_eq!(run.columns, vec![(0.0, 50.0), (50.0, 100.0)]);
    }

    #[test]
    fn lines_break_between() {
        // Three 46px lines, orphans and widows 1: two columns of two lines and one.
        let lines = vec![(0.0, 46.0), (46.0, 92.0), (92.0, 138.0)];
        let b = breaks(lines.clone(), lines, 138.0);
        assert_eq!(b.balance(2, None), 92.0);
        assert_eq!(b.fill(92.0, MAX_COLUMNS).columns, vec![(0.0, 92.0), (92.0, 138.0)]);
    }

    #[test]
    fn orphans_and_widows_keep_short_paragraphs_together() {
        // Two lines with orphans and widows 2 cannot split: one column holds both.
        let lines = vec![(0.0, 20.0), (20.0, 40.0)];
        let mut strict = lines.clone();
        strict.push((0.0, 40.0));
        let b = breaks(strict, lines, 40.0);
        assert_eq!(b.balance(2, None), 40.0);
    }

    #[test]
    fn monolithic_taller_than_column_is_cut() {
        // A 300px monolithic box in 100px columns (column-fill: auto) is cut at each column end.
        let b = breaks(vec![(0.0, 300.0)], vec![(0.0, 300.0)], 300.0);
        let run = b.fill(100.0, MAX_COLUMNS);
        assert_eq!(run.columns, vec![(0.0, 100.0), (100.0, 200.0), (200.0, 300.0)]);
    }

    #[test]
    fn column_after_break_between_blocks_starts_at_next_block() {
        // Two 18px paragraphs, 16px margins: the second column starts at the second paragraph,
        // its top margin truncated.
        let lines = vec![(16.0, 34.0), (50.0, 68.0)];
        let mut b = breaks(lines.clone(), lines, 84.0);
        b.gaps = vec![(34.0, 50.0)];
        let run = b.fill(34.0, MAX_COLUMNS);
        assert_eq!(run.columns, vec![(0.0, 34.0), (50.0, 84.0)]);
        // A column that ends in the margins ends where they start.
        assert_eq!(b.fill(40.0, MAX_COLUMNS).columns, vec![(0.0, 34.0), (50.0, 84.0)]);
        assert_eq!(b.balance(2, None), 34.0);
    }

    fn column(start: f32, end: f32, x: f32, top: f32, offset: (f32, f32)) -> ColumnFragment {
        ColumnFragment {
            start,
            end,
            strip_end: end,
            x,
            width: 100.0,
            top,
            height: 100.0,
            offset: Point { x: offset.0, y: offset.1 },
            spanner: false,
            extended: 0.0,
            exact_x: f32::NAN,
            block_rounding_error: 0.0,
        }
    }

    #[test]
    fn fragments_map_both_ways() {
        let columns = ColumnFragments {
            consumed_by_owner: Default::default(),
            continuation_ends: Default::default(),
            fragment_inline_rects: Default::default(),
            run_wrappers: Default::default(),
            wrapper_initial_consumption: Default::default(),
            first_after_spanner: Default::default(),
            strip_end: f32::INFINITY,
            nested: None,
            pushed: false,
            repeated: Vec::new(),
            fragments: vec![
                column(f32::NEG_INFINITY, 100.0, 0.0, 0.0, (0.0, 0.0)),
                column(100.0, f32::INFINITY, 120.0, 0.0, (120.0, -100.0)),
            ],
        };
        assert_eq!(columns.strip_to_columns(Point { x: 10.0, y: 150.0 }), Point { x: 130.0, y: 50.0 });
        assert_eq!(columns.columns_to_strip(Point { x: 130.0, y: 50.0 }), Point { x: 10.0, y: 150.0 });
        // In the gap's second half: the second column.
        assert_eq!(columns.columns_to_strip(Point { x: 112.0, y: 10.0 }), Point { x: -8.0, y: 110.0 });
        // Below the first column: nothing of the strip; below the last: its overflow.
        assert_eq!(columns.columns_to_strip(Point { x: 50.0, y: 120.0 }).y, f32::MAX);
        assert_eq!(columns.columns_to_strip(Point { x: 170.0, y: 120.0 }), Point { x: 50.0, y: 220.0 });
        let rect = columns.map_rect(kurbo::Rect::new(0.0, 0.0, 100.0, 200.0), 1.0);
        assert_eq!(rect, kurbo::Rect::new(0.0, 0.0, 220.0, 100.0));
    }

    #[test]
    fn a_position_in_a_truncated_margin_is_in_the_column_after_the_break() {
        // The first column ends at 100 where a margin starts, the second starts past it at 120;
        // a third follows.
        let columns = ColumnFragments {
            consumed_by_owner: Default::default(),
            continuation_ends: Default::default(),
            fragment_inline_rects: Default::default(),
            run_wrappers: Default::default(),
            wrapper_initial_consumption: Default::default(),
            first_after_spanner: Default::default(),
            strip_end: f32::INFINITY,
            nested: None,
            pushed: false,
            repeated: Vec::new(),
            fragments: vec![
                column(f32::NEG_INFINITY, 100.0, 0.0, 0.0, (0.0, 0.0)),
                column(120.0, 220.0, 120.0, 0.0, (120.0, -120.0)),
                column(220.0, f32::INFINITY, 240.0, 0.0, (240.0, -220.0)),
            ],
        };
        // An empty box at the margin's start is in the second column, where what follows it is
        // shown (not in the last).
        assert_eq!(columns.strip_to_columns(Point { x: 10.0, y: 100.0 }), Point { x: 130.0, y: -20.0 });
        assert_eq!(columns.shift_at(110.0), (120.0, -120.0));
        assert_eq!(columns.shift_at(99.0), (0.0, 0.0));
        assert_eq!(columns.shift_at(230.0), (240.0, -220.0));
    }

    #[test]
    fn a_spanner_is_a_row_of_its_own() {
        // Two columns of 0..200, a 30px spanner at 200..230, then two columns of 230..430.
        let spanner = ColumnFragment {
            start: 200.0,
            end: 230.0,
            strip_end: 230.0,
            x: 0.0,
            width: 220.0,
            top: 100.0,
            height: 30.0,
            offset: Point { x: 0.0, y: -100.0 },
            spanner: true,
            extended: 0.0,
            exact_x: f32::NAN,
            block_rounding_error: 0.0,
        };
        let columns = ColumnFragments {
            continuation_ends: Default::default(),
            consumed_by_owner: Default::default(),
            fragment_inline_rects: Default::default(),
            run_wrappers: Default::default(),
            wrapper_initial_consumption: Default::default(),
            first_after_spanner: Default::default(),
            strip_end: f32::INFINITY,
            nested: None,
            pushed: false,
            repeated: Vec::new(),
            fragments: vec![
                column(f32::NEG_INFINITY, 100.0, 0.0, 0.0, (0.0, 0.0)),
                column(100.0, 200.0, 120.0, 0.0, (120.0, -100.0)),
                spanner,
                column(230.0, 330.0, 0.0, 130.0, (0.0, -100.0)),
                column(330.0, f32::INFINITY, 120.0, 130.0, (120.0, -200.0)),
            ],
        };
        assert_eq!(columns.strip_to_columns(Point { x: 10.0, y: 210.0 }), Point { x: 10.0, y: 110.0 });
        assert_eq!(columns.strip_to_columns(Point { x: 10.0, y: 340.0 }), Point { x: 130.0, y: 140.0 });
        assert_eq!(columns.columns_to_strip(Point { x: 200.0, y: 110.0 }), Point { x: 200.0, y: 210.0 });
        assert_eq!(columns.columns_to_strip(Point { x: 130.0, y: 140.0 }), Point { x: 10.0, y: 340.0 });
    }
}

/// pyro: the resolved top padding of `node` (its percentages against `basis`).
fn padding_top_of(node: &crate::Node, basis: Option<f32>) -> f32 {
    node.layout_style().padding().top.resolve_or_zero(basis, resolve_calc_value)
}
