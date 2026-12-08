//! pyro: scroll-driven animations (CSS Scroll-driven Animations 1). An animation whose
//! `animation-timeline` is `scroll()`, `view()` or a timeline name takes its progress from a scroll
//! position, not from time: this module resolves the timeline (its scroll container, axis and, for a
//! view progress timeline, its subject and insets) and the animation's attachment range
//! (`animation-range`), and gives the animation's progress through that range from the current scroll
//! offsets and the last layout (as browsers sample scroll timelines from the last layout).

use style::properties::ComputedValues;
use style::values::computed::animation::{AnimationRangeEnd, AnimationRangeStart, AnimationTimeline, ViewTimelineInset};
use style::values::computed::{LengthPercentage, LengthPercentageOrAuto};
use style::values::generics::animation::AnimationRangeValue;
use style::values::specified::animation::{ScrollAxis, Scroller, TimelineRangeName};
use style_traits::ToCss;

use crate::node::Node;
use crate::BaseDocument;
use blitz_traits::node_id::NodeId;

/// A resolved timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A scroll progress timeline of a scroll container.
    Scroll,
    /// A view progress timeline of `subject` in its nearest scroll container.
    View { subject: NodeId },
}

#[derive(Clone, Debug)]
struct Resolved {
    kind: Kind,
    /// The scroll container (`None`: the viewport, the root scroller).
    source: Option<NodeId>,
    /// Vertical (block axis of a horizontal writing mode, or `y`).
    vertical: bool,
    inset: Option<ViewTimelineInset>,
}

/// The scroll position, the scroll range and the scrollport size along an axis.
struct Scroll {
    offset: f64,
    max: f64,
    port: f64,
}

/// pyro: an animation's attachment range on its timeline, as scroll offsets.
pub(crate) struct Attachment {
    scroll: Scroll,
    start: f64,
    end: f64,
    /// The view timeline's named ranges (`None`: a scroll timeline, whose only range is the whole).
    view: Option<ViewRanges>,
}

impl Attachment {
    /// The place of `pct` percent of the range `name` (a keyframe selector's `entry 25%`) as a
    /// fraction of the attachment range: below 0 or above 1 outside it (Scroll-driven Animations 1,
    /// "named range keyframes"). A scroll timeline has the one range `cover`, its whole (NaN: none).
    pub(crate) fn keyframe_offset(&self, name: &TimelineRangeName, pct: f64) -> f64 {
        let (from, to) = match &self.view {
            Some(ranges) => ranges.named(name),
            None if matches!(name, TimelineRangeName::Cover) => (0.0, self.scroll.max),
            None => return f64::NAN,
        };
        (from + (to - from) * pct / 100.0 - self.start) / (self.end - self.start)
    }

    /// The progress of the animation through its attachment range: 0 at the range's start, 1 at its
    /// end (outside it below 0 or above 1), and whether the timeline is at its end (its scroll
    /// container scrolled to the end of its range), where an animation's active end is inclusive
    /// (Web Animations 2, the "at progress timeline boundary" of the after phase).
    pub(crate) fn progress(&self) -> (f64, bool) {
        let p = (self.scroll.offset - self.start) / (self.end - self.start);
        let p = if self.scroll.offset <= 0.0 && p < 0.0 && p > -1e-5 { 0.0 } else { p };
        (p, self.scroll.offset >= self.scroll.max && p <= 1.0 + 1e-5)
    }
}

/// The attachment range of the animation at `index` of `node`'s style (`style`: the node's, or its
/// pseudo-element's): `None` when its timeline is `auto` (time-based) or inactive, or the range has
/// no length.
pub(crate) fn attachment(doc: &BaseDocument, node: NodeId, style: &ComputedValues, index: usize) -> Option<Attachment> {
    let ui = style.get_ui();
    let count = ui.animation_timeline_count();
    if count == 0 {
        return None;
    }
    let timeline = ui.animation_timeline_at(index % count);
    let resolved = resolve(doc, node, &timeline)?;
    let scroll = scroll_of(doc, resolved.source, resolved.vertical)?;
    let start_count = ui.animation_range_start_count().max(1);
    let end_count = ui.animation_range_end_count().max(1);
    let range_start: AnimationRangeStart = ui.animation_range_start_at(index % start_count);
    let range_end: AnimationRangeEnd = ui.animation_range_end_at(index % end_count);
    let (start, end, view) = match resolved.kind {
        Kind::Scroll => {
            if scroll.max <= 0.0 {
                return None;
            }
            let whole = (0.0, scroll.max);
            (offset_in(&range_start.0, whole, whole, 0.0), offset_in(&range_end.0, whole, whole, 1.0), None)
        }
        Kind::View { subject } => {
            let ranges = view_ranges(doc, subject, &resolved, &scroll)?;
            (ranges.offset(&range_start.0, 0.0), ranges.offset(&range_end.0, 1.0), Some(ranges))
        }
    };
    if !(end - start).is_finite() || end - start <= 0.0 {
        return None;
    }
    Some(Attachment { scroll, start, end, view })
}

/// One inset of a script-made view progress timeline (`ViewTimeline` `inset`): `auto`, a length
/// (px) or a percentage of the scrollport (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InsetValue {
    Auto,
    Px(f64),
    Fraction(f64),
}

/// What a script `ScrollTimeline` (`subject: None`) or `ViewTimeline` reads: the scroll offset of its
/// scroll container now and the scroll offsets of its start and end (a scroll timeline: 0 and the
/// scroll range; a view timeline: its cover range), and the scroll container (`None`: the viewport).
/// `None` when inactive: no scroll container (a `source` that is not one), or no layout.
pub fn timeline_state(
    doc: &BaseDocument,
    source: Option<NodeId>,
    subject: Option<NodeId>,
    axis: ScrollAxis,
    inset: [InsetValue; 2],
) -> Option<(f64, f64, f64, Option<NodeId>)> {
    timeline_ranges(doc, source, subject, axis, inset).map(|s| (s.offset, s.start, s.end, s.source))
}

/// [`timeline_state`] with a view timeline's contain range and subject size (a scroll timeline: its
/// whole range and 0), for an animation's attachment range (`rangeStart`/`rangeEnd`).
#[derive(Clone, Copy, Debug)]
pub struct TimelineRanges {
    pub offset: f64,
    pub start: f64,
    pub end: f64,
    pub source: Option<NodeId>,
    pub contain: (f64, f64),
    pub subject_size: f64,
    pub scroll_max: f64,
}

pub fn timeline_ranges(
    doc: &BaseDocument,
    source: Option<NodeId>,
    subject: Option<NodeId>,
    axis: ScrollAxis,
    inset: [InsetValue; 2],
) -> Option<TimelineRanges> {
    match subject {
        None => {
            // The root element scrolls as the viewport, and so does a body that is not a scroll
            // container of its own (the quirks-mode `document.scrollingElement`).
            let source = source.filter(|&id| {
                id != doc.root_element().id
                    && doc.get_node(id).is_none_or(|n| {
                        !(n.data.is_element_with_tag_name(&markup5ever::local_name!("body"))
                            && (!is_scroll_container(n) || is_viewport_propagated_body(doc, n)))
                    })
            });
            let axis_node = match source {
                Some(id) => {
                    let n = doc.get_node(id)?;
                    if !is_scroll_container(n) {
                        return None;
                    }
                    n
                }
                None => doc.root_element(),
            };
            // (The viewport's `block` and `inline` are in its principal writing mode.)
            let vertical = if source.is_some() { vertical(axis_node, axis) } else { axis_is_vertical(axis, viewport_horizontal(doc)) };
            let scroll = scroll_of(doc, source, vertical)?;
            Some(TimelineRanges {
                offset: scroll.offset,
                start: 0.0,
                end: scroll.max,
                source,
                contain: (0.0, scroll.max),
                subject_size: 0.0,
                scroll_max: scroll.max,
            })
        }
        Some(subject) => {
            let n = doc.get_node(subject)?;
            n.primary_styles()?;
            // pyro: a subject that generates no box (`display: none`) makes the view timeline
            // inactive (Scroll-driven Animations § 4.2; WPT scroll-animations
            // `css/view-timeline-dynamic`), not one measured from its stale layout.
            if !n.has_boxes() {
                return None;
            }
            let (source, vertical) = scroller_on_axis(doc, n, axis);
            let lp = |v: InsetValue| match v {
                InsetValue::Auto => LengthPercentageOrAuto::Auto,
                InsetValue::Px(px) => LengthPercentageOrAuto::LengthPercentage(LengthPercentage::new_length(
                    style::values::computed::Length::new(px as f32),
                )),
                InsetValue::Fraction(f) => LengthPercentageOrAuto::LengthPercentage(LengthPercentage::new_percent(
                    style::values::computed::Percentage(f as f32),
                )),
            };
            let resolved = Resolved {
                kind: Kind::View { subject },
                source,
                vertical,
                inset: Some(ViewTimelineInset { start: lp(inset[0]), end: lp(inset[1]) }),
            };
            let scroll = scroll_of(doc, source, vertical)?;
            let ranges = view_ranges(doc, subject, &resolved, &scroll)?;
            let subject_size = ranges.entry_crossing.1 - ranges.entry_crossing.0;
            Some(TimelineRanges {
                offset: scroll.offset,
                start: ranges.cover.0,
                end: ranges.cover.1,
                source,
                contain: ranges.contain,
                subject_size,
                scroll_max: scroll.max,
            })
        }
    }
}

/// [`timeline_ranges`] of a CSS `scroll(nearest <axis>)` timeline of `target` (an element, or the
/// box of its `::before`/`::after`) as script reads it: the scroll container it resolves to now
/// (`block` and `inline` in the writing mode of the nearest scroll container; one that does not
/// scroll along the axis is passed over), so that a style change moves the timeline's source as it
/// moves the animation's.
pub fn nearest_timeline_ranges(doc: &BaseDocument, target: NodeId, axis: ScrollAxis) -> Option<TimelineRanges> {
    let n = doc.get_node(target)?;
    let (source, vertical) = scroller_on_axis(doc, n, axis);
    let scroll = scroll_of(doc, source, vertical)?;
    Some(TimelineRanges {
        offset: scroll.offset,
        start: 0.0,
        end: scroll.max,
        source,
        contain: (0.0, scroll.max),
        subject_size: 0.0,
        scroll_max: scroll.max,
    })
}

/// Whether the animation at `index` of `style` is driven by a scroll or view progress timeline.
pub fn timeline_driven(style: &ComputedValues, index: usize) -> bool {
    let ui = style.get_ui();
    let count = ui.animation_timeline_count();
    count > 0 && !ui.animation_timeline_at(index % count).is_auto()
}

/// The scroll offset of a range value: a named range's start plus the length-percentage of its length,
/// or (no name) the length-percentage of `whole`. `default` (0 or 1) stands for `normal`.
fn offset_in(value: &AnimationRangeValue<LengthPercentage>, range: (f64, f64), whole: (f64, f64), default: f64) -> f64 {
    let (from, to) = match value.name {
        TimelineRangeName::Normal => return whole.0 + (whole.1 - whole.0) * default,
        TimelineRangeName::None => whole,
        _ => range,
    };
    let length = to - from;
    from + value.lp.resolve(app_units::Au::from_f64_px(length).into()).px() as f64
}

/// A view progress timeline's named ranges, as scroll offsets of its scroll container.
struct ViewRanges {
    cover: (f64, f64),
    contain: (f64, f64),
    entry: (f64, f64),
    exit: (f64, f64),
    entry_crossing: (f64, f64),
    exit_crossing: (f64, f64),
    /// The whole scroll range of the scroll container (`scroll`).
    scroll: (f64, f64),
}

impl ViewRanges {
    /// The scroll offsets of the named range (`cover` for any other name).
    fn named(&self, name: &TimelineRangeName) -> (f64, f64) {
        match name {
            TimelineRangeName::Scroll => self.scroll,
            TimelineRangeName::Contain => self.contain,
            TimelineRangeName::Entry => self.entry,
            TimelineRangeName::Exit => self.exit,
            TimelineRangeName::EntryCrossing => self.entry_crossing,
            TimelineRangeName::ExitCrossing => self.exit_crossing,
            _ => self.cover,
        }
    }

    fn offset(&self, value: &AnimationRangeValue<LengthPercentage>, default: f64) -> f64 {
        offset_in(value, self.named(&value.name), self.cover, default)
    }
}

fn unrounded_absolute_position(node: &Node, x: f64, y: f64) -> (f64, f64) {
    let x = x + node.unrounded_layout().location.x as f64 - node.scroll_offset().x;
    let y = y + node.unrounded_layout().location.y as f64 - node.scroll_offset().y;
    node.containing_block()
        .map(|i| {
            let containing = node.with(i);
            let p = containing.strip_to_columns(crate::util::Point { x: x as f32, y: y as f32 });
            let (dx, dy) = (p.x as f64 - x, p.y as f64 - y);
            unrounded_absolute_position(&containing, x + dx, y + dy)
        })
        .unwrap_or((x, y))
}

fn view_ranges(doc: &BaseDocument, subject: NodeId, resolved: &Resolved, scroll: &Scroll) -> Option<ViewRanges> {
    let subject_node = doc.get_node(subject)?;
    // pyro: a subject that generates no box (`display: none`) makes the view timeline inactive
    // (Scroll-driven Animations § 4.2), not one measured from its stale layout.
    if !subject_node.has_boxes() {
        return None;
    }
    let is_vertical_wm = resolved
        .source
        .and_then(|id| doc.get_node(id))
        .or_else(|| doc.try_root_element())
        .and_then(|n| n.primary_styles())
        .is_some_and(|s| s.writing_mode.is_vertical());
    let (subject_start, subject_size) = if let Some((sx, sy, sw, sh)) =
        svg_subject_rect(doc, subject_node, is_vertical_wm).or_else(|| inline_subject_rect(doc, subject_node, is_vertical_wm))
    {
        if resolved.vertical { (sy, sh) } else { (sx, sw) }
    } else {
        let size = if is_vertical_wm { subject_node.final_layout().size } else { subject_node.unrounded_layout().size };
        let subject_size = if resolved.vertical { size.height } else { size.width } as f64;
        // The subject's start edge in the scroll container's content coordinates (at scroll offset 0).
        // `absolute_position` takes off the scroll offsets on the way up, the subject's own included
        // (added back); the scroll container's and its ancestors' cancel out against its own position.
        let own_scroll = subject_node.scroll_offset();
        let subject_start = if is_vertical_wm {
            let subject_pos = subject_node.absolute_position(0.0, 0.0);
            if resolved.vertical { subject_pos.y as f64 + own_scroll.y } else { subject_pos.x as f64 + own_scroll.x }
        } else {
            let (sx, sy) = unrounded_absolute_position(subject_node, 0.0, 0.0);
            if resolved.vertical { sy + own_scroll.y } else { sx + own_scroll.x }
        };
        (subject_start, subject_size)
    };
    let port_start = match resolved.source {
        Some(source) => {
            let source = doc.get_node(source)?;
            let legend_extra = if resolved.vertical { fieldset_legend_extra(doc, source, !is_vertical_wm) } else { 0.0 };
            if is_vertical_wm {
                let p = source.absolute_position(0.0, 0.0);
                let border = source.final_layout().border;
                (if resolved.vertical { p.y + border.top } else { p.x + border.left }) as f64 + legend_extra
            } else {
                let (px, py) = unrounded_absolute_position(source, 0.0, 0.0);
                let border = source.unrounded_layout().border;
                if resolved.vertical { py + border.top as f64 + legend_extra } else { px + border.left as f64 }
            }
        }
        None => 0.0,
    };
    let (start, end) = (subject_start - port_start, subject_start - port_start + subject_size);
    // pyro: from a scroll origin at the right or bottom edge the subject's edges count from there.
    let scroller_node = resolved.source.and_then(|id| doc.get_node(id));
    let from_end = if resolved.vertical {
        origin_at_bottom(doc, scroller_node)
    } else {
        origin_at_right(doc, scroller_node)
    };
    let (start, end) = if from_end { (scroll.port - end, scroll.port - start) } else { (start, end) };
    let (inset_start, inset_end) = match &resolved.inset {
        Some(inset) => {
            // An `auto` inset is the scroll container's `scroll-padding` on that side: the snapport
            // is the view progress visibility range (Scroll-driven Animations 1).
            let padding = scroller_node.or_else(|| doc.try_root_element()).and_then(|n| n.primary_styles()).map(|style| {
                let padding = style.get_padding();
                let basis = app_units::Au::from_f64_px(scroll.port);
                let sides = if resolved.vertical { [&padding.scroll_padding_top, &padding.scroll_padding_bottom] } else { [&padding.scroll_padding_left, &padding.scroll_padding_right] };
                sides.map(|value| value.to_used_value(basis).map_or(0.0, app_units::Au::to_f64_px))
            });
            // (Measured from the scroll origin: where that is the right/bottom edge, its padding is the start's.)
            let [first, second] = padding.unwrap_or([0.0, 0.0]);
            let [auto_start, auto_end] = if from_end { [second, first] } else { [first, second] };
            (inset_px(&inset.start, scroll.port, auto_start), inset_px(&inset.end, scroll.port, auto_end))
        }
        None => (0.0, 0.0),
    };
    let port = scroll.port;
    // pyro: a sticky subject (or one in a sticky box) moves while it is stuck: its start edge is
    // `start + shift(scroll offset)`, and each range edge is where that moving edge meets the
    // port's (Scroll-driven Animations 1 § "view progress timeline", Chrome's sticky ranges).
    if let Some(sticky) = sticky_travel(doc, subject, resolved, port, port_start).filter(|_| !from_end) {
        let edges = (
            sticky.first(start, port - inset_end),
            sticky.first(start, port - inset_end - subject_size),
            sticky.last(start, inset_start),
            sticky.last(start, inset_start - subject_size),
        );
        if let (Some(a), Some(b), Some(c), Some(d)) = edges {
            let cover = (a, d);
            let contain = if subject_size <= port - inset_start - inset_end { (b, c) } else { (c, b) };
            return Some(ViewRanges {
                cover,
                contain,
                entry: (cover.0, contain.0),
                exit: (contain.1, cover.1),
                entry_crossing: (a, b),
                exit_crossing: (c, d),
                scroll: (0.0, scroll.max),
            });
        }
    }
    let cover = (start - port + inset_end, end - inset_start);
    let contain = if subject_size <= port - inset_start - inset_end {
        (end - port + inset_end, start - inset_start)
    } else {
        (start - inset_start, end - port + inset_end)
    };
    Some(ViewRanges {
        cover,
        contain,
        entry: (cover.0, contain.0),
        exit: (contain.1, cover.1),
        entry_crossing: (cover.0, cover.0 + subject_size),
        exit_crossing: (cover.1 - subject_size, cover.1),
        scroll: (0.0, scroll.max),
    })
}

/// How far the sticky box holding a view timeline's subject moves with the scroll offset (along the
/// timeline's axis): the box's constraint rectangle, in the scroll container's content coordinates.
struct StickyTravel {
    /// The sticky box's static start edge, its size and its margins along the axis.
    top: f64,
    size: f64,
    margin: (f64, f64),
    /// Its `top`/`left` and `bottom`/`right` insets (`None`: auto).
    inset: (Option<f64>, Option<f64>),
    /// The content box of its containing block.
    block: (f64, f64),
    port: f64,
}

impl StickyTravel {
    /// The offset of the box from its static place at scroll offset `scroll` (CSS Positioned Layout 3
    /// § 3.4: the insets move it into the scrollport, its containing block holds it).
    fn shift(&self, scroll: f64) -> f64 {
        let mut shift: f64 = 0.0;
        if let Some(end) = self.inset.1 {
            shift = shift.min(scroll + self.port - end - (self.top + self.size));
        }
        if let Some(start) = self.inset.0 {
            shift = shift.max(scroll + start - self.top);
        }
        let high = self.block.1 - (self.top + self.size + self.margin.1);
        let low = self.block.0 - (self.top - self.margin.0);
        shift.min(high).max(low)
    }

    /// The scroll offsets where `shift` changes its slope.
    fn breaks(&self) -> Vec<f64> {
        let high = self.block.1 - (self.top + self.size + self.margin.1);
        let low = self.block.0 - (self.top - self.margin.0);
        let mut out = vec![0.0];
        for (shift, from_start) in [(0.0, true), (high, true), (low, true), (0.0, false), (high, false), (low, false)] {
            if from_start {
                if let Some(start) = self.inset.0 { out.push(shift + self.top - start); }
            } else if let Some(end) = self.inset.1 {
                out.push(shift + self.top + self.size + end - self.port);
            }
        }
        out.retain(|s| s.is_finite());
        out.sort_by(|a, b| a.total_cmp(b));
        out.dedup();
        out
    }

    /// The subject's start edge, in port coordinates, at `scroll`; `start` is its static content start.
    fn edge(&self, start: f64, scroll: f64) -> f64 {
        start + self.shift(scroll) - scroll
    }

    /// The smallest scroll offset where the (never rising) edge is at or before `at`.
    fn first(&self, start: f64, at: f64) -> Option<f64> {
        let breaks = self.breaks();
        let y = |s: f64| self.edge(start, s);
        let (first, last) = (*breaks.first()?, *breaks.last()?);
        if y(first) <= at {
            let slope = y(first) - y(first - 1.0);
            return Some(if slope < 0.0 { first + y(first) - at } else { first });
        }
        for pair in breaks.windows(2) {
            let (y0, y1) = (y(pair[0]), y(pair[1]));
            if y1 <= at {
                return Some(pair[0] + (at - y0) * (pair[1] - pair[0]) / (y1 - y0));
            }
        }
        let slope = y(last + 1.0) - y(last);
        (slope < 0.0).then(|| last + (at - y(last)) / slope)
    }

    /// The largest scroll offset where the edge is at or after `at`.
    fn last(&self, start: f64, at: f64) -> Option<f64> {
        let breaks = self.breaks();
        let y = |s: f64| self.edge(start, s);
        let (first, last) = (*breaks.first()?, *breaks.last()?);
        if y(last) >= at {
            let slope = y(last + 1.0) - y(last);
            return Some(if slope < 0.0 { last + (at - y(last)) / slope } else { last });
        }
        for pair in breaks.windows(2).rev() {
            let (y0, y1) = (y(pair[0]), y(pair[1]));
            if y0 >= at {
                return Some(pair[0] + (at - y0) * (pair[1] - pair[0]) / (y1 - y0));
            }
        }
        let slope = y(first) - y(first - 1.0);
        (slope < 0.0).then(|| first - (at - y(first)))
    }
}

/// The travel of the nearest `position: sticky` box holding `subject` (it or an ancestor, inside its
/// scroll container) along the axis, when it has an inset on that axis; `None` otherwise. `port_start`
/// is the container's content origin in layout coordinates.
fn sticky_travel(doc: &BaseDocument, subject: NodeId, resolved: &Resolved, port: f64, port_start: f64) -> Option<StickyTravel> {
    use style::values::generics::position::GenericInset;
    let mut current = Some(subject);
    let sticky = loop {
        let id = current?;
        if Some(id) == resolved.source {
            return None;
        }
        let node = doc.get_node(id)?;
        if crate::stylo::is_sticky(node) {
            break node;
        }
        current = node.parent;
    };
    let style = sticky.primary_styles()?;
    let inset = |v: style::values::computed::Inset| match v {
        GenericInset::LengthPercentage(lp) => Some(lp.resolve(style::values::computed::Length::new(port as f32)).px() as f64),
        _ => None,
    };
    let (first, second) = if resolved.vertical {
        (inset(style.slow_clone_top()), inset(style.slow_clone_bottom()))
    } else {
        (inset(style.slow_clone_left()), inset(style.slow_clone_right()))
    };
    if first.is_none() && second.is_none() {
        return None;
    }
    let is_vertical_wm = style.writing_mode.is_vertical();
    let layout = if is_vertical_wm { sticky.final_layout() } else { sticky.unrounded_layout() };
    let axis = |size: taffy::Size<f32>| if resolved.vertical { size.height } else { size.width } as f64;
    let along = |node: &Node| {
        let scroll = node.scroll_offset();
        if is_vertical_wm {
            let p = node.absolute_position(0.0, 0.0);
            if resolved.vertical { p.y as f64 + scroll.y } else { p.x as f64 + scroll.x }
        } else {
            let (px, py) = unrounded_absolute_position(node, 0.0, 0.0);
            if resolved.vertical { py + scroll.y } else { px + scroll.x }
        }
    };
    let origin = along(sticky) - port_start;
    let margin = if resolved.vertical { (layout.margin.top, layout.margin.bottom) } else { (layout.margin.left, layout.margin.right) };
    // The containing block: the nearest ancestor that is no inline box.
    let mut block = sticky.parent;
    while let Some(id) = block {
        let node = doc.get_node(id)?;
        if node.primary_styles().is_some_and(|s| {
            let display = s.slow_clone_display();
            !(display.is_inline_flow() || display.is_contents())
        }) {
            break;
        }
        block = node.parent;
    }
    let block_node = doc.get_node(block?)?;
    let range = if Some(block_node.id) == resolved.source {
        // A direct child of the scroll container: its scrollable content bounds it.
        let size = if resolved.vertical { block_node.scroll_height() } else { block_node.scroll_width() } as f64;
        (0.0, size)
    } else {
        let layout = if is_vertical_wm { block_node.final_layout() } else { block_node.unrounded_layout() };
        let (before, after) = if resolved.vertical {
            (layout.border.top + layout.padding.top, layout.border.bottom + layout.padding.bottom)
        } else {
            (layout.border.left + layout.padding.left, layout.border.right + layout.padding.right)
        };
        let begin = along(block_node) - port_start;
        (begin + before as f64, begin + axis(layout.size) - after as f64)
    };
    Some(StickyTravel { top: origin, size: axis(layout.size), margin: (margin.0 as f64, margin.1 as f64), inset: (first, second), block: range, port })
}

fn inset_px(value: &LengthPercentageOrAuto, port: f64, auto: f64) -> f64 {
    match value {
        LengthPercentageOrAuto::Auto => auto,
        LengthPercentageOrAuto::LengthPercentage(lp) => lp.resolve(app_units::Au::from_f64_px(port).into()).px() as f64,
    }
}

/// The timeline `timeline` names for `node`.
fn resolve(doc: &BaseDocument, node: NodeId, timeline: &AnimationTimeline) -> Option<Resolved> {
    let n = doc.get_node(node)?;
    match timeline {
        AnimationTimeline::Auto => None,
        AnimationTimeline::Scroll(f) => {
            // pyro: `block`/`inline` are the writing mode of the nearest scroll container's (the
            // viewport's for `root`), and `nearest` skips the containers that do not scroll along
            // that axis (Scroll-driven Animations 1 § 2.1.1, `scroll()`; Chrome).
            let (source, vertical) = match f.scroller {
                Scroller::Root => (None, axis_is_vertical(f.axis, viewport_horizontal(doc))),
                Scroller::SelfElement => (Some(node).filter(|_| is_scroll_container(n)), vertical(n, f.axis)),
                Scroller::Nearest => scroller_on_axis(doc, n, f.axis),
            };
            // A `self` that is not a scroll container: inactive.
            if f.scroller == Scroller::SelfElement && source.is_none() {
                return None;
            }
            Some(Resolved { kind: Kind::Scroll, source, vertical, inset: None })
        }
        AnimationTimeline::View(v) => {
            let (source, vertical) = scroller_on_axis(doc, n, v.axis);
            Some(Resolved { kind: Kind::View { subject: node }, source, vertical, inset: Some(v.inset.clone()) })
        }
        AnimationTimeline::Timeline(name) => {
            let target_scope = name.scope.get_shadow_root_for_scoped(n).map(|r| r.id);
            let name = name.to_css_string();
            if name == "none" || name.is_empty() {
                return None;
            }
            named(doc, n, &name, target_scope)
        }
    }
}

fn scope_visible(doc: &BaseDocument, mut target_scope: Option<NodeId>, decl_scope: Option<NodeId>) -> bool {
    let Some(decl_host) = decl_scope else {
        return true;
    };
    while let Some(sr_host) = target_scope {
        if sr_host == decl_host {
            return true;
        }
        let Some(host_node) = doc.get_node(sr_host) else { break };
        target_scope = host_node.containing_shadow_host_id();
    }
    false
}

fn has_timeline_scope(doc: &BaseDocument, el: &Node, name: &str, target_scope: Option<NodeId>) -> bool {
    let Some(style) = el.primary_styles() else { return false };
    let ts = &style.get_ui().timeline_scope;
    if ts.value.is_none() {
        return false;
    }
    let decl_scope = ts.scope.get_shadow_root_for_scoped(el).map(|r| r.id);
    if !scope_visible(doc, target_scope, decl_scope) {
        return false;
    }
    let css = ts.value.to_css_string();
    css.split(',').map(str::trim).any(|scoped| scoped == name || scoped == "all")
}

#[derive(Clone)]
struct DeclaredTimeline {
    node: NodeId,
    is_scroll: bool,
    axis: String,
    inset: String,
    resolved: Option<Resolved>,
}

fn scoped_last(
    doc: &BaseDocument,
    scope_id: NodeId,
    name: &str,
    target_scope: Option<NodeId>,
    require_scroll_container: bool,
) -> Option<DeclaredTimeline> {
    let mut last: Option<DeclaredTimeline> = None;
    let mut stack = vec![scope_id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if id != scope_id {
            if has_timeline_scope(doc, n, name, None) {
                continue;
            }
            if let Some(decl) = declared(doc, n, name, target_scope, require_scroll_container) {
                last = Some(decl);
            }
        }
        stack.extend(n.after());
        stack.extend(n.children.iter().rev().copied().filter(|&c| doc.get_node(c).is_some_and(Node::is_element)));
        stack.extend(n.before());
    }
    last
}

/// The nearest ancestor-or-self of `node` declaring timeline `name`: a scroll progress timeline
/// before a view progress timeline on the same element (Scroll-driven Animations 1 §4.4.1).
/// pyro: an ancestor whose `timeline-scope` names it (or is `all`) scopes the lookup to its
/// subtree (or the document root acts as an implicit `timeline-scope: all`); naming conflicts
/// resolve to the last declaration in tree order.
fn named(doc: &BaseDocument, node: &Node, name: &str, target_scope: Option<NodeId>) -> Option<Resolved> {
    named_decl(doc, node, name, target_scope, true)?.resolved
}

fn named_decl(
    doc: &BaseDocument,
    node: &Node,
    name: &str,
    target_scope: Option<NodeId>,
    require_scroll_container: bool,
) -> Option<DeclaredTimeline> {
    let mut current = Some(node.id);
    while let Some(id) = current {
        let el = doc.get_node(id)?;
        if let Some(found) = declared(doc, el, name, target_scope, require_scroll_container) {
            return Some(found);
        }
        if has_timeline_scope(doc, el, name, target_scope) {
            return scoped_last(doc, id, name, None, require_scroll_container);
        }
        current = el.parent.filter(|&p| doc.get_node(p).is_some_and(Node::is_element));
    }
    scoped_last(doc, doc.root_element().id, name, target_scope, require_scroll_container)
}

/// Resolve a named CSS `animation-timeline` for the Web Animations JS API, respecting
/// `TreeScoped` shadow-tree visibility and `timeline-scope`.
pub fn named_declaration(doc: &BaseDocument, node: &Node, name: &str) -> Option<(NodeId, u8, bool, String, String)> {
    let target_scope = node
        .primary_styles()
        .and_then(|s| {
            let ui = s.get_ui();
            (0..ui.animation_timeline_count())
                .map(|i| ui.animation_timeline_at(i))
                .find_map(|tl| match tl {
                    AnimationTimeline::Timeline(t) if t.to_css_string() == name => {
                        Some(t.scope.get_shadow_root_for_scoped(node).map(|r| r.id))
                    }
                    _ => None,
                })
        })
        .unwrap_or_else(|| node.containing_shadow_host_id());
    let decl = named_decl(doc, node, name, target_scope, false)?;
    let n = doc.get_node(decl.node)?;
    if let Some(parent_id) = n.parent {
        if let Some(parent) = doc.get_node(parent_id) {
            if parent.before() == Some(decl.node) {
                return Some((parent_id, 2, decl.is_scroll, decl.axis, decl.inset));
            }
            if parent.after() == Some(decl.node) {
                return Some((parent_id, 3, decl.is_scroll, decl.axis, decl.inset));
            }
        }
    }
    Some((decl.node, 0, decl.is_scroll, decl.axis, decl.inset))
}

/// The timeline `name` that `el` declares itself (`None`: not declared or not visible in `target_scope`).
fn declared(
    doc: &BaseDocument,
    el: &Node,
    name: &str,
    target_scope: Option<NodeId>,
    require_scroll_container: bool,
) -> Option<DeclaredTimeline> {
    let style = el.primary_styles()?;
    let ui = style.get_ui();
    let axes = ui.scroll_timeline_axis_count().max(1);
    for i in (0..ui.scroll_timeline_name_count()).rev() {
        let decl = ui.scroll_timeline_name_at(i);
        if decl.to_css_string() == name {
            let decl_scope = decl.scope.get_shadow_root_for_scoped(el).map(|r| r.id);
            if !scope_visible(doc, target_scope, decl_scope) {
                continue;
            }
            let axis = ui.scroll_timeline_axis_at(i % axes);
            let axis_css = axis.to_css_string();
            let resolved = if !require_scroll_container || is_scroll_container(el) {
                Some(Resolved { kind: Kind::Scroll, source: Some(el.id), vertical: vertical(el, axis), inset: None })
            } else {
                None
            };
            return Some(DeclaredTimeline {
                node: el.id,
                is_scroll: true,
                axis: axis_css,
                inset: String::new(),
                resolved,
            });
        }
    }
    let axes = ui.view_timeline_axis_count().max(1);
    let insets = ui.view_timeline_inset_count().max(1);
    for i in (0..ui.view_timeline_name_count()).rev() {
        let decl = ui.view_timeline_name_at(i);
        if decl.to_css_string() == name {
            let decl_scope = decl.scope.get_shadow_root_for_scoped(el).map(|r| r.id);
            if !scope_visible(doc, target_scope, decl_scope) {
                continue;
            }
            let axis = ui.view_timeline_axis_at(i % axes);
            let inset = ui.view_timeline_inset_at(i % insets);
            let (source, vert) = scroller_on_axis(doc, el, axis);
            return Some(DeclaredTimeline {
                node: el.id,
                is_scroll: false,
                axis: axis.to_css_string(),
                inset: inset.to_css_string(),
                resolved: Some(Resolved {
                    kind: Kind::View { subject: el.id },
                    source,
                    vertical: vert,
                    inset: Some(inset),
                }),
            });
        }
    }
    None
}

/// Whether the horizontal scroll origin of `scroller` (`None`: the viewport) is its right edge:
/// `direction: rtl` in horizontal writing, `vertical-rl` blocks.
fn origin_at_right(doc: &BaseDocument, scroller: Option<&Node>) -> bool {
    match scroller {
        Some(n) if doc.try_root_element().is_none_or(|root| root.id != n.id) => {
            n.primary_styles().is_some_and(|s| crate::resolve::scrolls_leftward(s.writing_mode))
        }
        _ => doc.viewport_scrolls_leftward(),
    }
}

fn origin_at_bottom(doc: &BaseDocument, scroller: Option<&Node>) -> bool {
    match scroller {
        Some(n) if doc.try_root_element().is_none_or(|root| root.id != n.id) => {
            n.final_layout().scrollable_overflow_rect.is_reversed().y
        }
        _ => doc.try_root_element().is_some_and(|n| n.final_layout().scrollable_overflow_rect.is_reversed().y),
    }
}

/// Whether the axis is vertical for `node`'s writing mode.
fn vertical(node: &Node, axis: ScrollAxis) -> bool {
    axis_is_vertical(axis, node.primary_styles().is_none_or(|s| s.writing_mode.is_horizontal()))
}

fn axis_is_vertical(axis: ScrollAxis, horizontal_writing: bool) -> bool {
    match axis {
        ScrollAxis::Y => true,
        ScrollAxis::X => false,
        ScrollAxis::Block => horizontal_writing,
        ScrollAxis::Inline => !horizontal_writing,
    }
}

/// Whether the viewport's writing mode is horizontal: the root's, or its `<body>`'s where that
/// propagates (CSS Writing Modes 3 § 8; unless `contain` blocks it: `root_layout_wm`).
fn viewport_horizontal(doc: &BaseDocument) -> bool {
    doc.try_root_element().is_none_or(|root| !doc.root_layout_wm(root.id).is_vertical())
}

/// pyro: the scroll container a `scroll(nearest <axis>)` or `view(<axis>)` timeline of `node` takes
/// its progress from, and whether its axis is vertical. `block` and `inline` are in the writing mode
/// of the nearest scroll container (the viewport's when there is none), and a container that does
/// not scroll along that axis (`overflow-y: clip` for a vertical one) is passed over, up to the
/// viewport (`None`) (Scroll-driven Animations 1 § 2.1.1; Chrome: WPT `scroll-timeline-source-single-axis-*`).
fn scroller_on_axis(doc: &BaseDocument, node: &Node, axis: ScrollAxis) -> (Option<NodeId>, bool) {
    let first = nearest_scroll_container(doc, node);
    let horizontal = match first.and_then(|id| doc.get_node(id)) {
        Some(n) => n.primary_styles().is_none_or(|s| s.writing_mode.is_horizontal()),
        None => viewport_horizontal(doc),
    };
    let vertical = axis_is_vertical(axis, horizontal);
    let mut current = first;
    while let Some(n) = current.and_then(|id| doc.get_node(id)) {
        if scrolls_along(n, vertical) {
            return (Some(n.id), vertical);
        }
        current = nearest_scroll_container(doc, n);
    }
    (None, vertical)
}

fn is_svg_element(node: &Node) -> bool {
    node.element_data().is_some_and(|e| e.name.ns == markup5ever::ns!(svg))
}

/// Whether `node` is a scroll container along the (vertical or horizontal) axis: its overflow in
/// that axis is `auto`, `scroll` or `hidden` (not `visible` or `clip`).
fn scrolls_along(node: &Node, vertical: bool) -> bool {
    use style::values::computed::Overflow;
    if is_svg_element(node) {
        return false;
    }
    let Some(style) = node.primary_styles() else { return false };
    let b = style.get_box();
    matches!(if vertical { b.overflow_y } else { b.overflow_x }, Overflow::Auto | Overflow::Scroll | Overflow::Hidden)
}

fn is_scroll_container(node: &Node) -> bool {
    use style::values::computed::Overflow;
    if is_svg_element(node) {
        return false;
    }
    let Some(style) = node.primary_styles() else { return false };
    let b = style.get_box();
    let scrolls = |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
    scrolls(b.overflow_x) || scrolls(b.overflow_y)
}

/// The nearest ancestor scroll container (`None`: the viewport).
fn nearest_scroll_container(doc: &BaseDocument, node: &Node) -> Option<NodeId> {
    let root = doc.root_element().id;
    // pyro: an absolutely positioned box scrolls with its containing block's scroll containers,
    // not with the scroll containers it merely sits inside in the tree (Scroll-driven Animations
    // 1: `scroll(nearest)` is the nearest scroll container ancestor of the box's containing block
    // chain; WPT scroll-timeline-nearest-with-absolute-positioned-element). Out-of-flow boxes
    // know their containing block from layout (`Node::containing_block`).
    let out_of_flow = node.primary_styles().is_some_and(|s| {
        use style::computed_values::position::T as Position;
        matches!(s.slow_clone_position(), Position::Absolute | Position::Fixed)
    });
    let mut current = if out_of_flow { node.containing_block() } else { node.parent };
    while let Some(id) = current {
        let n = doc.get_node(id)?;
        if id == root {
            return None;
        }
        if !n.is_element() {
            // (Anonymous boxes of the containing block chain are passed over.)
            if out_of_flow {
                current = n.containing_block().or(n.parent);
                continue;
            }
            return None;
        }
        // (The body's overflow propagates to the viewport.)
        if is_scroll_container(n) && !is_viewport_propagated_body(doc, n) {
            return Some(id);
        }
        current = if out_of_flow { n.containing_block().or(n.parent) } else { n.parent };
    }
    None
}

fn is_viewport_propagated_body(doc: &BaseDocument, node: &Node) -> bool {
    let is_body = node.data.is_element_with_tag_name(&markup5ever::local_name!("body"));
    if !is_body {
        return false;
    }
    // The root's overflow is `visible`: the body's goes to the viewport.
    !is_scroll_container(doc.root_element())
}

/// The scroll state of `source` (`None`: the viewport) along the axis.
fn scroll_of(doc: &BaseDocument, source: Option<NodeId>, vertical: bool) -> Option<Scroll> {
    // pyro: the root element (the scrolling element) scrolls as the viewport does.
    let source = source.filter(|&id| doc.try_root_element().is_none_or(|root| root.id != id));
    match source {
        Some(id) => {
            let n = doc.get_node(id)?;
            // The page's offset (layout queries leave the node's own as the last capture set it).
            let own = (n.scroll_offset().x, n.scroll_offset().y);
            let page = match &doc.timeline_scroll {
                Some((elements, _)) => elements.get(&id).copied().unwrap_or((0.0, 0.0)),
                None => own,
            };
            // pyro: a scroll origin at the right edge (`direction: rtl`, `vertical-rl`) or bottom
            // edge (`sideways-lr` inline axis) scrolls to negative offsets: progress counts from
            // that origin (as the viewport's, below).
            let offset = if vertical {
                if n.final_layout().scrollable_overflow_rect.is_reversed().y { -page.1 } else { page.1 }
            } else if origin_at_right(doc, Some(n)) {
                -page.0
            } else {
                page.0
            };
            let legend_extra = if vertical { fieldset_legend_extra(doc, n, false) } else { 0.0 };
            let (client, size) = if vertical {
                ((n.client_height() as f64 - legend_extra).max(0.0), (n.scroll_height() as f64 - legend_extra).max(0.0))
            } else {
                (n.client_width() as f64, n.scroll_width() as f64)
            };
            // pyro: the scroll range `scrollWidth`/`scrollHeight` give (the scrollable overflow
            // resolved after layout: in-flow children's end margins too), as a scroll timeline's
            // (WPT scroll-animations `css/scroll-timeline-update-reversed-animation`).
            let size = size.max((resolved_scroll_size(doc, n, vertical) - legend_extra).max(0.0));
            let max = size - client;
            let max = if max > 1e-3 { max } else { 0.0 };
            Some(Scroll { offset, max, port: client })
        }
        None => {
            let root = doc.root_element();
            let viewport = doc.viewport();
            let scale = viewport.zoom() as f64;
            let (w, h) = viewport.window_size;
            // (Less the viewport's classic scrollbar gutters: its scrollport.)
            let g = doc.viewport_scrollbars.gutters;
            let port = if vertical {
                (h as f64 / scale - (g.top + g.bottom) as f64).max(0.0)
            } else {
                (w as f64 / scale - (g.left + g.right) as f64).max(0.0)
            };
            let page = match &doc.timeline_scroll {
                Some((_, viewport)) => *viewport,
                None => (doc.viewport_scroll().x, doc.viewport_scroll().y),
            };
            let offset = if vertical { page.1 } else { page.0 };
            // pyro: a root whose horizontal scroll origin is at its right edge (`vertical-rl`, or
            // horizontal with `direction: rtl`) scrolls to negative offsets: progress counts from
            // that origin (WPT scroll-animations `css/scroll-timeline-default-writing-mode-rl`).
            // (By the principal writing mode, as the viewport scrolls: `viewport_scrolls_leftward`.)
            let reversed = !vertical && doc.viewport_scrolls_leftward();
            let offset = if reversed { -offset } else { offset };
            // (The document's scroll size, leftward overflow counted where it scrolls from the
            // right: as `scrollWidth`.)
            // (At least the scrollport, less its classic scrollbars: with the gutters counted in the
            // viewport a document that fits would have a scroll range of the gutter's size.)
            let (dw, dh) = doc.document_scroll_size((
                (w as f64 / scale - (g.left + g.right) as f64).max(0.0),
                (h as f64 / scale - (g.top + g.bottom) as f64).max(0.0),
            ));
            let size = if vertical { dh } else { dw }.max(if vertical { root.scroll_height() } else { root.scroll_width() } as f64);
            Some(Scroll { offset, max: (size - port).max(0.0), port })
        }
    }
}

/// pyro: the scroll size along an axis from the box's resolved scrollable overflow (device px in
/// its border box), from its padding box's start edge (as the layout queries' `scrollHeight`).
fn resolved_scroll_size(doc: &BaseDocument, n: &Node, vertical: bool) -> f64 {
    let scale = doc.viewport().scale_f64();
    let o = n.scrollable_overflow().scale_from_origin(1.0 / scale);
    let l = n.final_layout();
    let reversed = l.scrollable_overflow_rect.is_reversed();
    if vertical {
        if reversed.y { (l.size.height - l.border.bottom) as f64 - o.y0 } else { o.y1 - l.border.top as f64 }
    } else if reversed.x {
        (l.size.width - l.border.right) as f64 - o.x0
    } else {
        o.x1 - l.border.left as f64
    }
}

/// pyro: HTML § 15.3.13: height a scrolling `<fieldset>`'s rendered `<legend>` adds above its
/// anonymous scrollable content box.
fn fieldset_legend_extra(doc: &BaseDocument, source: &Node, unrounded: bool) -> f64 {
    doc.fieldset_rendered_legend(source.id)
        .and_then(|lid| doc.get_node(lid))
        .map_or(0.0, |legend| {
            let (l, ll) = if unrounded {
                (source.unrounded_layout(), legend.unrounded_layout())
            } else {
                (source.final_layout(), legend.final_layout())
            };
            ((ll.size.height + ll.margin.top + ll.margin.bottom) - l.border.top).max(0.0) as f64
        })
}

/// pyro: document-space bounding box `(x, y, width, height)` of a non-atomic inline subject
/// (including empty inline `::before`/`::after` pseudo-elements).
fn inline_subject_rect(doc: &BaseDocument, subject: &Node, is_vertical_wm: bool) -> Option<(f64, f64, f64, f64)> {
    if !subject.is_non_atomic_inline() {
        return None;
    }
    let abs = |n: &Node| -> (f64, f64) {
        if is_vertical_wm {
            let p = n.absolute_position(0.0, 0.0);
            (p.x as f64, p.y as f64)
        } else {
            unrounded_absolute_position(n, 0.0, 0.0)
        }
    };
    if let Some(inline_root) = subject.inline_root_ancestor() {
        let (rx, ry) = abs(inline_root);
        let mut rect: Option<(f64, f64, f64, f64)> = None;
        if let Some(fragments) = subject.inline_fragment_boxes() {
            for f in fragments {
                let (x0, y0, x1, y1) = (rx + f.left as f64, ry + f.top as f64, rx + f.right as f64, ry + f.bottom as f64);
                rect = Some(match rect {
                    Some((ax0, ay0, ax1, ay1)) => (ax0.min(x0), ay0.min(y0), ax1.max(x1), ay1.max(y1)),
                    None => (x0, y0, x1, y1),
                });
            }
        }
        if let Some((x0, y0, x1, y1)) = rect {
            return Some((x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)));
        }
        let l = if is_vertical_wm { inline_root.final_layout() } else { inline_root.unrounded_layout() };
        return Some((rx + (l.border.left + l.padding.left) as f64, ry + (l.border.top + l.padding.top) as f64, 0.0, 0.0));
    }
    let mut cur = subject.containing_block().or(subject.parent);
    while let Some(pid) = cur {
        let p = doc.get_node(pid)?;
        if p.has_boxes() && !p.is_non_atomic_inline() {
            let (px, py) = abs(p);
            let l = if is_vertical_wm { p.final_layout() } else { p.unrounded_layout() };
            return Some((px + (l.border.left + l.padding.left) as f64, py + (l.border.top + l.padding.top) as f64, 0.0, 0.0));
        }
        cur = p.containing_block().or(p.parent);
    }
    None
}

/// pyro: document-space bounding box `(x, y, width, height)` of an SVG descendant subject inside
/// its outermost `<svg>` ancestor CSS box. Returns `None` if `subject` is not an SVG descendant.
fn svg_subject_rect(doc: &BaseDocument, subject: &Node, is_vertical_wm: bool) -> Option<(f64, f64, f64, f64)> {
    use kurbo::{Affine, Rect};
    if !is_svg_element(subject) {
        return None;
    }
    let mut chain = Vec::new();
    let mut cur = Some(subject.id);
    while let Some(id) = cur {
        let n = doc.get_node(id)?;
        if !is_svg_element(n) {
            break;
        }
        chain.push(id);
        cur = n.parent;
    }
    if chain.len() <= 1 {
        return None;
    }
    chain.reverse();
    let outer_svg = doc.get_node(*chain.first()?)?;
    let (ox, oy, ow, oh) = if is_vertical_wm {
        let p = outer_svg.absolute_position(0.0, 0.0);
        let l = outer_svg.final_layout();
        (
            (p.x + l.border.left + l.padding.left) as f64,
            (p.y + l.border.top + l.padding.top) as f64,
            (l.size.width - l.border.left - l.border.right - l.padding.left - l.padding.right).max(0.0) as f64,
            (l.size.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom).max(0.0) as f64,
        )
    } else {
        let (px, py) = unrounded_absolute_position(outer_svg, 0.0, 0.0);
        let l = outer_svg.unrounded_layout();
        (
            px + (l.border.left + l.padding.left) as f64,
            py + (l.border.top + l.padding.top) as f64,
            (l.size.width - l.border.left - l.border.right - l.padding.left - l.padding.right).max(0.0) as f64,
            (l.size.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom).max(0.0) as f64,
        )
    };
    let mut vp = (ow, oh);
    let mut ctm = Affine::translate((ox, oy));
    let mut pre_vb_box = None;
    for (idx, &id) in chain.iter().enumerate() {
        let n = doc.get_node(id)?;
        let el = n.element_data()?;
        let tag: &str = el.name.local.as_ref();
        if idx > 0 {
            if let Some(t) = el.attr(markup5ever::local_name!("transform")).and_then(|v| v.parse::<svgtypes::Transform>().ok()) {
                ctm *= Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]);
            }
        }
        if tag == "svg" {
            if idx > 0 {
                let x = svg_attr_len(el, "x", vp.0, 0.0);
                let y = svg_attr_len(el, "y", vp.1, 0.0);
                let w = svg_attr_len(el, "width", vp.0, vp.0);
                let h = svg_attr_len(el, "height", vp.1, vp.1);
                if idx + 1 == chain.len() {
                    pre_vb_box = Some((ctm, Rect::new(x, y, x + w, y + h)));
                }
                ctm *= Affine::translate((x, y));
                vp = (w, h);
            }
            if let Some(vb) = el.attr(markup5ever::local_name!("viewBox")).and_then(|s| s.parse::<svgtypes::ViewBox>().ok()).filter(|vb| vb.w > 0.0 && vb.h > 0.0) {
                let par = el
                    .attr(markup5ever::local_name!("preserveAspectRatio"))
                    .and_then(|s| s.parse::<svgtypes::AspectRatio>().ok())
                    .unwrap_or(svgtypes::AspectRatio { defer: false, align: svgtypes::Align::XMidYMid, slice: false });
                ctm *= svg_view_box_affine(vb, par, vp.0, vp.1);
                vp = (vb.w, vb.h);
            }
        }
    }
    let bbox = if let Some((ctm_before, rect)) = pre_vb_box {
        svg_transform_rect(ctm_before, rect)
    } else {
        svg_node_bbox(doc, subject, ctm, vp, true)?
    };
    Some((bbox.x0, bbox.y0, bbox.width(), bbox.height()))
}

fn svg_attr_len(el: &crate::ElementData, name: &str, basis: f64, default: f64) -> f64 {
    match el.attr(markup5ever::LocalName::from(name)).and_then(|v| v.trim().parse::<svgtypes::Length>().ok()) {
        Some(len) if len.unit == svgtypes::LengthUnit::Percent => basis * len.number / 100.0,
        Some(len) => len.number,
        None => default,
    }
}

fn svg_view_box_affine(vb: svgtypes::ViewBox, par: svgtypes::AspectRatio, vp_w: f64, vp_h: f64) -> kurbo::Affine {
    let (sx, sy) = (vp_w / vb.w, vp_h / vb.h);
    if matches!(par.align, svgtypes::Align::None) {
        return kurbo::Affine::new([sx, 0.0, 0.0, sy, -vb.x * sx, -vb.y * sy]);
    }
    let s = if par.slice { sx.max(sy) } else { sx.min(sy) };
    let (ew, eh) = (vb.w * s, vb.h * s);
    use svgtypes::Align::*;
    let ax = match par.align {
        XMinYMin | XMinYMid | XMinYMax => 0.0,
        XMidYMin | XMidYMid | XMidYMax => (vp_w - ew) * 0.5,
        XMaxYMin | XMaxYMid | XMaxYMax => vp_w - ew,
        None => 0.0,
    };
    let ay = match par.align {
        XMinYMin | XMidYMin | XMaxYMin => 0.0,
        XMinYMid | XMidYMid | XMaxYMid => (vp_h - eh) * 0.5,
        XMinYMax | XMidYMax | XMaxYMax => vp_h - eh,
        None => 0.0,
    };
    kurbo::Affine::translate((ax - vb.x * s, ay - vb.y * s)) * kurbo::Affine::scale(s)
}

impl crate::BaseDocument {
    /// pyro: transform from an inline `<svg>`'s border box to a descendant `<foreignObject>`'s
    /// user coordinate space (including `<svg>` border/padding, `viewBox`, and any intermediate
    /// `<g>` / `<a>` / nested `<svg>` transforms).
    pub fn foreign_object_svg_transform(&self, fo_id: NodeId) -> kurbo::Affine {
        let Some(fo) = self.get_node(fo_id) else {
            return kurbo::Affine::IDENTITY;
        };
        let Some(outer_svg_id) = fo.layout_parent.get() else {
            return kurbo::Affine::IDENTITY;
        };
        let mut chain = Vec::new();
        let mut cur = fo.parent;
        let mut reached = false;
        while let Some(id) = cur {
            let Some(n) = self.get_node(id) else { break };
            if !is_svg_element(n) {
                break;
            }
            chain.push(id);
            if id == outer_svg_id {
                reached = true;
                break;
            }
            cur = n.parent;
        }
        if !reached || chain.is_empty() {
            return kurbo::Affine::IDENTITY;
        }
        chain.reverse();
        let Some(outer) = self.get_node(outer_svg_id) else {
            return kurbo::Affine::IDENTITY;
        };
        let l = self.physical_unrounded_layout(outer.id);
        let ox = (l.border.left + l.padding.left) as f64;
        let oy = (l.border.top + l.padding.top) as f64;
        let ow = (l.size.width - l.border.left - l.border.right - l.padding.left - l.padding.right).max(0.0) as f64;
        let oh = (l.size.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom).max(0.0) as f64;
        let mut vp = (ow, oh);
        let mut ctm = kurbo::Affine::translate((ox, oy));
        for (idx, &id) in chain.iter().enumerate() {
            let Some(n) = self.get_node(id) else { break };
            let Some(el) = n.element_data() else { continue };
            let tag: &str = el.name.local.as_ref();
            if idx > 0 {
                if let Some(t) = el
                    .attr(markup5ever::local_name!("transform"))
                    .and_then(|v| v.parse::<svgtypes::Transform>().ok())
                {
                    ctm *= kurbo::Affine::new([t.a, t.b, t.c, t.d, t.e, t.f]);
                }
            }
            if tag == "svg" {
                if idx > 0 {
                    let x = svg_attr_len(el, "x", vp.0, 0.0);
                    let y = svg_attr_len(el, "y", vp.1, 0.0);
                    let w = svg_attr_len(el, "width", vp.0, vp.0);
                    let h = svg_attr_len(el, "height", vp.1, vp.1);
                    ctm *= kurbo::Affine::translate((x, y));
                    vp = (w, h);
                }
                if vp.0 > 0.0 && vp.1 > 0.0 {
                    if let Some(vb) = el
                        .attr(markup5ever::local_name!("viewBox"))
                        .and_then(|s| s.parse::<svgtypes::ViewBox>().ok())
                        .filter(|vb| vb.w > 0.0 && vb.h > 0.0)
                    {
                        let par = el
                            .attr(markup5ever::local_name!("preserveAspectRatio"))
                            .and_then(|s| s.parse::<svgtypes::AspectRatio>().ok())
                            .unwrap_or(svgtypes::AspectRatio {
                                defer: false,
                                align: svgtypes::Align::XMidYMid,
                                slice: false,
                            });
                        ctm *= svg_view_box_affine(vb, par, vp.0, vp.1);
                        vp = (vb.w, vb.h);
                    }
                }
            }
        }
        ctm
    }
}

fn svg_transform_rect(ctm: kurbo::Affine, rect: kurbo::Rect) -> kurbo::Rect {
    let corners = [
        kurbo::Point::new(rect.x0, rect.y0),
        kurbo::Point::new(rect.x1, rect.y0),
        kurbo::Point::new(rect.x1, rect.y1),
        kurbo::Point::new(rect.x0, rect.y1),
    ];
    let mut out = kurbo::Rect::from_points(ctm * corners[0], ctm * corners[2]);
    out = out.union_pt(ctm * corners[1]);
    out.union_pt(ctm * corners[3])
}

fn svg_node_bbox(doc: &BaseDocument, node: &Node, ctm: kurbo::Affine, vp: (f64, f64), is_subject: bool) -> Option<kurbo::Rect> {
    use kurbo::{BezPath, Circle, Ellipse, Rect, Shape};
    let el = node.element_data()?;
    let ctm = if is_subject {
        ctm
    } else if let Some(t) = el.attr(markup5ever::local_name!("transform")).and_then(|v| v.parse::<svgtypes::Transform>().ok()) {
        ctm * kurbo::Affine::new([t.a, t.b, t.c, t.d, t.e, t.f])
    } else {
        ctm
    };
    let tag: &str = el.name.local.as_ref();
    match tag {
        "rect" | "foreignObject" | "image" => {
            let x = svg_attr_len(el, "x", vp.0, 0.0);
            let y = svg_attr_len(el, "y", vp.1, 0.0);
            let w = svg_attr_len(el, "width", vp.0, 0.0);
            let h = svg_attr_len(el, "height", vp.1, 0.0);
            Some(svg_transform_rect(ctm, Rect::new(x, y, x + w, y + h)))
        }
        "circle" => {
            let cx = svg_attr_len(el, "cx", vp.0, 0.0);
            let cy = svg_attr_len(el, "cy", vp.1, 0.0);
            let r = svg_attr_len(el, "r", ((vp.0 * vp.0 + vp.1 * vp.1) / 2.0).sqrt(), 0.0);
            let mut path = Circle::new((cx, cy), r).into_path(0.1);
            path.apply_affine(ctm);
            Some(path.bounding_box())
        }
        "ellipse" => {
            let cx = svg_attr_len(el, "cx", vp.0, 0.0);
            let cy = svg_attr_len(el, "cy", vp.1, 0.0);
            let rx = svg_attr_len(el, "rx", vp.0, 0.0);
            let ry = svg_attr_len(el, "ry", vp.1, 0.0);
            let mut path = Ellipse::new((cx, cy), (rx, ry), 0.0).into_path(0.1);
            path.apply_affine(ctm);
            Some(path.bounding_box())
        }
        "line" => {
            let p1 = ctm * kurbo::Point::new(svg_attr_len(el, "x1", vp.0, 0.0), svg_attr_len(el, "y1", vp.1, 0.0));
            let p2 = ctm * kurbo::Point::new(svg_attr_len(el, "x2", vp.0, 0.0), svg_attr_len(el, "y2", vp.1, 0.0));
            Some(Rect::from_points(p1, p2))
        }
        "polyline" | "polygon" => {
            let pts_str = el.attr(markup5ever::local_name!("points"))?;
            let mut iter = svgtypes::PointsParser::from(pts_str);
            let first = ctm * kurbo::Point::from(iter.next()?);
            let mut bbox = Rect::from_points(first, first);
            for pt in iter {
                bbox = bbox.union_pt(ctm * kurbo::Point::from(pt));
            }
            Some(bbox)
        }
        "path" => {
            let d = el.attr(markup5ever::local_name!("d"))?;
            let mut path = BezPath::new();
            for seg in svgtypes::SimplifyingPathParser::from(d) {
                match seg.ok()? {
                    svgtypes::SimplePathSegment::MoveTo { x, y } => path.move_to((x, y)),
                    svgtypes::SimplePathSegment::LineTo { x, y } => path.line_to((x, y)),
                    svgtypes::SimplePathSegment::CurveTo { x1, y1, x2, y2, x, y } => path.curve_to((x1, y1), (x2, y2), (x, y)),
                    svgtypes::SimplePathSegment::Quadratic { x1, y1, x, y } => path.quad_to((x1, y1), (x, y)),
                    svgtypes::SimplePathSegment::ClosePath => path.close_path(),
                }
            }
            path.apply_affine(ctm);
            Some(path.bounding_box())
        }
        "g" | "a" | "switch" => {
            let mut union: Option<Rect> = None;
            for &cid in &node.children {
                if let Some(child) = doc.get_node(cid) {
                    if let Some(r) = svg_node_bbox(doc, child, ctm, vp, false) {
                        union = Some(union.map_or(r, |u| u.union(r)));
                    }
                }
            }
            union
        }
        "svg" if !is_subject => {
            let x = svg_attr_len(el, "x", vp.0, 0.0);
            let y = svg_attr_len(el, "y", vp.1, 0.0);
            let w = svg_attr_len(el, "width", vp.0, vp.0);
            let h = svg_attr_len(el, "height", vp.1, vp.1);
            Some(svg_transform_rect(ctm, Rect::new(x, y, x + w, y + h)))
        }
        _ => None,
    }
}
