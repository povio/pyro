//! Shared positioning pass for out-of-flow (`position: absolute` / `position: fixed`) boxes.
//!
//! Layout algorithms do not lay out their out-of-flow children directly (unless they are the
//! child's containing block). Instead they emit [`OofCandidate`] records which bubble up the tree
//! via [`LayoutOutput::oof_candidates`](crate::LayoutOutput) until they reach the box's containing
//! block, which lays the box out using the routine in this module.
use crate::geometry::{Line, Point, Rect, Size};
use crate::style::{
    AlignItemsKeyword, AlignSelf, AlignmentSafety, AvailableSpace, ContainingBlockClaims, CoreStyle, OofItemStyle,
    Overflow,
};
#[cfg(feature = "grid")]
use crate::tree::DetailedLayoutInfo;
use crate::tree::{
    AxisStaticPosition, Layout, LayoutContainingBlock, LayoutInput, LayoutOutput, LayoutPartialTreeExt, NodeId,
    OofCandidate, OofCandidates, OofPositioningArea, RequestedAxis, RunMode, SizingMode,
};
use crate::util::sys::{abs, f32_max, f32_min, Vec};
use crate::util::{MaybeMath, MaybeResolve, ResolveOrZero};
use crate::{AxisStaticEdge, BoxSizing, Direction};

#[cfg(feature = "content_size")]
use super::common::scrollable_overflow::{
    compute_scrollable_overflow_contribution, finalize_scrollable_overflow, ScrollableOverflowContainer,
};
use super::common::sizing_keyword::{resolve_absolute_sizing_keywords, resolve_sizing_keyword, SizingKeywordResolution};
use crate::geometry::AbsoluteAxis;
use crate::style::Dimension;

/// Resolve the final static offset of an out-of-flow box from its static position, given the
/// box's final size and resolved margins.
///
/// In each axis the box's margin box is aligned within the static-position area according to the
/// recorded alignment keyword. When the alignment is `safe` and the margin box overflows the
/// area, the fallback keyword is used instead (the `safe` overflow-position keyword from CSS
/// Box Alignment). The returned offset locates the box's border box and is relative to whatever
/// the static-position areas are relative to (the containing block's border box once a candidate
/// has bubbled to its containing block).
pub fn resolve_static_offset(
    static_position: Point<AxisStaticPosition>,
    final_size: Size<f32>,
    resolved_margin: Rect<f32>,
) -> Point<f32> {
    Point {
        x: resolve_static_offset_axis(
            static_position.x,
            final_size.width,
            Line { start: resolved_margin.left, end: resolved_margin.right },
        ),
        y: resolve_static_offset_axis(
            static_position.y,
            final_size.height,
            Line { start: resolved_margin.top, end: resolved_margin.bottom },
        ),
    }
}

/// Single-axis version of [`resolve_static_offset`]
fn resolve_static_offset_axis(sp: AxisStaticPosition, size: f32, margin: Line<f32>) -> f32 {
    let margin_box_size = size + margin.start + margin.end;
    let safe_area = sp.safe_area.unwrap_or(sp.area);
    let overflows = matches!(sp.align.safety, AlignmentSafety::Safe) && margin_box_size > safe_area.end - safe_area.start;
    if overflows {
        align_in_line(safe_area, margin_box_size, sp.align.fallback) + margin.start
    } else {
        align_in_line(sp.area, margin_box_size, sp.align.keyword) + margin.start
    }
}

/// Position a box of `size` within `container` so that it is aligned to the given physical edge
fn align_in_line(container: Line<f32>, size: f32, edge: AxisStaticEdge) -> f32 {
    match edge {
        AxisStaticEdge::Start => container.start,
        AxisStaticEdge::End => container.end - size,
        AxisStaticEdge::Center => (container.start + container.end - size) / 2.0,
    }
}

/// The self-alignment of an out-of-flow box in one axis, resolved relative to the writing mode
/// of its containing block (`Start` is the logical start edge of the containing block).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum OofAlignment {
    /// `normal` (or `auto`): stretch-fit sizing for non-replaced, non-table boxes; start alignment
    Normal,
    /// `stretch`: stretch-fit sizing; start alignment
    Stretch,
    /// Aligned to the logical start edge
    Start,
    /// Centered
    Center,
    /// Aligned to the logical end edge
    End,
}

impl OofAlignment {
    /// Convert an `align-self`/`justify-self` value for an out-of-flow box into a logical
    /// alignment relative to the containing block's writing mode.
    ///
    /// `alignment` must already have had `self-start`/`self-end` resolved against the containing
    /// block's direction (see [`AlignSelf::resolve_self_relative`]).
    fn from_resolved(alignment: AlignSelf) -> Self {
        debug_assert!(
            !matches!(alignment.keyword, AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd),
            "self-start/self-end must be resolved before computing out-of-flow alignment"
        );
        match alignment.keyword {
            AlignItemsKeyword::Normal => Self::Normal,
            AlignItemsKeyword::Stretch => Self::Stretch,
            AlignItemsKeyword::Center => Self::Center,
            AlignItemsKeyword::End
            | AlignItemsKeyword::FlexEnd
            | AlignItemsKeyword::FlowEnd
            | AlignItemsKeyword::SelfEnd
            // pyro: the fallback alignment of `last baseline` is `end`
            | AlignItemsKeyword::LastBaseline => Self::End,
            // The fallback alignment of `baseline` is `start`
            AlignItemsKeyword::Start
            | AlignItemsKeyword::FlexStart
            | AlignItemsKeyword::FlowStart
            | AlignItemsKeyword::SelfStart
            | AlignItemsKeyword::Baseline => Self::Start,
        }
    }

    /// The physical edge of the containing block the box's margin box is aligned to once its
    /// size has been determined. `Normal` and `Stretch` behave as `Start`.
    fn physical_edge(self, reversed: bool) -> AxisStaticEdge {
        match (self, reversed) {
            (Self::Center, _) => AxisStaticEdge::Center,
            (Self::End, false) | (Self::Normal | Self::Stretch | Self::Start, true) => AxisStaticEdge::End,
            (Self::End, true) | (Self::Normal | Self::Stretch | Self::Start, false) => AxisStaticEdge::Start,
        }
    }
}

/// The inputs to the absolute positioning layout model
/// (<https://www.w3.org/TR/css-position-3/#abspos-layout>) in a single axis. All coordinates
/// are physical (left-to-right / top-to-bottom) and relative to the start of the containing
/// block's inset-resolution area.
#[derive(Copy, Clone, Debug)]
struct OofAxis {
    /// The size of the containing block in this axis
    cb_size: f32,
    /// The original containing block in this axis (before a `position-area` cell replaced it),
    /// relative to the start of `cb_size`'s area. The default overflow limit of an overflowing box
    /// is the union of its IMCB and this line (<https://www.w3.org/TR/css-align-3/#auto-safety-position>).
    /// Without `position-area` it is `0..cb_size`.
    overflow_limit: Line<f32>,
    /// The box's resolved inset properties (`None` = `auto`)
    inset: Line<Option<f32>>,
    /// The box's resolved margins (`None` = `auto`)
    margin: Line<Option<f32>>,
    /// The box's static position (relative to the containing block's inset-resolution area)
    static_position: AxisStaticPosition,
    /// The box's self-alignment in this axis
    alignment: OofAlignment,
    /// The overflow-position modifier of the box's self-alignment in this axis
    safety: AlignmentSafety,
    /// Whether this is the inline axis of the containing block
    is_inline: bool,
    /// Whether the logical start edge of the containing block is the physical end edge of this
    /// axis (the inline axis of an RTL containing block)
    reversed: bool,
    /// Whether the containing block is a scroll container which scrolls in this axis
    is_scroll_axis: bool,
}

impl OofAxis {
    /// The physical edge corresponding to the logical start edge of the containing block
    fn start_edge(&self) -> AxisStaticEdge {
        if self.reversed {
            AxisStaticEdge::End
        } else {
            AxisStaticEdge::Start
        }
    }

    /// The physical edge corresponding to the logical end edge of the containing block
    fn end_edge(&self) -> AxisStaticEdge {
        if self.reversed {
            AxisStaticEdge::Start
        } else {
            AxisStaticEdge::End
        }
    }

    /// The inset-modified containing block (IMCB) in this axis
    /// <https://www.w3.org/TR/css-position-3/#resolving-insets>
    fn inset_modified_containing_block(&self) -> Line<f32> {
        let (mut imcb, weaker_edge) = match (self.inset.start, self.inset.end) {
            (Some(start), Some(end)) => (Line { start, end: self.cb_size - end }, self.end_edge()),
            // A lone auto inset resolves to zero, and is the weaker inset
            (Some(start), None) => (Line { start, end: self.cb_size }, AxisStaticEdge::End),
            (None, Some(end)) => (Line { start: 0.0, end: self.cb_size - end }, AxisStaticEdge::Start),
            // Both insets are auto: resolve them from the static position rectangle and the
            // alignment within it
            (None, None) => {
                let sp = self.static_position;
                let imcb = match sp.align.keyword {
                    AxisStaticEdge::Start => Line { start: sp.area.start, end: self.cb_size },
                    AxisStaticEdge::End => Line { start: 0.0, end: sp.area.end },
                    AxisStaticEdge::Center => {
                        // Center the IMCB on the static position rectangle's center, bounded by
                        // the nearer edge of the containing block
                        let center = (sp.area.start + sp.area.end) / 2.0;
                        let start_distance = center;
                        let end_distance = self.cb_size - center;
                        if abs(start_distance) <= abs(end_distance) {
                            Line { start: 0.0, end: 2.0 * start_distance }
                        } else {
                            Line { start: self.cb_size - 2.0 * end_distance, end: self.cb_size }
                        }
                    }
                };
                (imcb, self.end_edge())
            }
        };

        // Overconstrained insets: the weaker inset is reduced to bring the IMCB size up to zero
        // <https://www.w3.org/TR/css-position-3/#resolving-insets>
        if imcb.end < imcb.start {
            match weaker_edge {
                AxisStaticEdge::Start => imcb.start = imcb.end,
                _ => imcb.end = imcb.start,
            }
        }
        imcb
    }

    /// The size of the IMCB in this axis: the space available to the box's margin box
    fn inset_modified_containing_block_size(&self) -> f32 {
        let imcb = self.inset_modified_containing_block();
        imcb.end - imcb.start
    }

    /// The stretch-fit size of the box's border box: the IMCB minus the non-auto margins (auto
    /// margins are treated as zero) <https://www.w3.org/TR/css-position-3/#abspos-auto-size>
    fn stretch_fit_size(&self) -> f32 {
        let non_auto_margin_sum = self.margin.start.unwrap_or(0.0) + self.margin.end.unwrap_or(0.0);
        f32_max(self.inset_modified_containing_block_size() - non_auto_margin_sum, 0.0)
    }

    /// Whether an `auto` size in this axis is the stretch-fit size (rather than fit-content)
    /// <https://www.w3.org/TR/css-position-3/#abspos-auto-size>
    fn is_stretch_sized(&self, is_replaced: bool, is_table: bool) -> bool {
        let no_auto_inset = self.inset.start.is_some() && self.inset.end.is_some();
        no_auto_inset
            && match self.alignment {
                OofAlignment::Stretch => true,
                OofAlignment::Normal => !is_replaced && !is_table,
                _ => false,
            }
    }

    /// Resolve the box's auto margins given its final size
    /// <https://www.w3.org/TR/css-position-3/#abspos-margins>
    fn resolve_margins(&self, size: f32) -> Line<f32> {
        let both_insets = self.inset.start.is_some() && self.inset.end.is_some();
        let imcb = self.inset_modified_containing_block();
        let free_space = imcb.end - imcb.start - size;
        match (self.margin.start, self.margin.end) {
            (Some(start), Some(end)) => Line { start, end },
            // If either inset is auto then auto margins resolve to zero
            _ if !both_insets => Line { start: self.margin.start.unwrap_or(0.0), end: self.margin.end.unwrap_or(0.0) },
            (Some(start), None) => Line { start, end: free_space - start },
            (None, Some(end)) => Line { start: free_space - end, end },
            (None, None) => {
                // In the inline axis, negative free space is absorbed entirely by the end margin
                if free_space < 0.0 && self.is_inline {
                    if self.reversed {
                        Line { start: free_space, end: 0.0 }
                    } else {
                        Line { start: 0.0, end: free_space }
                    }
                } else {
                    Line { start: free_space / 2.0, end: free_space / 2.0 }
                }
            }
        }
    }

    /// Compute the physical start of the box's border box given its final size and margins
    /// <https://www.w3.org/TR/css-position-3/#abspos-alignment>
    fn position(&self, size: f32, margin: Line<f32>) -> f32 {
        let imcb = self.inset_modified_containing_block();
        match (self.inset.start, self.inset.end) {
            // Both insets are auto: static alignment, with safe overflow relative to the IMCB
            (None, None) => {
                let sp = self.static_position;
                let margin_box_size = size + margin.start + margin.end;
                let safe_area = sp.safe_area.unwrap_or(imcb);
                let offset = if sp.align.safety == AlignmentSafety::Safe && margin_box_size > safe_area.end - safe_area.start {
                    align_in_line(safe_area, margin_box_size, self.start_edge())
                } else {
                    align_in_line(sp.area, margin_box_size, sp.align.keyword)
                };
                offset + margin.start
            }
            // One auto inset: the margin box is aligned to the edge of the stronger inset
            (Some(_), None) => imcb.start + margin.start,
            (None, Some(_)) => imcb.end - size - margin.end,
            (Some(_), Some(_)) => {
                // Auto margins have already absorbed all of the free space
                if self.margin.start.is_none() || self.margin.end.is_none() {
                    return imcb.start + margin.start;
                }

                let margin_box_size = size + margin.start + margin.end;
                let imcb_size = imcb.end - imcb.start;
                let edge = self.alignment.physical_edge(self.reversed);
                let margin_box_start = match self.safety {
                    AlignmentSafety::Unsafe => align_in_line(imcb, margin_box_size, edge),
                    // Default and safe overflow alignment for absolutely positioned boxes:
                    // <https://www.w3.org/TR/css-align-3/#auto-safety-position>
                    AlignmentSafety::Safe | AlignmentSafety::Default => {
                        if margin_box_size <= imcb_size || self.alignment == OofAlignment::Normal {
                            // 1. Fits within the IMCB: align as specified
                            align_in_line(imcb, margin_box_size, edge)
                        } else {
                            // The overflow limit rect is the bounding rect of the IMCB and the
                            // original containing block (not a `position-area` cell), extended to infinity in the scrollable direction
                            // of a scroll container
                            let mut limit = Line {
                                start: imcb.start.min(self.overflow_limit.start),
                                end: f32_max(imcb.end, self.overflow_limit.end),
                            };
                            if self.is_scroll_axis && self.safety == AlignmentSafety::Default {
                                if self.reversed {
                                    limit.start = f32::NEG_INFINITY;
                                } else {
                                    limit.end = f32::INFINITY;
                                }
                            }
                            if margin_box_size <= limit.end - limit.start {
                                // 2. Fits within the overflow limit rect: cover the IMCB and align
                                // as specified as far as possible without overflowing the limit
                                let start = align_in_line(imcb, margin_box_size, edge);
                                f32_max(start.min(limit.end - margin_box_size), limit.start)
                            } else {
                                // 3. Start-align within the overflow limit rect
                                align_in_line(limit, margin_box_size, self.start_edge())
                            }
                        }
                    }
                };
                margin_box_start + margin.start
            }
        }
    }
}

/// Run the out-of-flow positioning pass for `node_id` after its layout algorithm has produced
/// `output`: lay out the out-of-flow candidates in `output.oof_candidates` for which the node is
/// the containing block, record them as the node's hoisted children, and replace
/// `output.oof_candidates` with the unclaimed remainder (which bubble further up the tree).
/// The scrollable overflow contributed by the claimed boxes is merged into
/// `output.scrollable_overflow_rect`.
///
/// This should be called once per `RunMode::PerformLayout` container layout, after the layout
/// algorithm (block/flexbox/grid) has run, and *inside* any layout caching wrapper (such as
/// [`compute_cached_layout`](crate::compute_cached_layout)) so that cache hits do not re-run the
/// pass. It is a no-op when `output.oof_positioning_area` is `None` (leaf and size-only outputs).
///
/// Which candidates the node claims is determined by the node's style via
/// [`CoreStyle::is_containing_block`]. `position: fixed` boxes unclaimed by every ancestor are
/// claimed by the final root positioning pass in [`compute_root_layout`](crate::compute_root_layout).
pub fn compute_oof_layout(tree: &mut impl LayoutContainingBlock, node_id: NodeId, output: &mut LayoutOutput) {
    let Some(area) = output.oof_positioning_area else { return };
    tree.clear_anchor_geometry_dependencies(node_id);
    if output.oof_candidates.is_empty() {
        tree.clear_hoisted_children(node_id);
        return;
    }

    let style = tree.get_core_container_style(node_id);
    let direction = style.direction();
    let claims = style.is_containing_block();
    // pyro: a scroll container's scrollable overflow size, the extent of the scrollable containing
    // block of an anchor-positioned box (css-position-4). The in-flow overflow rect already ends at the
    // container's end padding (`compute_scrollable_overflow_contribution` adds it for a scroll
    // container parent), so it is not added again: a 100px padding box over 180px of content with 10px
    // of padding is 200px wide, not 210px.
    #[cfg(feature = "content_size")]
    let scrollable = {
        let overflow = style.overflow();
        let reversed = output.scrollable_overflow_rect.is_reversed();
        let rect = output.scrollable_overflow_rect.rect();
        (overflow.x.is_scroll_container() || overflow.y.is_scroll_container()).then(|| Rect {
            left: if reversed.x { f32_min(0.0, rect.left) } else { 0.0 },
            right: if reversed.x { area.size.width } else { f32_max(area.size.width, rect.right) },
            top: if reversed.y { f32_min(0.0, rect.top) } else { 0.0 },
            bottom: if reversed.y { area.size.height } else { f32_max(area.size.height, rect.bottom) },
        })
    };
    #[cfg(not(feature = "content_size"))]
    let scrollable = None;
    drop(style);
    tree.set_oof_scrollable_size(node_id, scrollable);

    let candidates = output.oof_candidates.take();
    #[cfg(feature = "content_size")]
    let reversed = output.scrollable_overflow_rect.is_reversed();
    #[cfg(not(feature = "content_size"))]
    let reversed = Point { x: false, y: false };
    let result = compute_oof_layout_for_area_with_origin(
        tree,
        node_id,
        candidates.as_slice(),
        area,
        direction,
        claims,
        reversed,
        false,
    );
    tree.set_oof_scrollable_size(node_id, None);
    // Always record the hoisted child list (even when empty) so that lists recorded by previous
    // layout runs do not persist
    tree.clear_hoisted_children(node_id);
    tree.add_hoisted_children(node_id, &result.hoisted);
    output.oof_candidates = result.unclaimed;
    #[cfg(feature = "content_size")]
    {
        let reversed = output.scrollable_overflow_rect.is_reversed();
        let overflow = tree.get_core_container_style(node_id).overflow();
        output.scrollable_overflow_rect = finalize_scrollable_overflow(
            output.scrollable_overflow_rect.rect().union(result.scrollable_overflow_rect),
            area.size,
            reversed,
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container(),
        );
    }
}

/// The result of laying out out-of-flow candidates against an explicit positioning area.
pub struct OofLayoutResult {
    /// Candidates claimed and laid out by this pass, in document order.
    pub hoisted: Vec<NodeId>,
    /// Candidates not claimed by this pass, which must continue bubbling.
    pub unclaimed: OofCandidates,
    /// Scrollable overflow contributed by the claimed candidates, relative to the positioning
    /// area's inner top-left edge, in physical coordinates (RTL is not mirrored).
    pub scrollable_overflow_rect: Rect<f32>,
}

/// Lay out out-of-flow candidates against an explicit positioning area.
///
/// Unlike [`compute_oof_layout`], this function does not update the geometry owner's hoisted
/// children or merge overflow into a [`LayoutOutput`]. This is useful when the CSS containing
/// block does not have its own layout node and another node owns the resulting geometry.
///
/// `geometry_owner` supplies the layout tree operations, detailed layout information, and
/// scroll-container state used by the positioning pass. `direction` and `claims` describe the
/// actual CSS containing block.
pub fn compute_oof_layout_for_area(
    tree: &mut impl LayoutContainingBlock,
    geometry_owner: NodeId,
    candidates: &[OofCandidate],
    area: OofPositioningArea,
    direction: Direction,
    claims: ContainingBlockClaims,
) -> OofLayoutResult {
    compute_oof_layout_for_area_with_origin(
        tree,
        geometry_owner,
        candidates,
        area,
        direction,
        claims,
        Point { x: direction.is_rtl(), y: false },
        false,
    )
}

/// Lay out out-of-flow candidates against the initial containing block (`geometry_owner`).
#[allow(clippy::too_many_arguments)]
pub fn compute_oof_layout_for_icb(
    tree: &mut impl LayoutContainingBlock,
    geometry_owner: NodeId,
    candidates: &[OofCandidate],
    area: OofPositioningArea,
    direction: Direction,
) -> OofLayoutResult {
    compute_oof_layout_for_area_with_origin(
        tree,
        geometry_owner,
        candidates,
        area,
        direction,
        ContainingBlockClaims::ALL,
        Point { x: direction.is_rtl(), y: false },
        true,
    )
}

#[allow(clippy::too_many_arguments)]
/// Run the positioning pass using the containing block's algorithm-specific physical origins.
fn compute_oof_layout_for_area_with_origin(
    tree: &mut impl LayoutContainingBlock,
    geometry_owner: NodeId,
    candidates: &[OofCandidate],
    area: OofPositioningArea,
    direction: Direction,
    claims: ContainingBlockClaims,
    reversed: Point<bool>,
    initial_containing_block: bool,
) -> OofLayoutResult {
    let overflow = tree.get_core_container_style(geometry_owner).overflow();

    let mut hoisted = Vec::new();
    let mut unclaimed = OofCandidates::new();
    let scrollable_overflow_rect = perform_oof_layout(
        tree,
        geometry_owner,
        candidates,
        area.size,
        area.offset,
        direction,
        claims,
        overflow,
        Point { x: false, y: false },
        reversed,
        &mut hoisted,
        &mut unclaimed,
        initial_containing_block,
    );

    #[cfg(feature = "content_size")]
    let scrollable_overflow_rect = finalize_scrollable_overflow(
        scrollable_overflow_rect,
        area.size,
        reversed,
        overflow.x.is_scroll_container() || overflow.y.is_scroll_container(),
    )
    .rect();
    OofLayoutResult { hoisted, unclaimed, scrollable_overflow_rect }
}

/// The result of laying out a single out-of-flow box with [`layout_oof_box`].
pub(crate) struct OofBoxLayout {
    /// The box's final layout (its `location` is relative to the containing block's border box)
    pub layout: Layout,
    /// Out-of-flow candidates surfaced from within the box's subtree, with anchors relative to
    /// the box's own border box
    pub surfaced: OofCandidates,
    /// The box's `overflow` style
    #[cfg(feature = "content_size")]
    pub overflow: Point<Overflow>,
    /// The box's `contain` style
    #[cfg(feature = "content_size")]
    pub contain: crate::style::Contain,
}

/// Size and position a single out-of-flow box against its containing block, and store its layout.
///
/// - `area_size`/`area_offset` describe the inset-resolution area of the containing block
///   (border box minus borders and scrollbar gutters), relative to the containing block's border box.
/// - `container_overflow` is the `overflow` style of the containing block, which determines
///   whether overflowing boxes may be aligned into its scrollable overflow area.
/// - `grid_owner` is the node whose detailed layout info is consulted for grid placement: if it is
///   a grid container, the box is positioned relative to the grid area determined by its
///   grid-placement properties rather than the passed area.
/// - `before_layout` is called with the inputs of the final layout pass just before it runs, which
///   allows the caller to inspect the layout cache for the box.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_oof_box<Tree: LayoutContainingBlock>(
    tree: &mut Tree,
    candidate: OofCandidate,
    anchor_container: Option<NodeId>,
    area_size: Size<f32>,
    area_offset: Point<f32>,
    direction: Direction,
    container_overflow: Point<Overflow>,
    viewport_scrollable: Point<bool>,
    #[cfg(feature = "grid")] grid_owner: Option<NodeId>,
    before_layout: impl FnOnce(&mut Tree, &LayoutInput),
) -> OofBoxLayout {
    let (indices, count, order) = tree.position_try_options(candidate.node);
    let mut best = None;
    let selected = (count != 0).then(|| tree.selected_option_this_flush(candidate.node)).flatten();
    if let Some(selected) = selected {
        tree.set_position_try_option(candidate.node, selected);
    } else if count != 0 {
        const MAX_VALID_FALLBACKS: usize = 5;
        let mut trials = 0;
        let options = &indices[..count];
        let preferred = anchor_container.and_then(|container| tree.preferred_scroll_option(candidate.node, container)).filter(|index| options.contains(index) && order.is_none());
        for option in preferred.map(Some).into_iter().chain(core::iter::once(None)).chain(options.iter().copied().filter(|index| Some(*index) != preferred).map(Some)) {
            if option.is_some() && trials == MAX_VALID_FALLBACKS { break; }
            if (option.is_some() || preferred.is_some()) && !tree.set_position_try_option(candidate.node, option) { continue; }
            trials += usize::from(option.is_some());
            let Err((fits, space)) = solve_oof_box(tree, candidate, anchor_container, area_size, area_offset, direction, container_overflow, viewport_scrollable,
                #[cfg(feature = "grid")] grid_owner, true, |_,_| {}) else { unreachable!() };
            let score = if order == Some(true) { space.width } else { space.height };
            if fits && best.is_none_or(|(_, old)| score > old) {
                best = Some((option,score));
                if order.is_none() { break; }
            }
        }
        let chosen = best.map_or(preferred, |(option,_)| option);
        if order.is_some() || best.is_none() { tree.set_position_try_option(candidate.node, chosen); }
        tree.record_fitting_option(candidate.node, chosen);
    }
    let result = solve_oof_box(tree, candidate, anchor_container, area_size, area_offset, direction, container_overflow, viewport_scrollable,
        #[cfg(feature = "grid")] grid_owner, false, before_layout).ok().unwrap();
    if count != 0 { tree.set_position_try_option(candidate.node, None); }
    result
}

#[allow(clippy::too_many_arguments)]
fn solve_oof_box<Tree: LayoutContainingBlock>(
    tree: &mut Tree, candidate: OofCandidate, anchor_container: Option<NodeId>, area_size: Size<f32>, area_offset: Point<f32>,
    direction: Direction, container_overflow: Point<Overflow>, viewport_scrollable: Point<bool>, #[cfg(feature = "grid")] grid_owner: Option<NodeId>,
    trial: bool, before_layout: impl FnOnce(&mut Tree, &LayoutInput),
) -> Result<OofBoxLayout, (bool, Size<f32>)> {
    if trial {
        tree.set_anchor_trial(true);
    }
    let result = solve_oof_box_inner(
        tree,
        candidate,
        anchor_container,
        area_size,
        area_offset,
        direction,
        container_overflow,
        viewport_scrollable,
        #[cfg(feature = "grid")]
        grid_owner,
        trial,
        before_layout,
    );
    if trial {
        tree.set_anchor_trial(false);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn solve_oof_box_inner<Tree: LayoutContainingBlock>(
    tree: &mut Tree, candidate: OofCandidate, anchor_container: Option<NodeId>, area_size: Size<f32>, area_offset: Point<f32>,
    direction: Direction, container_overflow: Point<Overflow>, viewport_scrollable: Point<bool>, #[cfg(feature = "grid")] grid_owner: Option<NodeId>,
    trial: bool, before_layout: impl FnOnce(&mut Tree, &LayoutInput),
) -> Result<OofBoxLayout, (bool, Size<f32>)> {
    let anchor_container = anchor_container.filter(|_| tree.uses_anchor_queries(candidate.node));
    let child_style = tree.get_oof_item_style(candidate.node);

    // pyro: the scrollable containing block of a box with a valid default anchor in a scroll container
    let (area_size, area_offset) = anchor_container
        .and_then(|container| tree.oof_scrollable_area(candidate.node, container, area_size, area_offset))
        .unwrap_or((area_size, area_offset));
    // The containing block before a grid area or `position-area` cell replaces it bounds the
    // default overflow limit (css-align-3 § auto-safety-position, css-position-3 § original-cb; Chrome)
    let (original_size, original_offset) = (area_size, area_offset);

    // If the current node is a grid container then the box is positioned relative to the
    // grid area determined by its grid-placement properties (which falls back to the passed
    // area for `auto` placement)
    #[cfg(feature = "grid")]
    let (area_size, area_offset) = match grid_owner.map(|owner| tree.get_detailed_layout_info(owner)) {
        Some(DetailedLayoutInfo::Grid(grid_info)) => {
            let area_rect = Rect {
                left: area_offset.x,
                right: area_offset.x + area_size.width,
                top: area_offset.y,
                bottom: area_offset.y + area_size.height,
            };
            let grid_area = grid_info.resolve_absolute_grid_area(
                child_style.grid_row(),
                child_style.grid_column(),
                direction,
                area_rect,
            );
            (
                Size { width: grid_area.right - grid_area.left, height: grid_area.bottom - grid_area.top },
                Point { x: grid_area.left, y: grid_area.top },
            )
        }
        _ => (area_size, area_offset),
    };
    let anchor_area = anchor_container.and_then(|container| tree.oof_anchor_area(candidate.node, container, area_size, area_offset, trial));
    let anchor_center = anchor_container.map(|container| tree.oof_anchor_center(candidate.node, container));
    let (area_size, area_offset, area_shift) = anchor_area.map_or(
        (area_size, area_offset, Point::ZERO),
        |(size, offset, _, shift)| (size, offset, shift),
    );
    let original_offset = Point { x: original_offset.x + area_shift.x, y: original_offset.y + area_shift.y };
    let overflow_limit = |original_offset: f32, original_size: f32, cell_offset: f32| {
        let start = original_offset - cell_offset;
        Line { start, end: start + original_size }
    };
    let area_width = area_size.width;
    let area_height = area_size.height;

    let aspect_ratio = child_style.aspect_ratio();
    let sizes = anchor_container.and_then(|container| tree.oof_anchor_sizes(candidate.node, container, area_size));
    let mut margin =
        child_style.margin().map(|margin| margin.resolve_to_option(area_width, |val, basis| tree.calc(val, basis)));
    if let Some((_, anchors)) = sizes {
        margin.left = anchors.left.or(margin.left);
        margin.right = anchors.right.or(margin.right);
        margin.top = anchors.top.or(margin.top);
        margin.bottom = anchors.bottom.or(margin.bottom);
    }
    let padding = child_style.padding().resolve_or_zero(Some(area_width), |val, basis| tree.calc(val, basis));
    let border = child_style.border().resolve_or_zero(Some(area_width), |val, basis| tree.calc(val, basis));
    let padding_border_sum = (padding + border).sum_axes();
    let box_sizing_adjustment =
        if child_style.box_sizing() == BoxSizing::ContentBox { padding_border_sum } else { Size::ZERO };

    // Resolve inset
    let left = child_style.inset().left.maybe_resolve(area_width, |val, basis| tree.calc(val, basis));
    let right = child_style.inset().right.maybe_resolve(area_width, |val, basis| tree.calc(val, basis));
    let top = child_style.inset().top.maybe_resolve(area_height, |val, basis| tree.calc(val, basis));
    let bottom = child_style.inset().bottom.maybe_resolve(area_height, |val, basis| tree.calc(val, basis));
    let insets = anchor_container.map(|container| tree.oof_anchor_insets(candidate.node, container, area_size, area_offset));
    let left = insets.and_then(|rect| rect.left).or(left);
    let right = insets.and_then(|rect| rect.right).or(right);
    let top = insets.and_then(|rect| rect.top).or(top);
    let bottom = insets.and_then(|rect| rect.bottom).or(bottom);

    // Compute known dimensions from min/max/inherent size styles
    let mut size_style = child_style.size();
    let mut minimum = child_style.min_size();
    let mut maximum = child_style.max_size();
    if let Some(([preferred, min, max], _)) = sizes {
        if let Some(value) = preferred.width { size_style.width = crate::Dimension::length(value); }
        if let Some(value) = preferred.height { size_style.height = crate::Dimension::length(value); }
        if let Some(value) = min.width { minimum.width = crate::LengthPercentageAuto::length(value); }
        if let Some(value) = min.height { minimum.height = crate::LengthPercentageAuto::length(value); }
        if let Some(value) = max.width { maximum.width = crate::LengthPercentageAuto::length(value); }
        if let Some(value) = max.height { maximum.height = crate::LengthPercentageAuto::length(value); }
    }
    let style_size = size_style
        .maybe_resolve(area_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    // pyro: `min-width`/`min-height` are `auto` (the automatic minimum of a box with a preferred aspect ratio)
    let min_is_auto = minimum.map(|min| min.is_auto());
    let mut min_size = minimum
        .maybe_resolve(area_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment)
        .or(padding_border_sum.map(Some))
        .maybe_max(padding_border_sum);
    let mut max_size = maximum
        .maybe_resolve(area_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let mut known_dimensions = style_size.maybe_clamp(min_size, max_size);
    // pyro: sizing keywords in the minimum and maximum sizes (resolved below)
    let (min_keyword, max_keyword) = (child_style.min_size_keyword(), child_style.max_size_keyword());

    let is_replaced = child_style.is_replaced();
    let is_table = child_style.is_table();
    let is_block = child_style.is_block();
    let item_direction = child_style.direction();
    // Taffy only supports the `horizontal-tb` writing mode, so only the inline axis can be reversed.
    // `auto` (`None`) behaves as `normal` for absolutely positioned boxes: it does not defer to the
    // `*-items` properties of the containing block.
    let justify_self =
        child_style.justify_self().unwrap_or(AlignSelf::NORMAL).resolve_self_relative(item_direction, direction, true);
    let align_self =
        child_style.align_self().unwrap_or(AlignSelf::NORMAL).resolve_self_relative(item_direction, direction, false);
    let (orig_left, orig_right, orig_top, orig_bottom) = (left, right, top, bottom);
    let area_insets = |start: Option<f32>, end: Option<f32>, alignment: AlignSelf| {
        if anchor_area.is_some() && (alignment.keyword != AlignItemsKeyword::Normal || start.is_some() == end.is_some()) {
            (Some(start.unwrap_or(0.0)), Some(end.unwrap_or(0.0)))
        } else {
            (start, end)
        }
    };
    let (left, right) = area_insets(left, right, justify_self);
    let (top, bottom) = area_insets(top, bottom, align_self);
    if anchor_area.is_some() {
        margin = margin.map(|value| Some(value.unwrap_or(0.0)));
    } else if let Some(center) = anchor_center {
        if center.x.is_some() {
            margin.left = Some(margin.left.unwrap_or(0.0));
            margin.right = Some(margin.right.unwrap_or(0.0));
        }
        if center.y.is_some() {
            margin.top = Some(margin.top.unwrap_or(0.0));
            margin.bottom = Some(margin.bottom.unwrap_or(0.0));
        }
    }
    let justify_self = anchor_area
        .filter(|_| justify_self.keyword == AlignItemsKeyword::Normal && orig_left.is_some() == orig_right.is_some())
        .map_or(justify_self, |area| AlignSelf { keyword: area.2.x.keyword, safety: justify_self.safety });
    let align_self = anchor_area
        .filter(|_| align_self.keyword == AlignItemsKeyword::Normal && orig_top.is_some() == orig_bottom.is_some())
        .map_or(align_self, |area| AlignSelf { keyword: area.2.y.keyword, safety: align_self.safety });
    let overflow = child_style.overflow();
    let scrollbar_gutter_size = child_style.scrollbar_gutter_size();
    #[cfg(feature = "content_size")]
    let contain = child_style.contain();

    let is_viewport_fixed =
        child_style.position() == crate::Position::Fixed && anchor_container.is_some_and(|c| tree.oof_is_viewport(c));
    let viewport_scrollable = if is_viewport_fixed {
        anchor_container.map_or(Point { x: false, y: false }, |c| tree.oof_viewport_scrollable(c))
    } else {
        Point { x: false, y: false }
    };
    drop(child_style);

    // Static positions are relative to the containing block's border box: make them relative to
    // the inset-resolution area
    let static_position = if anchor_area.is_some() || tree.static_position_is_containing_block(candidate.node) {
        // pyro: the whole area (a box in the top layer)
        Point {
            x: AxisStaticPosition::from_alignment(justify_self, Line { start: 0.0, end: area_width }, direction.is_rtl()),
            y: AxisStaticPosition::from_alignment(align_self, Line { start: 0.0, end: area_height }, false),
        }
    } else {
        Point {
            x: AxisStaticPosition {
                area: candidate.static_position.x.area.map(|v| v - area_offset.x),
                align: candidate.static_position.x.align,
                safe_area: candidate.static_position.x.safe_area.map(|l| l.map(|v| v - area_offset.x)),
            },
            y: AxisStaticPosition {
                area: candidate.static_position.y.area.map(|v| v - area_offset.y),
                align: candidate.static_position.y.align,
                safe_area: candidate.static_position.y.safe_area.map(|l| l.map(|v| v - area_offset.y)),
            },
        }
    };

    let horizontal = OofAxis {
        cb_size: area_width,
        overflow_limit: overflow_limit(original_offset.x, original_size.width, area_offset.x),
        inset: Line { start: left, end: right },
        margin: Line { start: margin.left, end: margin.right },
        static_position: static_position.x,
        alignment: OofAlignment::from_resolved(justify_self),
        safety: justify_self.safety,
        is_inline: true,
        reversed: direction.is_rtl(),
        is_scroll_axis: if is_viewport_fixed {
            justify_self.safety != AlignmentSafety::Safe && viewport_scrollable.x
        } else {
            container_overflow.x.is_scroll_container()
        },
    };
    let vertical = OofAxis {
        cb_size: area_height,
        overflow_limit: overflow_limit(original_offset.y, original_size.height, area_offset.y),
        inset: Line { start: top, end: bottom },
        margin: Line { start: margin.top, end: margin.bottom },
        static_position: static_position.y,
        alignment: OofAlignment::from_resolved(align_self),
        safety: align_self.safety,
        is_inline: false,
        reversed: false,
        is_scroll_axis: if is_viewport_fixed {
            align_self.safety != AlignmentSafety::Safe && viewport_scrollable.y
        } else {
            container_overflow.y.is_scroll_container()
        },
    };
    let stretch_fit_size = Size { width: horizontal.stretch_fit_size(), height: vertical.stretch_fit_size() };
    // The space available to the box's border box is its stretch-fit size (the IMCB minus its
    // non-auto margins). The available space for a table never exceeds that of the containing
    // block (minus the margins) <https://www.w3.org/TR/css-tables-3/#abspos>
    let mut available_space = stretch_fit_size;
    if is_table {
        let non_auto_margin = margin.map(|m| m.unwrap_or(0.0));
        available_space = available_space.f32_min(Size {
            width: f32_max(area_width - non_auto_margin.horizontal_axis_sum(), 0.0),
            height: f32_max(area_height - non_auto_margin.vertical_axis_sum(), 0.0),
        });
    }
    let available_space = available_space.maybe_clamp(min_size, max_size).map(AvailableSpace::Definite);

    // Resolve any sizing keywords (min-content, max-content, fit-content, fit-content(...),
    // stretch) in the size styles. An explicitly sized axis takes precedence over the
    // automatic size below.
    if size_style.width.is_sizing_keyword() || size_style.height.is_sizing_keyword() {
        resolve_absolute_sizing_keywords(
            tree,
            candidate.node,
            &mut known_dimensions,
            size_style,
            area_size,
            stretch_fit_size,
            SizingMode::ContentSize,
        );
        known_dimensions = known_dimensions.maybe_apply_aspect_ratio(aspect_ratio).maybe_clamp(min_size, max_size);
    }

    // Resolve automatic sizes <https://www.w3.org/TR/css-position-3/#abspos-auto-size>
    //
    // An auto size is the stretch-fit size (the IMCB minus margins) if the self-alignment in
    // that axis is `stretch` (or `normal` for a non-replaced, non-table box) and neither inset is
    // auto. Otherwise it is the fit-content size, which is measured below. Stretch-fit sizes are
    // resolved first so that a size in the other axis can be transferred through the aspect ratio.
    // The block axis is the ratio-dependent axis, so a stretched inline size is transferred
    // through the aspect ratio rather than also stretching the block size. An explicit
    // `stretch` in both axes stretches both and ignores the aspect ratio.
    let stretch_width = known_dimensions.width.is_none() && horizontal.is_stretch_sized(is_replaced, is_table);
    let stretch_height = known_dimensions.height.is_none() && vertical.is_stretch_sized(is_replaced, is_table);
    let both_explicit_stretch =
        horizontal.alignment == OofAlignment::Stretch && vertical.alignment == OofAlignment::Stretch;
    let stretch_aspect_ratio =
        if stretch_width && stretch_height && both_explicit_stretch { None } else { aspect_ratio };
    if stretch_width {
        if is_table {
            // A table cannot be stretched smaller than its content: stretch-fit is a minimum
            min_size.width = Some(f32_max(min_size.width.unwrap_or(0.0), stretch_fit_size.width));
        } else {
            known_dimensions.width = Some(stretch_fit_size.width);
            known_dimensions =
                known_dimensions.maybe_apply_aspect_ratio(stretch_aspect_ratio).maybe_clamp(min_size, max_size);
        }
    }
    if known_dimensions.height.is_none() && stretch_height {
        if is_table {
            min_size.height = Some(f32_max(min_size.height.unwrap_or(0.0), stretch_fit_size.height));
        } else {
            known_dimensions.height = Some(stretch_fit_size.height);
            known_dimensions =
                known_dimensions.maybe_apply_aspect_ratio(stretch_aspect_ratio).maybe_clamp(min_size, max_size);
        }
    }

    // pyro: sizing keywords in `min-width`/`max-width`/`min-height`/`max-height` (`min-content`,
    // `max-content`, `fit-content`, `fit-content(...)`, `stretch`; css-sizing-3 § 5.1), which
    // `min_size`/`max_size` cannot say: each is the size the keyword would give the box, the widths
    // first, the heights at the width (WPT `position-absolute-fit-content`).
    if [min_keyword.width, min_keyword.height, max_keyword.width, max_keyword.height]
        .iter()
        .any(|keyword| keyword.is_sizing_keyword())
    {
        let resolve = |tree: &mut Tree, keyword: Dimension, axis: AbsoluteAxis, known: Size<Option<f32>>| {
            let (stretch, basis) = match axis {
                AbsoluteAxis::Horizontal => (stretch_fit_size.width, area_width),
                AbsoluteAxis::Vertical => (stretch_fit_size.height, area_height),
            };
            match resolve_sizing_keyword(keyword, Some(stretch), Some(basis), |val, basis| tree.calc(val, basis))? {
                SizingKeywordResolution::Exact(size) => Some(size),
                SizingKeywordResolution::Measure(available) => Some(tree.measure_child_size(
                    candidate.node,
                    match axis {
                        AbsoluteAxis::Horizontal => Size { width: None, height: known.height },
                        AbsoluteAxis::Vertical => Size { width: known.width, height: None },
                    },
                    area_size.map(Some),
                    match axis {
                        AbsoluteAxis::Horizontal => {
                            Size { width: available, height: AvailableSpace::Definite(stretch_fit_size.height) }
                        }
                        AbsoluteAxis::Vertical => Size {
                            width: AvailableSpace::Definite(known.width.unwrap_or(stretch_fit_size.width)),
                            height: available,
                        },
                    },
                    // pyro: when resolving `min-height`/`max-height` content keywords on an abspos
                    // block with a definite preferred height (`height: 0px` or `500px`), its
                    // percentage-height children resolve against that preferred height (CSSWG #11387).
                    if is_block && axis == AbsoluteAxis::Vertical && !is_replaced && !is_table && known.height.is_some() {
                        SizingMode::InherentSize
                    } else {
                        SizingMode::ContentSize
                    },
                    axis,
                    Line::FALSE,
                )),
            }
        };
        for axis in [AbsoluteAxis::Horizontal, AbsoluteAxis::Vertical] {
            let (min_kw, max_kw) = match axis {
                AbsoluteAxis::Horizontal => (min_keyword.width, max_keyword.width),
                AbsoluteAxis::Vertical => (min_keyword.height, max_keyword.height),
            };
            if let Some(size) = resolve(tree, min_kw, axis, known_dimensions) {
                let min = match axis {
                    AbsoluteAxis::Horizontal => &mut min_size.width,
                    AbsoluteAxis::Vertical => &mut min_size.height,
                };
                *min = Some(min.map_or(size, |min| f32_max(min, size)));
            }
            if let Some(size) = resolve(tree, max_kw, axis, known_dimensions) {
                let max = match axis {
                    AbsoluteAxis::Horizontal => &mut max_size.width,
                    AbsoluteAxis::Vertical => &mut max_size.height,
                };
                *max = Some(max.map_or(size, |max| max.min(size)));
            }
            known_dimensions = known_dimensions.maybe_clamp(min_size, max_size);
        }
    }

    // pyro: a size the preferred aspect ratio gives from the other axis's definite size is at least the
    // content's (the automatic minimum size, css-sizing-4 §5.1), unless a scroll container or a minimum is
    // set: the content height at the width, the min-content width at the height (WPT css-sizing
    // `aspect-ratio/abspos-012`, `-013`)
    if aspect_ratio.is_some() && !is_replaced && !is_table && !overflow.x.is_scroll_container() && !overflow.y.is_scroll_container() {
        let raw = size_style.maybe_resolve(area_size, |val, basis| tree.calc(val, basis));
        let no_min = |auto: bool, keyword: Dimension| auto && keyword.is_auto();
        match (raw.width, raw.height, known_dimensions.width, known_dimensions.height) {
            (Some(_), None, Some(width), Some(height)) if no_min(min_is_auto.height, min_keyword.height) => {
                let content = tree.measure_child_size(
                    candidate.node,
                    Size { width: Some(width), height: None },
                    area_size.map(Some),
                    Size { width: AvailableSpace::Definite(width), height: available_space.height },
                    SizingMode::ContentSize,
                    AbsoluteAxis::Vertical,
                    Line::FALSE,
                );
                known_dimensions.height = Some(height.max(content.maybe_min(max_size.height)));
            }
            (None, Some(_), Some(width), Some(height)) if no_min(min_is_auto.width, min_keyword.width) => {
                let content = tree.measure_child_size(
                    candidate.node,
                    // (without the height, which the ratio would turn into the width again)
                    Size::NONE,
                    area_size.map(Some),
                    Size { width: AvailableSpace::MinContent, height: AvailableSpace::Definite(height) },
                    SizingMode::ContentSize,
                    AbsoluteAxis::Horizontal,
                    Line::FALSE,
                );
                known_dimensions.width = Some(width.max(content.maybe_min(max_size.width)));
            }
            _ => {}
        }
    }

    // pyro: the `width` and `height` of an absolutely positioned table are minimums, as in flow: it is
    // never narrower than its min-content width nor shorter than its rows at that width (CSS Tables 3
    // § 3.9.2, § 3.9.4 and the abspos section; WPT css-tables `absolute-tables-002`, `-004`,
    // `-height-quirks-001`, css-position `position-absolute-table-001`). A width or height the table
    // takes from stretching is a minimum already (`min_size` above).
    // (A table's min-content width also wins over `max-width` in Chrome: it is applied again after the
    // final clamp below.)
    let table_min_width = if is_table && (known_dimensions.width.is_some() || max_size.width.is_some()) {
        Some(tree.measure_child_size(
            candidate.node,
            Size::NONE,
            area_size.map(Some),
            Size { width: AvailableSpace::MinContent, height: AvailableSpace::MaxContent },
            SizingMode::ContentSize,
            AbsoluteAxis::Horizontal,
            Line::FALSE,
        ))
    } else {
        None
    };
    if is_table {
        if let (Some(width), Some(content)) = (known_dimensions.width, table_min_width) {
            known_dimensions.width = Some(width.max(content));
        }
        // (the height is a minimum with or without a known width: without one the table is measured at its
        // shrink-to-fit width)
        if let Some(height) = known_dimensions.height {
            let width = known_dimensions.width;
            let content = tree.measure_child_size(
                candidate.node,
                Size { width, height: None },
                area_size.map(Some),
                Size { width: width.map_or(available_space.width, AvailableSpace::Definite), height: available_space.height },
                SizingMode::ContentSize,
                AbsoluteAxis::Vertical,
                Line::FALSE,
            );
            known_dimensions.height = Some(height.max(content));
        }
    }

    // pyro: a height known before the box's content is measured (its `height`, both insets, a ratio)
    // is definite; one its content gives is not, so its children's percentage heights behave as
    // `auto` (CSS 2.1 § 10.5; WPT CSS2 `normal-flow/blocks-025`).
    let height_is_definite = known_dimensions.height.is_some();
    let final_size = match (known_dimensions.width, known_dimensions.height) {
        (Some(width), Some(height)) => Size { width, height },
        // pyro: an automatic width and height with a preferred aspect ratio: the shrink-to-fit width between
        // its (transferred) minimum and maximum, the height the ratio gives from it, at least the content's
        // height at that width (the automatic minimum, unless a scroll container or a `min-height`; WPT
        // css-sizing `aspect-ratio/abspos-008`)
        (None, None) if aspect_ratio.is_some() && !is_replaced && !is_table => {
            let ratio = aspect_ratio.unwrap();
            let width = tree
                .measure_child_size(
                    candidate.node,
                    Size::NONE,
                    area_size.map(Some),
                    available_space,
                    SizingMode::ContentSize,
                    AbsoluteAxis::Horizontal,
                    Line::FALSE,
                )
                .maybe_clamp(min_size.width, max_size.width);
            let height = ((width - box_sizing_adjustment.width).max(0.0) / ratio + box_sizing_adjustment.height)
                .maybe_clamp(min_size.height, max_size.height);
            let content_minimum = min_keyword.height.is_auto()
                && min_is_auto.height
                && !overflow.x.is_scroll_container()
                && !overflow.y.is_scroll_container();
            let height = if content_minimum {
                let content = tree.measure_child_size(
                    candidate.node,
                    Size { width: Some(width), height: None },
                    area_size.map(Some),
                    Size { width: AvailableSpace::Definite(width), height: available_space.height },
                    SizingMode::ContentSize,
                    AbsoluteAxis::Vertical,
                    Line::FALSE,
                );
                height.max(content.maybe_min(max_size.height))
            } else {
                height
            };
            Size { width, height }
        }
        _ => {
            let measured_size = tree.measure_child_size_both(
                candidate.node,
                known_dimensions,
                area_size.map(Some),
                available_space,
                SizingMode::ContentSize,
                Line::FALSE,
            );
            // pyro: an `anchor-size()` minimum or maximum of one axis of a replaced box with a natural ratio (an
            // `<img>`) reaches the other axis through that ratio, so the box scales uniformly instead of being clamped
            // on one axis alone: the measure above saw the box's own style, where `anchor-size()` resolves to nothing
            // (CSS 2.1 § 10.4 with the resolved minimum/maximum; Chrome; WPT `anchor-size-replaced-001`). The measured
            // size is the natural one here: no size was given in either axis.
            let natural = measured_size.width > 0.0 && measured_size.height > 0.0
                && is_replaced && aspect_ratio.is_none() && known_dimensions.width.is_none() && known_dimensions.height.is_none();
            if let (true, Some(([_, min, max], _))) = (natural, sizes) {
                let ratio = measured_size.width / measured_size.height;
                let width_to_height = |width: f32| (width - box_sizing_adjustment.width).max(0.0) / ratio + box_sizing_adjustment.height;
                let height_to_width = |height: f32| (height - box_sizing_adjustment.height).max(0.0) * ratio + box_sizing_adjustment.width;
                if min.width.is_some() && min.height.is_none() {
                    if let Some(width) = min_size.width {
                        let height = width_to_height(width);
                        min_size.height = Some(min_size.height.map_or(height, |own| own.max(height)));
                    }
                }
                if min.height.is_some() && min.width.is_none() {
                    if let Some(height) = min_size.height {
                        let width = height_to_width(height);
                        min_size.width = Some(min_size.width.map_or(width, |own| own.max(width)));
                    }
                }
                if max.width.is_some() && max.height.is_none() {
                    if let Some(width) = max_size.width {
                        let height = width_to_height(width);
                        max_size.height = Some(max_size.height.map_or(height, |own| own.min(height)));
                    }
                }
                if max.height.is_some() && max.width.is_none() {
                    if let Some(height) = max_size.height {
                        let width = height_to_width(height);
                        max_size.width = Some(max_size.width.map_or(width, |own| own.min(width)));
                    }
                }
            }
            if is_table {
                // pyro: a table's `height` is a minimum (its rows make it taller; grid.rs lays it out so)
                Size {
                    width: known_dimensions.width.map_or(measured_size.width, |width| width.max(measured_size.width)),
                    height: known_dimensions.height.map_or(measured_size.height, |height| height.max(measured_size.height)),
                }
            } else {
                let mut size = known_dimensions.unwrap_or(measured_size);
                // pyro: when both width and height are auto on a non-replaced box (e.g. an abspos
                // grid with percentage tracks), re-measure height at the resolved width so
                // percentage tracks resolve against the container's intrinsic width
                // (WPT css-grid `grid-container-percentage-001`).
                if !is_replaced && known_dimensions.width.is_none() && known_dimensions.height.is_none() {
                    let clamped_w = size.width.maybe_clamp(min_size.width, max_size.width);
                    let h = tree.measure_child_size(
                        candidate.node,
                        Size { width: Some(clamped_w), height: None },
                        area_size.map(Some),
                        Size { width: AvailableSpace::Definite(clamped_w), height: available_space.height },
                        SizingMode::ContentSize,
                        AbsoluteAxis::Vertical,
                        Line::FALSE,
                    );
                    size.height = h;
                }
                size
            }
        }
    }
    .maybe_clamp(min_size, max_size);
    let final_size = match table_min_width {
        Some(min_width) => Size { width: final_size.width.max(min_width), ..final_size },
        None => final_size,
    };

    if trial || tree.checks_position_overflow(candidate.node) {
        let shift = anchor_container.map_or(Point::ZERO, |container| tree.position_try_scroll_offset_in_layout_axes(candidate.node, container));
        let visual_axis = |mut axis: OofAxis, delta: f32, anchored_start: bool, anchored_end: bool| {
            if anchored_start { axis.inset.start = axis.inset.start.map(|start| start - delta); }
            if anchored_end { axis.inset.end = axis.inset.end.map(|end| end + delta); }
            axis
        };
        let horizontal = visual_axis(horizontal, shift.x, insets.is_some_and(|r| r.left.is_some()), insets.is_some_and(|r| r.right.is_some()));
        let vertical = visual_axis(vertical, shift.y, insets.is_some_and(|r| r.top.is_some()), insets.is_some_and(|r| r.bottom.is_some()));
        let fits_axis = |axis: OofAxis, extent| extent <= axis.stretch_fit_size()
            && axis.inset.start.unwrap_or_default() + axis.inset.end.unwrap_or_default() <= axis.cb_size;
        let fits = fits_axis(horizontal, final_size.width) && fits_axis(vertical, final_size.height);
        if trial {
            let space = Size { width: horizontal.inset_modified_containing_block_size(), height: vertical.inset_modified_containing_block_size() };
            return Err((fits, space));
        }
        tree.set_position_overflow(candidate.node, !fits);
    }
    let layout_input = LayoutInput {
        known_dimensions: final_size.map(Some),
        known_dimensions_are_definite: Size { width: true, height: height_is_definite },
        parent_size: area_size.map(Some),
        available_space,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        run_mode: RunMode::PerformLayout,
        vertical_margins_are_collapsible: Line::FALSE,
        extra_padding: Rect::ZERO,
    };
    before_layout(tree, &layout_input);
    if !trial {
        tree.prepare_oof_children(candidate.node);
    }
    let mut layout_output = tree.compute_child_layout(candidate.node, layout_input);
    let calc_size = tree.uses_calc_size(candidate.node);
    let final_size = Size {
        width: if size_style.width.is_stretch() || calc_size { layout_output.size.width } else { final_size.width },
        height: if size_style.height.is_stretch() || calc_size { layout_output.size.height } else { final_size.height },
    };

    // Resolve auto margins <https://www.w3.org/TR/css-position-3/#abspos-margins>
    let horizontal_margin = horizontal.resolve_margins(final_size.width);
    let vertical_margin = vertical.resolve_margins(final_size.height);
    let resolved_margin = Rect {
        left: horizontal_margin.start,
        right: horizontal_margin.end,
        top: vertical_margin.start,
        bottom: vertical_margin.end,
    };

    // Align the margin box within the IMCB <https://www.w3.org/TR/css-position-3/#abspos-alignment>
    let mut location = Point {
        x: horizontal.position(final_size.width, horizontal_margin) + area_offset.x,
        y: vertical.position(final_size.height, vertical_margin) + area_offset.y,
    };
    let centered = |center: f32, extent: f32, axis: &OofAxis, offset: f32, margin: Line<f32>, shift: f32| {
        let low = offset + axis.inset.start.unwrap_or(0.) + margin.start;
        let high = offset + axis.cb_size - axis.inset.end.unwrap_or(0.) - margin.end - extent;
        let unshifted = center - (extent + margin.end - margin.start) * 0.5;
        let value = unshifted - shift;
        let scroll_moved = shift != 0.0 && low <= high && unshifted >= low - 0.5 && unshifted <= high + 0.5;
        let clamped = if axis.safety == AlignmentSafety::Unsafe || scroll_moved {
            value
        } else if high < low && axis.safety == AlignmentSafety::Default {
            // CSS Align 3 § 4.4 / CSS Anchor 1: auto-safety falls back to clamping within the
            // original containing block when the box overflows the inset-modified containing block.
            let cb_low = offset + margin.start;
            let cb_high = offset + axis.cb_size - margin.end - extent;
            if cb_high < cb_low {
                axis.position(extent, margin) + offset
            } else {
                value.min(cb_high).max(cb_low)
            }
        } else {
            value.min(high).max(low)
        };
        clamped + shift
    };
    if let Some(center) = anchor_center {
        let shift = anchor_container.map_or(Point::ZERO, |container| tree.position_try_scroll_offset_in_layout_axes(candidate.node, container));
        if let Some(x) = center.x { location.x = centered(x,final_size.width,&horizontal,area_offset.x,horizontal_margin,shift.x); }
        if let Some(y) = center.y { location.y = centered(y,final_size.height,&vertical,area_offset.y,vertical_margin,shift.y); }
    }

    // Note: axis intentionally switched here as scrollbars take up space in the opposite axis
    // to the axis in which scrolling is enabled.
    let scrollbar_size = scrollbar_gutter_size;

    let layout = Layout {
        order: candidate.order,
        size: final_size,
        #[cfg(feature = "content_size")]
        scrollable_overflow_rect: layout_output.scrollable_overflow_rect,
        scrollbar_size,
        location,
        padding,
        border,
        margin: resolved_margin,
    };
    tree.set_unrounded_layout(candidate.node, &layout);

    Ok(OofBoxLayout {
        layout,
        surfaced: layout_output.oof_candidates.take(),
        #[cfg(feature = "content_size")]
        overflow,
        #[cfg(feature = "content_size")]
        contain,
    })
}

/// Perform final layout on the out-of-flow candidates for which the current node is the
/// containing block, and collect the remainder into `unclaimed` for further bubbling.
///
/// - `node_id` is the current node. If its detailed layout info (as returned by
///   [`LayoutContainingBlock::get_detailed_layout_info`]) indicates that it is a grid container,
///   each claimed box is positioned relative to the grid area determined by its grid-placement
///   properties rather than the passed inset-resolution area.
/// - `candidates` is the merged, document-ordered list of candidates held by the current node
///   (direct out-of-flow children plus candidates bubbled from in-flow children). Anchors must be
///   relative to the current node's border box.
/// - `area_size`/`area_offset` describe the inset-resolution area of the current node
///   (border box minus borders and scrollbar gutters).
/// - `claims` describes which out-of-flow positions the current node acts as a containing block
///   for (see [`CoreStyle::is_containing_block`]). The final root positioning pass claims all.
/// - `container_overflow` is the `overflow` style of the containing block.
///
/// Laying out a claimed box may surface further candidates from within its subtree (e.g. a
/// `position: fixed` descendant of a `position: absolute` box). These are re-swept: claimed ones
/// are appended to the work list, unclaimed ones are added to `unclaimed`.
///
/// The ids of claimed boxes are appended to `hoisted` in order. Returns the scrollable overflow
/// contribution of the claimed boxes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_oof_layout(
    tree: &mut impl LayoutContainingBlock,
    node_id: NodeId,
    candidates: &[OofCandidate],
    area_size: Size<f32>,
    area_offset: Point<f32>,
    direction: Direction,
    claims: ContainingBlockClaims,
    container_overflow: Point<Overflow>,
    viewport_scrollable: Point<bool>,
    #[cfg_attr(not(feature = "content_size"), allow(unused_variables))] reversed: Point<bool>,
    hoisted: &mut Vec<NodeId>,
    unclaimed: &mut OofCandidates,
    initial_containing_block: bool,
) -> Rect<f32> {
    // pyro: any box in the top layer has the initial containing block, whatever its
    // ancestors claim (css-position-4 § 3.2): only the root pass lays it out.
    fn claimed(
        tree: &impl LayoutContainingBlock,
        node_id: NodeId,
        claims: ContainingBlockClaims,
        initial_containing_block: bool,
        candidate: &OofCandidate,
    ) -> bool {
        candidate.containing_block.is_some()
            || (claims.for_position(candidate.position)
                && (initial_containing_block || !tree.containing_block_passes_over(node_id, candidate.node))
                && (initial_containing_block
                    || !tree.static_position_is_containing_block(candidate.node)))
    }
    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let mut absolute_overflow_rect = Rect::ZERO;
    #[cfg(feature = "content_size")]
    if direction.is_rtl() {
        absolute_overflow_rect = absolute_overflow_rect.union(Rect { right: area_size.width.max(0.0), ..Rect::ZERO });
    }

    if candidates.is_empty() {
        return absolute_overflow_rect;
    }

    #[cfg(feature = "content_size")]
    let is_scroll_container = container_overflow.x.is_scroll_container() || container_overflow.y.is_scroll_container();
    #[cfg(feature = "content_size")]
    let overflow_container = ScrollableOverflowContainer {
        parent_is_scroll_container: is_scroll_container,
        parent_size: area_size,
        reversed,
        padding: Rect::ZERO,
    };

    // Split the candidate list into an initial work list of claimed candidates and the unclaimed
    // remainder. Further claimed candidates surfaced while laying out a claimed box are appended
    // to the work list (Blink-style re-sweep).
    let mut worklist: Vec<OofCandidate> = Vec::new();
    for candidate in candidates {
        // pyro: a candidate with a containing block of its own is laid out here.
        if claimed(&*tree, node_id, claims, initial_containing_block, candidate) {
            worklist.push(*candidate);
        } else {
            unclaimed.push(*candidate);
        }
    }

    #[cfg(not(feature = "grid"))]
    let _ = node_id;

    let mut index = 0;
    while index < worklist.len() {
        let candidate = worklist[index];
        index += 1;
        hoisted.push(candidate.node);

        let OofBoxLayout {
            layout,
            surfaced,
            #[cfg(feature = "content_size")]
            overflow,
            #[cfg(feature = "content_size")]
            contain,
        } = {
            // pyro: against its own containing block (an inline box's), not a grid area.
            let (box_area_size, box_area_offset) = candidate.containing_block.unwrap_or((area_size, area_offset));
            layout_oof_box(
                tree,
                candidate,
                Some(node_id),
                box_area_size,
                box_area_offset,
                direction,
                container_overflow,
                viewport_scrollable,
                #[cfg(feature = "grid")]
                candidate.containing_block.is_none().then_some(node_id),
                |_, _| {},
            )
        };
        let location = layout.location;
        let final_size = layout.size;

        // Re-sweep any candidates surfaced from within the box's subtree, translating their
        // anchors so they are relative to this node's border box
        let mut surfaced = surfaced;
        if !surfaced.is_empty() {
            surfaced.translate(location);
            let mut insert_at = index;
            for surfaced_candidate in surfaced.iter() {
                if claimed(&*tree, node_id, claims, initial_containing_block, surfaced_candidate) {
                    worklist.insert(insert_at, *surfaced_candidate);
                    insert_at += 1;
                } else {
                    unclaimed.push(*surfaced_candidate);
                }
            }
        }

        #[cfg(feature = "content_size")]
        {
            let anchor_shift = tree.oof_anchor_scroll_offset(candidate.node, node_id);
            let relative_location = Point {
                x: location.x - area_offset.x + anchor_shift.x,
                y: location.y - area_offset.y + anchor_shift.y,
            };
            absolute_overflow_rect = absolute_overflow_rect.union(compute_scrollable_overflow_contribution(
                relative_location,
                final_size,
                layout.scrollable_overflow_rect.rect(),
                layout.border,
                overflow,
                contain,
                &overflow_container,
                Rect::ZERO,
            ));
        }
    }

    absolute_overflow_rect
}

#[cfg(test)]
mod tests {
    use super::{resolve_static_offset, OofAlignment, OofAxis};
    use crate::geometry::{Line, Point, Rect, Size};
    use crate::style::AlignmentSafety;
    use crate::tree::{AxisStaticAlign, AxisStaticEdge, AxisStaticPosition};

    fn sp(
        area: Line<f32>,
        keyword: AxisStaticEdge,
        safety: AlignmentSafety,
        fallback: AxisStaticEdge,
    ) -> AxisStaticPosition {
        AxisStaticPosition { area, align: AxisStaticAlign { keyword, safety, fallback }, safe_area: None }
    }

    fn resolve_x(sp_x: AxisStaticPosition, width: f32, margin: Rect<f32>) -> f32 {
        let position = Point { x: sp_x, y: AxisStaticPosition::from_edge(0.0, AxisStaticEdge::Start) };
        resolve_static_offset(position, Size { width, height: 10.0 }, margin).x
    }

    const AREA: Line<f32> = Line { start: 10.0, end: 110.0 };
    const NO_MARGIN: Rect<f32> = Rect { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
    const MARGIN: Rect<f32> = Rect { left: 5.0, right: 15.0, top: 0.0, bottom: 0.0 };

    #[test]
    fn start_alignment() {
        let sp_x = sp(AREA, AxisStaticEdge::Start, AlignmentSafety::Unsafe, AxisStaticEdge::Start);
        assert_eq!(resolve_x(sp_x, 20.0, NO_MARGIN), 10.0);
        assert_eq!(resolve_x(sp_x, 20.0, MARGIN), 15.0);
    }

    #[test]
    fn end_alignment() {
        let sp_x = sp(AREA, AxisStaticEdge::End, AlignmentSafety::Unsafe, AxisStaticEdge::End);
        assert_eq!(resolve_x(sp_x, 20.0, NO_MARGIN), 90.0);
        assert_eq!(resolve_x(sp_x, 20.0, MARGIN), 75.0);
    }

    #[test]
    fn center_alignment() {
        let sp_x = sp(AREA, AxisStaticEdge::Center, AlignmentSafety::Unsafe, AxisStaticEdge::Center);
        assert_eq!(resolve_x(sp_x, 20.0, NO_MARGIN), 50.0);
        // Center offsets by half the margin difference
        assert_eq!(resolve_x(sp_x, 20.0, MARGIN), 45.0);
    }

    #[test]
    fn safe_alignment_falls_back_only_on_overflow() {
        let sp_x = sp(AREA, AxisStaticEdge::End, AlignmentSafety::Safe, AxisStaticEdge::Start);
        // Fits: aligned to the end
        assert_eq!(resolve_x(sp_x, 20.0, NO_MARGIN), 90.0);
        // Margin box exactly fills the area: no fallback
        assert_eq!(resolve_x(sp_x, 100.0, NO_MARGIN), 10.0);
        // Margin box overflows the area: falls back to start
        assert_eq!(resolve_x(sp_x, 120.0, NO_MARGIN), 10.0);
        assert_eq!(resolve_x(sp_x, 90.0, MARGIN), 15.0);
    }

    #[test]
    fn unsafe_alignment_never_falls_back() {
        let sp_x = sp(AREA, AxisStaticEdge::End, AlignmentSafety::Unsafe, AxisStaticEdge::Start);
        assert_eq!(resolve_x(sp_x, 120.0, NO_MARGIN), -10.0);
    }

    /// A 200-tall box with zero insets in a 150-tall `position-area` cell
    fn cell_axis(alignment: OofAlignment, overflow_limit: Line<f32>) -> OofAxis {
        OofAxis {
            cb_size: 150.0,
            overflow_limit,
            inset: Line { start: Some(0.0), end: Some(0.0) },
            margin: Line { start: Some(0.0), end: Some(0.0) },
            static_position: AxisStaticPosition::from_edge(0.0, AxisStaticEdge::Start),
            alignment,
            safety: AlignmentSafety::Default,
            is_inline: false,
            reversed: false,
            is_scroll_axis: false,
        }
    }

    #[test]
    fn default_overflow_limit_includes_original_containing_block() {
        const ZERO: Line<f32> = Line { start: 0.0, end: 0.0 };
        // Cell 250..400 of a 0..400 containing block (WPT css-anchor-position
        // `last-successful-basic`, flip-block): start alignment shifts up to stay inside the
        // containing block, not the cell
        let bottom_cell = cell_axis(OofAlignment::Start, Line { start: -250.0, end: 150.0 });
        assert_eq!(bottom_cell.position(200.0, ZERO), -50.0);
        // Cell 0..150 of the same containing block, end-aligned: clamped at its start
        let top_cell = cell_axis(OofAlignment::End, Line { start: 0.0, end: 400.0 });
        assert_eq!(top_cell.position(200.0, ZERO), 0.0);
        // Without position-area the limit is the containing block itself: start-aligned
        let no_area = cell_axis(OofAlignment::Start, Line { start: 0.0, end: 150.0 });
        assert_eq!(no_area.position(200.0, ZERO), 0.0);
    }

    #[test]
    fn degenerate_area() {
        // A zero-extent area (static positions emitted by block layout) behaves as an anchor point
        let anchor = AxisStaticPosition::from_edge(40.0, AxisStaticEdge::Start);
        assert_eq!(resolve_x(anchor, 20.0, NO_MARGIN), 40.0);
        let anchor_end = AxisStaticPosition::from_edge(40.0, AxisStaticEdge::End);
        assert_eq!(resolve_x(anchor_end, 20.0, NO_MARGIN), 20.0);
    }
}
