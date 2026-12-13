//! Computes the [flexbox](https://css-tricks.com/snippets/css/a-guide-to-flexbox/) layout algorithm on [`TaffyTree`](crate::TaffyTree) according to the [spec](https://www.w3.org/TR/css-flexbox-1/)
use crate::compute::common::alignment::{
    child_first_baseline, compute_alignment_offset, resolve_self_alignment_safety,
};
use crate::geometry::{Line, Point, Rect, Size};
use crate::geometry::AbsoluteAxis;
use crate::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace, Contain,
    JustifyContent, LengthPercentageAuto, Overflow, Position,
};
use crate::style::{CoreStyle, FlexDirection, FlexboxContainerStyle, FlexboxItemStyle};
use crate::style_helpers::{TaffyMaxContent, TaffyMinContent};
use crate::tree::{
    AxisStaticAlign, AxisStaticEdge, AxisStaticPosition, LayoutFlexboxContainer, LayoutPartialTreeExt, NodeId,
    OofPositioningArea,
};
use crate::tree::{Baselines, Layout, LayoutInput, LayoutOutput, OofCandidate, OofCandidates, RunMode, SizingMode};
use crate::util::debug::debug_log;
use crate::util::sys::{f32_max, f32_min, new_vec_with_capacity, Vec};
use crate::util::MaybeMath;
use crate::util::{MaybeResolve, ResolveOrZero};
use crate::{BoxGenerationMode, BoxSizing, Dimension, Direction, RequestedAxis};

use super::common::alignment::apply_alignment_fallback;
#[cfg(feature = "content_size")]
use super::common::scrollable_overflow::{
    compute_scrollable_overflow_contribution, finalize_scrollable_overflow, ScrollableOverflowContainer,
};
use super::common::sizing_keyword::{resolve_sizing_keyword, SizingKeywordResolution};

/// The intermediate results of a flexbox calculation for a single item
struct FlexItem {
    /// The identifier for the associated node
    node: NodeId,

    /// The order of the node relative to it's siblings
    order: u32,

    /// The base size of this item
    size: Size<Option<f32>>,
    /// The raw size style of this item. Used to detect and resolve sizing
    /// keywords (`min-content`, `max-content`, `fit-content`, `fit-content(...)`, and `stretch`)
    size_style: Size<Dimension>,
    /// The minimum allowable size of this item
    min_size: Size<Option<f32>>,
    /// The maximum allowable size of this item
    max_size: Size<Option<f32>>,
    /// The aspect ratio of this item
    aspect_ratio: Option<f32>,
    /// pyro: a replaced element's natural ratio (its `aspect-ratio` is `auto`), between content boxes
    natural_ratio: Option<f32>,
    /// pyro: the item is a replaced element
    is_replaced: bool,
    /// pyro: what the box `aspect_ratio` is between is smaller than the border box by: padding and
    /// border for a `content-box` box or `aspect-ratio: auto <ratio>` on a non-replaced box (a
    /// content-box ratio), else nothing (css-sizing-4 §5.1)
    ratio_inset: Size<f32>,
    /// pyro: the item is a table, never smaller than its min-content size in the main axis
    is_table: bool,
    /// pyro: the sizing keywords of its min and max sizes (`min_size`/`max_size` have none: `auto` there),
    /// resolved by measuring the item (`resolve_size_keyword`)
    min_size_keyword: Size<Dimension>,
    max_size_keyword: Size<Dimension>,
    /// pyro: whether each axis's authored `min-*` size was `auto` (an unresolvable percentage
    /// `min-*` size is not `auto` and behaves as `0`, not automatic minimum size).
    min_size_is_auto: Size<bool>,
    /// pyro: `visibility: collapse`, a collapsed flex item (css-flexbox-1 §4.4)
    collapse: bool,
    /// pyro: a collapsed item's strut, the cross size of its line in the layout round with every item in
    /// (`measure_collapsed_item_struts`); while it is set, the item is collected into a line with no main
    /// size and then left out of it (`exclude_collapsed_items`)
    strut: Option<f32>,
    /// The cross-alignment of this item
    align_self: AlignSelf,

    /// The overflow style of the item
    overflow: Point<Overflow>,
    /// The contain style of the item
    contain: Contain,
    /// pyro: the space the item's scrollbar gutters take in each axis (`CoreStyle::scrollbar_gutter_size`)
    scrollbar_size: Size<f32>,
    /// The flex shrink style of the item
    flex_shrink: f32,
    /// The flex grow style of the item
    flex_grow: f32,
    /// Whether the item's used flex basis is definite (rather than derived from the item's content)
    flex_basis_is_definite: bool,
    /// pyro: whether `flex-basis` was authored as something other than `auto`, so it overrides `width`/`height`
    flex_basis_overrides_main_size: bool,

    /// The minimum size of the item. This differs from min_size above because it also
    /// takes into account content based automatic minimum sizes
    resolved_minimum_main_size: f32,

    /// The `position: relative` offset of this item, resolved to (width, height) in the
    /// container's coordinate space (zero for non-relative items)
    relative_inset: Size<f32>,
    /// The margin of this item
    margin: Rect<f32>,
    /// Whether each margin is an auto margin or not
    margin_is_auto: Rect<bool>,
    /// The padding of this item
    padding: Rect<f32>,
    /// The border of this item
    border: Rect<f32>,

    /// The default size of this item
    flex_basis: f32,
    /// The default size of this item, minus padding and border
    inner_flex_basis: f32,
    /// The amount by which this item has deviated from its target size
    violation: f32,
    /// Whether the item hit its minimum main size while shrinking under negative free space.
    shrank_to_min: bool,
    /// Is the size of this item locked
    frozen: bool,

    /// Either the max- or min- content flex fraction
    /// See https://www.w3.org/TR/css-flexbox-1/#intrinsic-main-sizes
    content_flex_fraction: f32,
    /// pyro: the item's border-box min- or max-content contribution computed during intrinsic sizing
    content_contribution: f32,

    /// The proposed inner size of this item
    hypothetical_inner_size: Size<f32>,
    /// The proposed outer size of this item
    hypothetical_outer_size: Size<f32>,
    /// The size that this item wants to be
    target_size: Size<f32>,
    /// The size that this item wants to be, plus any padding and border
    outer_target_size: Size<f32>,

    /// The position of the bottom edge of this item
    baseline: f32,
    /// pyro: on a central baseline (`AlgoConstants::block_baseline_synthesis` 0.5, rows), the
    /// position of this item's central baseline (synthesized in its middle without one), for the
    /// container's `Baselines::dominant_first`.
    dominant_baseline: Option<f32>,
    /// pyro: the position of this item's last baseline in the container's block axis (synthesized at its block-end
    /// edge without one), for the container's `Baselines::last` (css-align-3 §9.1, Blink `BaselineAccumulator`)
    last_baseline: f32,
    /// pyro: on a central baseline (rows), the position of this item's central last baseline (synthesized in its
    /// middle), for the container's `Baselines::dominant_last`
    dominant_last_baseline: Option<f32>,
    /// pyro: in a row, for an item in baseline alignment, the position (in the container's block axis) of the
    /// baseline its baseline-sharing group aligns on, at its final place: the line's shared baseline
    aligned_baseline: Option<f32>,
    /// pyro: the item's block flow across the cross axis (`FlexboxItemStyle::baseline_flow`): `Some(far)` when it
    /// has baselines in that axis, `far` being whether its block-start is the line's far (right, bottom) side
    baseline_flow: Option<bool>,
    /// pyro: whether the item's baseline-sharing group (css-align-3 §9.1) aligns to the far side of its line
    /// (`FlexItem::baseline_group_is_far`), set with `baseline_distance` for items in baseline alignment
    baseline_group_is_far: bool,
    /// pyro: the distance from the item's outer (margin-box) edge on its baseline-sharing group's side to its
    /// baseline; 0 when its group has no other item in its line (the alignment is that of the side then)
    baseline_distance: f32,

    /// A temporary value for the main offset
    ///
    /// Offset is the relative position from the item's natural flow position based on
    /// relative position values, alignment, and justification. Does not include margin/padding/border.
    offset_main: f32,
    /// A temporary value for the cross offset
    ///
    /// Offset is the relative position from the item's natural flow position based on
    /// relative position values, alignment, and justification. Does not include margin/padding/border.
    offset_cross: f32,

    /// Out-of-flow candidates bubbled out of this item's subtree. Anchors are relative to the
    /// container's border box (translated when the item's final layout is computed).
    oof_candidates: OofCandidates,
}

impl FlexItem {
    /// The size that the item's size styles exclude: padding + border for `box-sizing: content-box`, otherwise zero
    fn box_sizing_adjustment(&self, style: &impl CoreStyle) -> Size<f32> {
        if style.box_sizing() == BoxSizing::ContentBox {
            (self.padding + self.border).sum_axes()
        } else {
            Size::ZERO
        }
    }

    /// Returns true if the item is a <https://www.w3.org/TR/css-overflow-3/#scroll-container>
    fn is_scroll_container(&self) -> bool {
        self.overflow.x.is_scroll_container() | self.overflow.y.is_scroll_container()
    }

    /// Returns true if either axis uses `overflow: scroll` or `overflow: auto`
    /// (`Overflow::Scroll`), excluding non-scrolling `Overflow::Hidden`.
    fn is_scrollable_container(&self) -> bool {
        matches!(self.overflow.x, Overflow::Scroll) || matches!(self.overflow.y, Overflow::Scroll)
    }

    /// Whether the used cross size of the item is the cross size of its flex line: it has a cross size of
    /// `stretch`, or of `auto` with `align-self: stretch`, and neither of its cross-axis margins is `auto`.
    #[inline(always)]
    fn is_stretched(&self, dir: FlexDirection) -> bool {
        let cross_size = self.size_style.cross(dir);
        !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
            && (cross_size.is_stretch() || (self.align_self == AlignSelf::STRETCH && cross_size.is_auto()))
    }

    /// Returns true if the item participates in baseline alignment: it has `align-self: baseline`
    /// and neither of its cross-axis margins are `auto`.
    /// See <https://www.w3.org/TR/css-flexbox-1/#baseline-participation>
    fn participates_in_baseline_alignment(&self, dir: FlexDirection) -> bool {
        self.align_self == AlignSelf::BASELINE
            && !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
    }

    /// pyro: whether the item takes part in last-baseline alignment (`align-self: last baseline`, no `auto`
    /// cross-axis margin); its group is aligned on the line's last baseline, from the line's cross end
    fn participates_in_last_baseline_alignment(&self, dir: FlexDirection) -> bool {
        self.align_self.keyword == AlignItemsKeyword::LastBaseline
            && !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
    }

    /// pyro: whether the item takes part in first- or last-baseline alignment
    fn participates_in_any_baseline_alignment(&self, dir: FlexDirection) -> bool {
        self.participates_in_baseline_alignment(dir) || self.participates_in_last_baseline_alignment(dir)
    }

    /// pyro: whether the item measures its baseline from its far (right, bottom) edge in the cross axis: the
    /// block-start of the writing mode its baseline is read in (Blink `DetermineBaselineWritingMode`) is there.
    /// That is its own for an item with baselines in the cross axis (`baseline_flow`); for one without, the
    /// container's in a row (its block-start, the top), and in a column the writing mode orthogonal to the
    /// container's (`FlexboxContainerStyle::inline_baseline_synthesis`).
    fn baseline_start_is_far(&self, constants: &AlgoConstants) -> bool {
        match self.baseline_flow {
            Some(far) => far,
            None => constants.is_column && constants.inline_baseline_start_is_far,
        }
    }

    /// pyro: whether the item's baseline-sharing group aligns to the far side of its line (css-align-3 §9.1,
    /// Blink `DetermineBaselineGroup`): items measure a first baseline from the block-start and a last one from
    /// the block-end of the writing mode they read it in, and align to that side; `wrap-reverse` swaps the two
    /// (Blink measures from the other side and puts the group at the other end of the line).
    fn baseline_group_is_far(&self, constants: &AlgoConstants) -> bool {
        let from_end = (self.align_self.keyword == AlignItemsKeyword::LastBaseline) != constants.is_wrap_reverse;
        self.baseline_start_is_far(constants) != from_end
    }
}

/// A line of [`FlexItem`] used for intermediate computation
struct FlexLine<'a> {
    /// The slice of items to iterate over during computation of this line
    items: &'a mut [FlexItem],
    /// The dimensions of the cross-axis
    cross_size: f32,
    /// The relative offset of the cross-axis
    offset_cross: f32,
}

/// Values that can be cached during the flexbox algorithm
#[derive(Clone)]
struct AlgoConstants {
    /// pyro: where items without a baseline synthesize one in the block axis
    /// (`FlexboxContainerStyle::block_baseline_synthesis`): 0.5 on a central baseline.
    block_baseline_synthesis: f32,
    /// pyro: in a column, where items without a baseline across the cross (inline) axis synthesize one, as a
    /// fraction of their border box from its left edge (`FlexboxContainerStyle::inline_baseline_synthesis`)
    inline_baseline_synthesis: f32,
    /// pyro: whether such items measure their baseline from the right edge (see `FlexItem::baseline_start_is_far`)
    inline_baseline_start_is_far: bool,
    /// The direction of the current segment being laid out
    dir: FlexDirection,
    /// The layout direction of the current segment being laid out
    layout_direction: Direction,
    /// Is this segment a row
    is_row: bool,
    /// Is this segment a column
    is_column: bool,
    /// Is wrapping enabled (in either direction)
    is_wrap: bool,
    /// Is the wrap direction inverted
    is_wrap_reverse: bool,
    /// Are items balanced across lines (`flex-wrap: balance`)?
    #[cfg(feature = "flexbox_balance")]
    is_balance: bool,
    /// The requested minimum number of lines (`flex-line-count`). `Some` for every
    /// multi-line container, `None` for `nowrap`.
    #[cfg(feature = "flexbox_balance")]
    line_count: Option<u16>,

    /// The item's min_size style
    min_size: Size<Option<f32>>,
    /// The item's max_size style
    max_size: Size<Option<f32>>,
    /// The border of this section
    border: Rect<f32>,
    /// The space between the content box and the border box.
    /// This consists of padding + border + scrollbar_gutter.
    content_box_inset: Rect<f32>,
    /// The border and scrollbar gutters surrounding the padding box.
    padding_box_inset: Rect<f32>,
    /// The resolved padding used for scrollable overflow contributions.
    #[cfg(feature = "content_size")]
    padding: Rect<f32>,
    /// The size reserved for scrollbar gutters in each axis
    scrollbar_gutter: Point<f32>,
    /// Whether the node being laid out is a scroll container
    #[cfg(feature = "content_size")]
    is_scroll_container: bool,
    /// The gap of this section
    gap: Size<f32>,
    /// The align_items property of this node
    align_items: AlignItems,
    /// The align_content property of this node
    align_content: AlignContent,
    /// The justify_content property of this node
    justify_content: JustifyContent,

    /// The border-box size of the node being laid out (if known)
    node_outer_size: Size<Option<f32>>,
    /// The content-box size of the node being laid out (if known)
    node_inner_size: Size<Option<f32>>,
    /// Whether the known main size of the node (if any) is definite. This is `false` when a parent
    /// imposes a main size on this node that is derived from the node's own content, in which case
    /// it is indefinite for the purposes of resolving percentage sizes of items and collecting items
    /// into flex lines. See <https://www.w3.org/TR/css-flexbox-1/#definite-sizes>.
    known_main_size_is_definite: bool,
    /// Whether the node has a known main size which is definite (as of the start of layout,
    /// before the main size is determined from the node's contents)
    has_definite_main_size: bool,
    /// Whether the node has a known cross size which is definite
    has_definite_cross_size: bool,
    /// pyro: whether `stretch` cross-size items stretch to the container's definite cross size
    /// during hypothetical cross-size measurement (CSSWG #11784; WPT `stretch/flex-line-003`, `-004`).
    stretch_cross_during_measure: bool,
    /// Whether the cross-axis space that non-stretched items are fit-content sized into is
    /// definite (either the node's cross size is definite, or the cross-axis available space is).
    /// A size resolved by fit-content sizing against definite available space is itself definite
    /// (see <https://www.w3.org/TR/css-sizing-3/#definite>).
    cross_axis_available_space_is_definite: bool,

    /// The size of the virtual container containing the flex items.
    container_size: Size<f32>,
    /// The size of the internal container
    inner_container_size: Size<f32>,
    /// pyro: parent-BFC float exclusions and fragmentainer `(first_col_end_rel, col_height)`
    /// for a fragmentable column flex container (`clearance-parallel-flow-002`).
    parallel_exclusions: Vec<(f32, f32, f32, f32, bool)>,
    parallel_fragmentainer: Option<(f32, f32)>,
}

impl AlgoConstants {
    /// When a multi-line container requests a minimum number of lines (`flex-line-count`),
    /// definite cross-axis available space for measuring items is divided between the requested
    /// number of lines (after subtracting the cross-axis gaps between them).
    /// See <https://github.com/w3c/csswg-drafts/issues/13414>
    #[inline]
    fn divided_cross_space(&self, cross_available_space: f32) -> f32 {
        #[cfg(feature = "flexbox_balance")]
        if let Some(line_count) = self.line_count {
            if line_count > 1 {
                let line_count = line_count as f32;
                return (cross_available_space - (line_count - 1.0) * self.gap.cross(self.dir)) / line_count;
            }
        }
        cross_available_space
    }
}

/// Computes the layout of a box according to the flexbox algorithm
pub fn compute_flexbox_layout(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    inputs: LayoutInput,
) -> LayoutOutput {
    let LayoutInput { known_dimensions, parent_size, run_mode, .. } = inputs;
    let style = tree.get_flexbox_container_style(node);

    // Pull these out earlier to avoid borrowing issues
    let contain = style.contain();
    let aspect_ratio = style.aspect_ratio();
    let padding = style.padding().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let border = style.border().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_sum } else { Size::ZERO };

    let min_size = style
        .min_size()
        .maybe_resolve(parent_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let max_size = style
        .max_size()
        .maybe_resolve(parent_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let clamped_style_size = if inputs.sizing_mode == SizingMode::InherentSize {
        style
            .size()
            .maybe_resolve(parent_size, |val, basis| tree.calc(val, basis))
            .maybe_apply_aspect_ratio(aspect_ratio)
            .maybe_add(box_sizing_adjustment)
            .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };

    // If both min and max in a given axis are set and max <= min then this determines the size in that axis
    let min_max_definite_size = min_size.zip_map(max_size, |min, max| match (min, max) {
        (Some(min), Some(max)) if max <= min => Some(min),
        _ => None,
    });

    // The size of the container should be floored by the padding and border
    let mut styled_based_known_dimensions =
        known_dimensions.or(min_max_definite_size.or(clamped_style_size).maybe_max(padding_border_sum));

    debug_log!("FLEX:", dbg:style.flex_direction());
    let height_from_ratio = aspect_ratio.is_some() && style.size().height.is_auto();
    drop(style);
    if let Some(preferred) = styled_based_known_dimensions.height.filter(|_| {
        inputs.sizing_mode == SizingMode::InherentSize && known_dimensions.height.is_none() && !height_from_ratio
    }) {
        let bounds = tree.get_flexbox_child_style(node);
        let content = |keyword: Dimension| {
            matches!(keyword.tag(), crate::CompactLength::MIN_CONTENT_TAG | crate::CompactLength::MAX_CONTENT_TAG)
        };
        let minimum = content(bounds.min_size_keyword().height);
        let maximum = content(bounds.max_size_keyword().height);
        drop(bounds);
        if minimum || maximum {
            let intrinsic = tree.measure_child_size(
                node,
                Size { width: styled_based_known_dimensions.width, height: None },
                parent_size,
                Size { height: AvailableSpace::MaxContent, ..inputs.available_space },
                SizingMode::ContentSize,
                AbsoluteAxis::Vertical,
                inputs.vertical_margins_are_collapsible,
            );
            styled_based_known_dimensions.height = Some(preferred
                .maybe_min(maximum.then_some(intrinsic))
                .maybe_max(minimum.then_some(intrinsic))
                .maybe_max(min_size.height));
        }
    }

    // pyro: a container whose width is not known yet (it shrinks to fit) resolves its items'
    // percentage padding and margins against zero while it finds its width, then lays them out
    // against that width (cyclic percentages, css-sizing-3 § 5.2.1; WPT css-flexbox
    // `percentage-padding-002`) — and likewise main/inline `stretch` sizing once its clamped
    // width is known (e.g. `inline-flex` with `min-inline-size`; WPT css-forms
    // `input-color-base-appearance-rendering`): it is laid out again at its width.
    if run_mode == RunMode::PerformLayout
        && styled_based_known_dimensions.width.is_none()
        && tree.child_ids(node).any(|child| {
            let style = tree.get_flexbox_child_style(child);
            let padding = style.padding();
            let margin = style.margin();
            !style.position().is_out_of_flow()
                && ([padding.left, padding.right, padding.top, padding.bottom]
                    .iter()
                    .any(|p| p.into_raw().uses_percentage())
                    || [margin.left, margin.right, margin.top, margin.bottom]
                        .iter()
                        .any(|m| m.into_raw().uses_percentage())
                    || style.size().width.is_stretch()
                    || style.size().width.into_raw().uses_percentage()
                    || style.min_size().width.into_raw().uses_percentage()
                    || style.max_size().width.into_raw().uses_percentage()
                    || style.flex_basis().is_stretch()
                    || style.min_size_keyword().width.is_stretch()
                    || style.max_size_keyword().width.is_stretch())
        })
    {
        let width = compute_flexbox_layout(
            tree,
            node,
            LayoutInput { run_mode: RunMode::ComputeSize, axis: RequestedAxis::Horizontal, ..inputs },
        )
        .size
        .width;
        return compute_flexbox_layout(
            tree,
            node,
            LayoutInput { known_dimensions: Size { width: Some(width), ..known_dimensions }, ..inputs },
        );
    }

    // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
    // is ComputeSize (and thus the container's size is all that we're interested in)
    if run_mode == RunMode::ComputeSize {
        if let Size { width: Some(width), height: Some(height) } = styled_based_known_dimensions {
            return LayoutOutput::from_outer_size(Size { width, height });
        }

        // We can also short-circuit if the width is known and only the width has been requested.
        if inputs.axis == RequestedAxis::Horizontal {
            if let Some(width) = styled_based_known_dimensions.width {
                return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
            }
        }
    }

    // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
    // is ComputeSize (and thus the container's size is all that we're interested in)
    if run_mode == RunMode::ComputeSize {
        if let Size { width: Some(width), height: Some(height) } = styled_based_known_dimensions {
            return LayoutOutput::from_outer_size(Size { width, height });
        }
    }

    // Normalize the definiteness flags: they only apply to dimensions which were passed in as known
    // by the parent. Dimensions resolved from the node's own style are always definite.
    let known_dimensions_are_definite = inputs
        .known_dimensions_are_definite
        .zip_map(known_dimensions, |is_definite, known_dimension| is_definite || known_dimension.is_none());

    let mut output = compute_preliminary(
        tree,
        node,
        LayoutInput { known_dimensions: styled_based_known_dimensions, known_dimensions_are_definite, ..inputs },
    );

    // Layout containment suppresses the box's baseline for baseline-alignment purposes
    if contain.suppresses_baseline() {
        output.baselines = Baselines::NONE;
    }

    output
}

/// Compute a preliminary size for an item
fn compute_preliminary(tree: &mut impl LayoutFlexboxContainer, node: NodeId, inputs: LayoutInput) -> LayoutOutput {
    let LayoutInput { known_dimensions, parent_size, available_space, run_mode, .. } = inputs;

    // Define some general constants we will need for the remainder of the algorithm.
    let mut constants = compute_constants(
        tree,
        tree.get_flexbox_container_style(node),
        known_dimensions,
        inputs.known_dimensions_are_definite,
        parent_size,
        available_space,
    );

    // A container with no children has no flex items or lines, so its size follows directly
    // from its own style and the available space.
    if tree.child_count(node) == 0 {
        return compute_empty_container_layout(tree, inputs, constants);
    }

    // 9. Flex Layout Algorithm

    // 9.1. Initial Setup

    // 1. Generate anonymous flex items as described in §4 Flex Items.
    debug_log!("generate_anonymous_flex_items");
    let (mut flex_items, has_hidden_children, has_oof_children) = generate_anonymous_flex_items(tree, node, &constants);

    // 9.2. Line Length Determination

    // 2. Determine the available main and cross space for the flex items
    debug_log!("determine_available_space");
    let available_space = determine_available_space(known_dimensions, available_space, &constants);

    // 3. Determine the flex base size and hypothetical main size of each item.
    debug_log!("determine_flex_base_size");
    determine_flex_base_size(tree, &constants, available_space, &mut flex_items);

    #[cfg(feature = "debug")]
    for item in flex_items.iter() {
        debug_log!("item.flex_basis", item.flex_basis);
        debug_log!("item.inner_flex_basis", item.inner_flex_basis);
        debug_log!("item.hypothetical_outer_size", dbg:item.hypothetical_outer_size);
        debug_log!("item.hypothetical_inner_size", dbg:item.hypothetical_inner_size);
        debug_log!("item.resolved_minimum_main_size", dbg:item.resolved_minimum_main_size);
    }

    // pyro: 10. Collapse visibility:collapse items, done before the lines are collected: a first round with
    // every item in gives each collapsed item its strut, the cross size of its line; this round collects them
    // into lines with no main size and leaves them out from there on (`exclude_collapsed_items`).
    let collapsed_items: Vec<NodeId> = flex_items.iter().filter(|item| item.collapse).map(|item| item.node).collect();
    if !collapsed_items.is_empty() {
        // Struts only make cross sizes
        if !(run_mode == RunMode::ComputeSize && constants.dir.main_axis_is_requested_axis(inputs.axis)) {
            measure_collapsed_item_struts(tree, node, &constants, known_dimensions, available_space, &mut flex_items);
        }
        for item in flex_items.iter_mut() {
            item.frozen = false;
            item.violation = 0.0;
            item.baseline = 0.0;
            item.baseline_distance = 0.0;
            if item.collapse {
                item.strut = Some(item.strut.unwrap_or(0.0));
                item.hypothetical_outer_size.set_main(constants.dir, 0.0);
            }
        }
    }

    // 4. Determine the main size of the flex container
    // This has already been done as part of compute_constants. The inner size is exposed as constants.node_inner_size.

    // 9.3. Main Size Determination

    // 5. Collect flex items into flex lines.
    debug_log!("collect_flex_lines");
    let stored_lines = (run_mode == RunMode::PerformLayout && !constants.is_row && constants.is_wrap)
        .then(|| tree.stored_flex_line_lengths(node))
        .flatten()
        .filter(|lengths| lengths.iter().sum::<usize>() == flex_items.len());
    let mut flex_lines = if let Some(lengths) = stored_lines {
        let mut lines = new_vec_with_capacity(lengths.len());
        let mut rest = flex_items.as_mut_slice();
        for len in lengths {
            let (line_items, tail) = rest.split_at_mut(len);
            lines.push(FlexLine { items: line_items, cross_size: 0.0, offset_cross: 0.0 });
            rest = tail;
        }
        lines
    } else {
        #[cfg(feature = "flexbox_balance")]
        let lines = if constants.is_balance {
            collect_balanced_flex_lines(&constants, available_space, &mut flex_items)
        } else {
            collect_flex_lines(tree, &constants, available_space, &mut flex_items)
        };
        #[cfg(not(feature = "flexbox_balance"))]
        let lines = collect_flex_lines(tree, &constants, available_space, &mut flex_items);
        if run_mode == RunMode::PerformLayout && !constants.is_row && constants.is_wrap {
            let lengths: Vec<usize> = lines.iter().map(|l| l.items.len()).collect();
            tree.store_flex_line_lengths(node, lengths);
        }
        lines
    };

    // pyro: collapsed items leave their lines, each line keeping the largest of their struts
    let line_struts = if collapsed_items.is_empty() { Vec::new() } else { exclude_collapsed_items(&mut flex_lines) };

    // If container size is undefined, determine the container's main size
    // and then re-resolve gaps based on newly determined size
    debug_log!("determine_container_main_size");
    size_container_main_axis(tree, node, available_space, &mut flex_lines, &mut constants);

    // If only the container's main size has been requested then we are done, as nothing below changes it. This
    // avoids measuring the cross size of every item.
    if run_mode == RunMode::ComputeSize && constants.dir.main_axis_is_requested_axis(inputs.axis) {
        let size = Size::ZERO.with_main(constants.dir, constants.container_size.main(constants.dir));
        return LayoutOutput::from_outer_size(size);
    }

    // 6. Resolve the flexible lengths of all the flex items to find their used main size.
    debug_log!("resolve_flexible_lengths");
    for line in &mut flex_lines {
        resolve_flexible_lengths(line, &constants);
    }

    // 9.4. Cross Size Determination

    // 7. Determine the hypothetical cross size of each item.
    debug_log!("determine_hypothetical_cross_size");
    for line in &mut flex_lines {
        determine_hypothetical_cross_size(tree, line, &constants, known_dimensions, available_space);
    }

    // Calculate child baselines. This function is internally smart and only computes child baselines
    // if they are necessary.
    debug_log!("calculate_children_base_lines");
    calculate_children_base_lines(tree, known_dimensions, available_space, &mut flex_lines, &constants);

    // 8. Calculate the cross size of each flex line.
    debug_log!("calculate_cross_size");
    calculate_cross_size(&mut flex_lines, known_dimensions, &constants);
    // pyro: a line is at least as tall as the struts of the collapsed items in it (step 10)
    for (line, strut) in flex_lines.iter_mut().zip(line_struts.iter()) {
        line.cross_size = line.cross_size.max(*strut);
    }

    // 9. Handle 'align-content: stretch'.
    debug_log!("handle_align_content_stretch");
    handle_align_content_stretch(&mut flex_lines, known_dimensions, &constants);

    // 10. Collapse visibility:collapse items. If any flex items have visibility: collapse,
    //     note the cross size of the line they’re in as the item’s strut size, and restart
    //     layout from the beginning.
    //
    //     In this second layout round, when collecting items into lines, treat the collapsed
    //     items as having zero main size. For the rest of the algorithm following that step,
    //     ignore the collapsed items entirely (as if they were display:none) except that after
    //     calculating the cross size of the lines, if any line’s cross size is less than the
    //     largest strut size among all the collapsed items in the line, set its cross size to
    //     that strut size.
    //
    //     Skip this step in the second layout round.

    // pyro: done before step 5 (`measure_collapsed_item_struts`, `exclude_collapsed_items`) and after step 8.

    // 11. Determine the used cross size of each flex item.
    debug_log!("determine_used_cross_size");
    determine_used_cross_size(tree, &mut flex_lines, &constants);

    // 9.5. Main-Axis Alignment

    // 12. Distribute any remaining free space.
    debug_log!("distribute_remaining_free_space");
    distribute_remaining_free_space(&mut flex_lines, &constants);

    // 9.6. Cross-Axis Alignment

    // 13. Resolve cross-axis auto margins (also includes 14).
    debug_log!("resolve_cross_axis_auto_margins");
    resolve_cross_axis_auto_margins(&mut flex_lines, &constants);

    // 15. Determine the flex container’s used cross size.
    debug_log!("determine_container_cross_size");
    let total_line_cross_size =
        determine_container_cross_size(&flex_lines, known_dimensions, available_space, &mut constants);

    // We have the container size.
    // If our caller does not care about performing layout we are done now.
    if run_mode == RunMode::ComputeSize {
        return LayoutOutput::from_outer_size(constants.container_size);
    }

    // 16. Align all flex lines per align-content.
    debug_log!("align_flex_lines_per_align_content");
    align_flex_lines_per_align_content(&mut flex_lines, &constants, total_line_cross_size);

    constants.parallel_exclusions = tree.take_flex_parallel_exclusions(node);
    constants.parallel_fragmentainer = tree.take_parallel_fragmentainer(node);

    // Do a final layout pass and gather the resulting layouts
    debug_log!("final_layout_pass");
    let (inflow_overflow_rect, max_bottom) = final_layout_pass(tree, &mut flex_lines, &constants);
    if known_dimensions.height.is_none() && (constants.dir.is_row() || constants.dir == FlexDirection::Column) {
        let expanded = (max_bottom + constants.content_box_inset.bottom)
            .maybe_clamp(constants.min_size.height, constants.max_size.height);
        if expanded > constants.container_size.height {
            constants.container_size.height = expanded;
        }
    }

    // pyro: the lines' cross extents as `calculate_layout_line` placed them (css-gaps-1: a gap decoration
    // runs along a line and between two lines). A wrap-reverse container places its lines last first; a
    // column in a right-to-left direction stacks them from the right edge.
    tree.record_flex_lines(node, || {
        let dir = constants.dir;
        let rtl_column = constants.is_column && constants.layout_direction.is_rtl();
        let mut total = if rtl_column {
            constants.container_size.width - constants.content_box_inset.cross_end(dir)
        } else {
            constants.content_box_inset.cross_start(dir)
        };
        let mut lines = new_vec_with_capacity(flex_lines.len());
        let mut place = |line: &FlexLine| {
            let cross_start = if rtl_column {
                total -= line.offset_cross + line.cross_size;
                total
            } else {
                let start = total + line.offset_cross;
                total += line.offset_cross + line.cross_size;
                start
            };
            lines.push(crate::tree::FlexLineInfo {
                cross_start,
                cross_size: line.cross_size,
                items: line.items.iter().map(|item| item.node).collect(),
            });
        };
        if constants.is_wrap_reverse {
            flex_lines.iter().rev().for_each(&mut place);
            // (Back in flex order: the first line is the last one placed.)
            lines.reverse();
        } else {
            flex_lines.iter().for_each(&mut place);
        }
        crate::tree::FlexLinesInfo { main_gap: constants.gap.main(dir), cross_gap: constants.gap.cross(dir), lines }
    });

    tree.record_flex_item_positions(node, flex_lines.iter().enumerate().flat_map(|(line_index, line)| {
        line.items.iter().enumerate().map(move |(index, item)| (item.node, line_index, index))
    }));

    // Collect out-of-flow candidates in document order (direct out-of-flow children interleaved
    // with candidates bubbled from in-flow children's subtrees). These are laid out by the
    // out-of-flow positioning pass (`compute_oof_layout`), which runs after this algorithm.
    let mut candidates = OofCandidates::new();
    collect_oof_candidates(tree, node, &constants, &mut flex_lines, &mut candidates, has_oof_children);

    let absolute_position_area = constants.container_size - constants.padding_box_inset.sum_axes();
    let absolute_position_offset = Point { x: constants.padding_box_inset.left, y: constants.padding_box_inset.top };

    debug_log!("hidden_layout");
    if has_hidden_children || !collapsed_items.is_empty() {
        let len = tree.child_count(node);
        for order in 0..len {
            let child = tree.get_child_id(node, order);
            // pyro: a collapsed item is not rendered either
            if tree.get_flexbox_child_style(child).box_generation_mode() == BoxGenerationMode::None
                || collapsed_items.contains(&child)
            {
                tree.set_unrounded_layout(child, &Layout::with_order(order as u32));
                tree.perform_child_layout(
                    child,
                    Size::NONE,
                    Size::NONE,
                    Size::MAX_CONTENT,
                    SizingMode::ContentSize,
                    Line::FALSE,
                );
            }
        }
    }

    // 8.5. Flex Container Baselines (css-flexbox-1 §8.5, css-align-3 §9.1; as Blink's `BaselineAccumulator`):
    // the first baseline comes from the startmost flex line, the last baseline from the endmost one, where
    // "startmost" refers to the line's visual position: for wrap-reverse containers the cross axis is flipped,
    // so the startmost line is the last line in flex-line order rather than the first.
    // pyro: in a row, from the line's shared baseline of the baseline-sharing group aligned to its cross-start
    // side (to its cross-end side for the last baseline), else of the other group, else from the line's
    // main-start item (main-end item for the last baseline). In a column, from the line's main-start (main-end)
    // item. "Main-start" is visual too: the last item in flex order for reverse directions.
    let (first_line, last_line) = match constants.is_wrap_reverse {
        true => (flex_lines.last(), flex_lines.first()),
        false => (flex_lines.first(), flex_lines.last()),
    };
    let main_start_item = |line: &FlexLine<'_>| -> Option<usize> {
        match line.items.is_empty() {
            true => None,
            false => Some(if constants.dir.is_reverse() { line.items.len() - 1 } else { 0 }),
        }
    };
    let main_end_item = |line: &FlexLine<'_>| -> Option<usize> {
        match line.items.is_empty() {
            true => None,
            false => Some(if constants.dir.is_reverse() { 0 } else { line.items.len() - 1 }),
        }
    };
    // The aligned baseline of the line's group on the far (`true`) or near side, if it has items
    let group_baseline = |line: &FlexLine<'_>, far: bool| -> Option<f32> {
        line.items
            .iter()
            .filter(|item| item.participates_in_any_baseline_alignment(constants.dir))
            .find(|item| item.baseline_group_is_far == far)
            .and_then(|item| item.aligned_baseline)
    };
    let central = constants.block_baseline_synthesis == 0.5;
    let (mut first_vertical_baseline, mut first_dominant_baseline) = (None, None);
    if let Some(line) = first_line {
        let group = match constants.is_column {
            true => None,
            false => group_baseline(line, false).or_else(|| group_baseline(line, true)),
        };
        let item = main_start_item(line).map(|index| &line.items[index]);
        match group {
            // (on a central baseline the group's is the central one; the alphabetic first baseline stays the
            // first participating item's own)
            Some(group) if central => {
                first_vertical_baseline = line
                    .items
                    .iter()
                    .find(|item| item.participates_in_any_baseline_alignment(constants.dir))
                    .map(|child| child.baseline);
                first_dominant_baseline = Some(group);
            }
            Some(group) => first_vertical_baseline = Some(group),
            None => {
                first_vertical_baseline = item.map(|child| child.baseline);
                first_dominant_baseline = item.and_then(|child| child.dominant_baseline);
            }
        }
    }
    let (mut last_vertical_baseline, mut last_dominant_baseline) = (None, None);
    if let Some(line) = last_line {
        let group = match constants.is_column {
            true => None,
            false => group_baseline(line, true).or_else(|| group_baseline(line, false)),
        };
        let item = main_end_item(line).map(|index| &line.items[index]);
        match group {
            Some(group) if central => {
                last_vertical_baseline = line
                    .items
                    .iter()
                    .rev()
                    .find(|item| item.participates_in_any_baseline_alignment(constants.dir))
                    .map(|child| child.last_baseline);
                last_dominant_baseline = Some(group);
            }
            Some(group) => last_vertical_baseline = Some(group),
            None => {
                last_vertical_baseline = item.map(|child| child.last_baseline);
                last_dominant_baseline = item.and_then(|child| child.dominant_last_baseline);
            }
        }
    }

    let mut output = LayoutOutput::from_sizes_and_baselines(
        constants.container_size,
        {
            #[cfg(feature = "content_size")]
            {
                finalize_scrollable_overflow(
                    inflow_overflow_rect,
                    constants.container_size
                        - constants.border.sum_axes()
                        - Size { width: constants.scrollbar_gutter.x, height: constants.scrollbar_gutter.y },
                    constants.scroll_origin_reversed(),
                    constants.is_scroll_container,
                )
            }
            #[cfg(not(feature = "content_size"))]
            {
                let _ = inflow_overflow_rect;
                crate::tree::ScrollableOverflow::ZERO
            }
        },
        Baselines {
            dominant_first: first_dominant_baseline,
            dominant_last: last_dominant_baseline,
            ..Baselines::new(first_vertical_baseline, last_vertical_baseline)
        },
    );
    output.oof_candidates = candidates;
    output.oof_positioning_area =
        Some(OofPositioningArea { size: absolute_position_area, offset: absolute_position_offset });
    output
}

/// 4. Determine the main size of the flex container: its known main size, or else the one its lines make
/// (and percentage gaps resolved again against it)
fn size_container_main_axis(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    available_space: Size<AvailableSpace>,
    flex_lines: &mut [FlexLine],
    constants: &mut AlgoConstants,
) {
    if let Some(inner_main_size) = constants.node_inner_size.main(constants.dir) {
        let outer_main_size = inner_main_size + constants.content_box_inset.main_axis_sum(constants.dir);
        constants.inner_container_size.set_main(constants.dir, inner_main_size);
        constants.container_size.set_main(constants.dir, outer_main_size);
    } else {
        // Sets constants.container_size and constants.outer_container_size
        determine_container_main_size(tree, available_space, flex_lines, constants);
        constants.node_inner_size.set_main(constants.dir, Some(constants.inner_container_size.main(constants.dir)));
        constants.node_outer_size.set_main(constants.dir, Some(constants.container_size.main(constants.dir)));

        debug_log!("constants.node_outer_size", dbg:constants.node_outer_size);
        debug_log!("constants.node_inner_size", dbg:constants.node_inner_size);

        // pyro: a column's percentage gaps stay as they resolved against its indefinite height (to
        // zero), as in Blink: resolved again against the height its content gave it, they pushed the
        // items past it (WPT `gap-percentage-wrap`)
        if !constants.is_row {
            return;
        }

        // Re-resolve percentage gaps
        let style = tree.get_flexbox_container_style(node);
        let inner_container_size = constants.inner_container_size.main(constants.dir);
        let new_gap = style
            .gap()
            .main(constants.dir)
            .maybe_resolve(inner_container_size, |val, basis| tree.calc(val, basis))
            .unwrap_or(0.0);
        constants.gap.set_main(constants.dir, new_gap);
    }
}

/// pyro: `visibility: collapse` (css-flexbox-1 §4.4, §9.4 step 10): flex layout with every item in, through
/// the cross sizes of the lines (steps 5 to 9), gives each collapsed item its strut, the cross size of its line
fn measure_collapsed_item_struts(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    constants: &AlgoConstants,
    known_dimensions: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    flex_items: &mut Vec<FlexItem>,
) {
    let mut constants = constants.clone();
    #[cfg(feature = "flexbox_balance")]
    let mut flex_lines = if constants.is_balance {
        collect_balanced_flex_lines(&constants, available_space, flex_items)
    } else {
        collect_flex_lines(tree, &constants, available_space, flex_items)
    };
    #[cfg(not(feature = "flexbox_balance"))]
    let mut flex_lines = collect_flex_lines(tree, &constants, available_space, flex_items);
    size_container_main_axis(tree, node, available_space, &mut flex_lines, &mut constants);
    for line in &mut flex_lines {
        resolve_flexible_lengths(line, &constants);
    }
    for line in &mut flex_lines {
        determine_hypothetical_cross_size(tree, line, &constants, known_dimensions, available_space);
    }
    calculate_children_base_lines(tree, known_dimensions, available_space, &mut flex_lines, &constants);
    calculate_cross_size(&mut flex_lines, known_dimensions, &constants);
    handle_align_content_stretch(&mut flex_lines, known_dimensions, &constants);
    for line in flex_lines {
        for item in line.items.iter_mut().filter(|item| item.collapse) {
            item.strut = Some(line.cross_size);
        }
    }
}

/// pyro: takes the collapsed items (those with a strut) out of their lines, where the rest of the algorithm
/// leaves them alone (each moves to its line's end, out of the line's slice); returns each line's largest strut
fn exclude_collapsed_items(flex_lines: &mut [FlexLine]) -> Vec<f32> {
    flex_lines
        .iter_mut()
        .map(|line| {
            // A stable sort: the other items keep their order
            line.items.sort_by_key(|item| item.strut.is_some());
            let kept = line.items.iter().take_while(|item| item.strut.is_none()).count();
            let strut = line.items[kept..].iter().filter_map(|item| item.strut).fold(0.0, f32::max);
            let items = core::mem::take(&mut line.items);
            line.items = items.split_at_mut(kept).0;
            strut
        })
        .collect()
}

/// Compute the layout of a flex container with no children. Equivalent to running the remainder of
/// [`compute_preliminary`] with zero flex items, without generating items or lines.
fn compute_empty_container_layout(
    tree: &mut impl LayoutFlexboxContainer,
    inputs: LayoutInput,
    mut constants: AlgoConstants,
) -> LayoutOutput {
    let LayoutInput { known_dimensions, available_space, run_mode, .. } = inputs;
    let dir = constants.dir;

    let available_space = determine_available_space(known_dimensions, available_space, &constants);

    if let Some(inner_main_size) = constants.node_inner_size.main(dir) {
        let outer_main_size = inner_main_size + constants.content_box_inset.main_axis_sum(dir);
        constants.inner_container_size.set_main(dir, inner_main_size);
        constants.container_size.set_main(dir, outer_main_size);
    } else {
        determine_container_main_size(tree, available_space, &mut [], &mut constants);
    }

    if run_mode == RunMode::ComputeSize && dir.main_axis_is_requested_axis(inputs.axis) {
        let size = Size::ZERO.with_main(dir, constants.container_size.main(dir));
        return LayoutOutput::from_outer_size(size);
    }

    let _ = determine_container_cross_size(&[], known_dimensions, inputs.available_space, &mut constants);

    // With no children there are no out-of-flow candidates, so the positioning area's value is
    // never read. It still has to be `Some`: that is what makes `compute_oof_layout` clear a
    // stale hoisted-children list from a run in which the container still had descendants.
    let mut output = LayoutOutput::from_outer_size(constants.container_size);
    #[cfg(feature = "content_size")]
    {
        output.scrollable_overflow_rect = finalize_scrollable_overflow(
            Rect {
                right: if constants.layout_direction.is_rtl() {
                    (constants.container_size.width
                        - constants.border.horizontal_axis_sum()
                        - constants.scrollbar_gutter.x)
                        .max(0.0)
                } else {
                    0.0
                },
                ..Rect::ZERO
            },
            constants.container_size
                - constants.border.sum_axes()
                - Size { width: constants.scrollbar_gutter.x, height: constants.scrollbar_gutter.y },
            constants.scroll_origin_reversed(),
            constants.is_scroll_container,
        );
    }
    output.oof_positioning_area = Some(OofPositioningArea { size: Size::ZERO, offset: Point::ZERO });
    output
}

/// Resolve the `normal` alignment keyword, which behaves as `stretch` for flex items.
/// <https://www.w3.org/TR/css-align-3/#align-flex>
#[inline(always)]
fn resolve_normal_alignment(alignment: AlignItems) -> AlignItems {
    match alignment.keyword {
        AlignItemsKeyword::Normal => AlignItems::STRETCH,
        _ => alignment,
    }
}

/// Compute constants that can be reused during the flexbox algorithm.
#[inline]
fn compute_constants(
    tree: &impl LayoutFlexboxContainer,
    style: impl FlexboxContainerStyle,
    known_dimensions: Size<Option<f32>>,
    known_dimensions_are_definite: Size<bool>,
    parent_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
) -> AlgoConstants {
    let dir = style.flex_direction();
    let block_baseline_synthesis = style.block_baseline_synthesis();
    let (inline_baseline_synthesis, inline_baseline_start_is_far) = style.inline_baseline_synthesis();
    let is_row = dir.is_row();
    let is_column = dir.is_column();
    let flex_wrap = style.flex_wrap();
    let is_wrap = flex_wrap.is_multi_line();
    let is_wrap_reverse = flex_wrap.is_reverse();
    #[cfg(feature = "flexbox_balance")]
    let is_balance = flex_wrap.is_balance();
    #[cfg(feature = "flexbox_balance")]
    let line_count = if is_wrap { Some(style.flex_line_count().max(1)) } else { None };

    let aspect_ratio = style.aspect_ratio();
    let padding = style.padding().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let border = style.border().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_sum } else { Size::ZERO };

    // `normal` behaves as `stretch` for flex items. This is resolved once here so that
    // items with an `align_self` of `None`, which defer to this value, are also resolved.
    let align_items = resolve_normal_alignment(style.align_items());
    // `normal` behaves as `stretch` for flex containers. In the main axis `stretch` behaves as
    // `flex-start`, so a `normal` justify-content is resolved straight to `flex-start`.
    // <https://www.w3.org/TR/css-align-3/#distribution-flex>
    let align_content = match style.align_content() {
        AlignContent { keyword: AlignContentKeyword::Normal, .. } => AlignContent::STRETCH,
        align_content => align_content,
    };
    let justify_content = match style.justify_content() {
        JustifyContent { keyword: AlignContentKeyword::Normal, .. } => JustifyContent::FLEX_START,
        justify_content => justify_content,
    };
    let layout_direction = style.direction();

    // Scrollbar gutters are reserved when the `overflow` property is set to `Overflow::Scroll`.
    // However, the axis are switched (transposed) because a node that scrolls vertically needs
    // *horizontal* space to be reserved for a scrollbar
    let scrollbar_gutter = {
        // pyro: `CoreStyle::scrollbar_gutter_size` (classic scrollbars' `overflow: auto` and `scrollbar-gutter`)
        let size = style.scrollbar_gutter_size();
        Point { x: size.width, y: size.height }
    };
    #[cfg(feature = "content_size")]
    let is_scroll_container = {
        let overflow = style.overflow();
        overflow.x.is_scroll_container() || overflow.y.is_scroll_container()
    };
    // pyro: the gutters at their edges (`CoreStyle::scrollbar_gutter`: both inline edges for
    // `scrollbar-gutter: stable both-edges`, the start edge for `direction: rtl`).
    let gutter_edges = {
        let g = style.scrollbar_gutter();
        match (layout_direction, style.direction()) {
            (Direction::Ltr, Direction::Rtl) | (Direction::Rtl, Direction::Ltr) => Rect { left: g.right, right: g.left, ..g },
            _ => g,
        }
    };
    let content_box_inset = padding + border + gutter_edges;
    let padding_box_inset = border + gutter_edges;
    #[cfg(feature = "content_size")]
    let padding = padding;

    let node_outer_size = known_dimensions;
    let node_inner_size = node_outer_size.maybe_sub(content_box_inset.sum_axes());
    let known_main_size_is_definite = known_dimensions_are_definite.main(dir);
    let has_definite_main_size = known_main_size_is_definite && known_dimensions.main(dir).is_some();
    let has_definite_cross_size = known_dimensions_are_definite.cross(dir) && known_dimensions.cross(dir).is_some();
    let cross_axis_available_space_is_definite =
        has_definite_cross_size || matches!(available_space.cross(dir), AvailableSpace::Definite(_));
    // pyro: a percentage row gap resolves against a definite height only: a height a parent flex
    // container gave without one of its own is not (Blink; WPT css-flexbox `gap-percentage-wrap`)
    let gap_basis = Size {
        width: node_inner_size.width,
        height: node_inner_size.height.filter(|_| known_dimensions_are_definite.height),
    };
    let gap = style.gap().resolve_or_zero(gap_basis.or(Size::zero()), |val, basis| tree.calc(val, basis));

    let container_size = Size::zero();
    let inner_container_size = Size::zero();

    let min_size = style
        .min_size()
        .maybe_resolve(parent_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let max_size = style
        .max_size()
        .maybe_resolve(parent_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let cross_size_is_intrinsic_keyword =
        style.size().cross(dir).is_sizing_keyword() && !style.size().cross(dir).is_stretch();
    let stretch_cross_during_measure = has_definite_cross_size
        && (!cross_size_is_intrinsic_keyword
            || max_size.cross(dir).is_some_and(|m| node_outer_size.cross(dir).is_some_and(|o| o >= m - 0.01)));

    AlgoConstants {
        block_baseline_synthesis,
        inline_baseline_synthesis,
        inline_baseline_start_is_far,
        dir,
        layout_direction,
        is_row,
        is_column,
        is_wrap,
        is_wrap_reverse,
        #[cfg(feature = "flexbox_balance")]
        is_balance,
        #[cfg(feature = "flexbox_balance")]
        line_count,
        min_size,
        max_size,
        border,
        gap,
        content_box_inset,
        padding_box_inset,
        #[cfg(feature = "content_size")]
        padding,
        scrollbar_gutter,
        #[cfg(feature = "content_size")]
        is_scroll_container,
        align_items,
        align_content,
        justify_content,
        node_outer_size,
        node_inner_size,
        known_main_size_is_definite,
        has_definite_main_size,
        has_definite_cross_size,
        stretch_cross_during_measure,
        cross_axis_available_space_is_definite,
        container_size,
        inner_container_size,
        parallel_exclusions: Vec::new(),
        parallel_fragmentainer: None,
    }
}

/// Resolve a `position: relative` item's inset to a single offset in the container's flex axes,
/// accounting for flex direction and writing direction.
fn resolve_relative_inset(inset: Rect<Option<f32>>, constants: &AlgoConstants) -> Size<f32> {
    let direction = constants.dir;
    let is_rtl_row = direction.is_row() && constants.layout_direction.is_rtl();
    let is_rtl_column = direction.is_column() && constants.layout_direction.is_rtl();
    let main = if is_rtl_row {
        inset.main_end(direction).or(inset.main_start(direction).map(|pos| -pos)).unwrap_or(0.0)
    } else {
        inset.main_start(direction).or(inset.main_end(direction).map(|pos| -pos)).unwrap_or(0.0)
    };
    let cross = if is_rtl_column {
        inset.cross_end(direction).map(|pos| -pos).or(inset.cross_start(direction)).unwrap_or(0.0)
    } else {
        inset.cross_start(direction).or(inset.cross_end(direction).map(|pos| -pos)).unwrap_or(0.0)
    };
    let mut out = Size::ZERO;
    out.set_main(direction, main);
    out.set_cross(direction, cross);
    out
}

/// Generate anonymous flex items.
///
/// # [9.1. Initial Setup](https://www.w3.org/TR/css-flexbox-1/#box-manip)
///
/// - [**Generate anonymous flex items**](https://www.w3.org/TR/css-flexbox-1/#algo-anon-box) as described in [§4 Flex Items](https://www.w3.org/TR/css-flexbox-1/#flex-items).
#[inline]
fn generate_anonymous_flex_items(
    tree: &impl LayoutFlexboxContainer,
    node: NodeId,
    constants: &AlgoConstants,
) -> (Vec<FlexItem>, bool, bool) {
    // Percentage sizes of items resolve against the container's inner size, but only if that size
    // is definite. A known main size which is derived from the container's own content is treated
    // as indefinite here.
    let percent_resolution_size = if constants.known_main_size_is_definite {
        constants.node_inner_size
    } else {
        constants.node_inner_size.with_main(constants.dir, None)
    };

    // Allocate once, for the child count, when the first item is generated (some children may not generate one)
    let child_count = tree.child_count(node);
    let mut flex_items = Vec::new();
    let mut has_hidden_children = false;
    let mut has_oof_children = false;

    for (index, child) in tree.child_ids(node).enumerate() {
        let child_style = tree.get_flexbox_child_style(child);
        if child_style.box_generation_mode() == BoxGenerationMode::None {
            has_hidden_children = true;
            continue;
        }
        let position = child_style.position();
        if position.is_out_of_flow() {
            has_oof_children = true;
            continue;
        }

        let aspect_ratio = child_style.aspect_ratio();
        // pyro: a replaced element's natural ratio is its preferred aspect ratio (css-sizing-4 §5.1),
        // between content boxes: a definite preferred cross size gives its main size and its
        // transferred size suggestion, a definite cross size its flex base size (css-flexbox-1 §9.2
        // B, §4.5). `aspect_ratio` (the property's, in the box-sizing box) stays the style's.
        let natural_ratio = aspect_ratio.is_none().then(|| child_style.natural_aspect_ratio()).flatten();
        let padding = child_style
            .padding()
            .resolve_or_zero(constants.node_inner_size.width, |val, basis| tree.calc(val, basis));
        let border = child_style
            .border()
            .resolve_or_zero(constants.node_inner_size.width, |val, basis| tree.calc(val, basis));
        let padding_border_sum = (padding + border).sum_axes();
        let is_content_box = child_style.box_sizing() == BoxSizing::ContentBox;
        let box_sizing_adjustment = if is_content_box {
            padding_border_sum
        } else {
            Size::ZERO
        };
        // pyro: a preferred cross size gives the main size through the ratio, but a preferred
        // main size gives no cross size: the cross size follows the used (flexed) main size,
        // determined with it (css-flexbox-1 §9.4; WPT css-sizing `flex-aspect-ratio-011/013`).
        let size_style = child_style.size();
        let style_size =
            size_style.maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis));
        // (sizes here are border boxes: a `content-box` box's ratio is its content box's too)
        let ratio_inset = if aspect_ratio.is_some()
            && (is_content_box || child_style.aspect_ratio_of_content_box())
        {
            padding_border_sum
        } else {
            Size::ZERO
        };
        let mut size = style_size.maybe_add(box_sizing_adjustment);
        if let (Some(ratio), None, Some(cross)) =
            (aspect_ratio, size.main(constants.dir), size.cross(constants.dir))
        {
            let inner_cross = (cross - ratio_inset.cross(constants.dir)).max(0.0);
            let inner_main = if constants.dir.is_row() { inner_cross * ratio } else { inner_cross / ratio };
            size.set_main(constants.dir, Some(inner_main + ratio_inset.main(constants.dir)));
        }
        let min_size = child_style
            .min_size()
            .maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis))
            .maybe_add(box_sizing_adjustment);
        let max_size = child_style
            .max_size()
            .maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis))
            .maybe_add(box_sizing_adjustment);
        let raw_margin = child_style.margin();
        if flex_items.capacity() == 0 {
            flex_items = new_vec_with_capacity(child_count);
        }
        flex_items.push(FlexItem {
            node: child,
            order: index as u32,
            size,
            size_style,
            min_size,
            max_size,
            aspect_ratio,
            natural_ratio,
            is_replaced: child_style.is_replaced(),
            ratio_inset,
            is_table: child_style.is_table(),
            min_size_keyword: child_style.min_size_keyword(),
            max_size_keyword: child_style.max_size_keyword(),
            min_size_is_auto: child_style.min_size().map(|d| d.is_auto()),
            collapse: child_style.is_collapsed(),
            strut: None,

            relative_inset: if position == Position::Relative {
                let inset = child_style.inset().zip_size(constants.node_inner_size, |p, s| {
                    p.maybe_resolve(s, |val, basis| tree.calc(val, basis))
                });
                resolve_relative_inset(inset, constants)
            } else {
                Size::ZERO
            },
            margin: raw_margin.resolve_or_zero(constants.node_inner_size.width, |val, basis| tree.calc(val, basis)),
            margin_is_auto: raw_margin.map(LengthPercentageAuto::is_auto),
            padding,
            border,
            align_self: resolve_normal_alignment(child_style.align_self().unwrap_or(constants.align_items))
                .resolve_self_relative(child_style.direction(), constants.layout_direction, constants.is_column),
            overflow: child_style.overflow(),
            contain: child_style.contain(),
            scrollbar_size: child_style.scrollbar_gutter_size(),
            flex_grow: child_style.flex_grow(),
            flex_shrink: child_style.flex_shrink(),
            flex_basis_is_definite: false,
            flex_basis_overrides_main_size: false,
            flex_basis: 0.0,
            inner_flex_basis: 0.0,
            violation: 0.0,
            shrank_to_min: false,
            frozen: false,

            resolved_minimum_main_size: 0.0,
            hypothetical_inner_size: Size::zero(),
            hypothetical_outer_size: Size::zero(),
            target_size: Size::zero(),
            outer_target_size: Size::zero(),
            content_flex_fraction: 0.0,
            content_contribution: 0.0,

            baseline: 0.0,
            dominant_baseline: None,
            last_baseline: 0.0,
            dominant_last_baseline: None,
            aligned_baseline: None,
            baseline_flow: child_style.baseline_flow(if constants.is_row {
                AbsoluteAxis::Vertical
            } else {
                AbsoluteAxis::Horizontal
            }),
            baseline_group_is_far: false,
            baseline_distance: 0.0,

            offset_main: 0.0,
            offset_cross: 0.0,

            oof_candidates: OofCandidates::NONE,
        });
    }
    (flex_items, has_hidden_children, has_oof_children)
}

/// Determine the available main and cross space for the flex items.
///
/// # [9.2. Line Length Determination](https://www.w3.org/TR/css-flexbox-1/#line-sizing)
///
/// - [**Determine the available main and cross space for the flex items**](https://www.w3.org/TR/css-flexbox-1/#algo-available).
///
/// For each dimension, if that dimension of the flex container’s content box is a definite size, use that;
/// if that dimension of the flex container is being sized under a min or max-content constraint, the available space in that dimension is that constraint;
/// otherwise, subtract the flex container’s margin, border, and padding from the space available to the flex container in that dimension and use that value.
/// **This might result in an infinite value**.
///
/// Note: the flex container's margins have already been subtracted from `outer_available_space` by its parent.
#[inline]
#[must_use]
fn determine_available_space(
    known_dimensions: Size<Option<f32>>,
    outer_available_space: Size<AvailableSpace>,
    constants: &AlgoConstants,
) -> Size<AvailableSpace> {
    // Note: min/max/preferred size styles have already been applied to known_dimensions in the `compute` function above
    let width = match known_dimensions.width {
        Some(node_width) => {
            AvailableSpace::Definite((node_width - constants.content_box_inset.horizontal_axis_sum()).max(0.0))
        }
        None => outer_available_space.width.maybe_sub(constants.content_box_inset.horizontal_axis_sum()).maybe_max(0.0),
    };

    let height = match known_dimensions.height {
        Some(node_height) => {
            AvailableSpace::Definite((node_height - constants.content_box_inset.vertical_axis_sum()).max(0.0))
        }
        None => outer_available_space.height.maybe_sub(constants.content_box_inset.vertical_axis_sum()).maybe_max(0.0),
    };

    Size { width, height }
}

/// Determine the flex base size and hypothetical main size of each item.
///
/// # [9.2. Line Length Determination](https://www.w3.org/TR/css-flexbox-1/#line-sizing)
///
/// - [**Determine the flex base size and hypothetical main size of each item:**](https://www.w3.org/TR/css-flexbox-1/#algo-main-item)
///
///     - A. If the item has a definite used flex basis, that’s the flex base size.
///
///     - B. If the flex item has ...
///
///         - an intrinsic aspect ratio,
///         - a used flex basis of content, and
///         - a definite cross size,
///
///       then the flex base size is calculated from its inner cross size and the flex item’s intrinsic aspect ratio.
///
///     - C. If the used flex basis is content or depends on its available space, and the flex container is being sized under a min-content
///       or max-content constraint (e.g. when performing automatic table layout \[CSS21\]), size the item under that constraint.
///       The flex base size is the item’s resulting main size.
///
///     - E. Otherwise, size the item into the available space using its used flex basis in place of its main size, treating a value of content as max-content.
///       If a cross size is needed to determine the main size (e.g. when the flex item’s main size is in its block axis) and the flex item’s cross size is auto and not definite,
///       in this calculation use fit-content as the flex item’s cross size. The flex base size is the item’s resulting main size.
///
///   When determining the flex base size, the item’s min and max main sizes are ignored (no clamping occurs).
///   Furthermore, the sizing calculations that floor the content box size at zero when applying box-sizing are also ignored.
///   (For example, an item with a specified size of zero, positive padding, and box-sizing: border-box will have an outer flex base size of zero—and hence a negative inner flex base size.)
#[inline]
fn determine_flex_base_size(
    tree: &mut impl LayoutFlexboxContainer,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &mut [FlexItem],
) {
    let dir = constants.dir;

    for child in flex_items.iter_mut() {
        // Parent size for child sizing
        let cross_axis_parent_size = constants.node_inner_size.cross(dir);
        let child_parent_size = Size::from_cross(dir, cross_axis_parent_size);
        // pyro: a replaced item with a natural ratio measures in a row against the container's width: one with
        // only a ratio (an SVG with a `viewBox` alone) stretch-fits it, less its margins, as in Blink (WPT
        // css-flexbox `svg-root-as-flex-item-003`); one with natural sizes does not read it
        let child_parent_size = match (dir.is_row() && child.is_replaced && child.natural_ratio.is_some(), constants.node_inner_size.main(dir)) {
            (true, Some(main)) => child_parent_size.with_main(dir, Some(main)),
            _ => child_parent_size,
        };

        // pyro: sizing keywords in the min and max cross sizes: the item measured in the cross axis
        let mut cross_keyword_resolved = false;
        for minimum in [true, false] {
            let keyword = if minimum { child.min_size_keyword.cross(dir) } else { child.max_size_keyword.cross(dir) };
            if !keyword.is_sizing_keyword() {
                continue;
            }
            let stretch = cross_axis_parent_size.map(|size| (size - child.margin.cross_axis_sum(dir)).max(0.0));
            let resolved =
                resolve_size_keyword(tree, child.node, keyword, dir.cross_axis(), Size::NONE, child_parent_size, stretch);
            if let Some(size) = resolved {
                cross_keyword_resolved = true;
                match minimum {
                    true => child.min_size.set_cross(dir, Some(size)),
                    false => child.max_size.set_cross(dir, Some(size)),
                }
            }
        }
        if let Some(ratio) = child.natural_ratio {
            let padding_border = (child.padding + child.border).sum_axes();
            let main = child.size.main(dir);
            if let (None, Some(cross)) = (main, child.size.cross(dir)) {
                // Clamp the cross size after resolving sizing keywords in min/max cross sizes.
                let cross = cross.maybe_clamp(child.min_size.cross(dir), child.max_size.cross(dir));
                let content_cross = (cross - padding_border.cross(dir)).max(0.0);
                let content_main = if dir.is_row() { content_cross * ratio } else { content_cross / ratio };
                child.size.set_main(dir, Some(content_main + padding_border.main(dir)));
            }
        }
        if cross_keyword_resolved
            && child.natural_ratio.is_none()
            && (child.size_style.main(dir).is_auto()
                || (child.size_style.main(dir).is_sizing_keyword() && !child.size_style.main(dir).is_stretch()))
        {
            if let Some(cross) = child.size.cross(dir) {
                let clamped = cross.maybe_clamp(child.min_size.cross(dir), child.max_size.cross(dir));
                if let Some(ratio) = child.aspect_ratio {
                    let inner_cross = (clamped - child.ratio_inset.cross(dir)).max(0.0);
                    let inner_main = if dir.is_row() { inner_cross * ratio } else { inner_cross / ratio };
                    child.size.set_main(dir, Some(inner_main + child.ratio_inset.main(dir)));
                }
            }
        }
        let child_style = tree.get_flexbox_child_style(child.node);

        // Available space for child sizing (excluding the child's margins)
        // Min/max sizes transferred through the aspect ratio are taken into account here
        // https://github.com/w3c/csswg-drafts/issues/10997
        let transferred_min_size = transfer_through_ratio(child.min_size, child.aspect_ratio, child.ratio_inset);
        let transferred_max_size = transfer_through_ratio(child.max_size, child.aspect_ratio, child.ratio_inset);
        let child_min_cross = transferred_min_size.cross(dir);
        let child_max_cross = transferred_max_size.cross(dir);

        // Clamp available space by min- and max- size
        let cross_axis_available_space: AvailableSpace = match available_space.cross(dir) {
            AvailableSpace::Definite(val) => AvailableSpace::Definite(
                (constants.divided_cross_space(cross_axis_parent_size.unwrap_or(val))
                    - child.margin.cross_axis_sum(dir))
                .max(0.0)
                .maybe_clamp(child_min_cross, child_max_cross),
            ),
            AvailableSpace::MinContent => match child_min_cross {
                Some(min) => AvailableSpace::Definite(min),
                None => AvailableSpace::MinContent,
            },
            AvailableSpace::MaxContent => match child_max_cross {
                Some(max) => AvailableSpace::Definite(max),
                None => AvailableSpace::MaxContent,
            },
        };

        // Known dimensions for child sizing
        let mut child_cross_size_is_definite = child.size.cross(dir).is_some();
        let child_known_dimensions = {
            let mut ckd = child.size.with_main(dir, None);
            // Clamp the definite cross size by the cross min/max sizes so that sizes
            // transferred through an intrinsic aspect ratio (e.g. for replaced elements)
            // are based on the used cross size.
            ckd.set_cross(
                dir,
                ckd.cross(dir).maybe_clamp(transferred_min_size.cross(dir), transferred_max_size.cross(dir)),
            );
            // pyro: `stretch` as the cross size stretches whatever `align-self` is (WPT css-sizing
            // `stretch/flexbox-auto-minimum-002`: its size transfers through the ratio to the automatic minimum)
            if (child.align_self == AlignSelf::STRETCH || child.size_style.cross(dir).is_stretch())
                && !child.margin_is_auto.cross_start(constants.dir)
                && !child.margin_is_auto.cross_end(constants.dir)
                && ckd.cross(dir).is_none()
            {
                // The cross size of a stretched item is definite if the container has a definite
                // cross size (https://www.w3.org/TR/css-flexbox-1/#definite-sizes)
                child_cross_size_is_definite =
                    !constants.is_wrap && constants.has_definite_cross_size && cross_axis_parent_size.is_some();
                // pyro: otherwise an item whose main size follows its cross size through a ratio is
                // measured at its fit-content cross size (§9.2 E: the available space is only its limit);
                // as wide as the available space, it made a column container sized to its content as wide
                // as that space, and the item as tall (WPT `flex-item-transferred-sizes-padding-*`,
                // `inline-flex-column-image-load`)
                if child_cross_size_is_definite
                    || (!dir.is_row() && child.aspect_ratio.is_none() && child.natural_ratio.is_none())
                {
                    ckd.set_cross(dir, cross_axis_available_space.into_option());
                }
            }
            ckd
        };

        let box_sizing_adjustment = child.box_sizing_adjustment(&child_style).main(dir);
        // Percentage flex basis values resolve against the container's inner main size, but only
        // if that size is definite. A known main size which is derived from the container's own
        // content is treated as indefinite here.
        let percent_resolution_main_size =
            if constants.known_main_size_is_definite { constants.node_inner_size.main(dir) } else { None };
        let flex_basis_style = child_style.flex_basis();
        child.flex_basis_overrides_main_size = !flex_basis_style.is_auto();
        let basis_calculation = child_style.flex_basis_calculation();
        let flex_basis = flex_basis_style
            .maybe_resolve(percent_resolution_main_size, |val, basis| tree.calc(val, basis))
            .maybe_add(box_sizing_adjustment);

        drop(child_style);

        child.flex_basis = 'flex_basis: {
            // A. If the item has a definite used flex basis, that’s the flex base size.

            // B. If the flex item has an intrinsic aspect ratio,
            //    a used flex basis of content, and a definite cross size,
            //    then the flex base size is calculated from its inner
            //    cross size and the flex item’s intrinsic aspect ratio.

            let main_size = child.size.main(dir);
            let main_stretch_size =
                percent_resolution_main_size.maybe_sub(child.margin.main_axis_sum(dir)).maybe_max(0.0);

            // A flex basis that is a sizing keyword (min-content, max-content, fit-content,
            // fit-content(...), stretch) is used in place of the main size property: `stretch`
            // resolves to an exact (definite) size while the other keywords determine the
            // available space constraint the item is measured under. A keyword that cannot be
            // resolved in the current context behaves as `content`.
            let keyword_main_available_space = if flex_basis_style.is_content() {
                // A flex basis of `content` indicates an automatic size based on the item's
                // content: the item is measured (ignoring its main size property) under the
                // default constraint below
                None
            } else if flex_basis_style.is_sizing_keyword() {
                match resolve_sizing_keyword(
                    flex_basis_style,
                    main_stretch_size,
                    percent_resolution_main_size,
                    |val, basis| tree.calc(val, basis),
                ) {
                    Some(SizingKeywordResolution::Exact(size)) => {
                        child.flex_basis_is_definite = true;
                        break 'flex_basis size;
                    }
                    Some(SizingKeywordResolution::Measure(available)) => Some(available),
                    None => None,
                }
            } else {
                if let Some(mut basis) = flex_basis.or(main_size.filter(|_| flex_basis_style.is_auto())) {
                    // pyro: a table's `height` is its grid's and its captions add to it: a column
                    // flex base size from it is the table's height laid out with it (WPT css-flexbox
                    // `table-as-item-stretch-cross-size-5`; an explicit flex basis is the box's).
                    if flex_basis.is_none() && child.is_table && !dir.is_row() {
                        let height = tree.measure_child_size(
                            child.node,
                            child_known_dimensions,
                            child_parent_size,
                            available_space,
                            SizingMode::InherentSize,
                            dir.main_axis(),
                            Line::FALSE,
                        );
                        basis = basis.max(height);
                    }
                    child.flex_basis_is_definite = true;
                    break 'flex_basis basis;
                };

                // A main size that is a sizing keyword either resolves to an exact size or
                // determines the available space constraint the item is measured under
                if flex_basis_style.is_auto() {
                    match resolve_sizing_keyword(
                        child.size_style.main(dir),
                        main_stretch_size,
                        percent_resolution_main_size,
                        |val, basis| tree.calc(val, basis),
                    ) {
                        Some(SizingKeywordResolution::Exact(size)) => {
                            child.flex_basis_is_definite = true;
                            break 'flex_basis size;
                        }
                        Some(SizingKeywordResolution::Measure(available)) => Some(available),
                        None => None,
                    }
                } else if available_space.main(dir) == AvailableSpace::MinContent && dir.is_row() {
                    // Percentage `flex-basis` unresolvable during row min-content sizing falls back
                    // to `min-content` so non-shrinking items (`flex: 1 0 calc(70% - ...)`) don't
                    // inflate their container's min-content size to max-content (WPT `row-compat-001`).
                    Some(AvailableSpace::MinContent)
                } else {
                    None
                }
            };

            // C. If the used flex basis is content or depends on its available space,
            //    and the flex container is being sized under a min-content or max-content
            //    constraint (e.g. when performing automatic table layout [CSS21]),
            //    size the item under that constraint. The flex base size is the item’s
            //    resulting main size.

            // This is covered by the implementation of E below, which passes the available_space constraint
            // through to the child size computation. It may need a separate implementation if/when D is implemented.

            // D. Otherwise, if the used flex basis is content or depends on its
            //    available space, the available main size is infinite, and the flex item’s
            //    inline axis is parallel to the main axis, lay the item out using the rules
            //    for a box in an orthogonal flow [CSS3-WRITING-MODES]. The flex base size
            //    is the item’s max-content main size.

            // TODO if/when vertical writing modes are supported

            // If the item has an aspect ratio and a definite cross size then the flex base size
            // is calculated by transferring that cross size through the aspect ratio (case B
            // above), and is therefore definite.
            if child_cross_size_is_definite {
                if let (Some(ratio), Some(cross)) = (child.aspect_ratio, child_known_dimensions.cross(dir)) {
                    child.flex_basis_is_definite = true;
                    let inset = child.ratio_inset;
                    let cross = (cross - inset.cross(dir)).max(0.0);
                    break 'flex_basis inset.main(dir) + if dir.is_row() { cross * ratio } else { cross / ratio };
                }
                // pyro: a natural ratio is between content boxes
                if let (Some(ratio), Some(cross)) = (child.natural_ratio, child_known_dimensions.cross(dir)) {
                    let padding_border = (child.padding + child.border).sum_axes();
                    let content_cross = (cross - padding_border.cross(dir)).max(0.0);
                    child.flex_basis_is_definite = true;
                    break 'flex_basis padding_border.main(dir)
                        + if dir.is_row() { content_cross * ratio } else { content_cross / ratio };
                }
            }

            // E. Otherwise, size the item into the available space using its used flex basis
            //    in place of its main size, treating a value of content as max-content.
            //    If a cross size is needed to determine the main size (e.g. when the
            //    flex item’s main size is in its block axis) and the flex item’s cross size
            //    is auto and not definite, in this calculation use fit-content as the
            //    flex item’s cross size. The flex base size is the item’s resulting main size.

            // pyro: an auto-width table in a row is laid out in the container's width (fit-content,
            // its percentage columns taking their share), as in Blink, whatever its `flex-basis`
            // keyword (WPT css-flexbox `table-as-item-percent-width-cell-001`,
            // `table-with-infinite-max-intrinsic-width`), whereas an explicit percentage-width
            // fixed table with `flex-basis: content` keeps its max-content size.
            let table_fit_width =
                match (child.is_table && dir.is_row() && child.size_style.main(dir).is_auto(), available_space.main(dir)) {
                (true, AvailableSpace::Definite(available)) => {
                    let width = constants.node_inner_size.main(dir).unwrap_or(available);
                    Some(AvailableSpace::Definite((width - child.margin.main_axis_sum(dir)).max(0.0)))
                }
                _ => None,
            };
            let child_available_space = Size::MAX_CONTENT
                .with_main(
                    dir,
                    table_fit_width.or(keyword_main_available_space).unwrap_or(
                        if available_space.main(dir) == AvailableSpace::MinContent
                            && !(dir.is_row() && !constants.is_wrap && child.flex_shrink == 0.0)
                        {
                            AvailableSpace::MinContent
                        } else {
                            AvailableSpace::MaxContent
                        },
                    ),
                )
                .with_cross(dir, cross_axis_available_space);

            debug_log!("COMPUTE CHILD BASE SIZE:");
            break 'flex_basis tree.measure_child_size(
                child.node,
                child_known_dimensions,
                child_parent_size,
                child_available_space,
                SizingMode::ContentSize,
                dir.main_axis(),
                Line::FALSE,
            );
        };

        // Floor flex-basis by the padding_border_sum (floors inner_flex_basis at zero)
        // This seems to be in violation of the spec which explicitly states that the content box should not be floored at zero
        // (like it usually is) when calculating the flex-basis. But including this matches both Chrome and Firefox's behaviour.
        //
        // TODO: resolve spec violation
        // Spec: https://www.w3.org/TR/css-flexbox-1/#intrinsic-item-contributions
        // Spec: https://www.w3.org/TR/css-flexbox-1/#change-2016-max-contribution
        let padding_border_sum = child.padding.main_axis_sum(constants.dir) + child.border.main_axis_sum(constants.dir);
        if let Some(calculation) = basis_calculation {
            child.flex_basis = calculation.apply((child.flex_basis - box_sizing_adjustment).max(0.0), percent_resolution_main_size, |val, size, percent| tree.resolve_size_calculation(val, size, percent)) + box_sizing_adjustment;
        }
        child.flex_basis = child.flex_basis.max(padding_border_sum);

        // The hypothetical main size is the item’s flex base size clamped according to its
        // used min and max main sizes (and flooring the content box size at zero).

        child.inner_flex_basis = child.flex_basis - padding_border_sum;

        let padding_border_axes_sums = (child.padding + child.border).sum_axes().map(Some);

        // pyro: sizing keywords in the min and max main sizes: the item measured in the main axis
        // (WPT `flex-item-max-width-min-content`, `flex-item-min-width-min-content-max-width`)
        for minimum in [true, false] {
            let keyword = if minimum { child.min_size_keyword.main(dir) } else { child.max_size_keyword.main(dir) };
            if !keyword.is_sizing_keyword() {
                continue;
            }
            let stretch = constants.node_inner_size.main(dir).map(|size| (size - child.margin.main_axis_sum(dir)).max(0.0));
            let known = child_known_dimensions.with_main(dir, None);
            let resolved = resolve_size_keyword(tree, child.node, keyword, dir.main_axis(), known, child_parent_size, stretch);
            if let Some(size) = resolved {
                match minimum {
                    true => child.min_size.set_main(dir, Some(size)),
                    false => child.max_size.set_main(dir, Some(size)),
                }
            } else if minimum && keyword.is_stretch() {
                // pyro: CSS Sizing 4 / CSSWG #11006: an indefinite `min-width`/`min-height: stretch`
                // on a flex item resolves as 0 and does not invoke automatic minimum sizing
                // (WPT css-sizing/stretch/indefinite-4).
                child.min_size.set_main(dir, Some(0.0));
            }
        }
        let transferred_max_size = transfer_through_ratio(child.max_size, child.aspect_ratio, child.ratio_inset);

        // Note that it is important that the `parent_size` parameter in the main axis is not set for this
        // function call as it used for resolving percentages, and percentage size in an axis should not contribute
        // to a min-content contribution in that same axis. However the `parent_size` and `available_space` *should*
        // be set to their usual values in the cross axis so that wrapping content can wrap correctly.
        //
        // See https://drafts.csswg.org/css-sizing-3/#min-percentage-contribution
        if child.min_size.main(dir).is_none()
            && !child.min_size_is_auto.main(dir)
            && !child.min_size_keyword.main(dir).is_sizing_keyword()
        {
            child.min_size.set_main(dir, Some(0.0));
        }
        let style_min_main_size =
            child.min_size.or(child.overflow.map(Overflow::maybe_into_automatic_min_size).into()).main(dir);

        child.resolved_minimum_main_size = style_min_main_size.unwrap_or_else(|| {
            // pyro: a non-replaced item of a preferred aspect ratio is at least as large as its
            // content (its automatic minimum size, css-sizing-4 §5.1): its min-content size is the
            // larger of the size its definite cross size gives through the ratio and its
            // content's min-content size measured without the ratio (WPT css-sizing
            // `flex-aspect-ratio-002/004/045/049..054`).
            let content_ratio_item = child.aspect_ratio.is_some() && !child.is_replaced;
            let content_min_content_main_size = match child_known_dimensions.cross(dir) {
                Some(cross) if content_ratio_item => Some(tree.measure_child_size(
                    child.node,
                    child_known_dimensions.with_cross(dir, None),
                    child_parent_size,
                    Size::MIN_CONTENT.with_cross(dir, AvailableSpace::Definite(cross)),
                    SizingMode::ContentSize,
                    dir.main_axis(),
                    Line::FALSE,
                )),
                _ => None,
            };
            let min_content_main_size = {
                let child_available_space = Size::MIN_CONTENT.with_cross(dir, cross_axis_available_space);

                debug_log!("COMPUTE CHILD MIN SIZE:");
                tree.measure_child_size(
                    child.node,
                    child_known_dimensions,
                    child_parent_size,
                    child_available_space,
                    SizingMode::ContentSize,
                    dir.main_axis(),
                    Line::FALSE,
                )
                .maybe_max(content_min_content_main_size)
            };

            // pyro: the min-content size of a replaced element with a definite (preferred or stretched) cross
            // size is that size through its natural ratio, as in Blink, smaller or larger than its natural size
            // (WPT `relayout-intrinsic-block-size`, `flexbox-min-width-auto-002a`).
            // (also through an `aspect-ratio` the property gives it: WPT css-sizing `flex-aspect-ratio-055`)
            let replaced_ratio = child.natural_ratio.or(child.aspect_ratio.filter(|_| child.is_replaced));
            let min_content_main_size = match (child_cross_size_is_definite, replaced_ratio) {
                (true, Some(ratio)) => match child_known_dimensions.cross(dir) {
                    Some(cross) => {
                        let cross = (cross - padding_border_axes_sums.cross(dir).unwrap_or(0.0)).max(0.0);
                        let through = if dir.is_row() { cross * ratio } else { cross / ratio };
                        through + padding_border_axes_sums.main(dir).unwrap_or(0.0)
                    }
                    None => min_content_main_size,
                },
                _ => min_content_main_size,
            };

            // 4.5. Automatic Minimum Size of Flex Items
            // https://www.w3.org/TR/css-flexbox-1/#min-size-auto
            // pyro: the specified size suggestion is the preferred main size, not one the ratio
            // transferred from the cross size (only a replaced item has a transferred size
            // suggestion); the min and max cross sizes bound it through the ratio.
            let specified_main_size = match content_ratio_item && child.size_style.main(dir).is_auto() {
                true => None,
                false if child.size_style.main(dir).is_stretch() => percent_resolution_main_size
                    .map(|size| (size - child.margin.main_axis_sum(dir)).max(padding_border_sum)),
                false => child.size.main(dir),
            };
            let clamped_min_content_size = min_content_main_size
                .maybe_min(specified_main_size)
                .maybe_min(transferred_max_size.main(dir))
                .maybe_max(if content_ratio_item { transferred_min_size.main(dir) } else { None });
            clamped_min_content_size.maybe_max(padding_border_axes_sums.main(dir))
        });
        // pyro: `min-width`/`min-height: calc-size(auto, ...)` is its calculation of the automatic
        // minimum size (WPT css-values `calc-size-flex-*`).
        if style_min_main_size.is_none() {
            if let Some(function) = tree.get_flexbox_child_style(child.node).calc_size_min().main(dir) {
                child.resolved_minimum_main_size =
                    function.apply(child.resolved_minimum_main_size, percent_resolution_main_size, |val, size, percent| tree.resolve_size_calculation(val, size, percent));
            }
        }

        // pyro: a table is never smaller than its min-content size (Blink): its width in a row, its content
        // height at its width in a column, whatever its `min-width`/`min-height`.
        if child.is_table {
            let min_content = tree.measure_child_size(
                child.node,
                child_known_dimensions,
                child_parent_size,
                Size::MIN_CONTENT.with_cross(dir, cross_axis_available_space),
                SizingMode::ContentSize,
                dir.main_axis(),
                Line::FALSE,
            );
            child.resolved_minimum_main_size = child.resolved_minimum_main_size.max(min_content);
            // Nor does a maximum size make it smaller (a table's `max-width` below its min-content width)
            if let Some(max) = child.max_size.main(dir) {
                child.max_size.set_main(dir, Some(max.max(min_content)));
            }
        }
        let transferred_max_size = transfer_through_ratio(child.max_size, child.aspect_ratio, child.ratio_inset);

        // Sizes transferred through the aspect ratio clamp the hypothetical main size,
        // but do not participate in resolving flexible lengths or clamping the final size.
        // https://github.com/w3c/csswg-drafts/issues/10997
        let hypothetical_inner_min_main = child
            .resolved_minimum_main_size
            .maybe_max(transferred_min_size.main(constants.dir))
            .maybe_max(padding_border_axes_sums.main(constants.dir));
        let hypothetical_inner_size =
            child.flex_basis.maybe_clamp(Some(hypothetical_inner_min_main), transferred_max_size.main(constants.dir));
        let hypothetical_outer_size = hypothetical_inner_size + child.margin.main_axis_sum(constants.dir);

        child.hypothetical_inner_size.set_main(constants.dir, hypothetical_inner_size);
        child.hypothetical_outer_size.set_main(constants.dir, hypothetical_outer_size);
    }
}

/// pyro: a sizing keyword (`min-content`, `max-content`, `fit-content`, `stretch`) in a flex item's minimum or
/// maximum size in `axis`, resolved: its content size measured under the keyword's constraint, or its stretch size
fn resolve_size_keyword(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    keyword: Dimension,
    axis: AbsoluteAxis,
    known_dimensions: Size<Option<f32>>,
    parent_size: Size<Option<f32>>,
    stretch: Option<f32>,
) -> Option<f32> {
    let available = match resolve_sizing_keyword(keyword, stretch, parent_size.get_abs(axis), |val, basis| tree.calc(val, basis)) {
        Some(SizingKeywordResolution::Exact(size)) => return Some(size),
        Some(SizingKeywordResolution::Measure(available)) => available,
        // `fit-content` with nothing to fit into (a column container's indefinite height) is the
        // max-content size (WPT css-flexbox `flex-item-min-block-size-intrinsic-max-block-size`)
        None if keyword.tag() == crate::CompactLength::FIT_CONTENT_KEYWORD_TAG => AvailableSpace::MaxContent,
        None => return None,
    };
    let mut known_dimensions = known_dimensions;
    match axis {
        AbsoluteAxis::Horizontal => known_dimensions.width = None,
        AbsoluteAxis::Vertical => known_dimensions.height = None,
    }
    let mut measure = |available: AvailableSpace| {
        let mut available_space = Size::MAX_CONTENT;
        match axis {
            AbsoluteAxis::Horizontal => available_space.width = available,
            AbsoluteAxis::Vertical => available_space.height = available,
        }
        tree.measure_child_size(
            node,
            known_dimensions,
            parent_size,
            available_space,
            SizingMode::ContentSize,
            axis,
            Line::FALSE,
        )
    };
    Some(match available {
        // `fit-content`: the max-content size, at most the available size but at least the min-content
        // size (CSS Sizing 3 §5.1), from the two intrinsic sizes, as block items' (`clamp_width_by_keywords`):
        // a grid container with `fr` tracks measures its max-content size under a definite one
        AvailableSpace::Definite(available) => {
            let min_content = measure(AvailableSpace::MinContent);
            let max_content = measure(AvailableSpace::MaxContent);
            max_content.min(min_content.max(available))
        }
        intrinsic => measure(intrinsic),
    })
}

/// Collect flex items into flex lines.
///
/// # [9.3. Main Size Determination](https://www.w3.org/TR/css-flexbox-1/#main-sizing)
///
/// - [**Collect flex items into flex lines**](https://www.w3.org/TR/css-flexbox-1/#algo-line-break):
///
///     - If the flex container is single-line, collect all the flex items into a single flex line.
///
///     - Otherwise, starting from the first uncollected item, collect consecutive items one by one until the first time that the next collected item would not fit into the flex container’s inner main size
///       (or until a forced break is encountered, see [§10 Fragmenting Flex Layout](https://www.w3.org/TR/css-flexbox-1/#pagination)).
///       If the very first uncollected item wouldn't fit, collect just it into the line.
///
///       For this step, the size of a flex item is its outer hypothetical main size. (**Note: This can be negative**.)
///
///       Repeat until all flex items have been collected into flex lines.
///
///       **Note that the "collect as many" line will collect zero-sized flex items onto the end of the previous line even if the last non-zero item exactly "filled up" the line**.
#[inline]
fn collect_flex_lines<'a>(
    tree: &impl LayoutFlexboxContainer,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &'a mut Vec<FlexItem>,
) -> Vec<FlexLine<'a>> {
    // Wrapping into multiple lines requires a definite main size. If the container's known main size
    // is derived from its own content (and is thus indefinite) then all items are collected into a
    // single flex line, matching how the container was sized under a min/max-content constraint.
    // pyro: so is a column's under a min-content constraint with no main size of its own: its min-content
    // block size is its single line's, as in Blink (WPT css-flexbox `flex-minimum-height-flex-items-029`)
    let intrinsic_column = !constants.is_row
        && constants.node_inner_size.main(constants.dir).is_none()
        && constants.max_size.main(constants.dir).is_none()
        && available_space.main(constants.dir) == AvailableSpace::MinContent;
    if !constants.is_wrap || !constants.known_main_size_is_definite || intrinsic_column {
        let mut lines = new_vec_with_capacity(1);
        lines.push(FlexLine { items: flex_items.as_mut_slice(), cross_size: 0.0, offset_cross: 0.0 });
        lines
    } else {
        // pyro: the max main size is the border box's: the lines wrap in its content box (less its
        // padding, border and scrollbar gutters; WPT css-flexbox `content-height-with-scrollbars`
        // with classic scrollbars).
        let max_inner_main =
            constants.max_size.main(constants.dir).map(|max| (max - constants.content_box_inset.main_axis_sum(constants.dir)).max(0.0));
        let main_axis_available_space = match max_inner_main {
            Some(max_size) => AvailableSpace::Definite({
                let available = available_space.main(constants.dir).into_option().unwrap_or(max_size);
                // If the container's main size is not definite then it is at most the max main size,
                // so the max size (and not the available space) is the limit that items wrap against.
                let available = if constants.has_definite_main_size { available } else { available.min(max_size) };
                available.maybe_max(constants.min_size.main(constants.dir))
            }),
            // A column container's automatic main size is content-based, so definite available space
            // handed down by an ancestor does not constrain where its lines wrap. Automatic widths
            // resolve against available space, so rows do wrap against it.
            None if !constants.dir.is_row()
                && !constants.has_definite_main_size
                && available_space.main(constants.dir).is_definite() =>
            {
                AvailableSpace::MaxContent
            }
            None => available_space.main(constants.dir),
        };

        match main_axis_available_space {
            // If we're sizing under a max-content constraint then the flex items will never wrap
            // (at least for now - future extensions to the CSS spec may add provisions for forced wrap points)
            AvailableSpace::MaxContent => {
                let mut lines = new_vec_with_capacity(1);
                lines.push(FlexLine { items: flex_items.as_mut_slice(), cross_size: 0.0, offset_cross: 0.0 });
                lines
            }
            // If flex-wrap is Wrap and we're sizing under a min-content constraint, then we take every possible wrapping opportunity
            // and place each item in it's own line
            AvailableSpace::MinContent => {
                let mut lines = new_vec_with_capacity(flex_items.len());
                let mut items = &mut flex_items[..];
                while !items.is_empty() {
                    // pyro: a collapsed item has no main size: it stays on the line before it
                    let len = 1 + items[1..].iter().take_while(|item| item.strut.is_some()).count();
                    let (line_items, rest) = items.split_at_mut(len);
                    lines.push(FlexLine { items: line_items, cross_size: 0.0, offset_cross: 0.0 });
                    items = rest;
                }
                lines
            }
            AvailableSpace::Definite(main_axis_available_space) => {
                let mut lines = new_vec_with_capacity(1);
                let mut flex_items = &mut flex_items[..];
                let main_axis_gap = constants.gap.main(constants.dir);

                while !flex_items.is_empty() {
                    // Find index of the first item in the next line
                    // (or the last item if all remaining items are in the current line)
                    let mut line_length = 0.0;
                    let mut sized_items = 0;
                    let index = flex_items
                        .iter()
                        .enumerate()
                        .find(|&(idx, child)| {
                            // pyro: a collapsed item has no main size and no gaps around it
                            if child.strut.is_some() {
                                return line_length > main_axis_available_space && idx != 0;
                            }
                            // Gaps only occur between items (not before the first one or after the last one)
                            // So first item in the line does not contribute a gap to the line length
                            let gap_contribution = if sized_items == 0 { 0.0 } else { main_axis_gap };
                            sized_items += 1;
                            if constants.dir == FlexDirection::Column {
                                if let Some(floor) = tree.child_min_top(child.node) {
                                    let min_start = floor - constants.content_box_inset.top - child.margin.top;
                                    if min_start > line_length + gap_contribution {
                                        line_length = min_start - gap_contribution;
                                    }
                                }
                            }
                            line_length += child.hypothetical_outer_size.main(constants.dir) + gap_contribution;
                            line_length > main_axis_available_space && idx != 0
                        })
                        .map(|(idx, _)| idx)
                        .unwrap_or(flex_items.len());

                    let (items, rest) = flex_items.split_at_mut(index);
                    lines.push(FlexLine { items, cross_size: 0.0, offset_cross: 0.0 });
                    flex_items = rest;
                }
                lines
            }
        }
    }
}

/// Collect flex items into balanced flex lines (`flex-wrap: balance`), such that the largest
/// line is as small as possible.
///
/// See <https://drafts.csswg.org/css-flexbox-2/#balance-values>
#[cfg(feature = "flexbox_balance")]
fn collect_balanced_flex_lines<'a>(
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &'a mut [FlexItem],
) -> Vec<FlexLine<'a>> {
    if flex_items.is_empty() {
        return new_vec_with_capacity(0);
    }

    // If the container's known main size is derived from its own content (and is thus indefinite)
    // then items are balanced without a size limit, matching how the container was sized under a
    // min/max-content constraint.
    let main_axis_available_space = if constants.known_main_size_is_definite {
        match constants.max_size.main(constants.dir) {
            Some(max_size) => AvailableSpace::Definite({
                let available = available_space.main(constants.dir).into_option().unwrap_or(max_size);
                // If the container's main size is not definite then it is at most the max main size,
                // so the max size (and not the available space) is the limit that items wrap against.
                let available = if constants.has_definite_main_size { available } else { available.min(max_size) };
                available.maybe_max(constants.min_size.main(constants.dir))
            }),
            // A column container's automatic main size is content-based, so definite available space
            // handed down by an ancestor does not constrain where its lines wrap. Automatic widths
            // resolve against available space, so rows do wrap against it.
            None if !constants.dir.is_row()
                && !constants.has_definite_main_size
                && available_space.main(constants.dir).is_definite() =>
            {
                AvailableSpace::MaxContent
            }
            None => available_space.main(constants.dir),
        }
    } else {
        AvailableSpace::MaxContent
    };

    // If we're sizing under a min-content constraint then we take every possible wrapping
    // opportunity and place each item in its own line, the same as greedy wrapping (the
    // min-content main size of a multi-line container is the size of its largest item)
    if main_axis_available_space == AvailableSpace::MinContent {
        let mut lines = new_vec_with_capacity(flex_items.len());
        let mut items = &mut flex_items[..];
        while !items.is_empty() {
            let (line_items, rest) = items.split_at_mut(1);
            lines.push(FlexLine { items: line_items, cross_size: 0.0, offset_cross: 0.0 });
            items = rest;
        }
        return lines;
    }

    let line_break_size = main_axis_available_space.into_option().unwrap_or(f32::INFINITY);
    let min_line_count = constants.line_count.unwrap_or(1) as usize;
    let item_counts = balance::balanced_line_item_counts(
        flex_items.iter().map(|item| item.hypothetical_outer_size.main(constants.dir)),
        line_break_size,
        constants.gap.main(constants.dir),
        min_line_count,
    );

    let mut lines = new_vec_with_capacity(item_counts.len());
    let mut items = &mut flex_items[..];
    for count in item_counts {
        let (line_items, rest) = items.split_at_mut(count);
        lines.push(FlexLine { items: line_items, cross_size: 0.0, offset_cross: 0.0 });
        items = rest;
    }
    debug_assert!(items.is_empty());
    lines
}

/// Compute whether each of an item's known dimensions should be treated as definite when performing
/// layout on the item. An item's post-flexing main size is only treated as definite if the container
/// has a definite main size or the item's used flex basis is definite.
/// See <https://www.w3.org/TR/css-flexbox-1/#definite-sizes>
#[inline]
fn item_known_dimension_definiteness(constants: &AlgoConstants, item: &FlexItem) -> Size<bool> {
    let dir = constants.dir;
    let main_is_definite = constants.has_definite_main_size || item.flex_basis_is_definite;

    // An item's cross size is definite if it is stretched (it stretches to the flex line, whose
    // size is known by the time the item's final layout is performed), or if its cross size style
    // resolved to a definite size. Additionally, a non-stretched item's cross *width* is fit-content
    // sized, and a size resolved by fit-content sizing against definite available space is itself
    // definite (<https://www.w3.org/TR/css-sizing-3/#definite>). The same does not apply to cross
    // heights, which are content-based and therefore indefinite when not stretched.

    let has_cross_auto_margins = item.margin_is_auto.cross_start(dir) || item.margin_is_auto.cross_end(dir);
    let cross_size = item.size_style.cross(dir);
    let is_stretched = !has_cross_auto_margins
        && (cross_size.is_stretch() || (item.align_self == AlignSelf::STRETCH && cross_size.is_auto()));
    let cross_is_definite = is_stretched
        || item.size.cross(dir).is_some()
        || (main_is_definite && item.aspect_ratio.is_some())
        || (!dir.is_row() && constants.cross_axis_available_space_is_definite);

    Size { width: true, height: true }.with_main(dir, main_is_definite).with_cross(dir, cross_is_definite)
}

/// Determine the container's main size (if not already known)
fn determine_container_main_size(
    tree: &mut impl LayoutFlexboxContainer,
    available_space: Size<AvailableSpace>,
    lines: &mut [FlexLine<'_>],
    constants: &mut AlgoConstants,
) {
    let dir = constants.dir;
    let main_content_box_inset = constants.content_box_inset.main_axis_sum(constants.dir);

    let outer_main_size: f32 = constants.node_outer_size.main(constants.dir).unwrap_or_else(|| {
        match available_space.main(dir) {
            AvailableSpace::Definite(main_axis_available_space) => {
                let main_axis_gap = constants.gap.main(constants.dir);
                let item_main_length = |child: &FlexItem| {
                    // pyro: a column's items contribute their hypothetical main sizes, as under an
                    // intrinsic constraint below (their automatic minimum sizes count: WPT css-flexbox
                    // `flex-minimum-height-flex-items-029`)
                    if !constants.is_row {
                        return child.hypothetical_outer_size.main(constants.dir);
                    }
                    let padding_border_sum = (child.padding + child.border).main_axis_sum(constants.dir);
                    (child.flex_basis.maybe_max(child.min_size.main(constants.dir))
                        + child.margin.main_axis_sum(constants.dir))
                    .max(padding_border_sum)
                };
                let longest_line_length: f32 = lines
                    .iter()
                    .map(|line| {
                        let line_main_axis_gap = sum_axis_gaps(main_axis_gap, line.items.len());
                        let total_target_size = line.items.iter().map(item_main_length).sum::<f32>();
                        total_target_size + line_main_axis_gap
                    })
                    .max_by(|a, b| a.total_cmp(b))
                    .unwrap_or(0.0);
                let size = longest_line_length + main_content_box_inset;

                // A balanced container can produce multiple lines that all fit within the
                // available space (via `flex-line-count`), in which case fit-content sizing
                // uses its max-content size: the longest line when items are balanced across
                // the minimum line count without a size limit.
                #[cfg(feature = "flexbox_balance")]
                if constants.is_balance {
                    let min_line_count = constants.line_count.unwrap_or(1);
                    let item_count = lines.iter().map(|line| line.items.len()).sum::<usize>();
                    if item_count == 0 {
                        return size;
                    }
                    let mut item_lengths: Vec<f32> = new_vec_with_capacity(item_count);
                    for line in lines.iter() {
                        for child in line.items.iter() {
                            item_lengths.push(item_main_length(child));
                        }
                    }
                    let item_counts = balance::balanced_line_item_counts(
                        item_lengths.iter().copied(),
                        f32::INFINITY,
                        main_axis_gap,
                        min_line_count.max(1) as usize,
                    );
                    let mut widest_line_length: f32 = 0.0;
                    let mut index = 0;
                    for count in item_counts {
                        let line_length: f32 = item_lengths[index..index + count].iter().sum::<f32>()
                            + sum_axis_gaps(main_axis_gap, count);
                        widest_line_length = widest_line_length.max(line_length);
                        index += count;
                    }
                    let max_content_size = widest_line_length + main_content_box_inset;
                    return f32_max(size, f32_min(max_content_size, main_axis_available_space));
                }

                if lines.len() > 1 {
                    if constants.is_row {
                        let min_content_size = compute_row_min_content_main_size(
                            tree,
                            available_space.with_main(dir, AvailableSpace::MinContent),
                            lines,
                            constants,
                            main_content_box_inset,
                        );
                        f32_max(main_axis_available_space + main_content_box_inset, min_content_size)
                    } else {
                        f32_max(size, main_axis_available_space)
                    }
                } else if !constants.is_row {
                    // Block axis: an auto height is the content height.
                    size
                } else {
                    // Inline axis: an auto-width container in definite available
                    // space is fit-content: min(max-content, max(min-content, available)).
                    let min_content_size = compute_row_min_content_main_size(
                        tree,
                        available_space.with_main(dir, AvailableSpace::MinContent),
                        lines,
                        constants,
                        main_content_box_inset,
                    );
                    f32_max(f32_min(size, main_axis_available_space + main_content_box_inset), min_content_size)
                }
            }
            // pyro: rows only: a wrapping row container's min-content width is its largest item's
            // min-content contribution (gaps are ignored; css-flexbox-1 §9.9.1, WPT css-flexbox
            // `intrinsic-size/row-wrap-001` and `flex-minimum-height-flex-items-029` for columns).
            AvailableSpace::MinContent if constants.is_wrap && constants.is_row => {
                compute_row_min_content_main_size(tree, available_space, lines, constants, main_content_box_inset)
            }
            // pyro: a column's wrapping items count with their automatic minimum sizes (WPT
            // css-flexbox `flex-minimum-height-flex-items-029`).
            AvailableSpace::MinContent if constants.is_wrap => {
                let longest_line_length: f32 = lines
                    .iter()
                    .map(|line| {
                        let line_main_axis_gap = sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());
                        let total_target_size = line
                            .items
                            .iter()
                            .map(|child| {
                                let padding_border_sum = (child.padding + child.border).main_axis_sum(constants.dir);
                                (child.flex_basis
                                    .maybe_min(child.max_size.main(constants.dir))
                                    .max(child.resolved_minimum_main_size)
                                    + child.margin.main_axis_sum(constants.dir))
                                .max(padding_border_sum)
                            })
                            .sum::<f32>();
                        total_target_size + line_main_axis_gap
                    })
                    .max_by(|a, b| a.total_cmp(b))
                    .unwrap_or(0.0);
                longest_line_length + main_content_box_inset
            }
            AvailableSpace::MinContent | AvailableSpace::MaxContent => {
                compute_intrinsic_main_size(tree, available_space, lines, constants, main_content_box_inset)
            }
        }
    });

    let outer_main_size = outer_main_size
        .maybe_clamp(constants.min_size.main(constants.dir), constants.max_size.main(constants.dir))
        .max(main_content_box_inset - constants.scrollbar_gutter.main(constants.dir));

    // let outer_main_size = inner_main_size + constants.padding_border.main_axis_sum(constants.dir);
    let inner_main_size = f32_max(outer_main_size - main_content_box_inset, 0.0);
    constants.container_size.set_main(constants.dir, outer_main_size);
    constants.inner_container_size.set_main(constants.dir, inner_main_size);
    constants.node_inner_size.set_main(constants.dir, Some(inner_main_size));
}

/// Compute a row flex container's min-content outer main size (`css-flexbox-1` §9.9.1).
fn compute_row_min_content_main_size(
    tree: &mut impl LayoutFlexboxContainer,
    available_space: Size<AvailableSpace>,
    lines: &mut [FlexLine<'_>],
    constants: &AlgoConstants,
    main_content_box_inset: f32,
) -> f32 {
    if constants.is_wrap {
        let dir = constants.dir;
        let longest_item: f32 = lines
            .iter()
            .flat_map(|line| line.items.iter())
            .map(|child| {
                let padding_border_sum = (child.padding + child.border).main_axis_sum(dir);
                let measured = if child.is_scroll_container() {
                    if (child.is_scrollable_container() || child.min_size.main(dir).is_some())
                        && child.flex_shrink > 0.0
                    {
                        child.size.main(dir).unwrap_or(0.0)
                    } else {
                        child.flex_basis
                    }
                } else if child.size.main(dir).is_some() && !child.flex_basis_overrides_main_size {
                    child.size.main(dir).unwrap()
                } else {
                    let cross_parent = constants.node_inner_size.cross(dir);
                    let cross_avail = available_space
                        .cross(dir)
                        .map_definite_value(|val| {
                            (constants.divided_cross_space(cross_parent.unwrap_or(val))
                                - child.margin.cross_axis_sum(dir))
                            .max(0.0)
                        })
                        .maybe_clamp(child.min_size.cross(dir), child.max_size.cross(dir));
                    let ckd = child.size.with_main(dir, None);
                    let m = tree.measure_child_size(
                        child.node,
                        ckd,
                        constants.node_inner_size,
                        available_space.with_cross(dir, cross_avail),
                        SizingMode::ContentSize,
                        dir.main_axis(),
                        Line::FALSE,
                    );
                    child.size.main(dir).map_or(m, |p| p.max(m))
                };
                let flex_basis_min =
                    if child.flex_shrink == 0.0 && child.flex_basis_is_definite { Some(child.flex_basis) } else { None };
                let flex_basis_max =
                    if child.flex_grow == 0.0 && child.flex_basis_is_definite { Some(child.flex_basis) } else { None };
                let min_bound = child
                    .min_size
                    .main(dir)
                    .maybe_max(flex_basis_min)
                    .or(flex_basis_min)
                    .unwrap_or(child.resolved_minimum_main_size)
                    .max(child.resolved_minimum_main_size);
                let max_bound = child
                    .max_size
                    .main(dir)
                    .maybe_min(flex_basis_max)
                    .or(flex_basis_max)
                    .unwrap_or(f32::INFINITY);
                measured.min(max_bound).max(min_bound).max(padding_border_sum)
                    + child.margin.main_axis_sum(dir)
            })
            .max_by(|a, b| a.total_cmp(b))
            .unwrap_or(0.0);
        longest_item + main_content_box_inset
    } else {
        compute_intrinsic_main_size(tree, available_space, lines, constants, main_content_box_inset)
    }
}

/// Compute a flex container's min- or max-content outer main size from flex fractions (`css-flexbox-1` §9.9.1).
fn compute_intrinsic_main_size(
    tree: &mut impl LayoutFlexboxContainer,
    available_space: Size<AvailableSpace>,
    lines: &mut [FlexLine<'_>],
    constants: &AlgoConstants,
    main_content_box_inset: f32,
) -> f32 {
    let dir = constants.dir;
    // Define a base main_size variable. This is mutated once for iteration over the outer
                // loop over the flex lines as:
                //   "The flex container’s max-content size is the largest sum of the afore-calculated sizes of all items within a single line."
                let mut main_size = 0.0;

                for line in lines.iter_mut() {
                    for item in line.items.iter_mut() {
                        let style_min = item.min_size.main(constants.dir);
                        let margin_sum = item.margin.main_axis_sum(constants.dir);
                        let style_preferred = item.size.main(constants.dir);
                        let style_max = item.max_size.main(constants.dir);

                        // The spec seems a bit unclear on this point (my initial reading was that the `.maybe_max(style_preferred)` should
                        // not be included here), however for row containers this matches both Chrome and Firefox as of 9th March 2023.
                        // For column containers the flex base size alone is the clamping basis (as the spec says): a column item's
                        // `height` must not inflate the container's max-content size beyond the item's flex-basis.
                        //
                        // Spec: https://www.w3.org/TR/css-flexbox-1/#intrinsic-item-contributions
                        // Spec modification: https://www.w3.org/TR/css-flexbox-1/#change-2016-max-contribution
                        // Issue: https://github.com/w3c/csswg-drafts/issues/1435
                        // Gentest: padding_border_overrides_size_flex_basis_0.html
                        // Gentest: blockflex_min_content_ignores_own_height_as_percentage_basis.html
                        // pyro: a row item with a definite flex basis has a contribution its flex basis does not
                        // clamp: Blink's rule for an inflexible item applies to the sum below instead. One with an
                        // indefinite basis (its content size) keeps the clamp, which holds its contribution to that
                        // content size (a vertical flex container's image: WPT css-flexbox
                        // `flexbox-vert-lr-with-img`).
                        let clamping_basis = if constants.is_row
                            && (item.flex_basis_is_definite
                                || available_space.main(dir) == AvailableSpace::MinContent)
                        {
                            None
                        } else if constants.is_row {
                            Some(item.flex_basis).maybe_max(style_preferred)
                        } else {
                            Some(item.flex_basis)
                        };
                        let flex_basis_min = clamping_basis.filter(|_| item.flex_shrink == 0.0);
                        let flex_basis_max = clamping_basis.filter(|_| item.flex_grow == 0.0);

                        let min_main_size = style_min
                            .maybe_max(flex_basis_min)
                            .or(flex_basis_min)
                            .unwrap_or(item.resolved_minimum_main_size)
                            .max(item.resolved_minimum_main_size);
                        let max_main_size =
                            style_max.maybe_min(flex_basis_max).or(flex_basis_max).unwrap_or(f32::INFINITY);

                        let content_contribution = match (min_main_size, style_preferred, max_main_size) {
                            // pyro: a column container's automatic block size is the sum of its
                            // items' hypothetical main sizes, as in Chromium: the flex base size clamped by
                            // the resolved minimum and the max size. An item's `height` only counts through
                            // its flex basis, so a `0px` basis contributes its minimum and a percentage basis
                            // of an indefinite container (used as `content`) its content height.
                            _ if !constants.is_row => {
                                // (the minimum wins over a smaller maximum: WPT css-flexbox
                                // `flex-item-min-block-size-intrinsic-max-block-size`)
                                item.flex_basis.maybe_min(style_max).max(item.resolved_minimum_main_size) + margin_sum
                            }
                            // If the clamping values are such that max <= min, then we can avoid the expensive step of computing the content size
                            // as we know that the clamping values will override it anyway
                            (min, Some(pref), max) if max <= min || max <= pref => pref.min(max).max(min) + margin_sum,
                            (min, _, max) if max <= min => min + margin_sum,

                            // Else compute the min- or -max content size and apply the full formula for computing the
                            // min- or max- content contribution
                            _ if item.is_scroll_container() => {
                                if available_space.main(dir) == AvailableSpace::MinContent
                                    && (item.is_scrollable_container() || item.min_size.main(dir).is_some())
                                    && item.flex_shrink > 0.0
                                {
                                    let item_pb_main = item.padding.main_axis_sum(constants.dir)
                                        + item.border.main_axis_sum(constants.dir);
                                    style_preferred
                                        .unwrap_or(0.0)
                                        .min(max_main_size)
                                        .max(min_main_size)
                                        .max(item_pb_main)
                                        + margin_sum
                                } else {
                                    item.flex_basis + margin_sum
                                }
                            }

                            // If the item has a definite preferred main size then that is its content
                            // contribution (an inherent-size measure of the item would return it), floored
                            // by the item's main-axis padding+border, so measuring the item can be skipped
                            // (unless `flex-basis` overrides `width` during `min-content` sizing of a row).
                            (_, Some(pref), _) => {
                                let item_pb_main = item.padding.main_axis_sum(constants.dir)
                                    + item.border.main_axis_sum(constants.dir);
                                let mut inner_main_size = pref.max(item_pb_main);
                                if constants.is_row
                                    && item.flex_basis_overrides_main_size
                                    && available_space.main(dir) == AvailableSpace::MinContent
                                {
                                    let measured = tree.measure_child_size(
                                        item.node,
                                        item.size.with_main(dir, None),
                                        constants.node_inner_size,
                                        available_space,
                                        SizingMode::ContentSize,
                                        dir.main_axis(),
                                        Line::FALSE,
                                    );
                                    inner_main_size = inner_main_size.max(measured).max(item_pb_main);
                                }
                                if constants.is_row {
                                    (inner_main_size + margin_sum).maybe_clamp(style_min, style_max)
                                } else {
                                    (inner_main_size.max(item.flex_basis) + margin_sum)
                                        .maybe_clamp(style_min, style_max)
                                }
                            }

                            _ => {
                                // Parent size for child sizing
                                let cross_axis_parent_size = constants.node_inner_size.cross(dir);

                                // Available space for child sizing (excluding the child's margins)
                                let child_min_cross = item.min_size.cross(dir);
                                let child_max_cross = item.max_size.cross(dir);
                                let cross_axis_available_space: AvailableSpace = available_space
                                    .cross(dir)
                                    .map_definite_value(|val| {
                                        (constants.divided_cross_space(cross_axis_parent_size.unwrap_or(val))
                                            - item.margin.cross_axis_sum(dir))
                                        .max(0.0)
                                    })
                                    .maybe_clamp(child_min_cross, child_max_cross);

                                let child_available_space = available_space.with_cross(dir, cross_axis_available_space);

                                // Known dimensions for child sizing
                                let child_known_dimensions = {
                                    let mut ckd = item.size.with_main(dir, None);
                                    // Clamp the definite cross size by the cross min/max sizes, as
                                    // `determine_flex_base_size` does: an item measured wider than its
                                    // max-width wraps onto fewer lines and under-reports its height.
                                    let transferred_min_size =
                                        transfer_through_ratio(item.min_size, item.aspect_ratio, item.ratio_inset);
                                    let transferred_max_size =
                                        transfer_through_ratio(item.max_size, item.aspect_ratio, item.ratio_inset);
                                    ckd.set_cross(
                                        dir,
                                        ckd.cross(dir).maybe_clamp(
                                            transferred_min_size.cross(dir),
                                            transferred_max_size.cross(dir),
                                        ),
                                    );
                                    if item.align_self == AlignSelf::STRETCH && ckd.cross(dir).is_none() {
                                        ckd.set_cross(dir, cross_axis_available_space.into_option());
                                    }
                                    ckd
                                };

                                // Either the min- or max- content size depending on which constraint we are sizing under.
                                // TODO: Optimise by using already computed values where available
                                debug_log!("COMPUTE CHILD BASE SIZE (for intrinsic main size):");
                                let measured_main_size = tree.measure_child_size(
                                    item.node,
                                    child_known_dimensions,
                                    constants.node_inner_size,
                                    child_available_space,
                                    SizingMode::ContentSize,
                                    dir.main_axis(),
                                    Line::FALSE,
                                );

                                // A known cross size is transferred through the item's aspect-ratio
                                // and floors the measured content size
                                let transferred_main_size = item
                                    .aspect_ratio
                                    .zip(child_known_dimensions.cross(dir))
                                    .map(|(ratio, cross)| if constants.is_row { cross * ratio } else { cross / ratio });

                                let inner_main_size = measured_main_size.maybe_max(transferred_main_size);

                                // This is somewhat bizarre in that it's asymmetrical depending whether the flex container is a column or a row.
                                //
                                // I *think* this might relate to https://drafts.csswg.org/css-flexbox-1/#algo-main-container:
                                //
                                //    "The automatic block size of a block-level flex container is its max-content size."
                                //
                                // Which could suggest that flex-basis defining a vertical size does not shrink because it is in the block axis, and the automatic size
                                // in the block axis is a MAX content size. Whereas a flex-basis defining a horizontal size does shrink because the automatic size in
                                // inline axis is MIN content size (although I don't have a reference for that).
                                //
                                // Ultimately, this was not found by reading the spec, but by trial and error fixing tests to align with Webkit/Firefox output.
                                // (see the `flex_basis_unconstraint_row` and `flex_basis_uncontraint_column` generated tests which demonstrate this)
                                if constants.is_row {
                                    (inner_main_size + margin_sum).maybe_clamp(style_min, style_max)
                                } else {
                                    (inner_main_size.max(item.flex_basis) + margin_sum)
                                        .maybe_clamp(style_min, style_max)
                                }
                            }
                        };
                        item.content_contribution = (content_contribution - margin_sum).max(0.0);
                        item.content_flex_fraction = {
                            let diff = item.content_contribution - item.flex_basis;
                            if diff > 0.0 {
                                if constants.is_row {
                                    if item.flex_grow == 0.0 {
                                        0.0
                                    } else if item.flex_grow < 1.0 {
                                        diff * item.flex_grow
                                    } else {
                                        diff / item.flex_grow
                                    }
                                } else {
                                    diff / f32_max(1.0, item.flex_grow)
                                }
                            } else if diff < 0.0 {
                                if constants.is_row && item.flex_shrink == 0.0 {
                                    -f32::INFINITY
                                } else {
                                    let scaled_shrink_factor = if constants.is_row {
                                        item.flex_shrink * item.inner_flex_basis
                                    } else {
                                        f32_max(1.0, item.flex_shrink) * item.inner_flex_basis
                                    };
                                    if scaled_shrink_factor == 0.0 { 0.0 } else { diff / scaled_shrink_factor }
                                }
                            } else {
                                // We are assuming that diff is 0.0 here and that we haven't accidentally introduced a NaN
                                0.0
                            }
                        };
                    }

                    let line_flex_fraction = line
                        .items
                        .iter()
                        .map(|item| item.content_flex_fraction)
                        .max_by(|a, b| a.total_cmp(b))
                        .unwrap_or(0.0);
                    let sum_flex_grow: f32 = line.items.iter().map(|item| item.flex_grow).sum();
                    let grow_scale = if sum_flex_grow > 0.0 && sum_flex_grow < 1.0 { 1.0 / sum_flex_grow } else { 1.0 };

                    // Add each item’s flex base size to the product of:
                    //   - its flex grow factor (or scaled flex shrink factor,if the chosen max-content flex fraction was negative)
                    //   - the chosen max-content flex fraction
                    // then clamp that result by the max main size floored by the min main size.
                    //
                    // The flex container’s max-content size is the largest sum of the afore-calculated sizes of all items within a single line.
                    // A wrapping row container is at least as large as its largest item (which matters when another item
                    // has a negative margin). This matches Chrome. Firefox does not apply this floor.
                    let floor_by_largest_item = constants.is_wrap && constants.is_row;
                    let mut largest_item_size = 0.0f32;
                    let item_main_size_sum = line
                        .items
                        .iter_mut()
                        .map(|item| {
                            let mut size = if constants.is_row {
                                if line_flex_fraction > 0.0 {
                                    item.flex_basis + item.flex_grow * line_flex_fraction * grow_scale
                                } else if item.content_flex_fraction <= 0.0
                                    && item.flex_shrink > 0.0
                                    && item.content_contribution < item.flex_basis
                                {
                                    item.content_contribution
                                } else {
                                    item.flex_basis
                                }
                            } else {
                                let flex_fraction = item.content_flex_fraction;
                                let flex_contribution = if item.content_flex_fraction > 0.0 {
                                    f32_max(1.0, item.flex_grow) * flex_fraction
                                } else if item.content_flex_fraction < 0.0 {
                                    let scaled_shrink_factor = f32_max(1.0, item.flex_shrink) * item.inner_flex_basis;
                                    if scaled_shrink_factor == 0.0 {
                                        0.0
                                    } else {
                                        scaled_shrink_factor * flex_fraction
                                    }
                                } else {
                                    0.0
                                };
                                item.flex_basis + flex_contribution
                            };
                            if constants.is_row {
                                let padding_border = (item.padding + item.border).main_axis_sum(constants.dir);
                                size = size
                                    .maybe_min(item.max_size.main(constants.dir))
                                    .max(item.resolved_minimum_main_size)
                                    .max(padding_border);
                            }
                            let size = size + item.margin.main_axis_sum(constants.dir);
                            if floor_by_largest_item {
                                largest_item_size = f32_max(largest_item_size, size);
                            }
                            size
                        })
                        .sum::<f32>();

                    let gap_sum = sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());
                    main_size = f32_max(main_size, f32_max(largest_item_size, item_main_size_sum + gap_sum))
                }

    main_size + main_content_box_inset
}

/// Measure a single flex item's intrinsic inner main size under `constraint` (`MinContent` or `MaxContent`)
/// for CSS Flexbox §9.9.1 row container intrinsic sizing.
fn measure_row_item_intrinsic_inner_size(
    tree: &mut impl LayoutFlexboxContainer,
    available_space: Size<AvailableSpace>,
    constants: &AlgoConstants,
    item: &FlexItem,
    constraint: AvailableSpace,
) -> f32 {
    let dir = constants.dir;
    let item_pb_main = (item.padding + item.border).main_axis_sum(dir);
    let style_preferred = item.size.main(dir);
    if item.is_scroll_container() {
        if constraint == AvailableSpace::MinContent
            && (item.is_scrollable_container() || item.min_size.main(dir).is_some())
            && item.flex_shrink > 0.0
        {
            return style_preferred.unwrap_or(0.0).max(item_pb_main);
        }
        return style_preferred.map_or(item.flex_basis, |pref| pref.max(item_pb_main));
    }
    if constraint == AvailableSpace::MaxContent {
        if let Some(pref) = style_preferred {
            return pref.max(item_pb_main);
        }
    }
    let cross_axis_parent_size = constants.node_inner_size.cross(dir);
    let child_min_cross = item.min_size.cross(dir);
    let child_max_cross = item.max_size.cross(dir);
    let cross_axis_available_space: AvailableSpace = available_space
        .cross(dir)
        .map_definite_value(|val| {
            (constants.divided_cross_space(cross_axis_parent_size.unwrap_or(val)) - item.margin.cross_axis_sum(dir))
                .max(0.0)
        })
        .maybe_clamp(child_min_cross, child_max_cross);
    let child_available_space = available_space.with_main(dir, constraint).with_cross(dir, cross_axis_available_space);
    let child_known_dimensions = {
        let mut ckd = item.size.with_main(dir, None);
        let transferred_min_size = transfer_through_ratio(item.min_size, item.aspect_ratio, item.ratio_inset);
        let transferred_max_size = transfer_through_ratio(item.max_size, item.aspect_ratio, item.ratio_inset);
        ckd.set_cross(
            dir,
            ckd.cross(dir).maybe_clamp(transferred_min_size.cross(dir), transferred_max_size.cross(dir)),
        );
        if item.align_self == AlignSelf::STRETCH && ckd.cross(dir).is_none() {
            ckd.set_cross(dir, cross_axis_available_space.into_option());
        }
        ckd
    };
    let measured_main_size = tree.measure_child_size(
        item.node,
        child_known_dimensions,
        constants.node_inner_size,
        child_available_space,
        SizingMode::ContentSize,
        dir.main_axis(),
        Line::FALSE,
    );
    let transferred_main_size = item
        .aspect_ratio
        .zip(child_known_dimensions.cross(dir))
        .map(|(ratio, cross)| if constants.is_row { cross * ratio } else { cross / ratio });
    let measured = measured_main_size.maybe_max(transferred_main_size).max(item_pb_main);
    if constraint == AvailableSpace::MinContent {
        measured.maybe_max(style_preferred)
    } else {
        measured
    }
}

/// Resolve the flexible lengths of the items within a flex line.
/// Sets the `main` component of each item's `target_size` and `outer_target_size`
///
/// # [9.7. Resolving Flexible Lengths](https://www.w3.org/TR/css-flexbox-1/#resolve-flexible-lengths)
#[inline]
fn resolve_flexible_lengths(line: &mut FlexLine, constants: &AlgoConstants) {
    let total_main_axis_gap = sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());

    // 1. Determine the used flex factor. Sum the outer hypothetical main sizes of all
    //    items on the line. If the sum is less than the flex container’s inner main size,
    //    use the flex grow factor for the rest of this algorithm; otherwise, use the
    //    flex shrink factor.

    let total_hypothetical_outer_main_size =
        line.items.iter().map(|child| child.hypothetical_outer_size.main(constants.dir)).sum::<f32>();
    let used_flex_factor: f32 = total_main_axis_gap + total_hypothetical_outer_main_size;
    let growing = used_flex_factor < constants.node_inner_size.main(constants.dir).unwrap_or(0.0);
    let shrinking = used_flex_factor > constants.node_inner_size.main(constants.dir).unwrap_or(0.0);
    let exactly_sized = !growing & !shrinking;

    // 2. Size inflexible items. Freeze, setting its target main size to its hypothetical main size
    //    - Any item that has a flex factor of zero
    //    - If using the flex grow factor: any item that has a flex base size
    //      greater than its hypothetical main size
    //    - If using the flex shrink factor: any item that has a flex base size
    //      smaller than its hypothetical main size

    for child in line.items.iter_mut() {
        let inner_target_size = child.hypothetical_inner_size.main(constants.dir);
        child.target_size.set_main(constants.dir, inner_target_size);

        if exactly_sized
            || (child.flex_grow == 0.0 && child.flex_shrink == 0.0)
            || (growing && child.flex_basis > child.hypothetical_inner_size.main(constants.dir))
            || (shrinking && child.flex_basis < child.hypothetical_inner_size.main(constants.dir))
        {
            child.frozen = true;
            let outer_target_size = inner_target_size + child.margin.main_axis_sum(constants.dir);
            child.outer_target_size.set_main(constants.dir, outer_target_size);
        }
    }

    if exactly_sized {
        return;
    }

    // 3. Calculate initial free space. Sum the outer sizes of all items on the line,
    //    and subtract this from the flex container’s inner main size. For frozen items,
    //    use their outer target main size; for other items, use their outer flex base size.

    let used_space: f32 = total_main_axis_gap
        + line
            .items
            .iter()
            .map(|child| {
                if child.frozen {
                    child.outer_target_size.main(constants.dir)
                } else {
                    child.flex_basis + child.margin.main_axis_sum(constants.dir)
                }
            })
            .sum::<f32>();

    let initial_free_space = constants.node_inner_size.main(constants.dir).maybe_sub(used_space).unwrap_or(0.0);

    // 4. Loop

    loop {
        // a. Check for flexible items. If all the flex items on the line are frozen,
        //    free space has been distributed; exit this loop.
        //    The space used by the items and the sums of the unfrozen items' flex factors
        //    (both needed for step b) are computed in the same pass.

        let mut all_frozen = true;
        let mut items_space: f32 = 0.0;
        let mut sum_flex_grow: f32 = 0.0;
        let mut sum_flex_shrink: f32 = 0.0;
        for child in line.items.iter() {
            if child.frozen {
                items_space += child.outer_target_size.main(constants.dir);
            } else {
                all_frozen = false;
                items_space += child.flex_basis + child.margin.main_axis_sum(constants.dir);
                sum_flex_grow += child.flex_grow;
                sum_flex_shrink += child.flex_shrink;
            }
        }
        if all_frozen {
            break;
        }

        // b. Calculate the remaining free space as for initial free space, above.
        //    If the sum of the unfrozen flex items’ flex factors is less than one,
        //    multiply the initial free space by this sum. If the magnitude of this
        //    value is less than the magnitude of the remaining free space, use this
        //    as the remaining free space.

        let used_space: f32 = total_main_axis_gap + items_space;

        let free_space = if growing && sum_flex_grow < 1.0 {
            (initial_free_space * sum_flex_grow - total_main_axis_gap)
                .maybe_min(constants.node_inner_size.main(constants.dir).maybe_sub(used_space))
        } else if shrinking && sum_flex_shrink < 1.0 {
            (initial_free_space * sum_flex_shrink - total_main_axis_gap)
                .maybe_max(constants.node_inner_size.main(constants.dir).maybe_sub(used_space))
        } else {
            (constants.node_inner_size.main(constants.dir).maybe_sub(used_space))
                .unwrap_or(used_flex_factor - used_space)
        };

        // c. Distribute free space proportional to the flex factors.
        //    - If the remaining free space is zero
        //        Do Nothing
        //    - If using the flex grow factor
        //        Find the ratio of the item’s flex grow factor to the sum of the
        //        flex grow factors of all unfrozen items on the line. Set the item’s
        //        target main size to its flex base size plus a fraction of the remaining
        //        free space proportional to the ratio.
        //    - If using the flex shrink factor
        //        For every unfrozen item on the line, multiply its flex shrink factor by
        //        its inner flex base size, and note this as its scaled flex shrink factor.
        //        Find the ratio of the item’s scaled flex shrink factor to the sum of the
        //        scaled flex shrink factors of all unfrozen items on the line. Set the item’s
        //        target main size to its flex base size minus a fraction of the absolute value
        //        of the remaining free space proportional to the ratio. Note this may result
        //        in a negative inner main size; it will be corrected in the next step.
        //    - Otherwise
        //        Do Nothing

        if free_space.is_normal() {
            if growing && sum_flex_grow > 0.0 {
                for child in line.items.iter_mut().filter(|child| !child.frozen) {
                    child
                        .target_size
                        .set_main(constants.dir, child.flex_basis + free_space * (child.flex_grow / sum_flex_grow));
                }
            } else if shrinking && sum_flex_shrink > 0.0 {
                let sum_scaled_shrink_factor: f32 = line
                    .items
                    .iter()
                    .filter(|child| !child.frozen)
                    .map(|child| child.inner_flex_basis * child.flex_shrink)
                    .sum();

                if sum_scaled_shrink_factor > 0.0 {
                    for child in line.items.iter_mut().filter(|child| !child.frozen) {
                        let scaled_shrink_factor = child.inner_flex_basis * child.flex_shrink;
                        child.target_size.set_main(
                            constants.dir,
                            child.flex_basis + free_space * (scaled_shrink_factor / sum_scaled_shrink_factor),
                        )
                    }
                }
            }
        }

        // d. Fix min/max violations. Clamp each non-frozen item’s target main size by its
        //    used min and max main sizes and floor its content-box size at zero. If the
        //    item’s target main size was made smaller by this, it’s a max violation.
        //    If the item’s target main size was made larger by this, it’s a min violation.

        let total_violation = line.items.iter_mut().filter(|child| !child.frozen).fold(0.0, |acc, child| -> f32 {
            let resolved_min_main: Option<f32> = child.resolved_minimum_main_size.into();
            let max_main = child.max_size.main(constants.dir);
            let clamped = child.target_size.main(constants.dir).maybe_clamp(resolved_min_main, max_main).max(0.0);
            child.violation = clamped - child.target_size.main(constants.dir);
            child.target_size.set_main(constants.dir, clamped);
            child.outer_target_size.set_main(
                constants.dir,
                child.target_size.main(constants.dir) + child.margin.main_axis_sum(constants.dir),
            );

            acc + child.violation
        });

        // e. Freeze over-flexed items. The total violation is the sum of the adjustments
        //    from the previous step ∑(clamped size - unclamped size). If the total violation is:
        //    - Zero
        //        Freeze all items.
        //    - Positive
        //        Freeze all the items with min violations.
        //    - Negative
        //        Freeze all the items with max violations.

        for child in line.items.iter_mut().filter(|child| !child.frozen) {
            if shrinking && child.violation > 0.0 {
                child.shrank_to_min = true;
            }
            match total_violation {
                v if v > 0.0 => child.frozen = child.violation > 0.0,
                v if v < 0.0 => child.frozen = child.violation < 0.0,
                _ => child.frozen = true,
            }
        }

        // f. Return to the start of this loop.
    }
}

/// Determine the hypothetical cross size of each item.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Determine the hypothetical cross size of each item**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-item)
///   by performing layout with the used main size and the available space, treating auto as fit-content.
#[inline]
fn determine_hypothetical_cross_size(
    tree: &mut impl LayoutFlexboxContainer,
    line: &mut FlexLine,
    constants: &AlgoConstants,
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
) {
    // If the flex container is single-line and has a definite cross size then that is the cross size of the
    // line, whatever the hypothetical cross sizes of the items are
    let line_cross_size_is_known = !constants.is_wrap && node_size.cross(constants.dir).is_some();

    for child in line.items.iter_mut() {
        let padding_border_sum = (child.padding + child.border).cross_axis_sum(constants.dir);

        // An item that will be stretched to a line whose cross size is already known is not measured: its
        // hypothetical cross size would be used neither for the line nor for the item
        // (see `calculate_cross_size` and `determine_used_cross_size`)
        if line_cross_size_is_known
            && child.is_stretched(constants.dir)
            && !child.participates_in_baseline_alignment(constants.dir)
        {
            continue;
        }

        // The available space passed to the child excludes the child's margins
        let child_available_main =
            (constants.container_size.main(constants.dir) - child.margin.main_axis_sum(constants.dir)).max(0.0).into();

        // Sizes transferred through the aspect ratio clamp the hypothetical cross size
        // https://github.com/w3c/csswg-drafts/issues/10997
        let transferred_min_cross = transfer_through_ratio(child.min_size, child.aspect_ratio, child.ratio_inset).cross(constants.dir);
        let transferred_max_cross = transfer_through_ratio(child.max_size, child.aspect_ratio, child.ratio_inset).cross(constants.dir);

        let cross_stretch_size = constants
            .node_inner_size
            .cross(constants.dir)
            .map(|val| constants.divided_cross_space(val))
            .maybe_sub(child.margin.cross_axis_sum(constants.dir))
            .maybe_max(0.0);

        let child_cross = child
            .size
            .cross(constants.dir)
            .or_else(|| {
                (constants.stretch_cross_during_measure
                    && child.size_style.cross(constants.dir).is_stretch()
                    && !child.margin_is_auto.cross_start(constants.dir)
                    && !child.margin_is_auto.cross_end(constants.dir))
                .then_some(cross_stretch_size)
                .flatten()
            })
            .maybe_clamp(transferred_min_cross, transferred_max_cross)
            .maybe_max(padding_border_sum)
            .map(|h| {
                if constants.is_row {
                    (h - tree.child_column_space_used(child.node)).max(0.0)
                } else {
                    h
                }
            });

        let child_available_cross = available_space
            .cross(constants.dir)
            .map_definite_value(|val| {
                (constants.divided_cross_space(val) - child.margin.cross_axis_sum(constants.dir)).max(0.0)
            })
            .maybe_clamp(transferred_min_cross, transferred_max_cross)
            .maybe_max(padding_border_sum);

        // A cross size that is a sizing keyword (min-content, max-content, fit-content,
        // fit-content(...)) determines the available space constraint the item is measured under.
        let child_available_cross = match resolve_sizing_keyword(
            child.size_style.cross(constants.dir),
            cross_stretch_size,
            constants.node_inner_size.cross(constants.dir),
            |val, basis| tree.calc(val, basis),
        ) {
            Some(SizingKeywordResolution::Measure(available)) => available,
            _ => child_available_cross,
        };

        // pyro: in a column container of indefinite width, a non-replaced item with a preferred
        // aspect ratio whose height comes from its content (no definite basis or height, no
        // growing) takes its own width, not one that height gives through the ratio (Chromium;
        // WPT css-sizing `aspect-ratio/flex-aspect-ratio-026`; `-013/014` keep theirs).
        let main_known = !(child.aspect_ratio.is_some()
            && !child.is_replaced
            && !constants.is_row
            && child.size.main(constants.dir).is_none()
            && !child.flex_basis_is_definite
            && child.flex_grow == 0.0
            && constants.node_inner_size.cross(constants.dir).is_none());
        let child_inner_cross = child_cross.unwrap_or_else(|| {
            tree.compute_child_layout(
                child.node,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: constants.dir.cross_axis().into(),
                    known_dimensions: Size {
                        width: if constants.is_row { child.target_size.width.into() } else { child_cross },
                        height: if constants.is_row {
                            child_cross
                        } else if main_known {
                            child.target_size.height.into()
                        } else {
                            None
                        },
                    },
                    known_dimensions_are_definite: item_known_dimension_definiteness(constants, child),
                    parent_size: constants.node_inner_size,
                    available_space: Size {
                        width: if constants.is_row { child_available_main } else { child_available_cross },
                        height: if constants.is_row { child_available_cross } else { child_available_main },
                    },
                    vertical_margins_are_collapsible: Line::FALSE,
                    extra_padding: Rect::ZERO,
                },
            )
            .size
            .get_abs(constants.dir.cross_axis())
            .maybe_clamp(transferred_min_cross, transferred_max_cross)
            .max(padding_border_sum)
        });
        let child_outer_cross = child_inner_cross + child.margin.cross_axis_sum(constants.dir);

        child.hypothetical_inner_size.set_cross(constants.dir, child_inner_cross);
        child.hypothetical_outer_size.set_cross(constants.dir, child_outer_cross);
    }
}

/// Calculate the base lines of the children.
///
/// pyro: for each item in baseline alignment, its baseline-sharing group (`FlexItem::baseline_group_is_far`)
/// and the distance from its margin edge on that group's side to its baseline (`FlexItem::baseline_distance`),
/// in both axes (css-align-3 §9, Blink `FlexLayoutAlgorithm::BaselineAscent`): in a row the cross axis is the
/// container's block axis and items whose block flow runs the other way (`vertical-lr` in `vertical-rl`) form
/// the other group; in a column it is the container's inline axis, where orthogonal items have baselines
/// (`Baselines::orthogonal_first`/`_last`, from `Baselines::transpose`) and parallel ones synthesize one.
#[inline]
fn calculate_children_base_lines(
    tree: &mut impl LayoutFlexboxContainer,
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
) {
    for line in flex_lines {
        // If a baseline-sharing group of a line has one or zero items then its baseline alignment is a no-op
        // (the item aligns to its group's side), so only items with another one in their group are measured
        let mut group_counts = [0usize; 2];
        for child in line.items.iter_mut() {
            child.baseline_distance = 0.0;
            if child.participates_in_any_baseline_alignment(constants.dir) {
                child.baseline_group_is_far = child.baseline_group_is_far(constants);
                group_counts[child.baseline_group_is_far as usize] += 1;
            }
        }
        if group_counts[0] <= 1 && group_counts[1] <= 1 {
            continue;
        }

        for child in line.items.iter_mut() {
            if !child.participates_in_any_baseline_alignment(constants.dir)
                || group_counts[child.baseline_group_is_far as usize] <= 1
            {
                continue;
            }

            let measured_size_and_baselines = tree.compute_child_layout(
                child.node,
                LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    known_dimensions: Size {
                        width: if constants.is_row {
                            child.target_size.width.into()
                        } else {
                            child.hypothetical_inner_size.width.into()
                        },
                        height: if constants.is_row {
                            child.hypothetical_inner_size.height.into()
                        } else {
                            child.target_size.height.into()
                        },
                    },
                    known_dimensions_are_definite: item_known_dimension_definiteness(constants, child),
                    parent_size: constants.node_inner_size,
                    // The available space passed to the child excludes the child's margins
                    available_space: Size {
                        width: if constants.is_row {
                            constants.container_size.width.into()
                        } else {
                            available_space.width.maybe_set(node_size.width)
                        },
                        height: if constants.is_row {
                            available_space.height.maybe_set(node_size.height)
                        } else {
                            constants.container_size.height.into()
                        },
                    }
                    .maybe_sub(child.margin.sum_axes())
                    .maybe_max(Size::ZERO),
                    vertical_margins_are_collapsible: Line::FALSE,
                    extra_padding: Rect::ZERO,
                },
            );

            let size = match constants.is_row {
                true => measured_size_and_baselines.size.height,
                false => measured_size_and_baselines.size.width,
            };
            let from_near = item_baseline_from_near(child, &measured_size_and_baselines.baselines, size, constants);
            let (margin_near, margin_far) = match constants.is_row {
                true => (child.margin.top, child.margin.bottom),
                false => (child.margin.left, child.margin.right),
            };
            child.baseline_distance = match child.baseline_group_is_far {
                true => margin_far + size - from_near,
                false => margin_near + from_near,
            };
        }
    }
}

/// pyro: an item's last baseline from its block-start edge for the container's baselines: a scroll container's
/// comes from its content as if unscrolled and is clamped to its border box, as its first baseline
/// (`child_first_baseline`; css-align-3, csswg-drafts#7660; WPT css-flexbox `flex-align-baseline-overflow-001`).
/// One without a last baseline stays `None`: the caller synthesizes it from the border box.
#[inline]
fn item_last_baseline(last_baseline: Option<f32>, height: f32, overflow_y: Overflow) -> Option<f32> {
    match overflow_y.is_scroll_container() {
        true => last_baseline.map(|baseline| baseline.min(height).max(0.0)),
        false => last_baseline,
    }
}

/// pyro: the distance from an item's near (left, top) border edge in the cross axis to the baseline it aligns on
/// (`calculate_children_base_lines`): its first or last baseline (per `align-self`), from the block-start of the
/// writing mode it is read in, or one synthesized; `size` is its cross size, `baselines` those of its layout
fn item_baseline_from_near(child: &FlexItem, baselines: &Baselines, size: f32, constants: &AlgoConstants) -> f32 {
    let is_last = child.align_self.keyword == AlignItemsKeyword::LastBaseline;
    // The item's baseline from the block-start of the writing mode it is read in (`None`:
    // synthesized), and where a synthesized one is, as a fraction of the cross size from the near edge
    let (baseline, synthesis) = if constants.is_row {
        // pyro: on a central baseline (vertical writing modes, text not sideways), an item's
        // central baseline, else its baseline, else one synthesized in its middle (Blink).
        let central = constants.block_baseline_synthesis == 0.5;
        let baseline = child.baseline_flow.and_then(|_| match is_last {
            false => child_first_baseline(
                if central { baselines.dominant_first.or(baselines.first) } else { baselines.first },
                size,
                child.overflow.y,
            ),
            // pyro: a box without a last baseline has one synthesized; a scroll container's is clamped
            // to its border box, one without a baseline at its bottom edge
            true => {
                let last = if central { baselines.dominant_last.or(baselines.last) } else { baselines.last };
                match child.overflow.y.is_scroll_container() {
                    true => Some(last.map_or(size, |last| last.min(size).max(0.0))),
                    false => last.map(|last| last.min(size)),
                }
            }
        });
        // (synthesized from the block-start of the item's writing mode, the container's for an
        // orthogonal item)
        let synthesis = match child.baseline_start_is_far(constants) {
            true => 1.0 - constants.block_baseline_synthesis,
            false => constants.block_baseline_synthesis,
        };
        (baseline, synthesis)
    } else {
        let baseline = child.baseline_flow.and_then(|_| {
            let raw = if is_last { baselines.orthogonal_last } else { baselines.orthogonal_first };
            match is_last && child.overflow.x.is_scroll_container() {
                true => Some(raw.map_or(size, |baseline| baseline.min(size).max(0.0))),
                false => child_first_baseline(raw, size, child.overflow.x).map(|baseline| baseline.min(size)),
            }
        });
        (baseline, constants.inline_baseline_synthesis)
    };
    // The baseline's distance from the item's near (left, top) border edge
    match baseline {
        Some(baseline) if child.baseline_start_is_far(constants) => size - baseline,
        Some(baseline) => baseline,
        None => size * synthesis,
    }
}

/// pyro: the largest `FlexItem::baseline_distance` of the items of `line` in each baseline-sharing group (`[near,
/// far]`), 0 for a group without items
#[inline]
fn baseline_group_max_distances(line: &FlexLine, constants: &AlgoConstants) -> [f32; 2] {
    let mut max_distances = [0.0f32; 2];
    for child in line.items.iter().filter(|child| child.participates_in_any_baseline_alignment(constants.dir)) {
        let max = &mut max_distances[child.baseline_group_is_far as usize];
        *max = max.max(child.baseline_distance);
    }
    max_distances
}

/// Calculate the cross size of each flex line.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Calculate the cross size of each flex line**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-line).
#[inline]
fn calculate_cross_size(flex_lines: &mut [FlexLine], node_size: Size<Option<f32>>, constants: &AlgoConstants) {
    // If the flex container is single-line and has a definite cross size,
    // the cross size of the flex line is the flex container’s inner cross size.
    if !constants.is_wrap && node_size.cross(constants.dir).is_some() {
        let cross_axis_padding_border = constants.content_box_inset.cross_axis_sum(constants.dir);
        let cross_min_size = constants.min_size.cross(constants.dir);
        let cross_max_size = constants.max_size.cross(constants.dir);
        flex_lines[0].cross_size = node_size
            .cross(constants.dir)
            .maybe_clamp(cross_min_size, cross_max_size)
            .maybe_sub(cross_axis_padding_border)
            .maybe_max(0.0)
            .unwrap_or(0.0);
    } else {
        // Otherwise, for each flex line:
        //
        //    1. Collect all the flex items whose inline-axis is parallel to the main-axis, whose
        //       align-self is baseline, and whose cross-axis margins are both non-auto. Find the
        //       largest of the distances between each item’s baseline and its hypothetical outer
        //       cross-start edge, and the largest of the distances between each item’s baseline
        //       and its hypothetical outer cross-end edge, and sum these two values.

        //    2. Among all the items not collected by the previous step, find the largest
        //       outer hypothetical cross size.

        //    3. The used cross-size of the flex line is the largest of the numbers found in the
        //       previous two steps and zero.
        for line in flex_lines.iter_mut() {
            // pyro: per baseline-sharing group (near and far side of the line), the largest distance from an
            // item's margin edge on that side to its baseline
            let max_distances = baseline_group_max_distances(line, constants);
            line.cross_size = line
                .items
                .iter()
                .map(|child| {
                    if child.participates_in_any_baseline_alignment(constants.dir) {
                        max_distances[child.baseline_group_is_far as usize] - child.baseline_distance
                            + child.hypothetical_outer_size.cross(constants.dir)
                    } else {
                        child.hypothetical_outer_size.cross(constants.dir)
                    }
                })
                .fold(0.0, |acc, x| acc.max(x));
        }

        // If the flex container is single-line, then clamp the line’s cross-size to be within the container’s computed min and max cross sizes.
        // Note that if CSS 2.1’s definition of min/max-width/height applied more generally, this behavior would fall out automatically.
        if !constants.is_wrap {
            let cross_axis_padding_border = constants.content_box_inset.cross_axis_sum(constants.dir);
            let cross_min_size = constants.min_size.cross(constants.dir);
            let cross_max_size = constants.max_size.cross(constants.dir);
            flex_lines[0].cross_size = flex_lines[0].cross_size.maybe_clamp(
                cross_min_size.maybe_sub(cross_axis_padding_border),
                cross_max_size.maybe_sub(cross_axis_padding_border),
            );
        }
    }
}

/// Handle 'align-content: stretch'.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Handle 'align-content: stretch'**](https://www.w3.org/TR/css-flexbox-1/#algo-line-stretch). If the flex container has a definite cross size, align-content is stretch,
///   and the sum of the flex lines' cross sizes is less than the flex container’s inner cross size,
///   increase the cross size of each flex line by equal amounts such that the sum of their cross sizes exactly equals the flex container’s inner cross size.
#[inline]
fn handle_align_content_stretch(flex_lines: &mut [FlexLine], node_size: Size<Option<f32>>, constants: &AlgoConstants) {
    if constants.align_content == AlignContent::STRETCH {
        let cross_axis_padding_border = constants.content_box_inset.cross_axis_sum(constants.dir);
        let cross_min_size = constants.min_size.cross(constants.dir);
        let cross_max_size = constants.max_size.cross(constants.dir);
        let container_min_inner_cross = node_size
            .cross(constants.dir)
            .or(cross_min_size)
            .maybe_clamp(cross_min_size, cross_max_size)
            .maybe_sub(cross_axis_padding_border)
            .maybe_max(0.0)
            .unwrap_or(0.0);

        let total_cross_axis_gap = sum_axis_gaps(constants.gap.cross(constants.dir), flex_lines.len());
        let lines_total_cross: f32 = flex_lines.iter().map(|line| line.cross_size).sum::<f32>() + total_cross_axis_gap;

        if lines_total_cross < container_min_inner_cross {
            let remaining = container_min_inner_cross - lines_total_cross;
            let addition = remaining / flex_lines.len() as f32;
            flex_lines.iter_mut().for_each(|line| line.cross_size += addition);
        }
    }
}

/// Determine the used cross size of each flex item.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Determine the used cross size of each flex item**](https://www.w3.org/TR/css-flexbox-1/#algo-stretch). If a flex item has align-self: stretch, its computed cross size property is auto,
///   and neither of its cross-axis margins are auto, the used outer cross size is the used cross size of its flex line, clamped according to the item’s used min and max cross sizes.
///   Otherwise, the used cross size is the item’s hypothetical cross size.
///
///   If the flex item has align-self: stretch, redo layout for its contents, treating this used size as its definite cross size so that percentage-sized children can be resolved.
///
///   **Note that this step does not affect the main size of the flex item, even if it has an intrinsic aspect ratio**.
#[inline]
fn determine_used_cross_size(
    tree: &mut impl LayoutFlexboxContainer,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
) {
    for line in flex_lines {
        let line_cross_size = line.cross_size;

        for child in line.items.iter_mut() {
            // A cross size of `stretch` stretches to the flex line like align-self: stretch
            // (but regardless of the alignment style)
            let stretch = (line_cross_size - child.margin.cross_axis_sum(constants.dir))
                .max((child.padding + child.border).cross_axis_sum(constants.dir));
            child.target_size.set_cross(
                constants.dir,
                if child.is_stretched(constants.dir) {
                    // `child.max_size.cross` was resolved against `constants.node_inner_size`
                    // without aspect-ratio transfer (and updated if a sizing keyword was resolved).
                    let max_cross = child.max_size.cross(constants.dir);

                    // pyro: the stretched size never falls below the item's padding and border, so an
                    // item overflowing its line aligns by the size it lays out at (WPT css-flexbox
                    // `flexbox-align-self-vert-rtl-004`)
                    (line_cross_size - child.margin.cross_axis_sum(constants.dir))
                        .max(0.0)
                        .maybe_clamp(child.min_size.cross(constants.dir), max_cross)
                        .max((child.padding + child.border).cross_axis_sum(constants.dir))
                } else if !constants.is_row
                    && constants.is_wrap
                    && child.size_style.cross(constants.dir).is_auto()
                    && line_cross_size
                        > child.hypothetical_inner_size.cross(constants.dir) + child.margin.cross_axis_sum(constants.dir)
                {
                    // pyro: an item of a wrapping column that is not stretched shrinks to fit the cross size
                    // of its line once that is known (wider than the container when another item made it so),
                    // its main size staying as it was (Blink; WPT css-flexbox `align-self-016`)
                    let available = (line_cross_size - child.margin.cross_axis_sum(constants.dir)).max(0.0);
                    let known = Size { width: None, height: Some(child.target_size.height) };
                    let mut measure = |space: AvailableSpace| {
                        tree.measure_child_size(
                            child.node,
                            known,
                            constants.node_inner_size,
                            Size { width: space, height: AvailableSpace::MaxContent },
                            SizingMode::ContentSize,
                            AbsoluteAxis::Horizontal,
                            Line::FALSE,
                        )
                    };
                    let (min_content, max_content) = (measure(AvailableSpace::MinContent), measure(AvailableSpace::MaxContent));
                    let fit = max_content.min(available).max(min_content);
                    fit.maybe_clamp(child.min_size.width, child.max_size.width)
                        .max(child.hypothetical_inner_size.cross(constants.dir))
                } else {
                    let hypothetical = child.hypothetical_inner_size.cross(constants.dir);
                    if child.min_size_keyword.cross(constants.dir).is_stretch() {
                        hypothetical.max(stretch)
                    } else if child.max_size_keyword.cross(constants.dir).is_stretch() {
                        // pyro: `max-*: stretch` clamped the hypothetical cross size against the container
                        // (`determine_flex_base_size`); against the line, a definite preferred size is clamped
                        // anew, so a line a sibling of a wrapping container made larger lets the item grow
                        // back to it (Blink; WPT css-sizing stretch/stretch-max-{block,inline}-size-001)
                        child
                            .size
                            .cross(constants.dir)
                            .unwrap_or(hypothetical)
                            .min(stretch)
                            .maybe_max(child.min_size.cross(constants.dir))
                    } else {
                        hypothetical
                    }
                },
            );

            child.outer_target_size.set_cross(
                constants.dir,
                child.target_size.cross(constants.dir) + child.margin.cross_axis_sum(constants.dir),
            );
        }
    }
}

/// Distribute any remaining free space.
///
/// # [9.5. Main-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#main-alignment)
///
/// - [**Distribute any remaining free space**](https://www.w3.org/TR/css-flexbox-1/#algo-main-align). For each flex line:
///
///   1. If the remaining free space is positive and at least one main-axis margin on this line is `auto`, distribute the free space equally among these margins.
///      Otherwise, set all `auto` margins to zero.
///
///   2. Align the items along the main-axis per `justify-content`.
#[inline]
fn distribute_remaining_free_space(flex_lines: &mut [FlexLine], constants: &AlgoConstants) {
    for line in flex_lines {
        let total_main_axis_gap = sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());
        let used_space: f32 = total_main_axis_gap
            + line.items.iter().map(|child| child.outer_target_size.main(constants.dir)).sum::<f32>();
        let mut free_space = constants.inner_container_size.main(constants.dir) - used_space;
        let mut num_auto_margins = 0;

        for child in line.items.iter_mut() {
            if child.margin_is_auto.main_start(constants.dir) {
                num_auto_margins += 1;
            }
            if child.margin_is_auto.main_end(constants.dir) {
                num_auto_margins += 1;
            }
        }

        if free_space > 0.0 && num_auto_margins > 0 {
            let margin = free_space / num_auto_margins as f32;

            for child in line.items.iter_mut() {
                if child.margin_is_auto.main_start(constants.dir) {
                    if constants.is_row {
                        child.margin.left = margin;
                    } else {
                        child.margin.top = margin;
                    }
                }
                if child.margin_is_auto.main_end(constants.dir) {
                    if constants.is_row {
                        child.margin.right = margin;
                    } else {
                        child.margin.bottom = margin;
                    }
                }
            }

            // The auto margins have absorbed all of the free space, leaving none for `justify-content`
            free_space = 0.0;
        }

        let num_items = line.items.len();
        let layout_reverse = constants.dir.is_reverse();
        let gap = constants.gap.main(constants.dir);
        // pyro: an overflowing `space-between` falls back to plain `flex-start`, not `safe flex-start`
        // (Blink; csswg-drafts#11937, WPT css-flexbox `justify-content_space-between-003.tentative`)
        let justify_content_mode = match constants.justify_content {
            crate::style::AlignContent { keyword: AlignContentKeyword::SpaceBetween, safety: crate::style::AlignmentSafety::Default }
                if free_space < 0.0 =>
            {
                AlignContentKeyword::FlexStart
            }
            justify_content => apply_alignment_fallback(free_space, num_items, justify_content),
        };

        let justify_item = |(i, child): (usize, &mut FlexItem)| {
            child.offset_main =
                compute_alignment_offset(free_space, num_items, gap, justify_content_mode, layout_reverse, i == 0);
        };

        if layout_reverse {
            line.items.iter_mut().rev().enumerate().for_each(justify_item);
        } else {
            line.items.iter_mut().enumerate().for_each(justify_item);
        }
    }
}

/// Resolve cross-axis `auto` margins.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Resolve cross-axis `auto` margins**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-margins).
///   If a flex item has auto cross-axis margins:
///
///   - If its outer cross size (treating those auto margins as zero) is less than the cross size of its flex line,
///     distribute the difference in those sizes equally to the auto margins.
///
///   - Otherwise, if the block-start or inline-start margin (whichever is in the cross axis) is auto, set it to zero.
///     Set the opposite margin so that the outer cross size of the item equals the cross size of its flex line.
#[inline]
fn resolve_cross_axis_auto_margins(flex_lines: &mut [FlexLine], constants: &AlgoConstants) {
    for line in flex_lines {
        let line_cross_size = line.cross_size;
        let max_baseline_distances = baseline_group_max_distances(line, constants);

        for child in line.items.iter_mut() {
            let free_space = line_cross_size - child.outer_target_size.cross(constants.dir);

            if child.margin_is_auto.cross_start(constants.dir) && child.margin_is_auto.cross_end(constants.dir) {
                if constants.is_row {
                    child.margin.top = free_space / 2.0;
                    child.margin.bottom = free_space / 2.0;
                } else {
                    child.margin.left = free_space / 2.0;
                    child.margin.right = free_space / 2.0;
                }
            } else if child.margin_is_auto.cross_start(constants.dir) {
                if constants.is_row {
                    child.margin.top = free_space;
                } else {
                    child.margin.left = free_space;
                }
            } else if child.margin_is_auto.cross_end(constants.dir) {
                if constants.is_row {
                    child.margin.bottom = free_space;
                } else {
                    child.margin.right = free_space;
                }
            } else {
                // 14. Align all flex items along the cross-axis.
                child.offset_cross =
                    align_flex_items_along_cross_axis(child, free_space, max_baseline_distances, constants);
            }
        }
    }
}

/// Align all flex items along the cross-axis.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Align all flex items along the cross-axis**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-align) per `align-self`,
///   if neither of the item's cross-axis margins are `auto`.
#[inline]
fn align_flex_items_along_cross_axis(
    child: &FlexItem,
    free_space: f32,
    max_baseline_distances: [f32; 2],
    constants: &AlgoConstants,
) -> f32 {
    let cross_axis_should_reverse = constants.is_column && matches!(constants.layout_direction, Direction::Rtl);

    // If align-self uses a "safe" overflow-position keyword and the item would overflow its
    // line cross size, fall back to logical Start to avoid data loss. See CSS Box Alignment 3
    // §4.3 <https://www.w3.org/TR/css-align-3/#overflow-values>. Otherwise, drop the safety
    // field so the match below operates on a bare keyword and stays exhaustive.
    let align_keyword = if child.align_self.is_safe() && free_space < 0.0 {
        AlignItemsKeyword::Start
    } else {
        child.align_self.keyword
    };

    match align_keyword {
        AlignItemsKeyword::Start => {
            if cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        AlignItemsKeyword::FlexStart | AlignItemsKeyword::FlowStart => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        AlignItemsKeyword::End => {
            if cross_axis_should_reverse {
                0.0
            } else {
                free_space
            }
        }
        AlignItemsKeyword::FlexEnd | AlignItemsKeyword::FlowEnd => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                0.0
            } else {
                free_space
            }
        }
        AlignItemsKeyword::Center => free_space / 2.0,
        // pyro: the item's baseline on its baseline-sharing group's, which aligns to the near or far side of the
        // line (`calculate_children_base_lines`; css-align-3 §9.3, Blink `FlexLayoutAlgorithm`): rows and columns,
        // first and last baselines, `wrap-reverse` and `rtl` alike
        AlignItemsKeyword::Baseline | AlignItemsKeyword::LastBaseline => {
            let delta = max_baseline_distances[child.baseline_group_is_far as usize] - child.baseline_distance;
            if child.baseline_group_is_far {
                free_space - delta
            } else {
                delta
            }
        }
        AlignItemsKeyword::Stretch => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        // Normal is resolved to Stretch, and SelfStart/SelfEnd are resolved to Start/End
        // against the item's own direction when flex items are generated.
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => unreachable!(),
    }
}

/// Determine the flex container’s used cross size.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Determine the flex container’s used cross size**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-container):
///
///     - If the cross size property is a definite size, use that, clamped by the used min and max cross sizes of the flex container.
///
///     - Otherwise, use the sum of the flex lines' cross sizes, clamped by the used min and max cross sizes of the flex container.
#[inline]
#[must_use]
fn determine_container_cross_size(
    flex_lines: &[FlexLine],
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    constants: &mut AlgoConstants,
) -> f32 {
    let total_cross_axis_gap = sum_axis_gaps(constants.gap.cross(constants.dir), flex_lines.len());
    let total_line_cross_size: f32 = flex_lines.iter().map(|line| line.cross_size).sum::<f32>();

    let padding_border_sum = constants.content_box_inset.cross_axis_sum(constants.dir);
    let cross_scrollbar_gutter = constants.scrollbar_gutter.cross(constants.dir);
    let min_cross_size = constants.min_size.cross(constants.dir);
    let max_cross_size = constants.max_size.cross(constants.dir);
    // pyro: a wrapping column without a width of its own in definite space (a float's shrink-to-fit
    // width) fits its lines into that space, as wide as its widest line at least (Blink; WPT
    // css-flexbox `multiline-shrink-to-fit`)
    let content_cross_size = total_line_cross_size + total_cross_axis_gap + padding_border_sum;
    let content_cross_size = match available_space.cross(constants.dir) {
        AvailableSpace::Definite(available) if !constants.is_row && flex_lines.len() > 1 => {
            let widest = flex_lines.iter().map(|line| line.cross_size).fold(0.0, f32::max) + padding_border_sum;
            content_cross_size.min(available.max(widest))
        }
        _ => content_cross_size,
    };
    let outer_container_size = node_size
        .cross(constants.dir)
        .unwrap_or(content_cross_size)
        .maybe_clamp(min_cross_size, max_cross_size)
        .max(padding_border_sum - cross_scrollbar_gutter);
    let inner_container_size = f32_max(outer_container_size - padding_border_sum, 0.0);

    constants.container_size.set_cross(constants.dir, outer_container_size);
    constants.inner_container_size.set_cross(constants.dir, inner_container_size);

    total_line_cross_size
}

/// Align all flex lines per `align-content`.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Align all flex lines**](https://www.w3.org/TR/css-flexbox-1/#algo-line-align) per `align-content`.
#[inline]
fn align_flex_lines_per_align_content(flex_lines: &mut [FlexLine], constants: &AlgoConstants, total_cross_size: f32) {
    let num_lines = flex_lines.len();
    let gap = constants.gap.cross(constants.dir);
    let total_cross_axis_gap = sum_axis_gaps(gap, num_lines);
    let free_space = constants.inner_container_size.cross(constants.dir) - total_cross_size - total_cross_axis_gap;

    let align_content_mode = apply_alignment_fallback(free_space, num_lines, constants.align_content);

    let align_line = |(i, line): (usize, &mut FlexLine)| {
        line.offset_cross =
            compute_alignment_offset(free_space, num_lines, gap, align_content_mode, constants.is_wrap_reverse, i == 0);
    };

    if constants.is_wrap_reverse {
        flex_lines.iter_mut().rev().enumerate().for_each(align_line);
    } else {
        flex_lines.iter_mut().enumerate().for_each(align_line);
    }
}

/// Calculates the layout for a flex-item
#[allow(clippy::too_many_arguments)]
fn calculate_flex_item(
    tree: &mut impl LayoutFlexboxContainer,
    item: &mut FlexItem,
    total_offset_main: &mut f32,
    total_offset_cross: f32,
    line_offset_cross: f32,
    max_cross_end: &mut f32,
    min_cross_start: &mut f32,
    max_bottom: &mut f32,
    line_pushed: &mut bool,
    #[cfg(feature = "content_size")] total_overflow_rect: &mut Rect<f32>,
    #[cfg(feature = "content_size")] overflow_container: &ScrollableOverflowContainer,
    constants: &AlgoConstants,
) {
    let container_size = constants.container_size;
    let node_inner_size = constants.node_inner_size;
    let direction = constants.dir;
    let layout_direction = constants.layout_direction;
    let item_known_dimension_definiteness = item_known_dimension_definiteness(constants, item);
    let used_space = if direction.is_row() { tree.child_column_space_used(item.node) } else { 0.0 };
    let col_expansion = if !direction.is_row()
        && !constants.has_definite_main_size
        && item.flex_basis_is_definite
        && item.size_style.height.is_auto()
        && !item.shrank_to_min
    {
        tree.child_column_expansion(item.node)
    } else {
        0.0
    };
    let mut known_dims = item.target_size;
    if used_space > 0.0 {
        known_dims.height += used_space;
    }
    if col_expansion > 0.0 {
        known_dims.height += col_expansion;
    }
    let mut par_shift_x = 0.0f32;
    if !constants.parallel_exclusions.is_empty() && direction == FlexDirection::Column && !constants.is_wrap {
        if let Some((first_end, frag_h)) = constants.parallel_fragmentainer.filter(|&(_, h)| h > 0.0) {
            let item_y = *total_offset_main + item.offset_main + item.margin.top;
            if item_y >= first_end - 0.01 {
                let idx = crate::util::sys::floor(((item_y - first_end) / frag_h + 1e-4).max(0.0));
                let band_start = first_end + idx * frag_h;
                let band_end = band_start + frag_h;
                let mut par_right_inset = 0.0f32;
                for &(ex_left, ex_right, ex_top, ex_bot, clear_full) in &constants.parallel_exclusions {
                    if !clear_full && ex_bot > band_start + 0.01 && ex_top < band_end - 0.01 {
                        if ex_left <= 0.01 {
                            par_shift_x = par_shift_x.max(ex_right);
                        }
                        if ex_right >= container_size.width - 0.01 {
                            par_right_inset = par_right_inset.max(container_size.width - ex_left);
                        }
                    }
                }
                if (par_shift_x > 0.0 || par_right_inset > 0.0)
                    && item.size_style.width.is_auto()
                    && item.size.width.is_none()
                {
                    let avail = (container_size.width
                        - constants.content_box_inset.horizontal_axis_sum()
                        - item.margin.horizontal_axis_sum()
                        - par_shift_x
                        - par_right_inset)
                        .max(0.0);
                    known_dims.width = known_dims.width.min(avail);
                }
            }
        }
    }
    let mut layout_output = tree.compute_child_layout(
        item.node,
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: known_dims.map(|s| s.into()),
            known_dimensions_are_definite: item_known_dimension_definiteness,
            parent_size: node_inner_size,
            // The available space passed to the child excludes the child's margins
            available_space: (container_size - item.margin.sum_axes()).map(|s| s.max(0.0).into()),
            vertical_margins_are_collapsible: Line::FALSE,
            extra_padding: Rect::ZERO,
        },
    );
    let LayoutOutput {
        size,
        #[cfg(feature = "content_size")]
        scrollable_overflow_rect,
        ..
    } = layout_output;

    let is_rtl_row = direction.is_row() && layout_direction.is_rtl();
    let is_rtl_column = direction.is_column() && layout_direction.is_rtl();
    if direction == FlexDirection::Column {
        if let Some(floor) = tree.child_min_top(item.node) {
            let min_total = floor - item.offset_main - item.margin.top;
            if min_total > *total_offset_main {
                *total_offset_main = min_total;
            }
        }
    }
    let main_relative_inset = item.relative_inset.main(direction);
    let cross_relative_inset = item.relative_inset.cross(direction);
    let effective_line_offset_cross = if is_rtl_column { 0.0 } else { line_offset_cross };

    let offset_main = if is_rtl_row {
        *total_offset_main - item.offset_main - item.margin.main_end(direction) - main_relative_inset - size.width
    } else {
        *total_offset_main + item.offset_main + item.margin.main_start(direction) + main_relative_inset
    };

    let base_cross = total_offset_cross
        + item.offset_cross
        + effective_line_offset_cross
        + item.margin.cross_start(direction);
    let pushed_cross = if direction.is_row() {
        match tree.child_min_top(item.node).filter(|&floor| floor > base_cross) {
            Some(floor) => {
                *line_pushed = true;
                floor
            }
            None => base_cross,
        }
    } else {
        base_cross
    };
    let offset_cross = pushed_cross + cross_relative_inset + par_shift_x;

    let inner_baseline =
        child_first_baseline(layout_output.baselines.first, size.height, item.overflow.y).unwrap_or(size.height);
    // pyro: its last baseline, synthesized at its block-end edge without one
    let inner_last_baseline =
        item_last_baseline(layout_output.baselines.last, size.height, item.overflow.y).unwrap_or(size.height);
    if direction.is_row() {
        let baseline_offset_cross = pushed_cross;
        let item_cross_end = pushed_cross + size.height + item.margin.cross_end(direction);
        *min_cross_start = (*min_cross_start).min(pushed_cross - item.margin.cross_start(direction));
        *max_cross_end = (*max_cross_end).max(item_cross_end);
        *max_bottom = (*max_bottom).max(item_cross_end);
        item.baseline = baseline_offset_cross + inner_baseline;
        item.dominant_baseline = (constants.block_baseline_synthesis == 0.5).then(|| {
            let baselines = &layout_output.baselines;
            baseline_offset_cross
                + child_first_baseline(baselines.dominant_first.or(baselines.first), size.height, item.overflow.y)
                    .unwrap_or(size.height * 0.5)
        });
        item.last_baseline = baseline_offset_cross + inner_last_baseline;
        item.dominant_last_baseline = (constants.block_baseline_synthesis == 0.5).then(|| {
            let baselines = &layout_output.baselines;
            baseline_offset_cross
                + item_last_baseline(baselines.dominant_last.or(baselines.last), size.height, item.overflow.y)
                    .unwrap_or(size.height * 0.5)
        });
        // pyro: the baseline the item aligned on, where its group's shared baseline is
        item.aligned_baseline = item.participates_in_any_baseline_alignment(direction).then(|| {
            baseline_offset_cross + item_baseline_from_near(item, &layout_output.baselines, size.height, constants)
        });
    } else {
        let baseline_offset_main = *total_offset_main + item.offset_main + item.margin.main_start(direction);
        if direction == FlexDirection::Column {
            *max_bottom = (*max_bottom).max(baseline_offset_main + size.height + item.margin.main_end(direction));
        }
        item.baseline = baseline_offset_main + inner_baseline;
        item.last_baseline = baseline_offset_main + inner_last_baseline;
        // pyro: a column container in a vertical writing mode exports the central baseline of its main-start
        // (main-end) item too, offset by that item's main-axis position as the alphabetic ones are (WPT
        // css-flexbox `flex-align-baseline-flex-002`: nested `flex-direction: column` in `vertical-rl`)
        item.dominant_baseline = (constants.block_baseline_synthesis == 0.5).then(|| {
            let baselines = &layout_output.baselines;
            baseline_offset_main
                + child_first_baseline(baselines.dominant_first.or(baselines.first), size.height, item.overflow.y)
                    .unwrap_or(size.height * 0.5)
        });
        item.dominant_last_baseline = (constants.block_baseline_synthesis == 0.5).then(|| {
            let baselines = &layout_output.baselines;
            baseline_offset_main
                + item_last_baseline(baselines.dominant_last.or(baselines.last), size.height, item.overflow.y)
                    .unwrap_or(size.height * 0.5)
        });
        item.aligned_baseline = None;
    }

    let location = if direction.is_row() {
        Point { x: offset_main, y: offset_cross }
    } else {
        Point { x: offset_cross, y: offset_main }
    };
    let scrollbar_size = Size {
        width: item.scrollbar_size.width,
        height: item.scrollbar_size.height,
    };

    tree.set_unrounded_layout(
        item.node,
        &Layout {
            order: item.order,
            size,
            #[cfg(feature = "content_size")]
            scrollable_overflow_rect,
            scrollbar_size,
            location,
            padding: item.padding,
            border: item.border,
            margin: item.margin,
        },
    );

    // Keep out-of-flow candidates from the item's subtree, translating anchors from
    // item-relative to container-relative coordinates
    item.oof_candidates = layout_output.oof_candidates.take();
    if !item.oof_candidates.is_empty() {
        item.oof_candidates.translate(location);
    }

    if is_rtl_row {
        *total_offset_main -= item.offset_main + item.margin.main_axis_sum(direction) + size.main(direction);
    } else {
        *total_offset_main += item.offset_main + item.margin.main_axis_sum(direction) + size.main(direction);
    }

    #[cfg(feature = "content_size")]
    {
        let contribution_location =
            Point { x: location.x - constants.padding_box_inset.left, y: location.y - constants.padding_box_inset.top };
        let contribution = compute_scrollable_overflow_contribution(
            contribution_location,
            size,
            scrollable_overflow_rect.rect(),
            item.border,
            item.overflow,
            item.contain,
            overflow_container,
            item.margin,
        );
        *total_overflow_rect = total_overflow_rect.union(contribution);
    }
}

/// Calculates the layout line
#[allow(clippy::too_many_arguments)]
fn calculate_layout_line(
    tree: &mut impl LayoutFlexboxContainer,
    line: &mut FlexLine,
    total_offset_cross: &mut f32,
    max_bottom: &mut f32,
    #[cfg(feature = "content_size")] overflow_rect: &mut Rect<f32>,
    #[cfg(feature = "content_size")] overflow_container: &ScrollableOverflowContainer,
    constants: &AlgoConstants,
) {
    let container_size = constants.container_size;
    let padding_border = constants.content_box_inset;
    let direction = constants.dir;
    let layout_direction = constants.layout_direction;
    let mut total_offset_main = if layout_direction.is_rtl() && direction.is_row() {
        container_size.width - padding_border.main_end(direction)
    } else {
        padding_border.main_start(direction)
    };
    let saved_offset_main = total_offset_main;
    let line_offset_cross = line.offset_cross;
    let mut max_cross_end = *total_offset_cross + line_offset_cross + line.cross_size;
    let mut min_cross_start = f32::INFINITY;
    let mut line_pushed = false;

    let is_rtl_column = layout_direction.is_rtl() && direction.is_column();
    if is_rtl_column {
        *total_offset_cross -= line_offset_cross + line.cross_size;
    }

    if direction.is_reverse() {
        for item in line.items.iter_mut().rev() {
            calculate_flex_item(
                tree,
                item,
                &mut total_offset_main,
                *total_offset_cross,
                line_offset_cross,
                &mut max_cross_end,
                &mut min_cross_start,
                max_bottom,
                &mut line_pushed,
                #[cfg(feature = "content_size")]
                overflow_rect,
                #[cfg(feature = "content_size")]
                overflow_container,
                constants,
            );
        }
    } else {
        for item in line.items.iter_mut() {
            calculate_flex_item(
                tree,
                item,
                &mut total_offset_main,
                *total_offset_cross,
                line_offset_cross,
                &mut max_cross_end,
                &mut min_cross_start,
                max_bottom,
                &mut line_pushed,
                #[cfg(feature = "content_size")]
                overflow_rect,
                #[cfg(feature = "content_size")]
                overflow_container,
                constants,
            );
        }
    }

    if !is_rtl_column {
        if direction.is_row() && !constants.is_wrap_reverse {
            let expanded_end = max_cross_end;
            let orig_end = *total_offset_cross + line_offset_cross + line.cross_size;
            let line_start = min_cross_start.max(*total_offset_cross + line_offset_cross);
            if line_pushed && expanded_end > line_start + line.cross_size + 1e-4 && expanded_end > orig_end + 1e-4 {
                let new_line_cross = expanded_end - line_start;
                let mut restretched = false;
                for item in line.items.iter_mut() {
                    if item.align_self.keyword == AlignItemsKeyword::Stretch
                        && item.size_style.cross(direction).is_auto()
                        && !item.margin_is_auto.cross_start(direction)
                        && !item.margin_is_auto.cross_end(direction)
                    {
                        let target_h = (new_line_cross - item.margin.cross_axis_sum(direction)).max(0.0);
                        if item.target_size.height < target_h - 1e-4 {
                            item.target_size.height = target_h;
                            restretched = true;
                        }
                    }
                }
                if restretched {
                    let mut main_cursor = saved_offset_main;
                    let mut dummy_ce = max_cross_end;
                    let mut dummy_cs = min_cross_start;
                    let mut dummy_lp = false;
                    if direction.is_reverse() {
                        for item in line.items.iter_mut().rev() {
                            calculate_flex_item(
                                tree,
                                item,
                                &mut main_cursor,
                                *total_offset_cross,
                                line_offset_cross,
                                &mut dummy_ce,
                                &mut dummy_cs,
                                max_bottom,
                                &mut dummy_lp,
                                #[cfg(feature = "content_size")]
                                overflow_rect,
                                #[cfg(feature = "content_size")]
                                overflow_container,
                                constants,
                            );
                        }
                    } else {
                        for item in line.items.iter_mut() {
                            calculate_flex_item(
                                tree,
                                item,
                                &mut main_cursor,
                                *total_offset_cross,
                                line_offset_cross,
                                &mut dummy_ce,
                                &mut dummy_cs,
                                max_bottom,
                                &mut dummy_lp,
                                #[cfg(feature = "content_size")]
                                overflow_rect,
                                #[cfg(feature = "content_size")]
                                overflow_container,
                                constants,
                            );
                        }
                    }
                }
            }
            *total_offset_cross = max_cross_end;
        } else {
            *total_offset_cross += line_offset_cross + line.cross_size;
        }
    }
}

/// Do a final layout pass and collect the resulting layouts.
#[inline]
fn final_layout_pass(
    tree: &mut impl LayoutFlexboxContainer,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
) -> (Rect<f32>, f32) {
    #[cfg(feature = "content_size")]
    let overflow_container = ScrollableOverflowContainer {
        parent_is_scroll_container: constants.is_scroll_container,
        parent_size: constants.container_size
            - constants.border.sum_axes()
            - Size { width: constants.scrollbar_gutter.x, height: constants.scrollbar_gutter.y },
        reversed: constants.scroll_origin_reversed(),
        padding: constants.padding,
    };
    let mut total_offset_cross = if constants.is_column && constants.layout_direction.is_rtl() {
        constants.container_size.width - constants.content_box_inset.cross_end(constants.dir)
    } else {
        constants.content_box_inset.cross_start(constants.dir)
    };

    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let mut overflow_rect = Rect::ZERO;
    let mut max_bottom = 0.0f32;

    if constants.is_wrap_reverse {
        for line in flex_lines.iter_mut().rev() {
            calculate_layout_line(
                tree,
                line,
                &mut total_offset_cross,
                &mut max_bottom,
                #[cfg(feature = "content_size")]
                &mut overflow_rect,
                #[cfg(feature = "content_size")]
                &overflow_container,
                constants,
            );
        }
    } else {
        for line in flex_lines.iter_mut() {
            calculate_layout_line(
                tree,
                line,
                &mut total_offset_cross,
                &mut max_bottom,
                #[cfg(feature = "content_size")]
                &mut overflow_rect,
                #[cfg(feature = "content_size")]
                &overflow_container,
                constants,
            );
        }
    }

    #[cfg(feature = "content_size")]
    if constants.layout_direction.is_rtl() {
        let client_width =
            (constants.container_size.width - constants.border.horizontal_axis_sum() - constants.scrollbar_gutter.x)
                .max(0.0);
        overflow_rect = overflow_rect.union(Rect { right: client_width, ..Rect::ZERO });
    }

    #[cfg(feature = "content_size")]
    if constants.is_scroll_container {
        let client_width =
            (constants.container_size.width - constants.border.horizontal_axis_sum() - constants.scrollbar_gutter.x)
                .max(0.0);
        overflow_rect = overflow_rect.union(Rect {
            left: if constants.layout_direction.is_rtl() { (client_width - constants.padding.left).min(0.0) } else { 0.0 },
            right: if constants.layout_direction.is_rtl() { client_width } else { constants.padding.right },
            top: 0.0,
            bottom: constants.padding.bottom,
        });
    }
    (overflow_rect, max_bottom)
}

/// Collect out-of-flow candidates in document order: direct out-of-flow children (computing their
/// static positions per the flexbox alignment rules) interleaved with the candidates bubbled out
/// of each in-flow item's subtree. Final sizing and positioning happens in the shared
/// out-of-flow positioning pass at the containing block.
#[inline]
fn collect_oof_candidates(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    constants: &AlgoConstants,
    flex_lines: &mut [FlexLine],
    candidates: &mut OofCandidates,
    has_oof_children: bool,
) {
    if !has_oof_children {
        for line in flex_lines.iter_mut() {
            for item in line.items.iter_mut() {
                if !item.oof_candidates.is_empty() {
                    candidates.append(&mut item.oof_candidates);
                }
            }
        }
        return;
    }

    // Lines are contiguous slices of the items in document order (reversal is applied to
    // positions, not storage), so walking the lines yields items sorted by `order`
    let mut items = flex_lines
        .iter_mut()
        .flat_map(|line| line.items.iter_mut())
        .filter(|item| !item.oof_candidates.is_empty())
        .peekable();

    let dir = constants.dir;
    let container_size = constants.container_size;
    let content_box_inset = constants.content_box_inset;

    let main_axis_is_horizontal = constants.is_row;
    let cross_axis_is_horizontal = !constants.is_row;
    let main_is_rtl = main_axis_is_horizontal && constants.layout_direction.is_rtl();
    let cross_is_rtl = cross_axis_is_horizontal && constants.layout_direction.is_rtl();
    let main_axis_flex_start_reversed = dir.is_reverse() ^ main_is_rtl;
    let cross_axis_flex_start_reversed = constants.is_wrap_reverse ^ cross_is_rtl;

    // The static-position area in each axis is the container's content box
    let main_area = Line {
        start: content_box_inset.main_start(dir),
        end: container_size.main(dir) - content_box_inset.main_end(dir),
    };
    let cross_area = Line {
        start: content_box_inset.cross_start(dir),
        end: container_size.cross(dir) - content_box_inset.cross_end(dir),
    };

    for order in 0..tree.child_count(node) {
        let child = tree.get_child_id(node, order);
        let child_style = tree.get_flexbox_child_style(child);
        let position = child_style.position();

        if child_style.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        // In-flow item: merge the candidates bubbled out of its subtree
        if !position.is_out_of_flow() {
            drop(child_style);
            if let Some(item) = items.next_if(|item| item.order == order as u32) {
                candidates.append(&mut item.oof_candidates);
            }
            continue;
        }

        let align_self = resolve_normal_alignment(child_style.align_self().unwrap_or(constants.align_items))
            .resolve_self_relative(child_style.direction(), constants.layout_direction, constants.is_column);
        drop(child_style);

        // Main-axis static position (justify-content).
        //
        // Stretch is an invalid value for justify_content in the flexbox algorithm, so we
        // treat it as if it wasn't set (and thus we default to FlexStart behaviour).
        // Normal has already been resolved to FlexStart.
        //
        // The `safe` overflow-position keyword is intentionally NOT applied here, even when
        // the abs-positioned item would overflow the main axis: Chrome does not apply safe
        // fallback to `justify-content` on absolutely-positioned flex items (only the
        // cross-axis `align-self` does so). Matching the layout authority over a strict
        // spec read keeps gentest fixtures green; reconsider if Chromium changes behavior.
        //
        // `start`/`end` are writing-mode relative (they flip for RTL but not for
        // reversed flex-directions), whereas `flex-start`/`flex-end` and the
        // distributed keywords' fallbacks are flex-relative.
        let main_keyword = constants.justify_content.keyword();
        let main_start_position = match main_keyword {
            AlignContentKeyword::Start | AlignContentKeyword::Baseline => !main_is_rtl,
            AlignContentKeyword::End | AlignContentKeyword::LastBaseline => main_is_rtl,
            _ => true,
        };
        let main_edge = match (main_keyword, main_axis_flex_start_reversed) {
            (AlignContentKeyword::SpaceBetween, false)
            | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, false)
            | (AlignContentKeyword::FlexStart | AlignContentKeyword::FlowStart, false)
            | (AlignContentKeyword::FlexEnd | AlignContentKeyword::FlowEnd, true) => AxisStaticEdge::Start,
            (
                AlignContentKeyword::Start
                | AlignContentKeyword::End
                | AlignContentKeyword::Baseline
                | AlignContentKeyword::LastBaseline,
                _,
            ) => {
                if main_start_position {
                    AxisStaticEdge::Start
                } else {
                    AxisStaticEdge::End
                }
            }
            (AlignContentKeyword::FlexEnd | AlignContentKeyword::FlowEnd, false)
            | (AlignContentKeyword::FlexStart | AlignContentKeyword::FlowStart, true)
            | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, true)
            | (AlignContentKeyword::SpaceBetween, true) => AxisStaticEdge::End,
            (AlignContentKeyword::SpaceEvenly, _)
            | (AlignContentKeyword::SpaceAround, _)
            | (AlignContentKeyword::Center, _) => AxisStaticEdge::Center,
        };

        // Cross-axis static position (align-self).
        //
        // `start`/`end` (and `baseline`, whose static-position fallback is `start`) are
        // writing-mode relative: they flip for RTL but not for `wrap-reverse`.
        // `flex-start`/`flex-end` and the `stretch` fallback are flex-relative.
        let cross_edge_for = |keyword: AlignItemsKeyword| {
            let start_position = match keyword {
                AlignItemsKeyword::Start | AlignItemsKeyword::Baseline => !cross_is_rtl,
                AlignItemsKeyword::End | AlignItemsKeyword::LastBaseline => cross_is_rtl,
                _ => true,
            };
            match (keyword, cross_axis_flex_start_reversed) {
                // Stretch alignment does not apply to absolutely positioned items
                // See "Example 3" at https://www.w3.org/TR/css-flexbox-1/#abspos-items
                // Note: Stretch should be FlexStart not Start when we support both
                (
                    AlignItemsKeyword::Start
                    | AlignItemsKeyword::End
                    | AlignItemsKeyword::Baseline
                    | AlignItemsKeyword::LastBaseline,
                    _,
                ) => {
                    if start_position {
                        AxisStaticEdge::Start
                    } else {
                        AxisStaticEdge::End
                    }
                }
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart | AlignItemsKeyword::FlowStart, false)
                | (AlignItemsKeyword::FlexEnd | AlignItemsKeyword::FlowEnd, true) => AxisStaticEdge::Start,
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart | AlignItemsKeyword::FlowStart, true)
                | (AlignItemsKeyword::FlexEnd | AlignItemsKeyword::FlowEnd, false) => AxisStaticEdge::End,
                (AlignItemsKeyword::Center, _) => AxisStaticEdge::Center,
                // Normal is resolved to Stretch, and SelfStart/SelfEnd are resolved to Start/End
                // against the item's own direction where `align_self` is read above.
                (AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd, _) => {
                    unreachable!()
                }
            }
        };

        let cross = AxisStaticPosition {
            area: cross_area,
            align: AxisStaticAlign {
                keyword: cross_edge_for(align_self.keyword),
                safety: align_self.safety,
                fallback: cross_edge_for(resolve_self_alignment_safety(align_self, true)),
            },
            safe_area: None,
        };
        let main = AxisStaticPosition { area: main_area, align: AxisStaticAlign::from_keyword(main_edge), safe_area: None };

        let static_position = if constants.is_row { Point { x: main, y: cross } } else { Point { x: cross, y: main } };
        candidates.push(OofCandidate { containing_block: None, node: child, order: order as u32, position, static_position });
    }
}

/// Computes the total space taken up by gaps in an axis given:
///   - The size of each gap
///   - The number of items (children or flex-lines) between which there are gaps
#[inline(always)]
fn sum_axis_gaps(gap: f32, num_items: usize) -> f32 {
    // Gaps only exist between items, so...
    if num_items <= 1 {
        // ...if there are less than 2 items then there are no gaps
        0.0
    } else {
        // ...otherwise there are (num_items - 1) gaps
        gap * (num_items - 1) as f32
    }
}

/// Balanced line breaking for `flex-wrap: balance`.
///
/// Implements the balancing algorithm from the CSS Flexbox Level 2 draft
/// (<https://drafts.csswg.org/css-flexbox-2/#balancing>). Items are divided into exactly
/// `line_count` contiguous sequences (lines), where `line_count` is the number of lines that
/// greedy line breaking would produce (with item sizes floored at zero), raised to the minimum
/// flex line count (`flex-line-count`, clamped to the number of items), such that:
///
/// - every line holds at least one item;
/// - no line's size exceeds the container's inner main size, unless the line holds a single
///   (overflowing) item;
/// - a zero-sized item is assigned to the end of the preceding line rather than the beginning
///   of a line, unless no valid division can glue it there: because extending the preceding
///   line through the item would make it exceed the container's inner main size (which covers
///   a preceding single overflowing item), or because gluing leaves the remaining lines
///   without a valid division of the remaining items;
/// - calling the difference between a line's size and the container's inner main size the
///   line's *error*, the sum of the squared errors of all lines is minimized;
/// - ties are broken by assigning the most items to the first line, then the most items to the
///   second line, and so on.
///
/// Because every division has the same line count, total item size, and total gap size,
/// minimizing the sum of squared errors is equivalent to minimizing the sum of squared *line
/// sizes*, which is what is actually computed: it needs no target size, so an indefinite
/// (infinite) container size needs no special handling — no line overflows, and the
/// minimization equalizes the line sizes. All arithmetic uses `f64`: finite `f32` sizes
/// convert exactly, and the squares and sums involved are far from `f64`'s limits, so
/// equally-balanced divisions compare equal and are resolved by the tie-break rather than by
/// rounding noise.
///
/// The minimization is a dynamic program over (line count, first item of suffix) accelerated
/// with the divide-and-conquer optimization, running in `O(line_count * item_count *
/// log(item_count))` time; the naive `O(line_count * item_count²)` dynamic program is kept as
/// a test oracle.
#[cfg(feature = "flexbox_balance")]
mod balance {
    use crate::util::sys::{new_vec_with_capacity, Vec};

    /// Score assigned to divisions that violate the line size constraint
    const INFEASIBLE: f64 = f64::INFINITY;

    /// Convert an item size in pixels to an `f64`, flooring negative sizes at zero. (An
    /// infinite size is clamped to the largest finite `f32` so that sums stay meaningful.)
    fn to_size(value: f32) -> f64 {
        (value as f64).clamp(0.0, f32::MAX as f64)
    }

    /// Line sizing shared by the scoring and readback phases
    struct LineSizes {
        /// Per item, the prefix sum of the item sizes through it (each item also contributes
        /// one trailing gap, so the size of the line holding items `start..=end` is
        /// `sums[end].0 - sums[start - 1].0 - gap_between_items`), paired with whether the
        /// item's (floored) size is zero
        sums: Vec<(f64, bool)>,
        /// The size of the gap between adjacent items on a line
        gap_between_items: f64,
        /// The container's inner main size, which lines may not exceed (unless they hold a
        /// single item)
        limit: f64,
    }

    impl LineSizes {
        /// The total number of items
        fn item_count(&self) -> usize {
            self.sums.len()
        }

        /// Whether the item at `index` has a (floored) size of zero
        fn is_zero_item(&self, index: usize) -> bool {
            self.sums[index].1
        }

        /// The size of the line holding items `start..=end`
        fn line_size(&self, start: usize, end: usize) -> f64 {
            let start_sum = if start == 0 { 0.0 } else { self.sums[start - 1].0 };
            self.sums[end].0 - start_sum - self.gap_between_items
        }

        /// The squared size of the line holding items `start..=end`, or [`INFEASIBLE`] for a
        /// line of more than one item exceeding the limit
        fn line_cost(&self, start: usize, end: usize) -> f64 {
            let size = self.line_size(start, end);
            if end > start && size > self.limit {
                return INFEASIBLE;
            }
            size * size
        }

        /// For every suffix of the items, the number of lines that greedy line breaking
        /// produces for it: each line collects consecutive items until the next item no longer
        /// fits, and if even the first item of a line doesn't fit, that line takes just the one
        /// (overflowing) item. (The entry for the empty suffix is zero.)
        ///
        /// This is also the *fewest* lines each suffix can validly be divided into, and a
        /// suffix can validly be divided into any number of lines from that count up to its
        /// item count: dividing at greedy line ends never violates the zero-sized-item rule
        /// (a line that can hold no more of the following items can never glue them), and
        /// from any in-range line count the same holds with line ends capped to leave one
        /// item per remaining line.
        fn suffix_greedy_line_counts(&self) -> Vec<u32> {
            let item_count = self.item_count();
            let mut counts: Vec<u32> = new_vec_with_capacity(item_count + 1);
            counts.extend(core::iter::repeat(0).take(item_count + 1));
            // The (exclusive) end of the greedy first line of the suffix, which only moves
            // down as the suffix grows leftwards since lines starting earlier are larger
            let mut line_end = item_count;
            for start in (0..item_count).rev() {
                while line_end > start + 1 && self.line_size(start, line_end - 1) > self.limit {
                    line_end -= 1;
                }
                counts[start] = 1 + counts[line_end];
            }
            counts
        }

        /// For every `start`, the largest `end` such that the line holding items `start..=end`
        /// does not exceed the limit (or `start` itself if even that one item overflows)
        fn fit_ends(&self) -> Vec<u32> {
            let item_count = self.item_count();
            let mut fit_ends: Vec<u32> = new_vec_with_capacity(item_count);
            // Lines starting later are smaller, so the fit end only moves up
            let mut fit_end = 0;
            for start in 0..item_count {
                if fit_end < start {
                    fit_end = start;
                }
                while fit_end + 1 < item_count && self.line_size(start, fit_end + 1) <= self.limit {
                    fit_end += 1;
                }
                fit_ends.push(fit_end as u32);
            }
            fit_ends
        }
    }

    /// One row of the balancing dynamic program: divisions of item suffixes into exactly
    /// `lines` lines
    struct Row<'a> {
        /// The line sizing for the items being divided
        sizes: &'a LineSizes,
        /// See [`LineSizes::fit_ends`]
        fit_ends: &'a [u32],
        /// The previous row: `prev[start]` is the minimum score of any valid division of items
        /// `start..` into exactly `lines - 1` lines ([`INFEASIBLE`] if there is none)
        prev: &'a [f64],
        /// The line ends that precede a non-zero item, in ascending order and capped to
        /// `max_end`. Line ends preceding a *zero* item are constrained by the
        /// zero-sized-item rule and handled separately: for a first line starting at `start`,
        /// the only end preceding a zero item that can be part of a valid division is
        /// `min(fit_ends[start], max_end)` — the line extended as far as the limit and the
        /// remaining lines' one-item-each budget allow. Ending earlier is forbidden by the
        /// rule (the zero item could be glued: the extended line fits and, per
        /// [`LineSizes::suffix_greedy_line_counts`], what remains after even the longest glued
        /// line divides validly into the remaining lines whenever what remains after the
        /// shorter line does, which it must for the division to be feasible at all), and
        /// ending later exceeds the limit on a line of more than one item.
        nonzero_ends: &'a [u32],
        /// The largest possible end of the first line: the remaining `lines - 1` lines need
        /// one item each
        max_end: usize,
    }

    /// Compute `cur[start]` and `opts[start]` for `start` in `start_lo..=start_hi`, where
    /// `cur[start]` is the minimum over valid ends `end` of
    /// `row.sizes.line_cost(start, end) + row.prev[end + 1]` and `opts[start]` is the largest
    /// `end` achieving that minimum. Ends preceding a non-zero item are minimized over
    /// `row.nonzero_ends[col_lo..col_hi]`; the (at most one) end preceding a zero item allowed
    /// by the zero-sized-item rule is merged in afterwards.
    ///
    /// Uses the divide-and-conquer dynamic programming optimization: over the ends preceding
    /// non-zero items, the cost function satisfies the concave quadrangle inequality (it is
    /// the square of a quantity that increases in `end` and decreases in `start`, plus a term
    /// depending on `end` alone, with infeasibility monotone in line length), so the largest
    /// minimizing end is non-decreasing in `start`. Solving the middle `start` therefore
    /// splits the end range in two, and each recursion level scans each candidate end a
    /// bounded number of times. (The ends constrained by the zero-sized-item rule are *not*
    /// monotone this way, which is why they are excluded from the scan and merged in
    /// separately.)
    fn fill_row(
        row: &Row,
        cur: &mut [f64],
        opts: &mut [u32],
        start_lo: usize,
        start_hi: usize,
        col_lo: usize,
        col_hi: usize,
    ) {
        if start_lo > start_hi {
            return;
        }
        let start = start_lo + (start_hi - start_lo) / 2;

        // Minimize over the in-range ends preceding a non-zero item, starting from `start`
        // (the line must hold at least one item)
        let first_col = col_lo + row.nonzero_ends[col_lo..col_hi].partition_point(|&end| (end as usize) < start);
        let mut min_cost = INFEASIBLE;
        let mut min_col = None;
        for col in first_col..col_hi {
            let end = row.nonzero_ends[col] as usize;
            let line_cost = row.sizes.line_cost(start, end);
            if line_cost == INFEASIBLE {
                // Every longer line also exceeds the limit
                break;
            }
            let cost = line_cost + row.prev[end + 1];
            // `<=` keeps the *largest* minimizing end, assigning the most items to the
            // earliest lines as the tie-break requires
            if cost <= min_cost {
                min_cost = cost;
                min_col = Some(col);
            }
        }

        // Merge the single end preceding a zero item that the zero-sized-item rule allows
        let mut min_end = min_col.map(|col| row.nonzero_ends[col] as usize);
        let zero_end = (row.fit_ends[start] as usize).min(row.max_end);
        if row.sizes.is_zero_item(zero_end + 1) {
            let cost = row.sizes.line_cost(start, zero_end) + row.prev[zero_end + 1];
            if cost < min_cost || (cost == min_cost && min_end.map_or(true, |end| end < zero_end)) {
                min_cost = cost;
                min_end = Some(zero_end);
            }
        }

        // Infeasible states are excluded from the range by the caller, and every feasible
        // state has a valid transition (see [`LineSizes::suffix_greedy_line_counts`])
        debug_assert!(min_cost.is_finite());
        cur[start] = min_cost;
        opts[start] = min_end.unwrap_or(start) as u32;

        // The zero-rule end is excluded from the narrowing: only the non-zero ends' minima
        // are monotone
        if start > start_lo {
            let col_hi = min_col.map_or(col_hi, |col| col + 1);
            fill_row(row, cur, opts, start_lo, start - 1, col_lo, col_hi);
        }
        if start < start_hi {
            let col_lo = min_col.unwrap_or(first_col);
            fill_row(row, cur, opts, start + 1, start_hi, col_lo, col_hi);
        }
    }

    /// Determine the number of items on each line that balances items across lines, such that
    /// the largest line is as small as possible, with a minimum of `min_line_count` lines
    /// (or one line per item if there are fewer items).
    ///
    /// `item_sizes` must be non-empty. The returned line item counts are all non-zero and sum to
    /// the number of items.
    ///
    /// Runs in `O(line_count * item_count * log(item_count))` time using
    /// `O(line_count * item_count)` transient memory.
    pub(super) fn balanced_line_item_counts(
        item_sizes: impl ExactSizeIterator<Item = f32>,
        line_limit: f32,
        gap_between_items: f32,
        min_line_count: usize,
    ) -> Vec<usize> {
        let item_count = item_sizes.len();
        debug_assert!(item_count > 0);
        let gap_between_items = to_size(gap_between_items);
        let limit = line_limit as f64;

        let mut sums: Vec<(f64, bool)> = new_vec_with_capacity(item_count);
        let mut sum = 0.0;
        for size in item_sizes {
            let size = to_size(size);
            sum += size + gap_between_items;
            sums.push((sum, size == 0.0));
        }
        let sizes = LineSizes { sums, gap_between_items, limit };

        // `suffix_greedy[start]` is the number of lines greedy line breaking produces for items
        // `start..`, which is also the *fewest* lines the suffix can validly be divided into
        let suffix_greedy = sizes.suffix_greedy_line_counts();
        let line_count = (suffix_greedy[0] as usize).max(min_line_count.clamp(1, item_count));

        let mut item_counts: Vec<usize> = new_vec_with_capacity(line_count);
        if line_count == item_count {
            // One item per line is the only division (this covers `flex-line-count` of at least
            // the item count as well as every item overflowing a line of its own)
            item_counts.extend(core::iter::repeat(1).take(item_count));
            return item_counts;
        }

        let fit_ends = sizes.fit_ends();
        let mut nonzero_ends: Vec<u32> = new_vec_with_capacity(item_count - 1);
        for end in 0..item_count - 1 {
            if !sizes.is_zero_item(end + 1) {
                nonzero_ends.push(end as u32);
            }
        }

        // `prev[start]` is the minimum total score of any valid division of items `start..`
        // into exactly `lines - 1` lines ([`INFEASIBLE`] if there is none), and `cur` is the
        // row being computed for `lines` lines: a division into `lines` lines is a first line
        // `start..=end` plus a division of `end + 1..` into `lines - 1` lines.
        // `opts[(lines - 2) * item_count + start]` records the largest `end` achieving
        // `cur[start]`, from which the chosen division is read back.
        let mut prev: Vec<f64> = new_vec_with_capacity(item_count);
        for start in 0..item_count {
            prev.push(sizes.line_cost(start, item_count - 1));
        }
        let mut cur: Vec<f64> = new_vec_with_capacity(item_count);
        cur.extend(core::iter::repeat(INFEASIBLE).take(item_count));
        let mut opts: Vec<u32> = new_vec_with_capacity((line_count - 1) * item_count);
        opts.extend(core::iter::repeat(0).take((line_count - 1) * item_count));
        for lines in 2..=line_count {
            // The remaining `lines - 1` lines need one item each, bounding this line's end
            let max_end = item_count - lines;
            // Starts whose suffix doesn't fit in `lines` lines even with greedy breaking are
            // infeasible; they form a prefix (a longer suffix never needs fewer lines), and
            // excluding them keeps every state `fill_row` solves feasible
            let mut first_start = 0;
            while first_start < max_end && suffix_greedy[first_start] as usize > lines {
                cur[first_start] = INFEASIBLE;
                first_start += 1;
            }
            let col_hi = nonzero_ends.partition_point(|&end| (end as usize) <= max_end);
            let row = Row { sizes: &sizes, fit_ends: &fit_ends, prev: &prev, nonzero_ends: &nonzero_ends, max_end };
            let opts_row = &mut opts[(lines - 2) * item_count..(lines - 1) * item_count];
            fill_row(&row, &mut cur, opts_row, first_start, max_end, 0, col_hi);
            core::mem::swap(&mut prev, &mut cur);
        }

        // Read the division back out front to back
        debug_assert!(prev[0].is_finite());
        let mut start = 0;
        for lines in (2..=line_count).rev() {
            let end = opts[(lines - 2) * item_count + start] as usize;
            item_counts.push(end - start + 1);
            start = end + 1;
        }
        item_counts.push(item_count - start);
        item_counts
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The number of lines that greedy line breaking produces: each line collects
        /// consecutive items until the next item no longer fits, and if even the first item of
        /// a line doesn't fit, that line takes just the one (overflowing) item
        fn greedy_line_count(sizes: &LineSizes) -> usize {
            let item_count = sizes.item_count();
            let mut line_count = 1;
            let mut index = 0;
            while index < item_count {
                let mut next = index;
                while next < item_count && sizes.line_size(index, next) <= sizes.limit {
                    next += 1;
                }
                if next == index {
                    next = index + 1;
                }
                index = next;
                if index < item_count {
                    line_count += 1;
                }
            }
            line_count
        }

        /// The zero-sized-item rule, brute force: a line `start..=end` (of a division of
        /// `start..` into `lines` lines) may only end before a zero-sized item if no division
        /// that extends the line through the item exists — every extension either exceeds the
        /// limit or leaves the remaining items without a valid division into the remaining
        /// lines. (`min_errors` rows below `lines` must already be computed.)
        fn zero_boundary_valid(sizes: &LineSizes, min_errors: &[f64], lines: usize, start: usize, end: usize) -> bool {
            let item_count = sizes.item_count();
            if !sizes.is_zero_item(end + 1) {
                return true;
            }
            for glued_end in end + 1..=item_count - lines {
                if sizes.line_size(start, glued_end) > sizes.limit {
                    break;
                }
                if min_errors[(lines - 2) * item_count + glued_end + 1].is_finite() {
                    return false;
                }
            }
            true
        }

        /// The naive `O(line_count * item_count²)` dynamic program from the spec, used as a
        /// test oracle for the divide-and-conquer optimized implementation
        fn naive_line_item_counts(
            item_sizes: &[f32],
            line_limit: f32,
            gap_between_items: f32,
            min_line_count: usize,
        ) -> Vec<usize> {
            let item_count = item_sizes.len();
            let gap_between_items = to_size(gap_between_items);
            let limit = line_limit as f64;

            let mut sums: Vec<(f64, bool)> = new_vec_with_capacity(item_count);
            let mut sum = 0.0;
            for size in item_sizes {
                let size = to_size(*size);
                sum += size + gap_between_items;
                sums.push((sum, size == 0.0));
            }
            let sizes = LineSizes { sums, gap_between_items, limit };

            let line_count = greedy_line_count(&sizes).max(min_line_count.clamp(1, item_count));

            // `min_errors[(lines - 1) * item_count + start]` is the minimum total score of any
            // valid division of items `start..` into exactly `lines` lines
            let mut min_errors: Vec<f64> = new_vec_with_capacity(line_count * item_count);
            for start in 0..item_count {
                min_errors.push(sizes.line_cost(start, item_count - 1));
            }
            for lines in 2..=line_count {
                let row = (lines - 1) * item_count;
                for start in 0..item_count {
                    let mut min_error = INFEASIBLE;
                    let mut end = start;
                    while end + lines <= item_count {
                        let line_cost = sizes.line_cost(start, end);
                        if line_cost == INFEASIBLE {
                            break;
                        }
                        if zero_boundary_valid(&sizes, &min_errors, lines, start, end) {
                            let error = line_cost + min_errors[row - item_count + end + 1];
                            if error < min_error {
                                min_error = error;
                            }
                        }
                        end += 1;
                    }
                    min_errors.push(min_error);
                }
            }

            // For each line, the *largest* end whose error plus the minimum remaining error
            // adds up to the (feasible) minimum is chosen
            assert!(min_errors[(line_count - 1) * item_count].is_finite());
            let mut item_counts: Vec<usize> = new_vec_with_capacity(line_count);
            let mut start = 0;
            for lines_after in (0..line_count).rev() {
                let target = min_errors[lines_after * item_count + start];
                let mut end = item_count - 1 - lines_after;
                loop {
                    if sizes.line_cost(start, end) != INFEASIBLE
                        && (lines_after == 0 || zero_boundary_valid(&sizes, &min_errors, lines_after + 1, start, end))
                    {
                        let remaining_error =
                            if lines_after == 0 { 0.0 } else { min_errors[(lines_after - 1) * item_count + end + 1] };
                        if sizes.line_cost(start, end) + remaining_error == target {
                            break;
                        }
                    }
                    assert!(end > start);
                    end -= 1;
                }
                item_counts.push(end - start + 1);
                start = end + 1;
            }
            assert_eq!(start, item_count);
            item_counts
        }

        #[test]
        fn zero_sized_item_rule() {
            // The zero item joins the first line even though the gap it brings makes the score
            // worse: [70, 0] / [20] has line sizes 80 / 20 (score 6800), while [70] / [0, 20]
            // would have line sizes 70 / 30 (score 5800)
            let counts = balanced_line_item_counts([70.0, 0.0, 20.0].iter().copied(), 100.0, 10.0, 1);
            assert_eq!(counts, [2, 1]);
            // The zero item is not glued to a single overflowing item's line
            let counts = balanced_line_item_counts([150.0, 0.0, 30.0].iter().copied(), 100.0, 0.0, 1);
            assert_eq!(counts, [1, 2]);
            // Zero items are glued as far as the requested line count allows
            let counts = balanced_line_item_counts([70.0, 0.0, 0.0].iter().copied(), 100.0, 0.0, 2);
            assert_eq!(counts, [2, 1]);
        }

        #[test]
        fn matches_naive_dp() {
            // A simple xorshift PRNG so the test is deterministic and dependency-free
            let mut state: u64 = 0x243F6A8885A308D3;
            let mut rand = move |bound: u32| -> u32 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 32) as u32) % bound
            };

            for case in 0..5000 {
                // Mostly small item counts (quantized sizes maximize ties, exercising the
                // tie-break rules), with some larger ones exercising the recursion
                let item_count = if case % 20 == 0 { (rand(60) + 1) as usize } else { (rand(15) + 1) as usize };
                let mut item_sizes: Vec<f32> = new_vec_with_capacity(item_count);
                for _ in 0..item_count {
                    let size = match rand(8) {
                        // Frequent zero items exercise the zero-sized-item rule
                        0 | 1 => 0.0,
                        2 => -10.0,
                        _ => rand(8) as f32 * 25.0,
                    };
                    item_sizes.push(size);
                }
                let line_limit = match rand(5) {
                    0 => f32::INFINITY,
                    _ => rand(10) as f32 * 30.0,
                };
                let gap_between_items = rand(4) as f32 * 5.0;
                let min_line_count = rand(item_count as u32 + 2) as usize;

                let expected = naive_line_item_counts(&item_sizes, line_limit, gap_between_items, min_line_count);
                let actual = balanced_line_item_counts(
                    item_sizes.iter().copied(),
                    line_limit,
                    gap_between_items,
                    min_line_count,
                );
                assert_eq!(
                    actual, expected,
                    "case {case}: item_sizes={item_sizes:?} line_limit={line_limit} \
                     gap_between_items={gap_between_items} min_line_count={min_line_count}"
                );
            }
        }
    }
}

#[cfg(feature = "content_size")]
impl AlgoConstants {
    /// Map main/cross reversal to physical axes, including RTL inline progression.
    fn scroll_origin_reversed(&self) -> Point<bool> {
        let main = self.dir.is_reverse();
        let cross = self.is_wrap_reverse;
        let (x, y) = if self.is_column { (cross, main) } else { (main, cross) };
        Point { x: x ^ self.layout_direction.is_rtl(), y }
    }
}

/// pyro: a size transferred through an item's preferred aspect ratio, which is between the boxes
/// `ratio_inset` smaller than the border boxes these sizes are (css-sizing-4 §5.1; WPT css-sizing
/// `aspect-ratio/flex-aspect-ratio-025/026`: `auto 19/1` under `box-sizing: border-box`).
#[inline]
fn transfer_through_ratio(size: Size<Option<f32>>, ratio: Option<f32>, ratio_inset: Size<f32>) -> Size<Option<f32>> {
    if ratio.is_none() || ratio_inset == Size::ZERO {
        return size.maybe_apply_aspect_ratio(ratio);
    }
    size.maybe_sub(ratio_inset)
        .map(|size| size.map(|size| size.max(0.0)))
        .maybe_apply_aspect_ratio(ratio)
        .maybe_add(ratio_inset)
}
