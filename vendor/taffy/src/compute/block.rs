//! Computes the CSS block layout algorithm in the case that the block container being laid out contains only block-level boxes
use crate::geometry::{FloatInsets, Line, Point, Rect, Size};
use crate::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AlignmentSafety, AvailableSpace,
    CoreStyle, LengthPercentageAuto, Overflow, Position,
};
use crate::style_helpers::TaffyMaxContent;
use crate::tree::{
    AxisStaticEdge, AxisStaticPosition, LayoutPartialTree, LayoutPartialTreeExt, NodeId, OofCandidate,
    OofCandidates, OofPositioningArea,
};
use crate::tree::{Baselines, CollapsibleMarginSet, Layout, LayoutInput, LayoutOutput, RunMode, SizingMode};
use crate::util::debug::debug_log;
use crate::util::sys::f32_max;
use crate::util::sys::Vec;
use crate::util::MaybeMath;
use crate::util::{MaybeResolve, ResolveOrZero};
use crate::{
    BlockContainerStyle, BlockItemStyle, BoxGenerationMode, BoxSizing, Contain, Dimension, Direction,
    LayoutBlockContainer, RequestedAxis, TextAlign,
};

#[cfg(feature = "float_layout")]
use super::float::{BfcSlot, ContentSlot, FloatContext, FloatIntrinsicWidthCalculator, FIT_TOLERANCE};
#[cfg(feature = "float_layout")]
use crate::{Clear, Float, FloatDirection};

/// Compute the block-axis offset that `align-content` applies to the in-flow content of a block
/// container, given the free space between the container's content box and its content.
///
/// The entire stack of in-flow content is treated as a single alignment subject, so the
/// distribution keywords (`space-*`, `stretch`) invoke their single-subject fallbacks. This is
/// used both by block layout and by inline formatting contexts (line boxes) which are laid out
/// externally to Taffy.
pub fn compute_block_align_content_offset(align_content: AlignContent, free_space: f32) -> f32 {
    let keyword = apply_alignment_fallback(free_space, 1, align_content);
    compute_alignment_offset(free_space, 1, 0.0, keyword, false, true)
}

/// Context for positioning Block and Float boxes within a Block Formatting Context
pub struct BlockFormattingContext {
    /// The float positioning context that handles positioning floats within this Block Formatting Context
    #[cfg(feature = "float_layout")]
    float_context: FloatContext,
    /// pyro: `(content_top, fragmentainer_height)` when this BFC is the active multicol strip
    /// under a definite fragmentainer height.
    #[cfg(feature = "float_layout")]
    fragmentainer: Option<(f32, f32)>,
}

impl Default for BlockFormattingContext {
    fn default() -> Self {
        Self {
            #[cfg(feature = "float_layout")]
            float_context: FloatContext::new(),
            #[cfg(feature = "float_layout")]
            fragmentainer: None,
        }
    }
}

impl BlockFormattingContext {
    /// Create a new `BlockFormattingContext` with the specified width constraint
    pub fn new() -> Self {
        Default::default()
    }

    /// Create an initial `BlockContext` for this `BlockFormattingContext`
    pub fn root_block_context(&mut self) -> BlockContext<'_> {
        BlockContext {
            bfc: self,
            y_offset: 0.0,
            insets: FloatInsets::ZERO,
            content_box_insets: FloatInsets::ZERO,
            float_content_contribution: f32::NEG_INFINITY,
            is_root: true,
            #[cfg(feature = "float_layout")]
            adjoining_floats: [false, false],
            #[cfg(feature = "float_layout")]
            top_adjoining_floats: None,
            trims_block_end: false,
            incoming_margin: CollapsibleMarginSet::ZERO,
        }
    }
}

/// A mark of how many floats a Block Formatting Context held when it was taken.
/// See [`BlockContext::float_mark`].
#[cfg(feature = "float_layout")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloatMark {
    /// The number of left floats
    left: usize,
    /// The number of right floats
    right: usize,
}

/// pyro: the floats of a Block Formatting Context and a block's float state at one point.
/// See [`BlockContext::float_snapshot`].
#[cfg(feature = "float_layout")]
#[derive(Debug, Clone)]
pub struct FloatSnapshot {
    float_context: FloatContext,
    float_content_contribution: f32,
    adjoining_floats: [bool; 2],
    top_adjoining_floats: Option<[bool; 2]>,
}

/// Context for each individual Block within a Block Formatting Context
///
/// Contains a mutable reference to the BlockFormattingContext + block-specific data
pub struct BlockContext<'bfc> {
    /// A mutable reference to the root BlockFormatttingContext that this BlockContext belongs to
    bfc: &'bfc mut BlockFormattingContext,
    /// The y-offset of the border-top of the block node, relative to the to the border-top of the
    /// root node of the Block Formatting Context it belongs to.
    y_offset: f32,
    /// The x-inset of the border-box in from each side of the block node, relative to the root node of the Block Formatting Context it belongs to.
    insets: FloatInsets,
    /// The x-insets of the content box
    content_box_insets: FloatInsets,
    /// The height that floats take up in the element (`f32::NEG_INFINITY` if the element's
    /// subtree does not contain any floats)
    float_content_contribution: f32,
    /// Whether the node is the root of the Block Formatting Context is belongs to.
    is_root: bool,
    /// Whether a float has been placed (on each side) whose position adjoins the current
    /// margin-collapse strut of this block (i.e. whose final position can still be moved by
    /// margins that collapse into that strut). Such floats force clearance on cleared elements
    /// whose margins adjoin the same strut.
    #[cfg(feature = "float_layout")]
    adjoining_floats: [bool; 2],
    /// The value of `adjoining_floats` frozen at the first point at which in-flow content was
    /// committed within this block (resolving the position of the block's top margin strut).
    /// `None` if no in-flow content has been committed yet.
    #[cfg(feature = "float_layout")]
    top_adjoining_floats: Option<[bool; 2]>,
    /// pyro: the parent trims the block-end margins that collapse through this block's bottom
    /// edge (`margin-trim: block-end` on it or on an ancestor whose block-end margin trimming
    /// reaches this block; see [`Self::set_trims_block_end`]).
    trims_block_end: bool,
    /// pyro: the collapsed margin already included in `y_offset` for this block's own top margin
    /// collapsing with its ancestor chain (so children collapsing with it subtract it from their
    /// own collapsed margin when estimating positions and float clearance thresholds).
    incoming_margin: CollapsibleMarginSet,
}

impl BlockContext<'_> {
    /// Create a sub-`BlockContext` for a child block node
    pub fn sub_context(&mut self, additional_y_offset: f32, insets: FloatInsets) -> BlockContext<'_> {
        self.sub_context_with_margin(additional_y_offset, insets, CollapsibleMarginSet::ZERO)
    }

    /// Create a sub-`BlockContext` for a child block node, tracking the collapsed margin already
    /// folded into `additional_y_offset`.
    pub fn sub_context_with_margin(
        &mut self,
        additional_y_offset: f32,
        insets: FloatInsets,
        incoming_margin: CollapsibleMarginSet,
    ) -> BlockContext<'_> {
        let insets = self.insets + insets;
        BlockContext {
            bfc: self.bfc,
            y_offset: self.y_offset + additional_y_offset,
            insets,
            content_box_insets: insets,
            float_content_contribution: f32::NEG_INFINITY,
            is_root: false,
            // Floats adjoining the parent's current strut also adjoin this block's top strut
            // (if this block's top margin collapses with its first child's, which is checked separately)
            #[cfg(feature = "float_layout")]
            adjoining_floats: self.adjoining_floats,
            #[cfg(feature = "float_layout")]
            top_adjoining_floats: None,
            trims_block_end: false,
            incoming_margin,
        }
    }

    /// Returns whether this block is the root block of it's Block Formatting Context
    pub fn is_bfc_root(&self) -> bool {
        self.is_root
    }

    /// pyro: whether the parent trims the block-end margins that collapse through this block's
    /// bottom edge (css-box-4 §3.3: they collapse with the trimmed block-end margin of the
    /// parent's last in-flow box). A layout made with it set depends on more than its
    /// `LayoutInput`, so it must not be cached.
    pub fn trims_block_end(&self) -> bool {
        self.trims_block_end
    }

    /// pyro: see [`Self::trims_block_end`].
    pub fn set_trims_block_end(&mut self, trims: bool) {
        self.trims_block_end = trims;
    }
}

#[cfg(feature = "float_layout")]
impl BlockContext<'_> {
    /// Set the width of the overall Block Formatting Context. This is used to resolve positions
    /// that are relative to the right of the context such as right-floated boxes.
    ///
    /// Sub-blocks within a Block Formatting Context should use the `Self::sub_context` method to create
    /// a sub-`BlockContext` with `insets` instead.
    pub fn set_width(&mut self, available_width: f32) {
        self.bfc.float_context.set_width(available_width);
    }

    /// Set the x-axis content-box insets of the `BlockContext`. These are the difference between the border-box
    /// and the content-box of the box (padding + border + scrollbar_gutter).
    pub fn apply_content_box_inset(&mut self, content_box_x_insets: FloatInsets) {
        self.content_box_insets = self.insets + content_box_x_insets;
    }

    /// Whether the float context contains any floats
    #[inline(always)]
    pub fn has_floats(&self) -> bool {
        self.bfc.float_context.has_floats()
    }

    /// Whether the float context contains any floats that extend to or below min_y
    #[inline(always)]
    pub fn has_active_floats(&self, min_y: f32) -> bool {
        self.bfc.float_context.has_active_floats(min_y + self.y_offset)
    }

    /// Position a floated box with the context. `id` identifies the box in [`Self::floats_placed_since`].
    pub fn place_floated_box(
        &mut self,
        id: u64,
        floated_box: Size<f32>,
        min_y: f32,
        direction: FloatDirection,
        clear: Clear,
        adjoins_unresolved_strut: bool,
    ) -> Point<f32> {
        if adjoins_unresolved_strut {
            self.adjoining_floats[direction as usize] = true;
        }
        let mut pos = self.bfc.float_context.place_floated_box(
            id,
            floated_box,
            min_y + self.y_offset,
            self.content_box_insets,
            direction,
            clear,
        );
        pos.y -= self.y_offset;
        pos.x -= self.insets.left;

        self.float_content_contribution = self.float_content_contribution.max(pos.y + floated_box.height);

        pos
    }

    /// pyro: [`Self::place_floated_box`] for a float with a `shape-outside` float area: `bands`
    /// as for [`FloatContext::shape_float`] (rows of the margin box with the shape's horizontal
    /// extent in each).
    #[allow(clippy::too_many_arguments)]
    pub fn place_shaped_floated_box(
        &mut self,
        id: u64,
        floated_box: Size<f32>,
        min_y: f32,
        direction: FloatDirection,
        clear: Clear,
        adjoins_unresolved_strut: bool,
        bands: &[(f32, f32, Option<(f32, f32)>)],
    ) -> Point<f32> {
        let before = self.bfc.float_context.line_insets_between(min_y + self.y_offset, f32::INFINITY, direction);
        let pos = self.place_floated_box(id, floated_box, min_y, direction, clear, adjoins_unresolved_strut);
        let abs = Point { x: pos.x + self.insets.left, y: pos.y + self.y_offset };
        let cb_inset = self.content_box_insets[direction];
        self.bfc.float_context.shape_float(abs, floated_box, direction, bands, &before, cb_inset);
        pos
    }

    /// pyro: put the margin box of an initial letter into the context (see
    /// [`FloatContext::place_initial_letter`]); `location` is its top-left corner relative to
    /// this block, as positions returned by [`Self::place_floated_box`] are.
    pub fn place_initial_letter(&mut self, location: Point<f32>, size: Size<f32>, direction: FloatDirection) {
        self.bfc.float_context.place_initial_letter(
            location.x + self.insets.left,
            location.y + self.y_offset,
            size,
            direction,
        );
        self.float_content_contribution = self.float_content_contribution.max(location.y + size.height);
    }

    /// pyro: the bottom of the lowest initial letter in the context, relative to this block
    /// (see [`FloatContext::initial_letter_clearance`]).
    pub fn initial_letter_clearance(&self) -> Option<f32> {
        self.bfc.float_context.initial_letter_clearance().map(|bottom| bottom - self.y_offset)
    }

    /// A mark of the floats placed in the Block Formatting Context so far, for [`Self::floats_placed_since`]
    pub fn float_mark(&self) -> FloatMark {
        let float_context = &self.bfc.float_context;
        FloatMark { left: float_context.left_floats().len(), right: float_context.right_floats().len() }
    }

    /// pyro: the floats placed in this Block Formatting Context so far and this block's float
    /// state, to lay content out again from this point (see [`Self::restore_floats`]).
    #[cfg(feature = "float_layout")]
    pub fn float_snapshot(&self) -> FloatSnapshot {
        FloatSnapshot {
            float_context: self.bfc.float_context.clone(),
            float_content_contribution: self.float_content_contribution,
            adjoining_floats: self.adjoining_floats,
            top_adjoining_floats: self.top_adjoining_floats,
        }
    }

    /// pyro: takes the floats back to a [`Self::float_snapshot`] of this block.
    #[cfg(feature = "float_layout")]
    pub fn restore_floats(&mut self, snapshot: &FloatSnapshot) {
        self.bfc.float_context = snapshot.float_context.clone();
        self.float_content_contribution = snapshot.float_content_contribution;
        self.adjoining_floats = snapshot.adjoining_floats;
        self.top_adjoining_floats = snapshot.top_adjoining_floats;
    }

    /// The id and position of each floated box placed since `mark` was taken: left floats in the
    /// order they were placed, then right floats. Positions are relative to this block, as
    /// returned by [`Self::place_floated_box`].
    pub fn floats_placed_since(&self, mark: FloatMark) -> impl Iterator<Item = (u64, Point<f32>)> + '_ {
        let float_context = &self.bfc.float_context;
        let left = float_context.left_floats()[mark.left..].iter().map(|placed| (placed, FloatDirection::Left));
        let right = float_context.right_floats()[mark.right..].iter().map(|placed| (placed, FloatDirection::Right));
        left.chain(right).map(move |(placed, direction)| {
            let pos = float_context.placed_position(placed, direction);
            (placed.id, Point { x: pos.x - self.insets.left, y: pos.y - self.y_offset })
        })
    }

    /// Search a space suitable for laying out non-floated content of the given height into
    pub fn find_content_slot(&self, min_y: f32, height: f32, clear: Clear, after: Option<usize>) -> ContentSlot {
        if self.has_exclusions() {
            return self.find_content_slot_after_x(min_y, height, clear, after, None);
        }
        let mut slot = self.bfc.float_context.find_content_slot(
            min_y + self.y_offset,
            height,
            self.content_box_insets,
            clear,
            after,
        );
        slot.y -= self.y_offset;
        slot.x -= self.insets.left;
        slot
    }

    /// Whether the BFC has any CSS exclusions (`wrap-flow != auto`).
    #[inline(always)]
    pub fn has_exclusions(&self) -> bool {
        self.bfc.float_context.has_exclusions()
    }

    /// Register a CSS exclusion box in this block's border-box coordinates.
    pub fn add_exclusion(
        &mut self,
        left: f32,
        right: f32,
        top: f32,
        bottom: f32,
        wrap_flow: crate::style::WrapFlow,
        is_rtl: bool,
    ) {
        self.bfc.float_context.add_exclusion(super::float::ExclusionRect {
            left: left + self.insets.left,
            right: right + self.insets.left,
            top: top + self.y_offset,
            bottom: bottom + self.y_offset,
            wrap_flow,
            is_rtl,
        });
    }

    /// Search for a content slot at or below `min_y` whose x-start is at least `min_x` (if given),
    /// accounting for both floats and CSS exclusions.
    pub fn find_content_slot_after_x(
        &self,
        min_y: f32,
        height: f32,
        clear: Clear,
        after: Option<usize>,
        mut min_x: Option<f32>,
    ) -> ContentSlot {
        let mut y = min_y;
        for _ in 0..64 {
            let mut slot = self.bfc.float_context.find_content_slot(
                y + self.y_offset,
                height,
                self.content_box_insets,
                clear,
                after,
            );
            slot.y -= self.y_offset;
            slot.x -= self.insets.left;
            if !self.has_exclusions() {
                return slot;
            }
            let left_bound = slot.x + self.insets.left;
            let right_bound = left_bound + slot.width;
            let abs_y = slot.y + self.y_offset;
            let slots = self.bfc.float_context.exclusion_slots(abs_y, height, left_bound, right_bound);
            if let Some((abs_x, w)) = slots.into_iter().find(|&(ax, w)| {
                let lx = ax - self.insets.left;
                w > 0.0 && min_x.is_none_or(|mx| lx >= mx - 0.01)
            }) {
                let ex_end = self
                    .bfc
                    .float_context
                    .next_exclusion_end_y(abs_y, height)
                    .map_or(f32::INFINITY, |b| b - self.y_offset - slot.y);
                return ContentSlot {
                    segment_id: Some(slot.segment_id.unwrap_or(0)),
                    x: abs_x - self.insets.left,
                    y: slot.y,
                    width: w,
                    height: slot.height.min(ex_end.max(0.0)),
                };
            }
            let next_ex = self
                .bfc
                .float_context
                .next_exclusion_end_y(abs_y, height)
                .map(|b| b - self.y_offset);
            let next_float = if slot.height.is_finite() { Some(slot.y + slot.height) } else { None };
            let next_y = match (next_ex, next_float) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => return slot,
            };
            if next_y <= y {
                return slot;
            }
            y = next_y;
            min_x = None;
        }
        ContentSlot {
            segment_id: None,
            x: self.content_box_insets.left - self.insets.left,
            y,
            width: 0.0,
            height: f32::INFINITY,
        }
    }

    /// Search for a space suitable for laying out a box that establishes an independent
    /// formatting context (whose border box must not overlap floats)
    pub fn find_bfc_slot(
        &self,
        min_y: f32,
        min_height: f32,
        margins: FloatInsets,
        direction: Direction,
        clear: Clear,
        after: Option<usize>,
        clear_limit: Option<f32>,
    ) -> BfcSlot {
        let mut slot = self.bfc.float_context.find_bfc_slot_with_limit(
            min_y + self.y_offset,
            min_height,
            self.content_box_insets,
            margins,
            direction,
            clear,
            after,
            clear_limit,
        );
        slot.y -= self.y_offset;
        slot.x -= self.insets.left;
        slot
    }

    /// pyro: marks floats placed since `mark` whose top is at or past `min_y` as parallel-flow floats.
    pub fn mark_parallel_floats_from(&mut self, mark: FloatMark, min_y: f32) {
        self.bfc.float_context.mark_parallel_floats_from(mark.left, mark.right, min_y);
    }

    /// pyro: extra height skipped by a fragmentable BFC root across impassable subsequent-column floats.
    pub fn parallel_float_skip_height(&self, start_y: f32, height: f32, min_width: f32, col_end: f32) -> f32 {
        self.bfc.float_context.parallel_float_skip_height(start_y + self.y_offset, height, min_width, col_end)
    }

    /// pyro: parent-BFC float exclusions after `col_end`, in child border-box coordinates.
    #[cfg(feature = "float_layout")]
    pub fn parallel_exclusions(
        &self,
        start_x: f32,
        start_y: f32,
        width: f32,
        definite_width: Option<f32>,
        col_end: f32,
    ) -> Vec<(f32, f32, f32, f32, bool)> {
        self.bfc.float_context.parallel_exclusions(
            start_x + self.insets.left,
            start_y + self.y_offset,
            width,
            definite_width,
            col_end,
        )
    }

    /// pyro: end of the fragmentainer (in root BFC coordinates) containing local `y`, when laying
    /// out a multicol strip under a definite fragmentainer height.
    pub fn fragmentainer_end(&self, y: f32) -> Option<f32> {
        let (top, height) = self.bfc.fragmentainer?;
        if height <= 0.0 {
            return None;
        }
        let rel = (y + self.y_offset - top).max(0.0);
        Some(top + ((rel / height + 1e-4).floor() + 1.0) * height)
    }

    /// pyro: `(first_col_end_rel, col_height)` for a child starting at `y`, when laying out a
    /// multicol strip under a definite fragmentainer height.
    pub fn fragmentainer_band(&self, y: f32) -> Option<(f32, f32)> {
        let (_, height) = self.bfc.fragmentainer?;
        let col_end = self.fragmentainer_end(y)?;
        Some((col_end - (y + self.y_offset), height))
    }

    /// pyro: lowest `bottom > y` among `WrapFlow::Clear` exclusions overlapping `[y, y + height)`.
    pub fn next_clear_exclusion_end_y(&self, y: f32, height: f32) -> Option<f32> {
        self.bfc.float_context.next_clear_exclusion_end_y(y + self.y_offset, height).map(|b| b - self.y_offset)
    }

    /// Get the bottom of lowest relevant float for the specific clear property before `before_y`
    pub fn cleared_threshold_before(&self, clear: Clear, before_y: Option<f32>) -> Option<f32> {
        self.bfc.float_context.cleared_threshold_before(clear, before_y).map(|threshold| threshold - self.y_offset)
    }

    /// Get the bottom of lowest relevant float for the specific clear property
    pub fn cleared_threshold(&self, clear: Clear) -> Option<f32> {
        self.bfc.float_context.cleared_threshold(clear).map(|threshold| threshold - self.y_offset)
    }

    /// Whether a float that is adjoining the current margin-collapse strut has been placed
    /// on the side(s) relevant to the passed clear property
    pub fn has_adjoining_float(&self, clear: Clear) -> bool {
        match clear {
            Clear::Left => self.adjoining_floats[0],
            Clear::Right => self.adjoining_floats[1],
            Clear::Both => self.adjoining_floats[0] || self.adjoining_floats[1],
            Clear::None => false,
        }
    }

    /// Merge adjoining float flags propagated from a child block into this block's flags
    fn merge_adjoining_floats(&mut self, flags: [bool; 2]) {
        self.adjoining_floats[0] |= flags[0];
        self.adjoining_floats[1] |= flags[1];
    }

    /// Record that in-flow content has been committed within this block, resolving the position of
    /// the current margin-collapse strut. Floats placed before this point no longer adjoin the
    /// current strut. The flags for the block's top strut are frozen at the first commit.
    fn commit_strut(&mut self) {
        if self.top_adjoining_floats.is_none() {
            self.top_adjoining_floats = Some(self.adjoining_floats);
        }
        self.adjoining_floats = [false, false];
    }

    /// The adjoining float flags for this block's top margin strut: floats placed while the
    /// position of the block's top strut was still unresolved
    fn top_adjoining_floats(&self) -> [bool; 2] {
        self.top_adjoining_floats.unwrap_or(self.adjoining_floats)
    }

    /// Update the height that descendent floats consume with the height that floats consume
    /// within a particular child (`child_contribution` is relative to this block's border-top)
    pub fn add_child_floated_content_height_contribution(&mut self, child_contribution: f32) {
        self.float_content_contribution = self.float_content_contribution.max(child_contribution);
    }

    /// Returns the height that descendent floats consume
    pub fn floated_content_height_contribution(&self) -> f32 {
        self.float_content_contribution
    }
}

#[cfg(not(feature = "float_layout"))]
impl BlockContext<'_> {
    #[inline(always)]
    /// Returns the height that descendent floats consume (always 0.0 when the float feature is disabled)
    fn float_content_contribution(&self) -> f32 {
        0.0
    }
}

use super::common::alignment::{apply_alignment_fallback, child_first_baseline, compute_alignment_offset};
#[cfg(feature = "content_size")]
use super::common::scrollable_overflow::{
    compute_scrollable_overflow_contribution, finalize_scrollable_overflow, ScrollableOverflowContainer,
};
use super::common::sizing_keyword::{resolve_sizing_keyword, SizingKeywordResolution};

/// Per-child data that is accumulated and modified over the course of the layout algorithm
struct BlockItem {
    /// The identifier for the associated node
    node_id: NodeId,

    /// The "source order" of the item. This is the index of the item within the children iterator,
    /// and controls the order in which the nodes are placed
    order: u32,

    /// Items that are tables don't have stretch sizing applied to them
    is_table: bool,

    /// Compressible replaced items resolve an auto width to their intrinsic size rather than
    /// being stretch-sized <https://www.w3.org/TR/CSS22/visudet.html#block-replaced-width>
    is_compressible_replaced: bool,

    /// For compressible replaced items, the cap on their min-content contribution from a
    /// percentage `width` or `max-width` resolved against zero
    /// <https://drafts.csswg.org/css-sizing-3/#replaced-percentage-min-contribution>
    min_content_width_cap: Option<f32>,

    /// Whether the child is a non-independent block or inline node
    is_in_same_bfc: bool,

    #[cfg(feature = "float_layout")]
    /// The `float` style of the node
    float: Float,
    #[cfg(feature = "float_layout")]
    /// The `clear` style of the node
    clear: Clear,
    #[cfg(feature = "float_layout")]
    /// The `wrap-flow` style of the node
    wrap_flow: crate::style::WrapFlow,

    /// The size style of this item. Used to detect and resolve sizing keywords
    /// (`min-content`, `max-content`, `fit-content`, `fit-content(...)`, and `stretch`).
    /// In the height (block) axis only `stretch` requires resolution: the intrinsic sizing
    /// keywords are all equal to the content size, which is what an auto height already
    /// resolves to.
    size_style: Size<Dimension>,

    /// The base size of this item
    size: Size<Option<f32>>,
    /// pyro: the item's width is its height's through its preferred aspect ratio, with an
    /// automatic minimum: its min-content width, no larger than its `max-width` (css-sizing-4 §5.1).
    min_width_is_content: bool,
    /// pyro: `min-width: calc-size(auto, ...)`, applied to that automatic minimum.
    calc_size_min_width: Option<crate::style::CalcSizeFunction>,
    /// pyro: the item's width is its height's through its preferred aspect ratio.
    width_from_ratio: bool,
    /// pyro: preferred aspect ratio + ratio box inset for transferring a resolved `height: stretch`
    /// to an `auto` width (WPT css-sizing/stretch/aspect-ratio-1).
    stretch_height_ratio: Option<(f32, Size<f32>)>,
    /// pyro: `min-width`/`min-height` and `max-width`/`max-height` that are sizing keywords
    /// (`BlockItemStyle::min_size_keyword`), which `min_size` and `max_size` do not hold.
    min_size_keyword: Size<Dimension>,
    max_size_keyword: Size<Dimension>,
    max_size_calculation: Size<Option<(Dimension, crate::style::CalcSizeFunction)>>,
    box_sizing_adjustment: Size<f32>,
    /// pyro: for an item that is no block container (a flex or grid container) and whose height is
    /// its width's through its preferred aspect ratio, with an automatic minimum: the ratio and
    /// what its box is smaller by than the border box. The item is as tall as its content when
    /// that is taller (no taller than its `max-height`); a block container sees to it itself.
    content_min_height_ratio: Option<(f32, Size<f32>)>,
    /// The minimum allowable size of this item
    min_size: Size<Option<f32>>,
    /// The maximum allowable size of this item
    max_size: Size<Option<f32>>,

    /// The overflow style of the item
    overflow: Point<Overflow>,
    /// The contain style of the item
    contain: Contain,
    /// CSS Rhythm Level 1: `block-step-size` in CSS pixels (`None` for `none`).
    block_step_size: Option<f32>,
    /// pyro: the space the item's scrollbar gutters take in each axis (`CoreStyle::scrollbar_gutter_size`)
    scrollbar_size: Size<f32>,

    /// The position style of the item
    position: Position,
    /// The `direction` style of the item (used to resolve `self-start`/`self-end`)
    direction: Direction,
    /// The `align-self` style of the item (used to derive the static position of out-of-flow items)
    align_self: Option<AlignSelf>,
    /// The `justify-self` style of the item (used to align in-flow items and to derive the static position of
    /// out-of-flow items)
    justify_self: Option<AlignSelf>,
    /// The final offset of this item
    inset: Rect<LengthPercentageAuto>,
    /// The margin of this item
    margin: Rect<LengthPercentageAuto>,
    /// The margin of this item
    padding: Rect<f32>,
    /// The margin of this item
    border: Rect<f32>,
    /// The sum of padding and border for this item
    padding_border_sum: Size<f32>,

    /// The computed border box size of this item
    computed_size: Size<f32>,
    /// The computed "static position" of this item. The static position is the position
    /// taking into account padding, border, margins, and scrollbar_gutters but not inset
    static_position: Point<f32>,
    /// pyro: the item is a block container (no replaced element): its last baseline is its own,
    /// none when it holds no line box.
    is_block_container: bool,
    /// pyro: the item is out of flow and was inline-level before `position` blockified it
    /// (`BlockItemStyle::original_display_is_inline`).
    is_inline_level_oof: bool,
    /// pyro: for such an item, the inline-axis point of its static position: where the content
    /// of a line starting at its place would sit (beside floats, by `text-align`).
    inline_static_x: Option<f32>,
    /// Whether margins can be collapsed through this item
    can_be_collapsed_through: bool,
    /// pyro: for an in-flow item of the same BFC laid out in `RunMode::PerformLayout`, its inputs
    /// and the y offset and insets of its block context: block-end margin trimming lays it out
    /// again with them when its last children's margins collapse with the trimmed margin.
    trim_relayout: Option<(LayoutInput, f32, FloatInsets)>,

    /// Pending layout for in-flow non-floated items. Held back from `set_unrounded_layout` so the
    /// post-loop `align-content` pass in `compute_inner` can shift `location.y` before commit.
    final_layout: Option<Layout>,

    /// Out-of-flow candidates bubbled out of this (in-flow) item's subtree. Anchors are relative
    /// to the item's border box until they are translated at merge time.
    oof_candidates: OofCandidates,
}

/// pyro: the sizes of a box with a preferred aspect ratio (css-sizing-4 §5), as outer sizes.
struct RatioSizes {
    /// `width`/`height`; the axis the ratio gives (from the other one, clamped by its own minimum
    /// and maximum first) is filled in.
    size: Size<Option<f32>>,
    /// `min-width`/`min-height`, and `max-width`/`max-height`. With both sizes `auto` the block
    /// axis' limits are transferred to the inline axis through the ratio: the minimum no larger
    /// than the inline maximum, the maximum no smaller than the inline minimum. Nothing is
    /// transferred into an axis whose size is given.
    min_size: Size<Option<f32>>,
    max_size: Size<Option<f32>>,
    /// The width is the height's through the ratio.
    width_from_ratio: bool,
    /// The height is the width's through the ratio (the used width's, when both are `auto`).
    height_from_ratio: bool,
}

/// pyro: see [`RatioSizes`]. `size`, `min_size` and `max_size` are the resolved style values, in
/// the box `box-sizing` names; `box_sizing_adjustment` makes them outer sizes; `ratio_inset` is what
/// the ratio's box is smaller by than that box (see [`aspect_ratio_inset`]).
fn resolve_sizes_with_aspect_ratio(
    mut size: Size<Option<f32>>,
    mut min_size: Size<Option<f32>>,
    mut max_size: Size<Option<f32>>,
    aspect_ratio: Option<f32>,
    ratio_inset: Size<f32>,
    box_sizing_adjustment: Size<f32>,
    padding_border_size: Size<f32>,
) -> RatioSizes {
    let mut width_from_ratio = false;
    let mut height_from_ratio = false;
    if let Some(ratio) = aspect_ratio {
        // A `border-box` size smaller than the padding and border is as small as they are, and the
        // other axis follows from that (WPT css-sizing `aspect-ratio/box-sizing-squashed`:
        // `height: 20px` with 20px borders and a ratio of 2 is 80 wide, not 40). A `content-box`
        // size is a content size: nothing to floor (its adjustment is the padding and border).
        let floor = Size {
            width: (padding_border_size.width - box_sizing_adjustment.width).max(0.0),
            height: (padding_border_size.height - box_sizing_adjustment.height).max(0.0),
        };
        let to_height = |width: f32| (width.max(floor.width) - ratio_inset.width).max(0.0) / ratio + ratio_inset.height;
        let to_width = |height: f32| (height.max(floor.height) - ratio_inset.height).max(0.0) * ratio + ratio_inset.width;
        match (size.width, size.height) {
            (Some(width), None) => {
                size.height = Some(to_height(width.maybe_clamp(min_size.width, max_size.width)));
                height_from_ratio = true;
            }
            (None, Some(height)) => {
                size.width = Some(to_width(height.maybe_clamp(min_size.height, max_size.height)));
                width_from_ratio = true;
            }
            (None, None) => {
                let transferred_min = min_size.height.map(to_width).map(|min| min.maybe_min(max_size.width));
                let transferred_max = max_size.height.map(to_width).map(|max| max.maybe_max(min_size.width));
                min_size.width = match (min_size.width, transferred_min) {
                    (Some(own), Some(transferred)) => Some(own.max(transferred)),
                    (own, transferred) => own.or(transferred),
                };
                max_size.width = match (max_size.width, transferred_max) {
                    (Some(own), Some(transferred)) => Some(own.min(transferred)),
                    (own, transferred) => own.or(transferred),
                };
                height_from_ratio = true;
            }
            (Some(_), Some(_)) => {}
        }
    }
    RatioSizes {
        size: size.maybe_add(box_sizing_adjustment),
        min_size: min_size.maybe_add(box_sizing_adjustment),
        max_size: max_size.maybe_add(box_sizing_adjustment),
        width_from_ratio,
        height_from_ratio,
    }
}

/// pyro: what the box of a preferred aspect ratio is smaller by than the box `box-sizing` names:
/// nothing, but for `aspect-ratio: auto <ratio>` on a non-replaced box, whose ratio is its content
/// box's whatever `box-sizing` says (css-sizing-4 §5.1).
#[inline]
fn aspect_ratio_inset(style: &impl CoreStyle, padding_border_size: Size<f32>) -> Size<f32> {
    if style.aspect_ratio_of_content_box() && style.box_sizing() == BoxSizing::BorderBox {
        padding_border_size
    } else {
        Size::ZERO
    }
}

/// Computes the layout of [`LayoutPartialTree`] according to the block layout algorithm
pub fn compute_block_layout(
    tree: &mut impl LayoutBlockContainer,
    node_id: NodeId,
    inputs: LayoutInput,
    block_ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    let LayoutInput { known_dimensions, parent_size, run_mode, .. } = inputs;
    let style = tree.get_block_container_style(node_id);

    // Pull these out earlier to avoid borrowing issues
    let overflow = style.overflow();
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let contain = style.contain();
    // css-align-3 §5.1.1: a non-`normal` `align-content` makes a block container establish an
    // independent formatting context. <https://drafts.csswg.org/css-align-3/#distribution-block>
    // Layout and paint containment also establish an independent formatting context.
    // <https://drafts.csswg.org/css-contain-2/#containment-layout>
    let establishes_new_bfc = is_scroll_container
        || style.align_content().keyword != AlignContentKeyword::Normal
        || contain.establishes_independent_formatting_context()
        || style.establishes_independent_formatting_context();
    let aspect_ratio = style.aspect_ratio();
    let padding = style.padding().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis)) + inputs.extra_padding;
    let border = style.border().resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let padding_border_size = (padding + border).sum_axes();
    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_size } else { Size::ZERO };

    // pyro: css-sizing-4 §5 ([`RatioSizes`])
    let ratio_inset = if aspect_ratio.is_some() {
        aspect_ratio_inset(&style, padding_border_size)
    } else {
        Size::ZERO
    };
    let sizes = resolve_sizes_with_aspect_ratio(
        style.size().maybe_resolve(parent_size, |val, basis| tree.calc(val, basis)),
        crate::util::maybe_resolve_min_size(style.min_size(), parent_size, |val, basis| tree.calc(val, basis)),
        resolve_block_maximum(&style, parent_size, |val, basis| tree.calc(val, basis)),
        aspect_ratio,
        ratio_inset,
        box_sizing_adjustment,
        padding_border_size,
    );
    let (min_size, max_size) = (sizes.min_size, sizes.max_size);
    let mut clamped_style_size = if inputs.sizing_mode == SizingMode::InherentSize {
        sizes.size.maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let is_compressible_replaced = style.is_compressible_replaced();
    let width_min_is_content = sizes.width_from_ratio
        && inputs.sizing_mode == SizingMode::InherentSize
        && known_dimensions.width.is_none()
        && !overflow.x.is_scroll_container()
        && style.min_size().width.is_auto()
        && !is_compressible_replaced;

    drop(style);

    // If both min and max in a given axis are set and max <= min then this determines the size in that axis
    let min_max_definite_size = min_size.zip_map(max_size, |min, max| match (min, max) {
        (Some(min), Some(max)) if max <= min => Some(min),
        _ => None,
    });

    // pyro: a height that is the width's through the aspect ratio is not known here: the box's
    // layout derives it from its used width, and its content can make it taller (the automatic
    // minimum size, css-sizing-4 §5.1).
    // A content-size measure (a flex item's flex base size) follows the ratio too: the
    // max-content height of a box of `min-width: 100px; aspect-ratio: 1` is 100px (WPT
    // css-sizing `flex-aspect-ratio-034..037`).
    let height_follows_ratio = sizes.height_from_ratio
        && known_dimensions.height.is_none()
        && min_max_definite_size.height.is_none();
    if height_follows_ratio {
        clamped_style_size.height = None;
    }
    let width_min_ratio = (width_min_is_content && min_max_definite_size.width.is_none())
        .then(|| clamped_style_size.width.take())
        .flatten();
    let child_style = tree.get_block_child_style(node_id);
    // pyro: when `width` is `auto` and derived from a definite `height` through `aspect-ratio`,
    // keep `clamped_style_size.width` unset for non-scroll-containers with `min-width: auto` so
    // `compute_inner` applies the automatic minimum size from content (CSS Sizing 4 §5.1).
    let width_follows_ratio = sizes.width_from_ratio
        && known_dimensions.width.is_none()
        && min_max_definite_size.width.is_none()
        && inputs.sizing_mode == SizingMode::InherentSize
        && !overflow.x.is_scroll_container()
        && !is_compressible_replaced
        && child_style.min_size().width.is_auto()
        && child_style.min_size_keyword().width.is_auto();
    drop(child_style);
    if width_follows_ratio {
        clamped_style_size.width = None;
    }
    let content_keyword = |keyword: Dimension| keyword.is_sizing_keyword() && !keyword.is_stretch();
    let (own_min_h, own_max_h) = tree.get_block_container_style(node_id).own_height_keywords();
    let has_height_content_keyword = !height_follows_ratio
        && (content_keyword(own_min_h) || content_keyword(own_max_h))
        && inputs.sizing_mode == SizingMode::InherentSize
        && known_dimensions.height.is_none();

    let styled_based_known_dimensions =
        known_dimensions.or(min_max_definite_size).or(clamped_style_size).maybe_max(padding_border_size);

    // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
    // is ComputeSize (and thus the container's size is all that we're interested in)
    if run_mode == RunMode::ComputeSize {
        if !has_height_content_keyword {
            if let Size { width: Some(width), height: Some(height) } = styled_based_known_dimensions {
                return LayoutOutput::from_outer_size(Size { width, height });
            }
        }

        // We can also short-circuit if the width is known and only the width has been requested.
        if inputs.axis == RequestedAxis::Horizontal {
            if let Some(width) = styled_based_known_dimensions.width {
                return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
            }
        }
    }

    // Unwrap the block formatting context if one was passed, or else create a new one
    debug_log!("BLOCK");
    let mut output = match block_ctx {
        Some(inherited_bfc) if !establishes_new_bfc => compute_inner(
            tree,
            node_id,
            LayoutInput { known_dimensions: styled_based_known_dimensions, ..inputs },
            height_follows_ratio,
            has_height_content_keyword,
            width_min_ratio,
            inherited_bfc,
        ),
        _ => compute_inner_in_new_bfc(
            tree,
            node_id,
            LayoutInput { known_dimensions: styled_based_known_dimensions, ..inputs },
            height_follows_ratio,
            has_height_content_keyword,
            width_min_ratio,
        ),
    };

    // Layout containment suppresses the box's baseline for baseline-alignment purposes
    if contain.suppresses_baseline() {
        output.baselines = Baselines::NONE;
    }

    output
}

/// [`compute_inner`] for a box that establishes a block formatting context.
// pyro: not inlined, so the formatting context is not part of the frame of
// `compute_block_layout` for the boxes that join their parent's (that frame is on the stack once
// per tree level of a recursive layout).
#[inline(never)]
fn compute_inner_in_new_bfc(
    tree: &mut impl LayoutBlockContainer,
    node_id: NodeId,
    inputs: LayoutInput,
    height_follows_ratio: bool,
    has_height_content_keyword: bool,
    width_min_ratio: Option<f32>,
) -> LayoutOutput {
    let mut root_bfc = BlockFormattingContext::new();
    #[cfg(feature = "float_layout")]
    {
        root_bfc.fragmentainer = tree.block_container_fragmentainer(node_id);
        for (left, right, top, bottom, clear_full) in tree.take_parallel_exclusions(node_id) {
            root_bfc.float_context.add_exclusion(super::float::ExclusionRect {
                left,
                right,
                top,
                bottom,
                wrap_flow: if clear_full { crate::style::WrapFlow::Clear } else { crate::style::WrapFlow::Both },
                is_rtl: false,
            });
        }
    }
    let mut root_ctx = root_bfc.root_block_context();
    compute_inner(tree, node_id, inputs, height_follows_ratio, has_height_content_keyword, width_min_ratio, &mut root_ctx)
}

/// Computes the layout of [`LayoutBlockContainer`] according to the block layout algorithm
fn compute_inner(
    tree: &mut impl LayoutBlockContainer,
    node_id: NodeId,
    inputs: LayoutInput,
    // pyro: the height is the used width's through the preferred aspect ratio (css-sizing-4 §5).
    height_follows_ratio: bool,
    has_height_content_keyword: bool,
    width_min_ratio: Option<f32>,
    #[allow(unused_mut)] mut block_ctx: &mut BlockContext<'_>,
) -> LayoutOutput {
    let LayoutInput {
        known_dimensions, parent_size, available_space, run_mode, vertical_margins_are_collapsible, ..
    } = inputs;

    let style = tree.get_block_container_style(node_id);
    let raw_padding = style.padding();
    let raw_border = style.border();
    let raw_margin = style.margin();
    let aspect_ratio = style.aspect_ratio();
    let padding = raw_padding.resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    let border = raw_border.resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
    // pyro: a box that is no containing block lays its children out in its containing block's
    // direction (`block_container_direction`).
    let direction = tree.block_container_direction(node_id).unwrap_or_else(|| style.direction());

    // Scrollbar gutters are reserved when the `overflow` property is set to `Overflow::Scroll`.
    // However, the axis are switched (transposed) because a node that scrolls vertically needs
    // *horizontal* space to be reserved for a scrollbar
    // pyro: `CoreStyle::scrollbar_gutter` (which edges, and classic scrollbars' `overflow: auto` and
    // `scrollbar-gutter`).
    let scrollbar_gutter = {
        let gutter = style.scrollbar_gutter();
        // The vertical scrollbar of a box laid out in its containing block's direction (an anonymous box).
        match (direction, style.direction()) {
            (Direction::Ltr, Direction::Rtl) | (Direction::Rtl, Direction::Ltr) => Rect { left: gutter.right, right: gutter.left, ..gutter },
            _ => gutter,
        }
    };
    let padding_border = padding + border;
    let padding_border_size = padding_border.sum_axes();
    let content_box_inset = padding_border + scrollbar_gutter;

    // Apply content box inset
    #[cfg(feature = "float_layout")]
    block_ctx.apply_content_box_inset(FloatInsets::new(content_box_inset.left, content_box_inset.right));

    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_size } else { Size::ZERO };
    // pyro: css-sizing-4 §5 ([`RatioSizes`])
    let ratio_inset = if aspect_ratio.is_some() {
        aspect_ratio_inset(&style, padding_border_size)
    } else {
        Size::ZERO
    };
    let mut raw_min_size =
        crate::util::maybe_resolve_min_size(style.min_size(), parent_size, |val, basis| tree.calc(val, basis));
    let mut raw_max_size = resolve_block_maximum(&style, parent_size, |val, basis| tree.calc(val, basis));
    if inputs.sizing_mode == SizingMode::ContentSize {
        match inputs.axis {
            RequestedAxis::Horizontal => {
                raw_min_size.width = None;
                raw_max_size.width = None;
            }
            RequestedAxis::Vertical => {
                raw_min_size.height = None;
                raw_max_size.height = None;
            }
            RequestedAxis::Both => {
                raw_min_size = Size::NONE;
                raw_max_size = Size::NONE;
            }
        }
    }
    let sizes = resolve_sizes_with_aspect_ratio(
        style.size().maybe_resolve(parent_size, |val, basis| tree.calc(val, basis)),
        raw_min_size,
        raw_max_size,
        aspect_ratio,
        ratio_inset,
        box_sizing_adjustment,
        padding_border_size,
    );
    let (size, mut min_size, max_size) = (sizes.size, sizes.min_size, sizes.max_size);
    // pyro: the quirky html and body fill the viewport (`block_container_fill_height`)
    let fill_height = if inputs.sizing_mode == SizingMode::InherentSize && size.height.is_none() {
        tree.block_container_fill_height(node_id, parent_size)
    } else {
        None
    };
    if let Some(fill) = fill_height {
        min_size.height = Some(min_size.height.map_or(fill, |min| min.max(fill)));
    }
    // pyro: the height the aspect ratio gives a border box of a width, between `min-height` and
    // `max-height`, when the height follows the ratio.
    let ratio_height = |outer_width: f32| -> Option<f32> {
        let ratio = aspect_ratio.filter(|_| height_follows_ratio)?;
        let ratio_box_inset = box_sizing_adjustment + ratio_inset;
        let height = (outer_width - ratio_box_inset.width).max(0.0) / ratio + ratio_box_inset.height;
        Some(height.maybe_clamp(min_size.height, max_size.height))
    };
    // pyro: the automatic minimum size in the block axis of a box whose height follows its ratio is
    // its content height (css-sizing-4 §5.1), unless it is a scroll container.
    let calc_size_min_height = style.calc_size_min().height;
    // pyro: `min-height`/`max-height` content keywords (`min-content`, `max-content`,
    // `fit-content`): the content height, applied to the box's own height below. A block-level
    // box's parent applies them too (`block_item_known_dimensions`); an atomic inline, a float or
    // an out-of-flow box has only this (WPT css-sizing `hori-block-size-*-with-min-or-max-content`).
    let content_keyword = |keyword: Dimension| keyword.is_sizing_keyword() && !keyword.is_stretch();
    let height_keywords = {
        let (min, max) = style.own_height_keywords();
        // pyro: a height the preferred aspect ratio gives from the width is the box's intrinsic
        // height: its content does not change it (WPT css-sizing `aspect-ratio/intrinsic-size-010`)
        (content_keyword(min) && !height_follows_ratio, content_keyword(max) && !height_follows_ratio)
    };
    // pyro: (a `min-height` keyword reads as `auto` in `min_size`)
    let min_height_is_content = height_follows_ratio
        && style.min_size().height.is_auto()
        && style.own_height_keywords().0.is_auto()
        && !style.overflow().y.is_scroll_container();

    // css-sizing-4: a definite size in one axis transfers through `aspect-ratio`
    // to make the other definite. Deriving it from `known_dimensions` self-gates
    // the transfer — a block parent fills an axis only when it's a real
    // constraint (e.g. the stretched width at final layout) and leaves it None
    // while probing intrinsic sizes, so measure passes stay content-based. Only a
    // newly-filled axis is adopted (and clamped); an incoming known size is left
    // as the parent resolved it (re-clamping would undo padding/border overrides).
    let input_width_none = known_dimensions.width.is_none();
    let known_dimensions = if height_follows_ratio {
        // pyro: the height is settled once the content is laid out
        known_dimensions
    } else {
        // pyro: through the box the ratio is between (`ratio_inset` + `box_sizing_adjustment`
        // from the border box; WPT css-sizing `flex-aspect-ratio-025` `auto 19/1`)
        let inset = box_sizing_adjustment + ratio_inset;
        let derived = known_dimensions
            .maybe_sub(inset)
            .map(|size| size.map(|size| size.max(0.0)))
            .maybe_apply_aspect_ratio(aspect_ratio)
            .maybe_add(inset)
            .maybe_clamp(min_size, max_size);
        Size {
            width: if width_min_ratio.is_some() { known_dimensions.width } else { known_dimensions.width.or(derived.width) },
            height: known_dimensions.height.or(derived.height),
        }
    };
    let width_from_ratio = input_width_none && known_dimensions.width.is_some();
    let percentage_basis_dimensions = Size {
        width: known_dimensions.width,
        height: known_dimensions
            .height
            .filter(|_| inputs.known_dimensions_are_definite.height)
            // pyro: a known height that is no basis (a table cell's stretched height): the box's own
            // `height` is (`LayoutInput::known_dimensions_are_definite`).
            .or_else(|| {
                (known_dimensions.height.is_some()
                    && !inputs.known_dimensions_are_definite.height
                    && inputs.sizing_mode == SizingMode::InherentSize
                    && tree.block_container_restricts_percent_scrollers(node_id))
                    .then(|| size.height.maybe_clamp(min_size.height, max_size.height))
                    .flatten()
            })
            // pyro: percentages resolve against the height the ratio gives
            .or_else(|| known_dimensions.width.and_then(ratio_height)),
    };
    let container_content_box_size = percentage_basis_dimensions.maybe_sub(content_box_inset.sum_axes());

    let overflow = style.overflow();
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let establishes_new_bfc = is_scroll_container
        || style.align_content().keyword != AlignContentKeyword::Normal
        || style.contain().establishes_independent_formatting_context()
        || style.establishes_independent_formatting_context();
    // pyro: a `line-clamp` container (see below).
    let own_formatting_context = style.establishes_independent_formatting_context();

    // Determine margin collapsing behaviour
    //
    // Whether a child's margins could collapse through each of this box's block-axis edges: the
    // box does not establish a new BFC and has neither border nor padding on that side.
    let children_margins_adjoin_own_edges = Line {
        start: vertical_margins_are_collapsible.start
            && !establishes_new_bfc
            && !style.position().is_out_of_flow()
            && padding.top == 0.0
            && border.top == 0.0,
        end: vertical_margins_are_collapsible.end
            && !establishes_new_bfc
            && !style.position().is_out_of_flow()
            && padding.bottom == 0.0
            && border.bottom == 0.0,
    };
    let own_margins_collapse_with_children = Line {
        start: children_margins_adjoin_own_edges.start,
        end: children_margins_adjoin_own_edges.end && size.height.is_none(),
    };
    let has_styles_preventing_being_collapsed_through = !style.is_block()
        || block_ctx.is_bfc_root()
        || establishes_new_bfc
        || style.position().is_out_of_flow()
        || padding.top > 0.0
        || padding.bottom > 0.0
        || border.top > 0.0
        || border.bottom > 0.0;

    let text_align = style.text_align();
    // pyro: where `text-align` puts the content of a line (`BlockContainerStyle::text_align_edge`).
    let line_edge = style.text_align_edge();
    let align_content = style.align_content();
    let justify_items = style.justify_items();
    // pyro: `margin-trim`
    let margin_trim = style.margin_trim();
    let min_width_is_content = width_from_ratio
        && !overflow.x.is_scroll_container()
        && inputs.sizing_mode == SizingMode::InherentSize
        && style.min_size().width.is_auto()
        && !style.is_compressible_replaced();
    drop(style);
    let min_width_is_content =
        min_width_is_content && tree.get_block_child_style(node_id).min_size_keyword().width.is_auto();

    // 1. Generate items
    let (mut items, has_hidden_children) = generate_item_list(tree, node_id, container_content_box_size);

    // 2. Compute container width
    let container_outer_width = if let Some(width) = known_dimensions.width {
        if min_width_is_content {
            let percentage_height = percentage_basis_dimensions
                .height
                .or(container_content_box_size.height);
            let min_content = determine_content_based_container_width(tree, &items, AvailableSpace::MinContent, percentage_height)
                + content_box_inset.horizontal_axis_sum();
            width.max(min_content.maybe_min(max_size.width))
        } else {
            width
        }
    } else {
        let intrinsic_width = if items.is_empty() && width_min_ratio.is_none() {
            content_box_inset.horizontal_axis_sum()
        } else {
            let available_width = if width_min_ratio.is_some() {
                AvailableSpace::MinContent
            } else {
                available_space.width.maybe_sub(content_box_inset.horizontal_axis_sum())
            };
            // pyro: percentage heights in the children resolve against a definite height of the
            // container in this pass too, as at final layout (a float of `height: 100px` around a
            // `height: 100%` canvas is as wide as the canvas there; WPT css-sizing
            // `intrinsic-percent-replaced-*`).
            let percentage_height = percentage_basis_dimensions
                .height
                .or(if inputs.sizing_mode == SizingMode::InherentSize || height_keywords.0 || height_keywords.1 {
                    size.height.maybe_max(min_size.height)
                } else {
                    None
                })
                // pyro: the quirky html and body (their filled height)
                .or(fill_height)
                .or(if tree.block_container_passes_percentage_height(node_id) { parent_size.height } else { None })
                // pyro: a multi-column strip's or a table cell's (`block_container_percentage_height`)
                .or_else(|| tree.block_container_percentage_height(node_id))
                .maybe_sub(content_box_inset.vertical_axis_sum());
            determine_content_based_container_width(tree, &items, available_width, percentage_height)
                + content_box_inset.horizontal_axis_sum()
        };
        // pyro: a content size ignores the box's own `min-width`/`max-width`, as inline layout's
        // does (a flex base size is the content's, `max-width` clamps the hypothetical size only;
        // WPT css-flexbox `flex-base-size-ignores-max-width`)
        // (a box with a ratio keeps them: its height follows the width they give)
        let (min_width, max_width) = match inputs.sizing_mode {
            SizingMode::ContentSize if aspect_ratio.is_none() => (None, None),
            _ => (min_size.width.maybe_max(width_min_ratio).or(width_min_ratio), max_size.width),
        };
        intrinsic_width.maybe_clamp(min_width, max_width).maybe_max(Some(padding_border_size.width))
    };

    // Short-circuit if computing size and both dimensions known
    if !has_height_content_keyword {
        if let (RunMode::ComputeSize, Some(container_outer_height)) = (run_mode, known_dimensions.height) {
            return LayoutOutput::from_outer_size(Size { width: container_outer_width, height: container_outer_height });
        }
    }

    // We can also short-circuit if the width is known and only the width has been requested.
    if run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
        return LayoutOutput::from_outer_size(Size { width: container_outer_width, height: 0.0 });
    }

    // pyro: a width the content gave (a float's or an inline-block's shrink-to-fit width) is
    // the basis of the children's percentages from here on, as a given one is: their sizes
    // were resolved without it (`min-width: 200%` in a float did nothing; WPT css-sizing
    // `intrinsic-percent-non-replaced-*`).
    if container_content_box_size.width.is_none() && !items.is_empty() {
        let inner_width = (container_outer_width - content_box_inset.horizontal_axis_sum()).max(0.0);
        (items, _) = generate_item_list(
            tree,
            node_id,
            Size { width: Some(inner_width), height: container_content_box_size.height },
        );
    }

    // Under `SizingMode::ContentSize` the container's own `height`/`min-height` are ignored,
    // so they cannot serve as the percentage basis for children either
    // (https://drafts.csswg.org/css-flexbox/#min-size-auto: the content size suggestion
    // must not be influenced by the item's specified height).
    let container_own_resolution_height = percentage_basis_dimensions
        .height
        // pyro
        .or_else(|| ratio_height(container_outer_width))
        .or(if inputs.sizing_mode == SizingMode::InherentSize || height_keywords.0 || height_keywords.1 {
            size.height.maybe_max(min_size.height)
        } else {
            None
        })
        // pyro: the quirky html and body (their filled height)
        .or(fill_height)
        // pyro: a multi-column container's strip (the column height).
        .or_else(|| tree.block_container_percentage_height(node_id));
    let container_percentage_resolution_height = container_own_resolution_height
        // pyro: a box that is no containing block (an inline box laid out around its blocks)
        // or a quirks-mode auto-height block hands its own containing block's height on.
        .or(if tree.block_container_passes_percentage_height(node_id) { parent_size.height } else { None });
    let container_stretch_resolution_height = container_own_resolution_height
        .or(if tree.block_container_passes_stretch_height(node_id) { parent_size.height } else { None });

    // 3. Perform final item layout and return content height
    //
    // Percentage padding and borders resolve against the *containing block's* width
    // (`parent_size`), not the box's own width. These only differ when the box has a
    // non-stretch width. Fall back to the box's own width when the parent size is
    // unknown (e.g. at the root of the layout tree).
    let percentage_resolution_width = parent_size.width.unwrap_or(container_outer_width);
    let resolved_padding =
        raw_padding.resolve_or_zero(Some(percentage_resolution_width), |val, basis| tree.calc(val, basis));
    let resolved_border =
        raw_border.resolve_or_zero(Some(percentage_resolution_width), |val, basis| tree.calc(val, basis));
    let resolved_content_box_inset = resolved_padding + resolved_border + scrollbar_gutter;

    // pyro: a fieldset's rendered legend (HTML § 15.3.13) is out of the flow of its content: laid out
    // shrink-to-fit at the start of its inline axis (its auto margins align it), its margin box centred
    // on the block-start border; the content starts below whichever of the border and the legend is
    // taller (as Chromium: the anonymous fieldset content box). Put back among the items once they are
    // laid out, its layout set (`block_child_is_rendered_legend`).
    let mut content_box_inset = content_box_inset;
    let mut resolved_content_box_inset = resolved_content_box_inset;
    let mut rendered_legend: Option<(usize, BlockItem)> = None;
    if let Some(index) = items
        .iter()
        .position(|item| !item.position.is_out_of_flow() && item.float == Float::None)
        .filter(|&index| tree.block_child_is_rendered_legend(items[index].node_id))
    {
        let mut legend = items.remove(index);
        let inner_width = (container_outer_width - resolved_content_box_inset.horizontal_axis_sum()).max(0.0);
        let margin: Rect<Option<f32>> = Rect {
            left: legend.margin.left.maybe_resolve(Some(inner_width), |val, basis| tree.calc(val, basis)),
            right: legend.margin.right.maybe_resolve(Some(inner_width), |val, basis| tree.calc(val, basis)),
            top: legend.margin.top.maybe_resolve(Some(inner_width), |val, basis| tree.calc(val, basis)),
            bottom: legend.margin.bottom.maybe_resolve(Some(inner_width), |val, basis| tree.calc(val, basis)),
        };
        let (margin_left, margin_right) = (margin.left.unwrap_or(0.0), margin.right.unwrap_or(0.0));
        let available = (inner_width - margin_left - margin_right).max(0.0);
        // pyro: a percentage block size of the legend resolves against the fieldset's content box
        // (its item size already did; WPT `fieldset-percentage-block-size`).
        let parent = Size { width: Some(inner_width), height: container_content_box_size.height };
        let known_height = legend.size.height.maybe_clamp(legend.min_size.height, legend.max_size.height);
        let width = match legend.size.width {
            Some(width) => width,
            None => {
                let mut measure = |space: AvailableSpace| {
                    tree.measure_child_size(
                        legend.node_id,
                        Size::NONE,
                        parent,
                        Size { width: space, height: AvailableSpace::MaxContent },
                        SizingMode::InherentSize,
                        crate::AbsoluteAxis::Horizontal,
                        Line::FALSE,
                    )
                };
                let min_content = measure(AvailableSpace::MinContent);
                let max_content = measure(AvailableSpace::MaxContent);
                max_content.min(available).max(min_content)
            }
        }
        .maybe_clamp(legend.min_size.width, legend.max_size.width)
        .max(legend.padding_border_sum.width);
        let mut output = tree.compute_child_layout(
            legend.node_id,
            LayoutInput {
                run_mode,
                sizing_mode: SizingMode::InherentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(width), height: known_height },
                known_dimensions_are_definite: Size { width: true, height: known_height.is_some() },
                parent_size: parent,
                available_space: Size { width: AvailableSpace::Definite(width), height: AvailableSpace::MaxContent },
                vertical_margins_are_collapsible: Line::FALSE,
                extra_padding: Rect::ZERO,
            },
        );
        let (margin_top, margin_bottom) = (margin.top.unwrap_or(0.0), margin.bottom.unwrap_or(0.0));
        let outer_height = output.size.height + margin_top + margin_bottom;
        let free = (inner_width - width - margin_left - margin_right).max(0.0);
        let rtl = direction == Direction::Rtl;
        let justify = legend.justify_self.map(|justify| justify.keyword);
        let start_offset = match (justify, margin.left.is_none(), margin.right.is_none()) {
            // (`justify-self`, which a legend's `align` gives it)
            (Some(AlignItemsKeyword::Center), _, _) => free / 2.0,
            (Some(AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd | AlignItemsKeyword::SelfEnd), _, _) => {
                if rtl { 0.0 } else { free }
            }
            (Some(AlignItemsKeyword::Start | AlignItemsKeyword::FlexStart | AlignItemsKeyword::SelfStart), _, _) => {
                if rtl { free } else { 0.0 }
            }
            (_, left_auto, right_auto) => match (left_auto, right_auto) {
            (true, true) => free / 2.0,
            (true, false) => free,
            (false, true) => 0.0,
            (false, false) if rtl => free,
            (false, false) => 0.0,
            },
        };
        let box_end = resolved_border.top.max(outer_height);
        let ideal_y = (resolved_border.top - output.size.height) / 2.0;
        let location = Point {
            x: resolved_border.left + resolved_padding.left + margin_left + start_offset,
            y: ideal_y.clamp(margin_top, box_end - output.size.height - margin_bottom),
        };
        legend.final_layout = Some(Layout {
            order: legend.order,
            size: output.size,
            #[cfg(feature = "content_size")]
            scrollable_overflow_rect: output.scrollable_overflow_rect,
            scrollbar_size: legend.scrollbar_size,
            location,
            padding: legend.padding,
            border: legend.border,
            margin: Rect { left: margin_left, right: margin_right, top: margin_top, bottom: margin_bottom },
        });
        legend.oof_candidates = output.oof_candidates.take();
        let extra = (outer_height - resolved_border.top).max(0.0);
        content_box_inset.top += extra;
        resolved_content_box_inset.top += extra;
        // pyro: with a definite block size, the legend's spill past the border comes out of the
        // content box (HTML § 15.3.13): percentage heights in the content resolve against what is
        // left of it, at least zero (WPT `fieldset-block-size`). Its items were resolved without it.
        if let (true, Some(height)) = (extra > 0.0, container_content_box_size.height) {
            let inner_width = (container_outer_width - content_box_inset.horizontal_axis_sum()).max(0.0);
            let basis = Size { width: Some(inner_width), height: Some((height - extra).max(0.0)) };
            let (mut regenerated, _) = generate_item_list(tree, node_id, basis);
            if index < regenerated.len() {
                regenerated.remove(index);
                items = regenerated;
            }
        }
        rendered_legend = Some((index, legend));
    }

    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let (
        mut inflow_overflow_rect,
        mut intrinsic_outer_height,
        first_child_top_margin_set,
        last_child_bottom_margin_set,
        mut first_baseline,
        mut last_baseline,
        mut inline_last_baseline,
        mut dominant_baselines,
    ) = perform_final_layout_on_in_flow_children(
        tree,
        run_mode,
        &mut items,
        container_outer_width,
        container_percentage_resolution_height,
        container_stretch_resolution_height,
        content_box_inset,
        resolved_content_box_inset,
        resolved_border,
        #[cfg(feature = "content_size")]
        resolved_padding,
        text_align,
        line_edge,
        justify_items,
        direction,
        own_margins_collapse_with_children,
        tree.block_container_stretch_margins_adjoin(node_id).unwrap_or(children_margins_adjoin_own_edges),
        margin_trim,
        #[cfg(feature = "content_size")]
        is_scroll_container,
        block_ctx,
    );
    if let Some((index, legend)) = rendered_legend.take() {
        let index = index.min(items.len());
        items.insert(index, legend);
    }

    // Root BFCs contain floats: the content height extends to the bottom margin edge of any
    // floated descendant, and the container's bottom padding and border sit below that
    // pyro: but for a `line-clamp` container: its height ends with its lines, floats or not (WPT
    // css-overflow `line-clamp-with-floats-016`).
    #[cfg(feature = "float_layout")]
    if (block_ctx.is_bfc_root() || establishes_new_bfc) && !own_formatting_context {
        intrinsic_outer_height = intrinsic_outer_height
            .max(block_ctx.floated_content_height_contribution() + resolved_content_box_inset.bottom);
    }

    let container_outer_height = known_dimensions
        .height
        .unwrap_or_else(|| match ratio_height(container_outer_width) {
            // pyro: the ratio's height, or the content's when that is taller and `min-height` is
            // `auto` (never past `max-height`).
            Some(height) if min_height_is_content => {
                // pyro: `min-height: calc-size(auto, ...)` is its calculation of the content height
                let content = match calc_size_min_height {
                    Some(function) => function.apply(intrinsic_outer_height, parent_size.height, |val, size, percent| tree.resolve_size_calculation(val, size, percent)),
                    None => intrinsic_outer_height,
                };
                height.max(content.maybe_min(max_size.height))
            }
            Some(height) => height,
            None if inputs.sizing_mode == SizingMode::ContentSize => intrinsic_outer_height,
            None => intrinsic_outer_height.maybe_clamp(min_size.height, max_size.height),
        });
    let container_outer_height = if inputs.sizing_mode == SizingMode::InherentSize {
        let (min_keyword, max_keyword) = height_keywords;
        let height = if max_keyword { container_outer_height.min(intrinsic_outer_height) } else { container_outer_height };
        if min_keyword {
            let min_h = match calc_size_min_height {
                Some(function) => {
                    let inset = box_sizing_adjustment.height;
                    function.apply((intrinsic_outer_height - inset).max(0.0), parent_size.height, |val, size, percent| {
                        tree.resolve_size_calculation(val, size, percent)
                    }) + inset
                }
                None => intrinsic_outer_height,
            };
            height.max(min_h)
        } else {
            height
        }
    } else {
        container_outer_height
    }
    .maybe_max(Some(padding_border_size.height));
    let final_outer_size = Size { width: container_outer_width, height: container_outer_height };

    // CSS2 §8.3.1: the bottom margin of a block with `height: auto` collapses with its last
    // in-flow child's bottom margin only if the box's `min-height` is less than the box's
    // used height. When `min-height` determines the used height, the last child's bottom
    // margin no longer adjoins the box's bottom edge, so it stays inside the box instead of
    // collapsing with the box's own bottom margin.
    let height_constrained_by_min_height = matches!(min_size.height, Some(h) if h > 0.0 && h >= container_outer_height);
    let max_height_separates_bottom_edge = max_size.height.is_some_and(|max_height| {
        container_outer_height == max_height && intrinsic_outer_height > container_outer_height
    });
    let own_bottom_margin_collapses_with_children =
        own_margins_collapse_with_children.end && !height_constrained_by_min_height && !max_height_separates_bottom_edge;

    // Apply `align-content` to in-flow non-floated items if requested. The per-item layouts were
    // held back in `item.final_layout` so that this step can shift `location.y` before tree commit.
    //
    // For block layout the entire stack of in-flow children is treated as a single alignment
    // subject. That means distribution keywords (`space-between`, `space-around`,
    // `space-evenly`, `stretch`) must invoke the single-subject fallback unconditionally —
    // which is what passing `num_items = 1` to `apply_alignment_fallback` does. The whole
    // group then shifts by one offset, with zero inter-item gap.
    if align_content.keyword != AlignContentKeyword::Normal && !tree.block_container_is_fragmented(node_id) {
        let container_inner_height = container_outer_height - resolved_content_box_inset.vertical_axis_sum();
        let inflow_content_height = intrinsic_outer_height - resolved_content_box_inset.vertical_axis_sum();
        let free_space = container_inner_height - inflow_content_height;
        let group_offset = compute_block_align_content_offset(align_content, free_space);
        first_baseline = first_baseline.map(|baseline| baseline + group_offset);
        last_baseline = last_baseline.map(|baseline| baseline + group_offset);
        inline_last_baseline = inline_last_baseline.map(|baseline| baseline + group_offset);
        dominant_baselines = dominant_baselines.map(|b| b.map(|baseline| baseline + group_offset));
        for item in items.iter_mut() {
            if let Some(layout) = item.final_layout.as_mut() {
                layout.location.y += group_offset;
            }
            // The static positions of out-of-flow children move with the in-flow content
            if item.position.is_out_of_flow() {
                item.static_position.y += group_offset;
            }
        }
        let any_in_flow = items.iter().any(|item| item.final_layout.is_some());
        if any_in_flow {
            #[cfg(feature = "content_size")]
            {
                inflow_overflow_rect = Rect::ZERO;
                let overflow_container = ScrollableOverflowContainer {
                    parent_is_scroll_container: is_scroll_container,
                    parent_size: final_outer_size - resolved_border.sum_axes() - scrollbar_gutter.sum_axes(),
                    reversed: Point { x: direction.is_rtl(), y: false },
                    padding: resolved_padding,
                };
                for item in items.iter() {
                    if let Some(layout) = item.final_layout.as_ref() {
                        let contribution_location = Point {
                            x: layout.location.x - resolved_border.left - scrollbar_gutter.left,
                            y: layout.location.y - resolved_border.top,
                        };
                        inflow_overflow_rect = inflow_overflow_rect.union(compute_scrollable_overflow_contribution(
                            contribution_location,
                            layout.size,
                            layout.scrollable_overflow_rect.rect(),
                            layout.border,
                            item.overflow,
                            item.contain,
                            &overflow_container,
                            layout.margin.map(|value| value.min(0.0)),
                        ));
                    }
                }
            }
        }
    }

    // Determine whether this node can be collapsed through
    let all_in_flow_children_can_be_collapsed_through = items.iter().all(|item| {
        #[cfg(feature = "float_layout")]
        if item.float.is_floated() {
            return true;
        }
        item.position.is_out_of_flow() || item.can_be_collapsed_through
    });
    // CSS2 §8.3.1: a box's top and bottom margins collapse through it only if its *used* height
    // is zero, so `height`/`min-height`/`max-height` are judged by the height they resolve to
    // (e.g. `height: 1px; max-height: 0` collapses, `min-height: 1%` under an auto-height
    // parent collapses) rather than by their computed values.
    let can_be_collapsed_through = !has_styles_preventing_being_collapsed_through
        && container_outer_height == 0.0
        && all_in_flow_children_can_be_collapsed_through;

    let mut output = LayoutOutput {
        size: final_outer_size,
        #[cfg(feature = "content_size")]
        scrollable_overflow_rect: crate::tree::ScrollableOverflow::ZERO,
        baselines: Baselines {
            inline_last: inline_last_baseline,
            dominant_first: dominant_baselines[0],
            dominant_last: dominant_baselines[1],
            ..Baselines::new(first_baseline, last_baseline)
        },
        top_margin: if own_margins_collapse_with_children.start {
            first_child_top_margin_set
        } else {
            let margin_top = raw_margin.top.resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
            CollapsibleMarginSet::from_margin(margin_top)
        },
        bottom_margin: if own_bottom_margin_collapses_with_children {
            last_child_bottom_margin_set
        } else {
            let margin_bottom =
                raw_margin.bottom.resolve_or_zero(parent_size.width, |val, basis| tree.calc(val, basis));
            CollapsibleMarginSet::from_margin(margin_bottom)
        },
        margins_can_collapse_through: can_be_collapsed_through,
        oof_candidates: OofCandidates::NONE,
        oof_positioning_area: None,
    };

    // Short-circuit if computing size.
    //
    // Note: it is important that we return the margin-collapsing related outputs here as Parent block containers
    // rely on the `top_margin`/`bottom_margin` of their children to compute their own intrinsic height.
    if run_mode == RunMode::ComputeSize {
        return output;
    }

    // Commit deferred child layouts to the tree and record block-flow overlap.
    // pyro: whether in-flow boxes overlap in the block axis (`set_block_flow_overlap`).
    {
        let mut overlap = false;
        let mut reach = f32::NEG_INFINITY;
        let mut after_overflow = false;
        // pyro: the content of a last child that overflows it overflows this box too (a trimmed
        // line's glyphs nested in blocks reach into what follows them all).
        let mut last_overflows = false;
        for item in items.iter() {
            let Some(layout) = item.final_layout.as_ref() else { continue };
            tree.set_unrounded_layout(item.node_id, layout);
            if layout.size.height > 0.0 && (after_overflow || layout.location.y + 0.01 < reach) {
                overlap = true;
            }
            reach = reach.max(layout.location.y + layout.size.height);
            let (child_overlap, child_overflows) = tree.block_child_flow_overlap(item.node_id);
            overlap |= child_overlap;
            after_overflow |= child_overflows;
            last_overflows = child_overflows;
        }
        tree.set_block_flow_overlap(
            node_id,
            overlap,
            last_overflows || intrinsic_outer_height > container_outer_height + 0.01,
        );
    }

    // 4. Collect out-of-flow candidates in document order (direct out-of-flow children plus
    // candidates bubbled from in-flow children's subtrees). These are laid out by the
    // out-of-flow positioning pass (`compute_oof_layout`), which runs after this algorithm.
    let mut candidates = OofCandidates::new();
    for item in items.iter_mut() {
        if item.position.is_out_of_flow() {
            // The static-position rectangle of an out-of-flow child of a block container spans
            // the container's content box in the inline axis, and is a zero-height line at the
            // child's hypothetical position in the block axis. The child's self-alignment
            // properties determine how it is aligned within that rectangle.
            // <https://www.w3.org/TR/css-position-3/#staticpos-rect>
            // pyro: an inline-level one's is a point on the line at its place.
            let inline_area = match item.inline_static_x {
                Some(x) => Line { start: x, end: x },
                None => Line {
                    start: resolved_content_box_inset.left,
                    end: container_outer_width - resolved_content_box_inset.right,
                },
            };
            let block_area = Line { start: item.static_position.y, end: item.static_position.y };
            // A `justify_self` of `None` takes the container's `justify-items`. Block containers have
            // no `align-items`, so an `align_self` of `None` behaves as `normal`.
            let justify_self =
                item.justify_self.unwrap_or(justify_items).resolve_self_relative(item.direction, direction, true);
            let align_self =
                item.align_self.unwrap_or(AlignItems::NORMAL).resolve_self_relative(item.direction, direction, false);
            candidates.push(OofCandidate { containing_block: None,
                node: item.node_id,
                order: item.order,
                position: item.position,
                static_position: Point {
                    x: AxisStaticPosition::from_alignment(justify_self, inline_area, direction.is_rtl()),
                    y: AxisStaticPosition::from_alignment(align_self, block_area, false),
                },
            });
        } else if !item.oof_candidates.is_empty() {
            // Translate anchors from item-relative to container-relative coordinates
            if let Some(layout) = item.final_layout.as_ref() {
                item.oof_candidates.translate(layout.location);
            }
            candidates.append(&mut item.oof_candidates);
        }
    }

    let absolute_position_inset = resolved_border + scrollbar_gutter;
    let absolute_position_area = final_outer_size - absolute_position_inset.sum_axes();
    let absolute_position_offset = Point { x: absolute_position_inset.left, y: absolute_position_inset.top };
    output.oof_candidates = candidates;
    output.oof_positioning_area =
        Some(OofPositioningArea { size: absolute_position_area, offset: absolute_position_offset });

    #[cfg(feature = "content_size")]
    {
        let client_width =
            (final_outer_size.width - resolved_border.horizontal_axis_sum() - scrollbar_gutter.horizontal_axis_sum())
                .max(0.0);
        if direction.is_rtl() {
            inflow_overflow_rect = inflow_overflow_rect.union(Rect { right: client_width, ..Rect::ZERO });
        }
        if is_scroll_container {
            inflow_overflow_rect = inflow_overflow_rect.union(Rect {
                left: if direction.is_rtl() { (client_width - resolved_padding.left).min(0.0) } else { 0.0 },
                right: if direction.is_rtl() { client_width } else { resolved_padding.right },
                top: 0.0,
                bottom: resolved_padding.bottom,
            });
        }
        output.scrollable_overflow_rect = finalize_scrollable_overflow(
            inflow_overflow_rect,
            final_outer_size - resolved_border.sum_axes() - scrollbar_gutter.sum_axes(),
            Point { x: direction.is_rtl(), y: false },
            is_scroll_container,
        );
    }

    // 5. Perform hidden layout on hidden children
    if has_hidden_children {
        let len = tree.child_count(node_id);
        for order in 0..len {
            let child = tree.get_child_id(node_id, order);
            let child_style = tree.get_block_child_style(child);
            if child_style.box_generation_mode() == BoxGenerationMode::None {
                drop(child_style);
                tree.set_unrounded_layout(child, &Layout::with_order(order as u32));
                tree.perform_child_layout(
                    child,
                    Size::NONE,
                    Size::NONE,
                    Size::MAX_CONTENT,
                    SizingMode::InherentSize,
                    Line::FALSE,
                );
            }
        }
    }

    output
}

fn resolve_block_maximum(
    style: &impl CoreStyle,
    parent_size: Size<Option<f32>>,
    calc: impl Fn(*const (), f32) -> f32,
) -> Size<Option<f32>> {
    let maximum = style.max_size();
    let percentage_basis = style.max_size_percentage_basis();
    let resolve = |value: LengthPercentageAuto, context: Option<f32>, basis: Option<bool>| match basis {
        None => value.maybe_resolve(context, &calc),
        Some(true) if context.is_none() => None,
        Some(_) => value.maybe_resolve(Some(context.unwrap_or_default()), &calc).map(|size| size.max(0.0)),
    };
    Size {
        width: resolve(maximum.width, parent_size.width, percentage_basis.width),
        height: resolve(maximum.height, parent_size.height, percentage_basis.height),
    }
}

/// Create a `Vec` of `BlockItem` structs where each item in the `Vec` represents a child of the current node
// pyro: not inlined, so its locals stay out of `compute_inner`'s frame, which is on the
// stack once per tree level of a recursive layout.
#[inline(never)]
fn generate_item_list(
    tree: &impl LayoutBlockContainer,
    node: NodeId,
    node_inner_size: Size<Option<f32>>,
) -> (Vec<BlockItem>, bool) {
    let child_count = tree.child_count(node);
    if child_count == 0 {
        return (Vec::new(), false);
    }

    let mut items = Vec::new();
    let mut has_hidden_children = false;
    let mut order = 0u32;

    for child_node_id in tree.child_ids(node) {
        let child_style = tree.get_block_child_style(child_node_id);
        if child_style.box_generation_mode() == BoxGenerationMode::None {
            has_hidden_children = true;
            continue;
        }

        let aspect_ratio = child_style.aspect_ratio();
        let padding =
            child_style.padding().resolve_or_zero(node_inner_size.width, |val, basis| tree.calc(val, basis));
        let border =
            child_style.border().resolve_or_zero(node_inner_size.width, |val, basis| tree.calc(val, basis));
        let pb_sum = (padding + border).sum_axes();
        let box_sizing = child_style.box_sizing();
        let box_sizing_adjustment = if box_sizing == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };

        let position = child_style.position();
        let overflow = child_style.overflow();

        #[cfg(feature = "float_layout")]
        let float = child_style.float();
        #[cfg(feature = "float_layout")]
        let is_not_floated = float == Float::None;

        #[cfg(not(feature = "float_layout"))]
        let is_not_floated = true;

        let size_style = child_style.size();
        let raw_min_size = child_style.min_size();
        let raw_max_size = child_style.max_size();
        let min_size_keyword = child_style.min_size_keyword();
        let ratio_inset = if aspect_ratio.is_some()
            && child_style.aspect_ratio_of_content_box()
            && box_sizing == BoxSizing::BorderBox
        {
            pb_sum
        } else {
            Size::ZERO
        };

        // pyro: a percentage-height scroll container in a table cell whose height is indefinite
        // is sized as if its height were 0 (`block_container_restricts_percent_scrollers`).
        let mut own_size = size_style.maybe_resolve(node_inner_size, |val, basis| tree.calc(val, basis));
        if own_size.height.is_none()
            && node_inner_size.height.is_none()
            && size_style.height.into_raw().uses_percentage()
            && (overflow.x.is_scroll_container() || overflow.y.is_scroll_container())
            && tree.block_container_restricts_percent_scrollers(node)
            && tree.block_container_percentage_height(node).is_none()
        {
            own_size.height = size_style.height.maybe_resolve(Some(0.0), |val, basis| tree.calc(val, basis));
        }
        // pyro: css-sizing-4 §5 ([`RatioSizes`])
        let max_size_percentage_basis = child_style.max_size_percentage_basis();
        let resolve_max = |value: LengthPercentageAuto, context: Option<f32>, basis: Option<bool>| match basis {
            None => value.maybe_resolve(context, |val, basis| tree.calc(val, basis)),
            Some(true) if context.is_none() => None,
            Some(_) => value
                .maybe_resolve(Some(context.unwrap_or_default()), |val, basis| tree.calc(val, basis))
                .map(|size| size.max(0.0)),
        };
        let resolved_max_size = Size {
            width: resolve_max(raw_max_size.width, node_inner_size.width, max_size_percentage_basis.width),
            height: resolve_max(raw_max_size.height, node_inner_size.height, max_size_percentage_basis.height),
        };
        let sizes = resolve_sizes_with_aspect_ratio(
            own_size,
            crate::util::maybe_resolve_min_size(raw_min_size, node_inner_size, |val, basis| tree.calc(val, basis)),
            resolved_max_size,
            aspect_ratio,
            ratio_inset,
            box_sizing_adjustment,
            pb_sum,
        );
        let is_compressible_replaced_style = child_style.is_compressible_replaced();
        // pyro: (a `min-width` keyword reads as `auto` in `min_size`)
        let min_width_is_content = sizes.width_from_ratio
            && raw_min_size.width.is_auto()
            && min_size_keyword.width.is_auto()
            && !is_compressible_replaced_style
            && !overflow.x.is_scroll_container();

        let is_block = child_style.is_block();
        let is_table = child_style.is_table();
        // pyro: a tree may keep a block-level child at its content width
        // (`block_child_width_fits_content`), as for compressible replaced elements.
        let is_compressible_replaced =
            is_compressible_replaced_style || tree.block_child_width_fits_content(child_node_id);
        let min_content_width_cap = if is_compressible_replaced_style {
            let calc = |val, basis| tree.calc(val, basis);
            let width = size_style.width.maybe_resolve(Some(0.0), calc);
            let max_width = raw_max_size.width.maybe_resolve(Some(0.0), calc);
            width.map_or(max_width, |width| Some(width.maybe_min(max_width))).maybe_add(box_sizing_adjustment.width)
        } else {
            None
        };
        let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
        let contain = child_style.contain();

        let is_in_same_bfc: bool = is_block
            && !is_table
            && !position.is_out_of_flow()
            && is_not_floated
            && !is_scroll_container
            && !contain.establishes_independent_formatting_context()
            && child_style.align_content().keyword == AlignContentKeyword::Normal
            // pyro
            && !child_style.establishes_independent_formatting_context()
            && !tree.block_child_establishes_formatting_context(child_node_id);

        if items.capacity() == 0 {
            items = Vec::with_capacity(child_count);
        }
        items.push(BlockItem {
            node_id: child_node_id,
            order,
            is_table,
            is_compressible_replaced,
            min_content_width_cap,
            // pyro: a block-level replaced element (or form control) keeps its border box clear
            // of floats, as a table or a new formatting context does (CSS2 §9.5; WPT `floats-039`).
            is_in_same_bfc: is_in_same_bfc && !is_compressible_replaced,
            #[cfg(feature = "float_layout")]
            float,
            #[cfg(feature = "float_layout")]
            // pyro: see `LayoutBlockContainer::block_child_clears_floats`.
            clear: if tree.block_child_clears_floats(child_node_id) {
                Clear::Both
            } else {
                match (child_style.clear(), tree.block_child_run_in_clear(child_node_id)) {
                    (Clear::Both, _) | (_, Clear::Both) | (Clear::Left, Clear::Right) | (Clear::Right, Clear::Left) => Clear::Both,
                    (Clear::None, other) | (other, Clear::None) => other,
                    (a, _) => a,
                }
            },
            #[cfg(feature = "float_layout")]
            wrap_flow: child_style.wrap_flow(),
            size_style,
            // pyro: a height the aspect ratio gives is the item's own layout's to settle
            // (its content can make it taller): it is not handed down as known.
            size: if sizes.height_from_ratio && is_block && !is_table {
                Size { width: sizes.size.width, height: None }
            } else {
                sizes.size
            },
            min_size: sizes.min_size,
            max_size: sizes.max_size,
            min_width_is_content,
            calc_size_min_width: child_style.calc_size_min().width,
            width_from_ratio: sizes.width_from_ratio,
            stretch_height_ratio: aspect_ratio
                .filter(|_| size_style.width.is_auto() && size_style.height.is_stretch())
                .map(|ratio| (ratio, box_sizing_adjustment + ratio_inset)),
            min_size_keyword,
            max_size_keyword: child_style.max_size_keyword(),
            max_size_calculation: child_style.max_size_calculation(),
            box_sizing_adjustment,
            content_min_height_ratio: aspect_ratio.filter(|_| {
                sizes.height_from_ratio
                    && !is_block
                    && !is_table
                    && !is_compressible_replaced_style
                    && !child_style.breaks_lines_in_block_axis()
                    && raw_min_size.height.is_auto()
                    && min_size_keyword.height.is_auto()
                    && !overflow.y.is_scroll_container()
            })
            .map(|ratio| (ratio, box_sizing_adjustment + ratio_inset)),
            overflow,
            contain,
            block_step_size: child_style.block_step_size(),
            scrollbar_size: child_style.scrollbar_gutter_size(),
            position,
            direction: child_style.direction(),
            align_self: child_style.align_self(),
            justify_self: child_style.justify_self(),
            inset: child_style.inset(),
            margin: child_style.margin(),
            padding,
            border,
            padding_border_sum: pb_sum,

            // Fields to be computed later (for now we initialise with dummy values)
            computed_size: Size::zero(),
            static_position: Point::zero(),
            is_block_container: is_block && !is_compressible_replaced_style,
            is_inline_level_oof: position.is_out_of_flow() && child_style.original_display_is_inline(),
            inline_static_x: None,
            can_be_collapsed_through: false,
            trim_relayout: None,
            final_layout: None,
            oof_candidates: OofCandidates::new(),
        });
        order += 1;
    }

    (items, has_hidden_children)
}

/// Resolve the `stretch` sizing keyword for an item's height style. In the block axis the
/// intrinsic sizing keywords (`min-content`, `max-content`, `fit-content`, `fit-content(...)`)
/// are all equal to the content size, which is what an auto height already resolves to, so
/// only `stretch` requires explicit resolution.
///
/// Each of the item's block-axis margins is subtracted from the stretch size unless it is
/// flagged in `margins_treated_as_zero`: when stretching a block-level box, a margin that
/// could collapse through the corresponding edge of the containing block (which has neither
/// border nor padding on that side and does not establish a new BFC) is treated as zero.
/// <https://github.com/w3c/csswg-drafts/issues/11044#issuecomment-2599101601>
/// <https://github.com/w3c/csswg-drafts/issues/13260>
#[inline]
fn resolve_stretch_height(
    height_style: Dimension,
    container_inner_height: Option<f32>,
    item_margin: Rect<f32>,
    margins_treated_as_zero: Line<bool>,
) -> Option<f32> {
    if !height_style.is_stretch() {
        return None;
    }
    let mut height = container_inner_height?;
    if !margins_treated_as_zero.start {
        height -= item_margin.top;
    }
    if !margins_treated_as_zero.end {
        height -= item_margin.bottom;
    }
    Some(height)
}

/// Compute the offset applied to a box by its `inset` if it is `position: relative` (CSS2.2 9.4.3).
///
/// Percentages resolve against the containing block's content box (`parent_size`); a percentage
/// that cannot be resolved behaves as `auto`. If both insets in an axis are non-auto, `top` wins
/// over `bottom`, and `left` wins over `right` in LTR (`right` over `left` in RTL).
#[inline]
fn resolve_relative_offset(
    item: &BlockItem,
    parent_size: Size<Option<f32>>,
    direction: Direction,
    tree: &impl LayoutPartialTree,
) -> Point<f32> {
    if item.position != Position::Relative {
        return Point::ZERO;
    }
    let inset = item.inset.zip_size(parent_size, |p, s| p.maybe_resolve(s, |val, basis| tree.calc(val, basis)));
    let x = if direction.is_rtl() {
        inset.right.map(|x| -x).or(inset.left)
    } else {
        inset.left.or(inset.right.map(|x| -x))
    };
    Point { x: x.unwrap_or(0.0), y: inset.top.or(inset.bottom.map(|x| -x)).unwrap_or(0.0) }
}

/// Compute the content-based width in the case that the width of the container is not known
// pyro: not inlined (see `generate_item_list`).
#[inline(never)]
fn determine_content_based_container_width(
    tree: &mut impl LayoutPartialTree,
    items: &[BlockItem],
    available_width: AvailableSpace,
    percentage_height: Option<f32>,
) -> f32 {
    let available_space = Size { width: available_width, height: AvailableSpace::MinContent };
    let parent_size = Size { width: None, height: percentage_height };

    let mut max_child_width = 0.0;
    #[cfg(feature = "float_layout")]
    let mut float_contribution = FloatIntrinsicWidthCalculator::new(available_width);
    for item in items.iter().filter(|item| !item.position.is_out_of_flow()) {
        // pyro: see `LayoutPartialTree::block_item_intrinsic_width_override`.
        if let Some(width) = tree.block_item_intrinsic_width_override(item.node_id) {
            max_child_width = f32::max(max_child_width, width);
            continue;
        }
        let mut known_dimensions = item.size.maybe_clamp(item.min_size, item.max_size);
        // pyro
        if let (true, Some(width)) = (item.min_width_is_content, known_dimensions.width) {
            known_dimensions.width = Some(width.max(ratio_min_content_width(tree, item, Size::NONE)));
        }
        // pyro: `min-width`/`max-width` that are sizing keywords (`fit-content` is the content's
        // width under this pass's own constraint)
        if let Some(width) = known_dimensions.width {
            let available = match available_space.width {
                AvailableSpace::Definite(available) => Some(available),
                AvailableSpace::MaxContent => Some(f32::INFINITY),
                AvailableSpace::MinContent => Some(0.0),
            };
            known_dimensions.width = Some(clamp_width_by_keywords(tree, item, width, available, None, Size::NONE, false));
        }

        // pyro: in an intrinsic size a percentage resolves against zero, also inside `calc()`:
        // `calc(10% + 100px)` counts 100px (upstream dropped the whole margin; WPT
        // `calc-margins-block`).
        // pyro: also under a definite available width (a shrink-to-fit box: abspos, float,
        // inline-block): percentages in the contribution are zero, and resolve only once the
        // box's width is known (Blink `ComputeMinMaxMargins`; WPT css-sizing
        // `abspos-auto-sizing-fit-content-percentage-*`). The available width the item is
        // measured in still has them resolved against it.
        let item_x_margin_sum =
            item.margin.resolve_or_zero(Some(0.0), |val, basis| tree.calc(val, basis)).horizontal_axis_sum();
        let item_x_available_margin_sum = item
            .margin
            .resolve_or_zero(available_space.width.into_option().or(Some(0.0)), |val, basis| tree.calc(val, basis))
            .horizontal_axis_sum();
        let width = known_dimensions.width.unwrap_or_else(|| {
            let item_available_width =
                match resolve_sizing_keyword(item.size_style.width, None, None, |val, basis| tree.calc(val, basis)) {
                    Some(SizingKeywordResolution::Measure(available_width)) => available_width,
                    Some(SizingKeywordResolution::Exact(width)) => AvailableSpace::Definite(width),
                    None => available_space.width.maybe_sub(item_x_available_margin_sum),
                };
            let width = tree.measure_child_size(
                item.node_id,
                known_dimensions,
                parent_size,
                Size { width: item_available_width, height: available_space.height },
                SizingMode::InherentSize,
                crate::AbsoluteAxis::Horizontal,
                // Must match the value passed when laying the item out (see `Cache`)
                if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
            );
            // The cap is the item's min-content contribution, so its fit-content contribution is
            // min(max-content, max(cap, available))
            match (item.min_content_width_cap, item_available_width) {
                (Some(cap), AvailableSpace::MinContent) => width.min(cap).maybe_max(item.min_size.width),
                (Some(cap), AvailableSpace::Definite(available)) => {
                    width.min(cap.max(available)).maybe_max(item.min_size.width)
                }
                // pyro: its `min-width` as resolved here (a percentage in `calc()` against zero:
                // `calc(160px + 0%)` is 160px; css-sizing-3 § 5.2.1c), which its own layout, where
                // the percentage has no basis, drops (WPT css-sizing `intrinsic-percent-non-replaced-001`)
                _ => width.maybe_max(item.min_size.width),
            }
        });
        // pyro: keyword `min-width`/`max-width` bound an automatic width's contribution too
        // (`min-width: max-content` on a block in a flex item; WPT css-flexbox
        // `flex-item-content-is-min-width-max-content`)
        let width = match (known_dimensions.width, available_space.width) {
            (Some(_), _) => width,
            // (`stretch` only against a definite width: there is nothing to stretch to otherwise)
            (None, available) => clamp_width_by_keywords(tree, item, width, available.into_option(), None, Size::NONE, false),
        };

        // pyro: a table is never narrower than its min-content width, whatever its `width` or
        // `max-width` (CSS Tables 3 §3.9.2): its contribution is at least that.
        let width = if item.is_table && (item.size.width.is_some() || item.max_size.width.is_some()) {
            let content = tree.measure_child_size(
                item.node_id,
                Size::NONE,
                Size::NONE,
                Size { width: AvailableSpace::MinContent, height: AvailableSpace::MaxContent },
                SizingMode::ContentSize,
                crate::AbsoluteAxis::Horizontal,
                if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
            );
            width.max(content)
        } else {
            width
        };
        let width = f32_max(width, item.padding_border_sum.width) + item_x_margin_sum;

        #[cfg(feature = "float_layout")]
        if let Some(direction) = item.float.float_direction() {
            float_contribution.add_float(width, direction, item.clear);
            continue;
        }

        max_child_width = f32_max(max_child_width, width);
    }

    #[cfg(feature = "float_layout")]
    {
        max_child_width = max_child_width.max(float_contribution.result());
    }

    max_child_width
}

/// pyro: the automatic minimum width of an item whose width is its height's through its aspect
/// ratio (`BlockItem::min_width_is_content`): its min-content width, no larger than its `max-width`.
fn ratio_min_content_width(
    tree: &mut impl LayoutPartialTree,
    item: &BlockItem,
    parent_size: Size<Option<f32>>,
) -> f32 {
    let width = tree.measure_child_size(
        item.node_id,
        Size::NONE,
        parent_size,
        Size { width: AvailableSpace::MinContent, height: AvailableSpace::MaxContent },
        // The content's width: the item's own `width` and `height` (and so its ratio) aside
        SizingMode::ContentSize,
        crate::AbsoluteAxis::Horizontal,
        if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
    );
    // pyro: `min-width: calc-size(auto, ...)` is its calculation of it.
    let width = match item.calc_size_min_width {
        Some(function) => function.apply(width, parent_size.width, |val, size, percent| tree.resolve_size_calculation(val, size, percent)),
        None => width,
    };
    width.maybe_min(item.max_size.width)
}

/// pyro: a width between the item's `min-width` and `max-width` when they are sizing keywords
/// (`min-content`, `max-content`, `fit-content`, `stretch`): each is the item's content width
/// under that constraint, or its stretch width. `stretch_width` and `container_width`: what
/// `fit-content`/`stretch` and `fit-content(<percentage>)` resolve against (`None` in an
/// intrinsic sizing pass, where those keywords do nothing).
fn clamp_width_by_keywords(
    tree: &mut impl LayoutPartialTree,
    item: &BlockItem,
    width: f32,
    stretch_width: Option<f32>,
    container_width: Option<f32>,
    parent_size: Size<Option<f32>>,
    resolve_stretch: bool,
) -> f32 {
    let calculation = item.max_size_calculation.width;
    if item.min_size_keyword.width.is_auto() && item.max_size_keyword.width.is_auto() && calculation.is_none() {
        return width;
    }
    let mut resolve = |keyword: Dimension, basis: Option<f32>| -> Option<f32> {
        if (!resolve_stretch || container_width.is_none()) && keyword.is_stretch() {
            return None;
        }
        let resolution = resolve_sizing_keyword(keyword, stretch_width, basis, |val, basis| tree.calc(val, basis))?;
        Some(match resolution {
            SizingKeywordResolution::Exact(width) => width,
            SizingKeywordResolution::Measure(available_width) => {
                let mut measure = |available_width: AvailableSpace| {
                    tree.measure_child_size(
                        item.node_id,
                        // (its height stays: percentage heights in it resolve as they will)
                        Size { width: None, height: item.size.height.maybe_clamp(item.min_size.height, item.max_size.height) },
                        parent_size,
                        Size { width: available_width, height: AvailableSpace::MaxContent },
                        // The content's width, the item's own `width` aside
                        SizingMode::ContentSize,
                        crate::AbsoluteAxis::Horizontal,
                        if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
                    )
                };
                let content_width = match available_width {
                    // `fit-content` (and `fit-content(<length-percentage>)`): the max-content
                    // width, at most the available width but at least the min-content width (CSS
                    // Sizing 3 §5.1), from the two intrinsic widths. A measure under the definite
                    // width is not that for every box: a grid container with `fr` columns
                    // measured its max-content width there, and `min-width: fit-content` (BBC
                    // News' grids) made it as wide as its `max-width`.
                    AvailableSpace::Definite(available) => {
                        let min_content = measure(AvailableSpace::MinContent);
                        let max_content = measure(AvailableSpace::MaxContent);
                        max_content.min(min_content.max(available))
                    }
                    intrinsic => measure(intrinsic),
                };
                // pyro: a width the preferred aspect ratio gives from a definite height is the box's
                // intrinsic width: its content does not widen it (css-sizing-4 §5.1; WPT css-sizing
                // `aspect-ratio/intrinsic-size-010`)
                if item.width_from_ratio {
                    width
                } else {
                    content_width
                }
            }
        })
    };
    // pyro: in an intrinsic sizing pass a percentage in `fit-content(<percentage>)` is cyclic
    // (css-sizing-3 § 5.2.1): in `max-width` it is as if `none`, the max-content width is left; in
    // `min-width` it counts as zero, the min-content width is left (WPT css-sizing
    // `fit-content-length-percentage-012`, `-013`).
    // (A calculation is not resolved against an infinite basis: `calc(200px - 10%)` would be
    // negative there and give the min-content width.)
    let max_keyword = calculation.map_or(item.max_size_keyword.width, |(basis, _)| basis);
    let cyclic = container_width.is_none()
        && (max_keyword.into_raw().tag() == crate::style::CompactLength::FIT_CONTENT_PERCENT_TAG || max_keyword.into_raw().is_fit_content_calc());
    let max = if cyclic { resolve(Dimension::max_content(), None) } else { resolve(max_keyword, container_width) };
    let min = resolve(item.min_size_keyword.width, container_width.or(Some(0.0)));
    let max = max.map(|basis| calculated_maximum(tree, basis, calculation, container_width, item.box_sizing_adjustment.width));
    let bounded = width.maybe_min(max).maybe_max(min);
    if calculation.is_some() { bounded.maybe_max(item.min_size.width) } else { bounded }
}

fn calculated_maximum(
    tree: &impl LayoutPartialTree,
    border_box_basis: f32,
    calculation: Option<(Dimension, crate::style::CalcSizeFunction)>,
    percentage_basis: Option<f32>,
    inset: f32,
) -> f32 {
    match calculation {
        Some((_, function)) => function.apply((border_box_basis - inset).max(0.0), percentage_basis, |val, size, percent| {
            tree.resolve_size_calculation(val, size, percent)
        }) + inset,
        None => border_box_basis,
    }
}

/// Resolve the known dimensions an in-flow block-level item is laid out with
#[allow(clippy::too_many_arguments)]
fn block_item_known_dimensions(
    tree: &mut impl LayoutBlockContainer,
    item: &BlockItem,
    stretch_width: f32,
    container_inner_width: f32,
    container_percentage_resolution_height: Option<f32>,
    item_non_auto_margin: Rect<f32>,
    children_margins_adjoin_own_edges: Line<bool>,
    parent_size: Size<Option<f32>>,
    is_stretch: bool,
    is_fit_content: bool,
) -> Size<Option<f32>> {
    // Unless stretched, tables and compressible replaced elements resolve their own width
    // <https://www.w3.org/TR/CSS22/visudet.html#block-replaced-width>
    // pyro: `stretch` in `width`, `min-width` or `max-width` is the stretch width for them too
    // (beside floats: the slot's;
    // WPT css-sizing `stretch/replaced-next-to-float-*`)
    let stretch_keyword = item.size_style.width.is_stretch()
        || item.min_size_keyword.width.is_stretch()
        || item.max_size_keyword.width.is_stretch()
        || item.max_size_calculation.width.is_some_and(|(basis, _)| basis.is_stretch());
    if (item.is_table || item.is_compressible_replaced) && !is_stretch && !stretch_keyword {
        let keyword_height = resolve_stretch_height(
            item.size_style.height,
            container_percentage_resolution_height,
            item_non_auto_margin,
            children_margins_adjoin_own_edges,
        );
        Size {
            width: None,
            height: keyword_height.maybe_clamp(item.min_size.height, item.max_size.height),
        }
    } else {
        // The automatic width of a block-level box whose `justify-self` is neither `normal` nor `stretch`
        // is equivalent to `fit-content` rather than `stretch`
        let width_style = if is_fit_content && item.size_style.width.is_auto() {
            Dimension::fit_content()
        } else {
            item.size_style.width
        };

        // Items with a sizing keyword width (min-content, max-content, fit-content,
        // fit-content(...), stretch) resolve their width either directly or by measuring
        // the item under the corresponding available space constraint
        let keyword_width =
            resolve_sizing_keyword(width_style, Some(stretch_width), Some(container_inner_width), |val, basis| {
                tree.calc(val, basis)
            })
            .map(|resolution| match resolution {
                SizingKeywordResolution::Exact(width) => width,
                SizingKeywordResolution::Measure(item_available_width) => tree.measure_child_size(
                    item.node_id,
                    Size::NONE,
                    parent_size,
                    Size { width: item_available_width, height: AvailableSpace::MaxContent },
                    SizingMode::InherentSize,
                    crate::AbsoluteAxis::Horizontal,
                    // Must match the value passed when laying the item out (see `Cache`)
                    if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
                ),
            });

        let keyword_height = resolve_stretch_height(
            item.size_style.height,
            container_percentage_resolution_height,
            item_non_auto_margin,
            children_margins_adjoin_own_edges,
        );

        // pyro
        let ratio_min_width =
            if item.min_width_is_content { Some(ratio_min_content_width(tree, item, parent_size)) } else { None };

        let ratio_width = match (keyword_height, item.stretch_height_ratio) {
            (Some(height), Some((ratio, inset))) => {
                let h = height.maybe_clamp(item.min_size.height, item.max_size.height);
                Some((h - inset.height).max(0.0) * ratio + inset.width)
            }
            _ => None,
        };

        let mut known_dimensions = item
            .size
            .map_width(|width| {
                Some(
                    width
                        .or(keyword_width)
                        .or(ratio_width)
                        .unwrap_or(stretch_width)
                        .maybe_clamp(item.min_size.width, item.max_size.width)
                        .maybe_max(ratio_min_width),
                )
            })
            .map_height(|height| height.or(keyword_height))
            .maybe_clamp(item.min_size, item.max_size);

        // pyro: `min-width`/`max-width` that are sizing keywords
        if let Some(width) = known_dimensions.width {
            known_dimensions.width = Some(clamp_width_by_keywords(
                tree,
                item,
                width,
                Some(stretch_width),
                Some(container_inner_width),
                parent_size,
                true,
            ));
        }
        // pyro: `min-height`/`max-height` that are sizing keywords: the content height at the
        // item's width for the content keywords, the stretch height for `stretch`. A height of
        // `auto` is the content height already, so only `stretch` can change it.
        let calculation = item.max_size_calculation.height;
        let min_keyword = item.min_size_keyword.height;
        let max_keyword = calculation.map_or(item.max_size_keyword.height, |(basis, _)| basis);
        if let (Some(width), false) = (known_dimensions.width, min_keyword.is_auto() && max_keyword.is_auto()) {
            let mut content_height = None;
            let mut resolve = |keyword: Dimension| -> Option<f32> {
                if keyword.is_auto() {
                    None
                } else if keyword.is_stretch() {
                    resolve_stretch_height(
                        keyword,
                        container_percentage_resolution_height,
                        item_non_auto_margin,
                        children_margins_adjoin_own_edges,
                    )
                } else {
                    Some(*content_height.get_or_insert_with(|| {
                        tree.measure_child_size(
                            item.node_id,
                            Size { width: Some(width), height: None },
                            parent_size,
                            Size { width: AvailableSpace::Definite(width), height: AvailableSpace::MaxContent },
                            SizingMode::ContentSize,
                            crate::AbsoluteAxis::Vertical,
                            if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
                        )
                    }))
                }
            };
            let (max, min) = (resolve(max_keyword), resolve(min_keyword));
            let automatic = if known_dimensions.height.is_none()
                && (calculation.is_some() || min_keyword.is_stretch() || max_keyword.is_stretch())
            {
                resolve(Dimension::max_content())
            } else {
                None
            };
            let max = max.map(|basis| calculated_maximum(tree, basis, calculation, parent_size.height, item.box_sizing_adjustment.height));
            match known_dimensions.height {
                Some(height) => {
                    let bounded = height.maybe_min(max).maybe_max(min);
                    known_dimensions.height = Some(if calculation.is_some() { bounded.maybe_max(item.min_size.height) } else { bounded });
                }
                None => {
                    if let Some(content) = automatic {
                        let bounded = if calculation.is_some() || max_keyword.is_stretch() {
                            content.maybe_min(max).maybe_max(min).maybe_max(item.min_size.height)
                        } else {
                            content.maybe_max(min)
                        };
                        if bounded != content {
                            known_dimensions.height = Some(bounded);
                        }
                    }
                }
            }
        }

        // pyro: `BlockItem::content_min_height_ratio`
        if let (Some((ratio, inset)), Some(width), true) =
            (item.content_min_height_ratio, known_dimensions.width, keyword_height.is_none())
        {
            let height = known_dimensions.height.unwrap_or_else(|| {
                ((width - inset.width).max(0.0) / ratio + inset.height)
                    .maybe_clamp(item.min_size.height, item.max_size.height)
            });
            let content_height = tree.measure_child_size(
                item.node_id,
                Size { width: Some(width), height: None },
                parent_size,
                Size { width: AvailableSpace::Definite(width), height: AvailableSpace::MaxContent },
                SizingMode::ContentSize,
                crate::AbsoluteAxis::Vertical,
                if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
            );
            known_dimensions.height = Some(height.max(content_height.maybe_min(item.max_size.height)));
        }
        known_dimensions
    }
}

/// Compute each child's final size and position
#[inline]
#[allow(clippy::too_many_arguments)]
fn perform_final_layout_on_in_flow_children<Tree: LayoutBlockContainer>(
    tree: &mut Tree,
    run_mode: RunMode,
    items: &mut [BlockItem],
    container_outer_width: f32,
    container_percentage_resolution_height: Option<f32>,
    container_stretch_resolution_height: Option<f32>,
    content_box_inset: Rect<f32>,
    resolved_content_box_inset: Rect<f32>,
    resolved_border: Rect<f32>,
    #[cfg(feature = "content_size")] resolved_padding: Rect<f32>,
    text_align: TextAlign,
    #[cfg_attr(not(feature = "float_layout"), allow(unused_variables))] line_edge: AxisStaticEdge,
    justify_items: AlignItems,
    direction: Direction,
    own_margins_collapse_with_children: Line<bool>,
    children_margins_adjoin_own_edges: Line<bool>,
    margin_trim: Line<bool>,
    #[cfg(feature = "content_size")] is_scroll_container: bool,
    block_ctx: &mut BlockContext<'_>,
) -> (Rect<f32>, f32, CollapsibleMarginSet, CollapsibleMarginSet, Option<f32>, Option<f32>, Option<f32>, [Option<f32>; 2]) {
    // Resolve container_inner_width for sizing child nodes using initial content_box_inset
    let container_inner_width = (container_outer_width - resolved_content_box_inset.horizontal_axis_sum()).max(0.0);
    #[cfg(feature = "content_size")]
    let overflow_container = ScrollableOverflowContainer {
        parent_is_scroll_container: is_scroll_container,
        parent_size: Size { width: container_inner_width + resolved_padding.horizontal_axis_sum(), height: 0.0 },
        reversed: Point { x: direction.is_rtl(), y: false },
        padding: resolved_padding,
    };
    let container_percentage_resolution_height =
        container_percentage_resolution_height.maybe_sub(resolved_content_box_inset.vertical_axis_sum());
    let container_stretch_resolution_height =
        container_stretch_resolution_height.maybe_sub(resolved_content_box_inset.vertical_axis_sum());
    let parent_size = Size { width: Some(container_inner_width), height: container_percentage_resolution_height };
    // pyro: Quirks Mode §3.5 applies to height sizing only, not relative positioning insets
    // (WPT quirks `percentage-height-quirk-relpos-percent.html`).
    let relpos_parent_size = Size { width: Some(container_inner_width), height: container_stretch_resolution_height };
    // Vertical available space in block flow is indefinite, NOT a min-content
    // constraint: MaxContent is taffy's representation of "indefinite".
    // Passing MinContent here made every descendant grid believe it was being
    // sized under a min-content constraint, in which the maximize-tracks step
    // has zero free space — so auto rows containing only scroll-container
    // items (overflow != visible, automatic minimum size = 0) collapsed to
    // zero height. Browsers size such rows to the item's content.
    let available_space =
        Size { width: AvailableSpace::Definite(container_inner_width), height: AvailableSpace::MaxContent };

    // TODO: handle nested blocks with different widths
    #[cfg(feature = "float_layout")]
    if block_ctx.is_bfc_root() {
        block_ctx.set_width(container_outer_width);
        block_ctx.apply_content_box_inset(FloatInsets::new(
            resolved_content_box_inset.left,
            resolved_content_box_inset.right,
        ));
    }

    // If this block's top margin does not collapse with its children's then the position of its
    // top margin strut is resolved relative to it, and floats adjoining ancestor struts do not
    // adjoin this block's strut.
    #[cfg(feature = "float_layout")]
    if !own_margins_collapse_with_children.start {
        block_ctx.commit_strut();
    }

    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let incoming_margin = if own_margins_collapse_with_children.start {
        block_ctx.incoming_margin
    } else {
        CollapsibleMarginSet::ZERO
    };
    let mut inflow_overflow_rect = Rect::ZERO;
    let mut committed_y_offset = resolved_content_box_inset.top;
    let mut y_offset_for_absolute = resolved_content_box_inset.top;
    let mut first_child_top_margin_set = CollapsibleMarginSet::ZERO;
    let mut active_collapsible_margin_set = CollapsibleMarginSet::ZERO;
    let mut is_collapsing_with_first_margin_set = true;
    let mut first_baseline: Option<f32> = None;
    // pyro: and its last baseline, the last baseline of its last in-flow child that has one.
    let mut last_baseline: Option<f32> = None;
    let mut inline_last_baseline: Option<f32> = None;
    // pyro: the same two in the dominant baseline (`Baselines::dominant_first`), from the
    // children that give the first and last baselines (none where such a child has none).
    let mut dominant_baselines: [Option<f32>; 2] = [None, None];
    // Whether the active margin set contains the margins of a self-collapsing element with
    // clearance. Such margins collapse with the margins of following siblings but the resulting
    // margin does not collapse with the bottom margin of the parent block.
    let mut active_margin_set_has_clearance = false;
    // pyro: `margin-trim: block-start` (css-box-4 §3.3): the block-start margins of the in-flow
    // boxes at the container's block-start edge are truncated to zero, with every margin that
    // collapses with them: the margins their descendants collapse through them, and both margins
    // of a box that is collapsed through, after which the next box is at the edge.
    let mut trims_start_margin = margin_trim.start;
    // pyro: a block whose bottom margin collapses with its children's and that the parent trims
    // at that edge trims them too: they collapse with the parent's trimmed margin (WPT
    // `margin-trim/block-container-block-end-self-collapsing-children-nested-*`).
    let margin_trim =
        Line { start: margin_trim.start, end: margin_trim.end || (block_ctx.trims_block_end() && own_margins_collapse_with_children.end) };
    // pyro: `margin-trim: block-end`: the bottom of the last in-flow box that is not collapsed
    // through, and whether there is one.
    let mut last_solid_item_bottom: Option<f32> = None;
    let mut has_in_flow_box = false;

    #[cfg(feature = "float_layout")]
    {
        let cb_w = (container_outer_width - resolved_border.horizontal_axis_sum()).max(0.0);
        let cb_h = container_percentage_resolution_height;
        for item in items.iter() {
            if item.position.is_out_of_flow() && item.wrap_flow != crate::style::WrapFlow::Auto {
                let inset_left = item.inset.left.maybe_resolve(Some(cb_w), |val, basis| tree.calc(val, basis));
                let inset_right = item.inset.right.maybe_resolve(Some(cb_w), |val, basis| tree.calc(val, basis));
                let inset_top = item.inset.top.maybe_resolve(cb_h, |val, basis| tree.calc(val, basis));
                let inset_bottom = item.inset.bottom.maybe_resolve(cb_h, |val, basis| tree.calc(val, basis));
                let margin = item.margin.map(|m| m.maybe_resolve(Some(cb_w), |val, basis| tree.calc(val, basis)).unwrap_or(0.0));
                let width = item.size.width.or_else(|| {
                    match (inset_left, inset_right) {
                        (Some(l), Some(r)) => Some((cb_w - l - r - margin.left - margin.right).max(0.0)),
                        _ => None,
                    }
                });
                let height = item.size.height.or_else(|| {
                    match (inset_top, inset_bottom, cb_h) {
                        (Some(t), Some(b), Some(h)) => Some((h - t - b - margin.top - margin.bottom).max(0.0)),
                        _ => None,
                    }
                });
                if let (Some(w), Some(h)) = (width, height) {
                    let left = resolved_border.left
                        + inset_left
                            .or_else(|| inset_right.map(|r| cb_w - r - w - margin.left - margin.right))
                            .unwrap_or(resolved_content_box_inset.left - resolved_border.left);
                    let top = resolved_border.top
                        + inset_top
                            .or_else(|| match (inset_bottom, cb_h) {
                                (Some(b), Some(ch)) => Some(ch - b - h - margin.top - margin.bottom),
                                _ => None,
                            })
                            .unwrap_or(resolved_content_box_inset.top - resolved_border.top)
                        - resolved_content_box_inset.top;
                    block_ctx.add_exclusion(
                        left,
                        left + w + margin.left + margin.right,
                        top,
                        top + h + margin.top + margin.bottom,
                        item.wrap_flow,
                        direction == Direction::Rtl,
                    );
                }
            }
        }
    }

    #[cfg(feature = "float_layout")]
    let mut has_active_floats = block_ctx.has_active_floats(committed_y_offset) || block_ctx.has_exclusions();
    #[cfg(not(feature = "float_layout"))]
    let has_active_floats = false;

    for item in items.iter_mut() {
        if item.position.is_out_of_flow() {
            let x = match direction {
                Direction::Ltr => resolved_content_box_inset.left,
                Direction::Rtl => container_outer_width - resolved_content_box_inset.right,
            };
            item.static_position = Point { x, y: y_offset_for_absolute };
            // pyro: an inline-level out-of-flow child (inline-level before `position` blockified
            // it) has the static position of the start of a line at its place: beside the floats
            // there, where `text-align` puts the line's content (Blink's
            // `HandleOutOfFlowPositioned`; WPT `inline-level-absolute-in-block-level-context-*`).
            #[cfg(feature = "float_layout")]
            if item.is_inline_level_oof {
                let line_start = resolved_content_box_inset.left;
                let line_end = container_outer_width - resolved_content_box_inset.right;
                let (left, right) = if block_ctx.has_active_floats(y_offset_for_absolute) {
                    let slot = block_ctx.find_content_slot(y_offset_for_absolute, 0.0, Clear::None, None);
                    (slot.x.max(line_start), (slot.x + slot.width).min(line_end))
                } else {
                    (line_start, line_end)
                };
                let right = right.max(left);
                item.inline_static_x = Some(match line_edge {
                    AxisStaticEdge::Start => left,
                    AxisStaticEdge::End => right,
                    AxisStaticEdge::Center => (left + right) / 2.0,
                });
            }
        } else {
            #[cfg_attr(not(feature = "float_layout"), allow(unused_mut))]
            let mut item_margin = item
                .margin
                .map(|margin| margin.resolve_to_option(container_inner_width, |val, basis| tree.calc(val, basis)));
            // pyro: `margin-trim: block-start` (floats are not in flow and keep their margins)
            #[cfg(feature = "float_layout")]
            let trims_item_start_margin = trims_start_margin && !item.float.is_floated();
            #[cfg(not(feature = "float_layout"))]
            let trims_item_start_margin = trims_start_margin;
            if trims_item_start_margin {
                item_margin.top = Some(0.0);
            }
            let item_non_auto_margin = item_margin.map(|m| m.unwrap_or(0.0));
            let item_non_auto_x_margin_sum = item_non_auto_margin.horizontal_axis_sum();

            let scrollbar_size = item.scrollbar_size;

            // Handle floated boxes
            #[cfg(feature = "float_layout")]
            if let Some(float_direction) = item.float.float_direction() {
                has_active_floats = true;

                // A float with `width: auto` is shrink-to-fit (fit-content) sized: the available
                // space clamped between its min-content and max-content sizes.
                let available_width = (container_inner_width - item_non_auto_x_margin_sum).max(0.0);
                let (item_known_width, item_available_width) = match resolve_sizing_keyword(
                    item.size_style.width,
                    Some(available_width),
                    Some(container_inner_width),
                    |val, basis| tree.calc(val, basis),
                ) {
                    Some(SizingKeywordResolution::Measure(available)) => (None, available),
                    Some(SizingKeywordResolution::Exact(width)) => (Some(width), AvailableSpace::Definite(width)),
                    None => (None, AvailableSpace::Definite(available_width)),
                };
                let item_known_height = resolve_stretch_height(
                    item.size_style.height,
                    container_stretch_resolution_height,
                    item_non_auto_margin,
                    // The margins of a float never collapse
                    Line::FALSE,
                );
                let item_known_width = if !item.min_size_keyword.width.is_auto() || !item.max_size_keyword.width.is_auto() {
                    let preferred = item_known_width.or(item.size.width).unwrap_or_else(|| {
                        tree.measure_child_size(
                            item.node_id,
                            Size { width: None, height: item_known_height },
                            parent_size,
                            Size { width: item_available_width, height: AvailableSpace::MaxContent },
                            SizingMode::InherentSize,
                            crate::AbsoluteAxis::Horizontal,
                            Line::FALSE,
                        )
                    });
                    Some(clamp_width_by_keywords(
                        tree, item, preferred.maybe_clamp(item.min_size.width, item.max_size.width),
                        Some(available_width), Some(container_inner_width), parent_size, true,
                    ).maybe_max(item.min_size.width))
                } else {
                    item_known_width
                };
                let item_known_height = if item.min_size_keyword.height.is_stretch() || item.max_size_keyword.height.is_stretch() {
                    container_stretch_resolution_height.map(|height| {
                        let stretch = (height - item_non_auto_margin.vertical_axis_sum()).max(0.0);
                        let preferred = item_known_height.or(item.size.height).unwrap_or_else(|| tree.measure_child_size(
                            item.node_id, Size { width: item_known_width, height: None }, parent_size,
                            Size { width: item_available_width, height: AvailableSpace::MaxContent },
                            SizingMode::InherentSize, crate::AbsoluteAxis::Vertical, Line::FALSE,
                        ));
                        preferred.maybe_clamp(item.min_size.height, item.max_size.height)
                            .maybe_min(item.max_size_keyword.height.is_stretch().then_some(stretch))
                            .maybe_max(item.min_size_keyword.height.is_stretch().then_some(stretch))
                            .maybe_max(item.min_size.height)
                    }).or(item_known_height)
                } else { item_known_height };
                let mut item_layout = tree.perform_child_layout(
                    item.node_id,
                    Size { width: item_known_width, height: item_known_height },
                    parent_size,
                    Size { width: item_available_width, height: AvailableSpace::MaxContent },
                    SizingMode::InherentSize,
                    // A float establishes a new block formatting context: its margins do not
                    // collapse with the margins of its children
                    Line::FALSE,
                );
                item.oof_candidates = item_layout.oof_candidates.take();
                let margin_box = item_layout.size + item_non_auto_margin.sum_axes();

                // Floats that occur between collapsing margins are positioned as if they had an otherwise
                // empty anonymous block parent taking part in the flow, so the pending collapsible margins
                // contribute to the float's minimum y position (unless those margins collapse with the
                // container's own top margin, in which case they are applied outside the container).
                //
                // In the latter case the position of the float is not fully resolved: margins contributed
                // by later siblings can still collapse into the strut and move the container (and float).
                // Such floats force clearance on cleared elements whose margins adjoin the same strut.
                let adjoins_unresolved_strut =
                    is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start;
                let y_offset_for_float = if adjoins_unresolved_strut {
                    committed_y_offset
                } else {
                    committed_y_offset + active_collapsible_margin_set.resolve()
                };
                let floored = tree.block_child_min_top(item.node_id).filter(|&floor| floor - item_non_auto_margin.top > y_offset_for_float);
                let y_offset_for_float = floored.map_or(y_offset_for_float, |floor| floor - item_non_auto_margin.top);
                let adjoins_unresolved_strut = adjoins_unresolved_strut && floored.is_none();

                // pyro: a float with a `shape-outside` float area
                let mut location = match tree.float_shape_bands(item.node_id, margin_box, item_non_auto_margin, container_inner_width) {
                    Some(bands) => block_ctx.place_shaped_floated_box(
                        item.node_id.into(),
                        margin_box,
                        y_offset_for_float,
                        float_direction,
                        item.clear,
                        adjoins_unresolved_strut,
                        &bands,
                    ),
                    None => block_ctx.place_floated_box(
                        item.node_id.into(),
                        margin_box,
                        y_offset_for_float,
                        float_direction,
                        item.clear,
                        adjoins_unresolved_strut,
                    ),
                };

                // Ensure that content that appears after a float does not get positioned before/above the float
                //
                // FIXME: this isn't quite right, because a second float at the same location
                // shouldn't cause content to push down to it's level
                // committed_y_offset = committed_y_offset.max(location.y);
                // y_offset_for_absolute = y_offset_for_absolute.max(location.y);

                // Convert the margin-box location returned by float placement into a border-box location
                // for the output Layout
                location.y += item_non_auto_margin.top;
                location.x += item_non_auto_margin.left;

                // A relatively positioned float is placed as a float first, then offset by its
                // inset. The offset does not affect the placement of other content (CSS 2.2 9.4.3).
                let inset_offset = resolve_relative_offset(item, relpos_parent_size, direction, tree);
                location.x += inset_offset.x;
                location.y += inset_offset.y;

                // println!("BLOCK FLOATED BOX ({:?}) {:?}", item.node_id, float_direction);
                // println!("w:{} h:{} x:{}, y:{}", margin_box.width, margin_box.height, location.x, location.y);

                // Deferred to the post-loop pass in `compute_inner` (like in-flow items) so that
                // `align-content` can shift `location.y` before the layout is committed.
                item.final_layout = Some(Layout {
                    order: item.order,
                    size: item_layout.size,
                    #[cfg(feature = "content_size")]
                    scrollable_overflow_rect: item_layout.scrollable_overflow_rect,
                    scrollbar_size,
                    location,
                    padding: item.padding,
                    border: item.border,
                    margin: item_non_auto_margin,
                });

                #[cfg(feature = "content_size")]
                {
                    // TODO: Should the overflow of floated boxes count as "inflow_overflow_rect"
                    // or should it be counted separately?
                    let contribution_location = Point {
                        x: location.x - resolved_content_box_inset.left + resolved_padding.left,
                        y: location.y - resolved_border.top,
                    };
                    inflow_overflow_rect = inflow_overflow_rect.union(compute_scrollable_overflow_contribution(
                        contribution_location,
                        item_layout.size,
                        item_layout.scrollable_overflow_rect.rect(),
                        item.border,
                        item.overflow,
                        item.contain,
                        &overflow_container,
                        item_non_auto_margin.map(|value| value.min(0.0)),
                    ));
                }

                continue;
            }

            // Handle non-floated boxes

            // `justify-self` on an in-flow block-level box (css-align-3 §6.1.1). `None` takes the
            // container's `justify-items`, and `normal` lays the box out according to the default
            // block layout rules. `stretch` does too: the default rules already stretch an
            // auto-width box, so it only differs from `normal` for tables and replaced boxes, which
            // would otherwise resolve their own width.
            let justify_self =
                item.justify_self.unwrap_or(justify_items).resolve_self_relative(item.direction, direction, true);
            let is_stretch = justify_self.keyword == AlignItemsKeyword::Stretch;
            // The (resolved) `justify-self` if it is neither `normal` nor `stretch`
            let non_stretch_justify_self = match justify_self.keyword {
                AlignItemsKeyword::Normal | AlignItemsKeyword::Stretch => None,
                _ => Some(justify_self),
            };

            // The inputs to lay the item out with, given the stretch width available to it
            let item_inputs = |tree: &mut Tree, stretch_width: f32| LayoutInput {
                run_mode,
                sizing_mode: SizingMode::InherentSize,
                axis: RequestedAxis::Both,
                known_dimensions: block_item_known_dimensions(
                    tree,
                    item,
                    stretch_width,
                    container_inner_width,
                    container_stretch_resolution_height,
                    item_non_auto_margin,
                    children_margins_adjoin_own_edges,
                    parent_size,
                    is_stretch,
                    non_stretch_justify_self.is_some(),
                ),
                known_dimensions_are_definite: Size {
                    width: true,
                    height: item.max_size_calculation.height.is_none() || !item.size_style.height.is_auto() || item.size.height.is_some(),
                },
                parent_size,
                available_space: available_space.map_width(|_| AvailableSpace::Definite(stretch_width)),
                vertical_margins_are_collapsible: if item.is_in_same_bfc { Line::TRUE } else { Line::FALSE },
                extra_padding: Rect::ZERO,
            };

            let mut y_margin_offset: f32 = 0.0;
            #[cfg(feature = "float_layout")]
            let mut item_avoids_floats = false;
            #[cfg(feature = "float_layout")]
            let mut item_pushed_below_float = false;

            // pyro: the narrowest border box the item can have in a slot: a table, a
            // replaced element or a box of an intrinsic width is as wide as it is laid
            // out in the slot (WPT `floats-wrap-bfc-004`), any other auto width shrinks
            // to the slot, down to its padding and border, its `min-width` and what its
            // negative margins prop it up to (CSS2 §10.3.3).
            let plain_auto = !item.is_in_same_bfc
                && item.size.width.is_none()
                && item.size_style.width.is_auto()
                && !item.is_table
                && !item.is_compressible_replaced
                && non_stretch_justify_self.is_none()
                // pyro: an orthogonal box's width is its block size, set by its
                // content: it is as wide as it is laid out in the slot.
                && !tree.block_child_is_orthogonal(item.node_id);

            let (stretch_width, float_avoiding_position, float_avoiding_width) = if item.is_in_same_bfc {
                let stretch_width = (container_inner_width - item_non_auto_x_margin_sum).max(0.0);
                let position = Point { x: 0.0, y: 0.0 };
                let width = 0.0;

                (stretch_width, position, width)
            } else {
                'block: {
                    // Set y_margin_offset (different bfc child)
                    if !is_collapsing_with_first_margin_set || !own_margins_collapse_with_children.start {
                        y_margin_offset =
                            active_collapsible_margin_set.collapse_with_margin(item_non_auto_margin.top).resolve();
                    };
                    let min_y = committed_y_offset + y_margin_offset;
                    // pyro: a container query container beside floats is placed no higher than the slot
                    // it was last placed in to be styled at its width (`block_child_float_floor`).
                    let cq_width = tree.block_child_container_query_width(item.node_id);
                    let min_y = match cq_width.and(tree.block_child_float_floor(item.node_id)) {
                        Some(floor) => min_y.max(floor),
                        None => min_y,
                    };

                    // In addition to the running flag, check the float context directly:
                    // floats placed by the subtree of a preceding in-flow sibling (in the same
                    // BFC) are not reflected in the flag
                    #[cfg(feature = "float_layout")]
                    if has_active_floats || block_ctx.has_active_floats(min_y) {
                        let x_margins = FloatInsets::new(item_non_auto_margin.left, item_non_auto_margin.right);
                        // An auto width resolves to at least the negation of the margin sum
                        // (so that the margin box width is non-negative, per CSS2 §10.3.3)
                        let min_auto_width = -item_non_auto_x_margin_sum;

                        // Find the highest slot (at or below `min_y`) with enough horizontal space
                        // for the item's border box, which must not overlap any float
                        // The item's height isn't known until it is laid out, so only its styled
                        // (minimum) height is checked against floats below its top edge
                        let mut min_height = item
                            .size
                            .height
                            .maybe_clamp(item.min_size.height, item.max_size.height)
                            .or(item.min_size.height)
                            .unwrap_or(0.0)
                            .max(item.padding_border_sum.height);
                        let frag_end = block_ctx.fragmentainer_end(min_y);
                        let frag_bfc_child = frag_end.is_some() && tree.block_child_is_fragmentable(item.node_id);
                        if let Some(col_end) = frag_end.filter(|_| frag_bfc_child) {
                            let bfc_min_y = min_y + block_ctx.y_offset;
                            min_height = min_height.min((col_end - bfc_min_y).max(1.0));
                        }
                        let mut slot_segment = None;
                        let mut height_retries = 0;
                        let slot = loop {
                            let slot = block_ctx.find_bfc_slot(
                                min_y,
                                min_height,
                                x_margins,
                                direction,
                                item.clear,
                                slot_segment,
                                frag_end,
                            );
                            let Some(segment_id) = slot.segment_id else { break slot };
                            let stretch_width = slot.stretch_width.max(min_auto_width).max(0.0);
                            let mut laid_out = None;
                            let width = if plain_auto {
                                min_auto_width.maybe_clamp(item.min_size.width, item.max_size.width)
                            } else if item.is_table || item.size.width.is_none() {
                                let inputs = item_inputs(tree, stretch_width);
                                let size = tree.compute_child_layout(item.node_id, inputs).size;
                                laid_out = Some(size);
                                size.width
                            } else {
                                let width =
                                    item.size.width.unwrap_or(0.0).maybe_clamp(item.min_size.width, item.max_size.width);
                                // pyro: `max-width: stretch` (and the other keywords) bound it in the slot
                                // (WPT css-sizing `stretch/bfc-next-to-float-2`)
                                clamp_width_by_keywords(
                                    tree,
                                    item,
                                    width,
                                    Some(stretch_width),
                                    Some(container_inner_width),
                                    parent_size,
                                    true,
                                )
                            };
                            if width.max(item.padding_border_sum.width) > slot.border_width + FIT_TOLERANCE {
                                slot_segment = Some(segment_id);
                                continue;
                            }
                            // pyro: a container query container in a slot of another width than it was
                            // styled at takes the slot for now: it is styled at the slot's width, and
                            // placed again from here (css-contain-3 § 2.1; the queries may change what
                            // fits: WPT container-queries `inline-size-bfc-floats`).
                            if let Some(styled) = cq_width {
                                // (the width it gets there: the slot's for an auto width, which stretches to it,
                                // else its own; a fixed-width container in a wider slot is styled already)
                                let item_width =
                                    if plain_auto { slot.border_width } else { width.max(item.padding_border_sum.width) };
                                if styled.is_none_or(|styled| (styled - item_width).abs() > FIT_TOLERANCE) {
                                    tree.set_block_child_float_floor(item.node_id, slot.y);
                                    break slot;
                                }
                            }
                            // pyro: the item must not overlap the floats beside any of its height,
                            // which it has once laid out in the slot: taller than the slot stays as
                            // wide, it is placed again beside the floats of its height (WPT
                            // `table-among-floats-001`, `floats-bfc-003`).
                            if slot.height.is_finite() && height_retries < 8 && !frag_bfc_child {
                                let height = match laid_out {
                                    Some(size) => size.height,
                                    None => {
                                        let inputs = item_inputs(tree, stretch_width);
                                        tree.compute_child_layout(item.node_id, inputs).size.height
                                    }
                                };
                                if height > slot.height + FIT_TOLERANCE && height > min_height + FIT_TOLERANCE {
                                    min_height = height;
                                    height_retries += 1;
                                    continue;
                                }
                            }
                            break slot;
                        };

                        // If the item had to move down to avoid floats then it "separates from the
                        // float": similarly to clearance, its top margin no longer collapses with
                        // the parent's margins.
                        if slot.y > min_y {
                            item_pushed_below_float = true;
                        }

                        has_active_floats = slot.segment_id.is_some();
                        item_avoids_floats = true;
                        let stretch_width = slot.stretch_width.max(min_auto_width).max(0.0);
                        break 'block (stretch_width, Point { x: slot.x, y: slot.y }, slot.border_width);
                    }

                    if !has_active_floats {
                        let stretch_width = (container_inner_width - item_non_auto_x_margin_sum).max(0.0);
                        break 'block (
                            stretch_width,
                            Point { x: resolved_content_box_inset.left, y: min_y },
                            container_inner_width,
                        );
                    }

                    unreachable!("One of the above cases will always be hit");
                }
            };

            let inputs = item_inputs(tree, stretch_width);

            #[cfg(feature = "float_layout")]
            let clear_threshold = {
                let clear_y = committed_y_offset
                    + if is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start {
                        let resolved_incoming = incoming_margin.resolve();
                        incoming_margin
                            .collapse_with_set(active_collapsible_margin_set)
                            .collapse_with_margin(item_non_auto_margin.top)
                            .resolve()
                            - resolved_incoming
                    } else {
                        active_collapsible_margin_set.collapse_with_margin(item_non_auto_margin.top).resolve()
                    };
                block_ctx.cleared_threshold_before(item.clear, block_ctx.fragmentainer_end(clear_y))
            };
            // pyro: whether a float placed before the item adjoins the strut its top margin would
            // collapse into, read before the item's own floats join that strut: a cleared box's own
            // float forced clearance on it, moving it up to that float's bottom over the box before
            // it (`.c { clear: both; height: 50px }` blocks holding floats overlapped).
            #[cfg(feature = "float_layout")]
            let forced_clearance = block_ctx.has_adjoining_float(item.clear);
            #[cfg(feature = "float_layout")]
            let clear_pos = clear_threshold.unwrap_or(f32::NEG_INFINITY);
            #[cfg(not(feature = "float_layout"))]
            let clear_pos = f32::NEG_INFINITY;

            // The height consumed by floats within a same-BFC child, relative to the child's
            // border-top. Added to the parent's contribution once the child's position is known.
            #[cfg(feature = "float_layout")]
            let mut child_float_contribution = f32::NEG_INFINITY;

            let mut item_layout = if item.is_in_same_bfc {
                // Replaced elements may not have a known width (they are sized by their
                // measure function rather than stretch-sized)
                let width = inputs.known_dimensions.width.unwrap_or(stretch_width).max(item.padding_border_sum.width);

                // TODO: account for auto margins
                let inset_left = item_non_auto_margin.left + content_box_inset.left;
                let inset_right = container_outer_width - width - inset_left;
                let insets = FloatInsets::new(inset_left, inset_right);

                // Compute child layout. The child's position is estimated from its top margin collapsed with
                // the preceding margins (the child's own collapsed-through margins are not yet known).
                let escapes_top = is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start;
                let (estimated_y, child_incoming_margin) = if escapes_top {
                    let collapsed = incoming_margin
                        .collapse_with_set(active_collapsible_margin_set)
                        .collapse_with_margin(item_non_auto_margin.top);
                    (committed_y_offset + (collapsed.resolve() - incoming_margin.resolve()), collapsed)
                } else {
                    let collapsed = active_collapsible_margin_set.collapse_with_margin(item_non_auto_margin.top);
                    (committed_y_offset + collapsed.resolve(), collapsed)
                };
                let child_y_offset = estimated_y.max(clear_pos);
                let cleared_incoming_margin = CollapsibleMarginSet::from_margin(item_non_auto_margin.top);
                #[cfg(feature = "float_layout")]
                let float_mark = block_ctx.float_mark();
                #[cfg(feature = "float_layout")]
                let float_snapshot = block_ctx.float_snapshot();
                let sub_incoming = if child_y_offset > estimated_y {
                    cleared_incoming_margin
                } else {
                    child_incoming_margin
                };
                let mut child_block_ctx = block_ctx.sub_context_with_margin(child_y_offset, insets, sub_incoming);
                let output = tree.compute_block_child_layout(item.node_id, inputs, Some(&mut child_block_ctx));
                item.trim_relayout = (margin_trim.end && inputs.run_mode == RunMode::PerformLayout)
                    .then_some((inputs, child_y_offset, insets));

                // Extract float contribution from child block context
                #[cfg(feature = "float_layout")]
                {
                    child_float_contribution = child_block_ctx.floated_content_height_contribution();
                    let child_top_adjoining_floats = child_block_ctx.top_adjoining_floats();
                    // Floats placed while the position of the child's top margin strut was unresolved
                    // also adjoin this block's current strut
                    block_ctx.merge_adjoining_floats(child_top_adjoining_floats);
                }

                #[cfg(feature = "float_layout")]
                let relayout = Some((inputs, insets, child_y_offset, float_mark, float_snapshot));
                #[cfg(not(feature = "float_layout"))]
                let relayout: Option<()> = None;
                (output, relayout)
            } else {
                #[cfg(feature = "float_layout")]
                let has_par_ex = inputs.run_mode == RunMode::PerformLayout
                    && item_avoids_floats
                    && tree.child_count(item.node_id) > 0
                    && tree.block_child_is_fragmentable(item.node_id)
                    && if let Some(col_end) = block_ctx.fragmentainer_end(float_avoiding_position.y) {
                        let par_ex = block_ctx.parallel_exclusions(
                            float_avoiding_position.x,
                            float_avoiding_position.y,
                            float_avoiding_width,
                            item.size.width,
                            col_end,
                        );
                        if !par_ex.is_empty() {
                            tree.set_parallel_exclusions(item.node_id, par_ex);
                            tree.set_parallel_fragmentainer(
                                item.node_id,
                                block_ctx.fragmentainer_band(float_avoiding_position.y),
                            );
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                let output = tree.compute_child_layout(item.node_id, inputs);
                #[cfg(feature = "float_layout")]
                if has_par_ex {
                    tree.clear_parallel_exclusions();
                }
                (output, None)
            };
            let (mut item_layout, same_bfc_float_relayout) = item_layout;
            #[cfg(feature = "float_layout")]
            if item_avoids_floats && tree.block_child_is_fragmentable(item.node_id) {
                let min_auto_width = -item_non_auto_x_margin_sum;
                let min_req_width = if plain_auto {
                    min_auto_width.maybe_clamp(item.min_size.width, item.max_size.width).max(item.padding_border_sum.width)
                } else {
                    item_layout.size.width.max(item.padding_border_sum.width)
                };
                if tree.child_count(item.node_id) == 0 || inputs.known_dimensions.height.is_some() {
                    if let Some(col_end) = block_ctx.fragmentainer_end(float_avoiding_position.y) {
                        let skip = block_ctx.parallel_float_skip_height(
                            float_avoiding_position.y,
                            item_layout.size.height,
                            min_req_width,
                            col_end,
                        );
                        if skip > 0.0 {
                            item_layout.size.height += skip;
                        }
                    }
                }
                if inputs.run_mode == RunMode::PerformLayout && plain_auto {
                    if let Some((first_col_end_rel, col_height)) = block_ctx.fragmentainer_band(float_avoiding_position.y) {
                        if col_height > 0.0 && item_layout.size.height > first_col_end_rel + FIT_TOLERANCE {
                            let x_margins = FloatInsets::new(item_non_auto_margin.left, item_non_auto_margin.right);
                            let total_h = item_layout.size.height;
                            let mut slice_rects = Vec::new();
                            slice_rects.push((0.0, first_col_end_rel.min(total_h), 0.0, item_layout.size.width));
                            let mut rel_start = first_col_end_rel;
                            while rel_start < total_h - FIT_TOLERANCE {
                                let rel_end = (rel_start + col_height).min(total_h);
                                let slice_min_y = float_avoiding_position.y + rel_start;
                                let mut slice_seg = None;
                                let slice_slot = loop {
                                    let s = block_ctx.find_bfc_slot(
                                        slice_min_y,
                                        (rel_end - rel_start).max(1.0),
                                        x_margins,
                                        direction,
                                        Clear::None,
                                        slice_seg,
                                        None,
                                    );
                                    if let Some(seg_id) = s.segment_id {
                                        if s.border_width.max(0.0) + FIT_TOLERANCE < min_req_width {
                                            slice_seg = Some(seg_id);
                                            continue;
                                        }
                                    }
                                    break s;
                                };
                                let w = slice_slot.border_width.max(min_req_width).max(0.0);
                                let dx = slice_slot.x - float_avoiding_position.x;
                                let s0 = rel_start + (slice_slot.y - slice_min_y).max(0.0);
                                if s0 < rel_end - FIT_TOLERANCE {
                                    slice_rects.push((s0, rel_end, dx, w));
                                }
                                rel_start = rel_end;
                            }
                            if slice_rects.iter().any(|&(_, _, dx, w)| {
                                dx.abs() > FIT_TOLERANCE || (w - item_layout.size.width).abs() > FIT_TOLERANCE
                            }) {
                                tree.set_parallel_bfc_inline_rects(item.node_id, slice_rects);
                            }
                        }
                    }
                }
            }
            item.oof_candidates = item_layout.oof_candidates.take();
            let mut final_size = item_layout.size;

            // CSS Rhythm Level 1 § 2.1: round outer block-size up to a positive multiple of
            // `block-step-size` by adding extra margin equally to block-start and block-end.
            let mut block_step_adjusted = false;
            if let Some(step) = item.block_step_size.filter(|&s| s > 0.0) {
                let mt = item_margin.top.unwrap_or(0.0);
                let mb = item_margin.bottom.unwrap_or(0.0);
                let outer_height = final_size.height + mt + mb;
                let target_outer = if outer_height <= 0.0 {
                    step
                } else {
                    (outer_height / step).ceil() * step
                };
                let extra = (target_outer - outer_height).max(0.0);
                if extra > 0.0 {
                    item_margin.top = Some(mt + extra * 0.5);
                    item_margin.bottom = Some(mb + extra * 0.5);
                    block_step_adjusted = true;
                }
            }

            has_in_flow_box = true;
            // pyro: `margin-trim: block-start`
            if trims_item_start_margin {
                item_layout.top_margin = CollapsibleMarginSet::ZERO;
                if item_layout.margins_can_collapse_through {
                    item_layout.bottom_margin = CollapsibleMarginSet::ZERO;
                    item_margin.bottom = Some(0.0);
                } else {
                    trims_start_margin = false;
                }
            }

            let top_margin_set = if block_step_adjusted {
                CollapsibleMarginSet::from_margin(item_margin.top.unwrap_or(0.0))
            } else {
                item_layout.top_margin.collapse_with_margin(item_margin.top.unwrap_or(0.0))
            };
            let mut bottom_margin_set = if block_step_adjusted {
                CollapsibleMarginSet::from_margin(item_margin.bottom.unwrap_or(0.0))
            } else {
                item_layout.bottom_margin.collapse_with_margin(item_margin.bottom.unwrap_or(0.0))
            };

            let mut float_avoiding_position = float_avoiding_position;
            if block_step_adjusted && !item.is_in_same_bfc {
                if !is_collapsing_with_first_margin_set || !own_margins_collapse_with_children.start {
                    let old_y_margin_offset = y_margin_offset;
                    y_margin_offset = active_collapsible_margin_set.collapse_with_set(top_margin_set).resolve();
                    float_avoiding_position.y += y_margin_offset - old_y_margin_offset;
                }
            }

            // Expand auto margins to fill available space
            // Note: Vertical auto-margins for relatively positioned block items simply resolve to 0.
            // See: https://www.w3.org/TR/CSS21/visudet.html#abs-non-replaced-width
            let free_x_space = f32_max(0.0, stretch_width - final_size.width);
            let x_axis_auto_margin_size = {
                let auto_margin_count = item_margin.left.is_none() as u8 + item_margin.right.is_none() as u8;
                if auto_margin_count > 0 {
                    free_x_space / auto_margin_count as f32
                } else {
                    0.0
                }
            };
            let resolved_margin = Rect {
                left: item_margin.left.unwrap_or(x_axis_auto_margin_size),
                right: item_margin.right.unwrap_or(x_axis_auto_margin_size),
                top: item_margin.top.unwrap_or(0.0),
                bottom: item_margin.bottom.unwrap_or(0.0),
            };

            // Resolve item inset
            let inset_offset = resolve_relative_offset(item, relpos_parent_size, direction, tree);

            // Set y_margin_offset (same bfc child)
            if item.is_in_same_bfc
                && (!is_collapsing_with_first_margin_set || !own_margins_collapse_with_children.start)
            {
                y_margin_offset = active_collapsible_margin_set.collapse_with_set(top_margin_set).resolve();
                #[cfg(feature = "float_layout")]
                if block_ctx.has_exclusions() {
                    if let Some(clear_end) = block_ctx.next_clear_exclusion_end_y(committed_y_offset + y_margin_offset, final_size.height) {
                        y_margin_offset = y_margin_offset.max(clear_end - committed_y_offset);
                    }
                }
            };

            // Compute clearance (CSS2.2 9.5.2). Clearance is introduced if the hypothetical position of the
            // item's top border edge (the position it would have with normal margin collapsing) is not past
            // the bottom of the relevant floats. When clearance is introduced the item's border edge is
            // placed at `max(float bottom, hypothetical position)`.
            #[cfg(feature = "float_layout")]
            let mut has_clearance = false;
            #[cfg(not(feature = "float_layout"))]
            let has_clearance = false;
            #[cfg(feature = "float_layout")]
            if item.is_in_same_bfc {
                if let Some(threshold) = clear_threshold {
                    // The hypothetical position always includes the item's collapsed top margin set, even
                    // when those margins collapse with the container's own top margin (and are thus applied
                    // outside the container): in that case they still move the container (and hence the item)
                    // relative to the floats.
                    let (hypothetical_y, escaped_margin) =
                        if is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start {
                            let resolved_incoming = incoming_margin.resolve();
                            let collapsed_with_item = incoming_margin
                                .collapse_with_set(active_collapsible_margin_set)
                                .collapse_with_set(top_margin_set)
                                .resolve();
                            let escaped =
                                incoming_margin.collapse_with_set(active_collapsible_margin_set).resolve() - resolved_incoming;
                            (committed_y_offset + (collapsed_with_item - resolved_incoming), escaped)
                        } else {
                            (
                                committed_y_offset + active_collapsible_margin_set.collapse_with_set(top_margin_set).resolve(),
                                0.0,
                            )
                        };
                    // Clearance is forced (regardless of the hypothetical position) if a relevant float is
                    // adjoining the margin-collapse strut that the item's top margin would collapse into:
                    // if the margins were allowed to collapse they would pull the float down with the item,
                    // so clearance is inserted to separate the two, placing the item just below the float.
                    if forced_clearance || hypothetical_y < threshold {
                        has_clearance = true;
                        // Clearance stops the item's top margin collapsing with preceding margins. If those
                        // preceding margins collapse with the container's own top margin they are applied
                        // outside the container (moving it down), so the item's cleared position within the
                        // container must be reduced by that amount to keep its absolute position correct.
                        y_margin_offset = threshold - committed_y_offset - escaped_margin;
                    }
                }

                // If a same-BFC child placed floats relative to `estimated_y.max(clear_pos)` and its
                // resolved border-top position (`committed_y_offset + y_margin_offset`) differs — e.g.
                // because its own top margin collapsed with a child's positive margin — re-lay it out
                // from the snapshot at the resolved position so FloatContext matches the child's box.
                if let Some((relayout_inputs, insets, child_ctx_y, float_mark_before, float_snapshot)) = same_bfc_float_relayout {
                    let actual_child_y = committed_y_offset + y_margin_offset;
                    let still_escaping = is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start && !has_clearance;
                    if !still_escaping && (actual_child_y - child_ctx_y).abs() > 1e-4 && block_ctx.float_mark() != float_mark_before {
                        block_ctx.restore_floats(&float_snapshot);
                        let relayout_incoming = if has_clearance {
                            CollapsibleMarginSet::from_margin(item_non_auto_margin.top)
                        } else {
                            active_collapsible_margin_set.collapse_with_margin(item_non_auto_margin.top)
                        };
                        let mut child_block_ctx = block_ctx.sub_context_with_margin(actual_child_y, insets, relayout_incoming);
                        item_layout = tree.compute_block_child_layout(item.node_id, relayout_inputs, Some(&mut child_block_ctx));
                        item.oof_candidates = item_layout.oof_candidates.take();
                        item.trim_relayout = (margin_trim.end && relayout_inputs.run_mode == RunMode::PerformLayout)
                            .then_some((relayout_inputs, actual_child_y, insets));
                        child_float_contribution = child_block_ctx.floated_content_height_contribution();
                        let child_top_adjoining_floats = child_block_ctx.top_adjoining_floats();
                        block_ctx.merge_adjoining_floats(child_top_adjoining_floats);
                        final_size = item_layout.size;
                        if !block_step_adjusted {
                            if trims_item_start_margin && item_layout.margins_can_collapse_through {
                                item_layout.bottom_margin = CollapsibleMarginSet::ZERO;
                            }
                            bottom_margin_set = item_layout.bottom_margin.collapse_with_margin(item_margin.bottom.unwrap_or(0.0));
                        }
                    }
                    let item_end_y = actual_child_y + final_size.height;
                    if let Some(col_end) = block_ctx.fragmentainer_end(item_end_y) {
                        block_ctx.mark_parallel_floats_from(float_mark_before, col_end);
                    }
                    block_ctx.add_child_floated_content_height_contribution(actual_child_y + child_float_contribution);
                }
            }

            item.computed_size = item_layout.size;
            item.can_be_collapsed_through = item_layout.margins_can_collapse_through && !has_clearance;
            item.static_position = if item.is_in_same_bfc {
                let uncleared_y = committed_y_offset + active_collapsible_margin_set.resolve();
                Point {
                    x: match direction {
                        Direction::Ltr => resolved_content_box_inset.left,
                        Direction::Rtl => container_outer_width - resolved_content_box_inset.right - final_size.width,
                    },
                    y: uncleared_y.max(clear_pos),
                }
            } else {
                // TODO: handle inset and margins
                Point {
                    x: match direction {
                        Direction::Ltr => float_avoiding_position.x,
                        Direction::Rtl => float_avoiding_position.x + float_avoiding_width - final_size.width,
                    },
                    y: float_avoiding_position.y,
                }
            };
            let mut location = if item.is_in_same_bfc {
                Point {
                    x: match direction {
                        Direction::Ltr => resolved_content_box_inset.left + inset_offset.x + resolved_margin.left,
                        Direction::Rtl => {
                            container_outer_width
                                - resolved_content_box_inset.right
                                - final_size.width
                                - resolved_margin.right
                                + inset_offset.x
                        }
                    },
                    y: committed_y_offset + y_margin_offset + inset_offset.y,
                }
            } else {
                // When the item avoids floats, its non-auto margins are already accounted for in the
                // slot's border-box position/width (margins may overlap floats), so only the auto
                // portion of the resolved margin is added here.
                #[cfg(feature = "float_layout")]
                let (extra_margin_left, extra_margin_right) = if item_avoids_floats {
                    (
                        resolved_margin.left - item_non_auto_margin.left,
                        resolved_margin.right - item_non_auto_margin.right,
                    )
                } else {
                    (resolved_margin.left, resolved_margin.right)
                };
                #[cfg(not(feature = "float_layout"))]
                let (extra_margin_left, extra_margin_right) = (resolved_margin.left, resolved_margin.right);

                // TODO: handle inset and margins
                Point {
                    x: match direction {
                        Direction::Ltr => float_avoiding_position.x + extra_margin_left + inset_offset.x,
                        Direction::Rtl => {
                            float_avoiding_position.x + float_avoiding_width - final_size.width - extra_margin_right
                                + inset_offset.x
                        }
                    },
                    y: float_avoiding_position.y + inset_offset.y,
                }
            };

            // Floats within the child are positioned relative to the child's border-top.

            // Apply alignment. `justify-self` aligns the item's margin box within its alignment
            // container and takes precedence over legacy `text-align`, but auto margins (which have
            // already absorbed the free space) take precedence over `justify-self`.
            let has_auto_x_margin = item_margin.left.is_none() || item_margin.right.is_none();
            let item_outer_width = item_layout.size.width + resolved_margin.horizontal_axis_sum();
            if let (Some(justify_self), false) = (non_stretch_justify_self, has_auto_x_margin) {
                // The alignment container is the containing block, except that a BFC-establishing
                // box placed next to a float aligns within the space left over by the float (in
                // which case the slot is already inset by the item's margins).
                #[cfg(feature = "float_layout")]
                let (container_start, free_x_space) = if item_avoids_floats {
                    (float_avoiding_position.x - resolved_margin.left, float_avoiding_width - item_layout.size.width)
                } else {
                    (resolved_content_box_inset.left, container_inner_width - item_outer_width)
                };
                #[cfg(not(feature = "float_layout"))]
                let (container_start, free_x_space) =
                    (resolved_content_box_inset.left, container_inner_width - item_outer_width);

                let keyword = if matches!(justify_self.safety, AlignmentSafety::Safe) && free_x_space < 0.0 {
                    AlignItemsKeyword::Start
                } else {
                    justify_self.keyword
                };
                let align_to_end = match keyword {
                    AlignItemsKeyword::Center => None,
                    // pyro: `last baseline` falls back to `end` (it aligns flex rows only)
                    AlignItemsKeyword::End
                    | AlignItemsKeyword::FlexEnd
                    | AlignItemsKeyword::SelfEnd
                    | AlignItemsKeyword::LastBaseline => Some(true),
                    _ => Some(false),
                };
                let offset = match align_to_end {
                    None => free_x_space / 2.0,
                    Some(end) if end != direction.is_rtl() => free_x_space,
                    Some(_) => 0.0,
                };
                location.x = container_start + resolved_margin.left + inset_offset.x + offset;
            } else if non_stretch_justify_self.is_none() && item_outer_width < container_inner_width {
                let free_x_space = container_inner_width - item_outer_width;
                match (text_align, direction) {
                    (TextAlign::Auto, _) => {
                        // Do nothing
                    }
                    (TextAlign::LegacyLeft, Direction::Ltr) => {
                        // Do nothing. Left aligned by default.
                    }
                    (TextAlign::LegacyLeft, Direction::Rtl) => location.x -= free_x_space,
                    (TextAlign::LegacyRight, Direction::Ltr) => location.x += free_x_space,
                    (TextAlign::LegacyRight, Direction::Rtl) => {
                        // Do nothing. Right aligned by default.
                    }
                    (TextAlign::LegacyCenter, Direction::Ltr) => location.x += free_x_space / 2.0,
                    (TextAlign::LegacyCenter, Direction::Rtl) => location.x -= free_x_space / 2.0,
                }
            }

            // A block container's first baseline is the first baseline of its first in-flow child
            // that has one. The child's relative offset does not affect it.
            // pyro: an orthogonal child contributes no baseline set (css-align-3 §9.1).
            let orthogonal = tree.block_child_is_orthogonal(item.node_id);
            if first_baseline.is_none() && !orthogonal && !tree.block_child_is_rendered_legend(item.node_id) {
                let child_baseline =
                    child_first_baseline(item_layout.baselines.first, item_layout.size.height, item.overflow.y);
                first_baseline = child_baseline.map(|baseline| location.y - inset_offset.y + baseline);
                if first_baseline.is_some() {
                    dominant_baselines[0] =
                        item_layout.baselines.dominant_first.map(|baseline| location.y - inset_offset.y + baseline);
                }
            }
            // pyro: CSS Align 3 last baseline (`baseline-source: last`, flex/grid `last baseline`):
            // tables contribute their last baseline and scroll-container children clamp to their
            // border box (`child_first_baseline`).
            let is_legend = tree.block_child_is_rendered_legend(item.node_id);
            let child_last_baseline = if orthogonal || is_legend {
                None
            } else if item.is_block_container {
                child_first_baseline(item_layout.baselines.last, item_layout.size.height, item.overflow.y)
            } else {
                child_first_baseline(
                    item_layout.baselines.last.or(item_layout.baselines.first),
                    item_layout.size.height,
                    item.overflow.y,
                )
            };
            if let Some(baseline) = child_last_baseline {
                last_baseline = Some(location.y - inset_offset.y + baseline);
                let dominant = item_layout
                    .baselines
                    .dominant_last
                    .or_else(|| (!item.is_block_container).then_some(item_layout.baselines.dominant_first).flatten())
                    .map(|b| {
                        if item.overflow.y.is_scroll_container() {
                            b.min(item_layout.size.height).max(0.0)
                        } else {
                            b
                        }
                    });
                dominant_baselines[1] = dominant.map(|baseline| location.y - inset_offset.y + baseline);
            }
            // pyro: CSS 2.1 § 10.8.1 inline-block last baseline (`baseline-source: auto`):
            // a scroll-container block child gives its bottom margin edge (`baseline-block-with-overflow-001`),
            // and a table child is skipped (`position-relative-table-*`).
            let child_inline_last = if item.is_table || orthogonal || is_legend {
                None
            } else if item.overflow.y.is_scroll_container() && item.is_block_container {
                Some(item_layout.size.height + resolved_margin.bottom)
            } else if item.is_block_container {
                item_layout.baselines.inline_last
            } else {
                item_layout.baselines.inline_last.or(item_layout.baselines.last).or(item_layout.baselines.first)
            };
            if let Some(baseline) = child_inline_last {
                inline_last_baseline = Some(location.y - inset_offset.y + baseline);
            }

            // Used auto margins include float-avoidance offsets, unlike the alignment margins above.
            #[cfg(feature = "float_layout")]
            let resolved_margin = {
                let mut margin = resolved_margin;
                if item_avoids_floats {
                    if item_margin.left.is_none() {
                        margin.left += float_avoiding_position.x - resolved_content_box_inset.left;
                    }
                    if item_margin.right.is_none() {
                        margin.right += container_outer_width
                            - resolved_content_box_inset.right
                            - float_avoiding_position.x
                            - float_avoiding_width;
                    }
                }
                margin
            };

            // pyro: see `LayoutBlockContainer::block_child_min_top`.
            if let Some(floor) = tree.block_child_min_top(item.node_id) {
                if location.y < floor {
                    location.y = floor;
                }
            }

            // Defer `set_unrounded_layout` to the post-loop pass in `compute_inner` so that
            // `align-content` can shift `location.y` before the layout is committed to the tree.
            item.final_layout = Some(Layout {
                order: item.order,
                size: item_layout.size,
                #[cfg(feature = "content_size")]
                scrollable_overflow_rect: item_layout.scrollable_overflow_rect,
                scrollbar_size,
                location,
                padding: item.padding,
                border: item.border,
                margin: resolved_margin,
            });

            #[cfg(feature = "content_size")]
            {
                let contribution_location = Point {
                    x: location.x - resolved_content_box_inset.left + resolved_padding.left,
                    y: location.y - resolved_border.top,
                };
                inflow_overflow_rect = inflow_overflow_rect.union(compute_scrollable_overflow_contribution(
                    contribution_location,
                    final_size,
                    item_layout.scrollable_overflow_rect.rect(),
                    item.border,
                    item.overflow,
                    item.contain,
                    &overflow_container,
                    resolved_margin.map(|value| value.min(0.0)),
                ));
            }

            // Update first_child_top_margin_set
            //
            // The top margin of an item with clearance does not collapse with the container's top margin,
            // so clearance terminates collapsing without contributing the item's own margins.
            #[cfg(feature = "float_layout")]
            if is_collapsing_with_first_margin_set && item_pushed_below_float {
                // The item's top margin "separated from the float" and must not
                // propagate to the parent
                is_collapsing_with_first_margin_set = false;
            }
            if is_collapsing_with_first_margin_set && has_clearance {
                is_collapsing_with_first_margin_set = false;
            } else if is_collapsing_with_first_margin_set {
                if item.can_be_collapsed_through {
                    first_child_top_margin_set = first_child_top_margin_set
                        .collapse_with_set(top_margin_set)
                        .collapse_with_set(bottom_margin_set);
                } else {
                    first_child_top_margin_set = first_child_top_margin_set.collapse_with_set(top_margin_set);
                    is_collapsing_with_first_margin_set = false;
                }
            }

            // Update active_collapsible_margin_set
            if item.can_be_collapsed_through {
                active_collapsible_margin_set = active_collapsible_margin_set
                    .collapse_with_set(top_margin_set)
                    .collapse_with_set(bottom_margin_set);
                y_offset_for_absolute = committed_y_offset + item_layout.size.height + y_margin_offset;
            } else {
                let overflow_trim = tree.block_child_overflow_trim(item.node_id);
                committed_y_offset = location.y - inset_offset.y + (item_layout.size.height - overflow_trim).max(0.0);
                last_solid_item_bottom = Some(committed_y_offset);
                // A self-collapsing item with clearance is not collapsed through (its margins do not collapse
                // with margins of preceding siblings), but its top and bottom margins still collapse with each
                // other and with the margins of following siblings.
                if has_clearance && item_layout.margins_can_collapse_through {
                    // The element's border edge stays at the cleared position, but its collapsed margin
                    // extends below it: the border edge sits `top margin` inside the collapsed margin, so
                    // following content is offset by `collapsed margin - top margin` from the border edge.
                    committed_y_offset -= top_margin_set.resolve();
                    active_collapsible_margin_set = top_margin_set.collapse_with_set(bottom_margin_set);
                    active_margin_set_has_clearance = true;
                } else {
                    active_collapsible_margin_set = bottom_margin_set;
                    active_margin_set_has_clearance = false;
                }
                y_offset_for_absolute = committed_y_offset + active_collapsible_margin_set.resolve();
                // Committing in-flow content resolves the position of the current margin-collapse strut,
                // so floats placed before this point no longer force clearance
                #[cfg(feature = "float_layout")]
                block_ctx.commit_strut();
            }
        }
    }

    // pyro: `margin-trim: block-end` (css-box-4 §3.3): the block-end margin of the last in-flow
    // box is truncated to zero, with every margin that collapses with it: those of the boxes
    // after the last one that is not collapsed through (which then sit at its bottom edge), or
    // every margin when all the boxes are collapsed through.
    if margin_trim.end && has_in_flow_box {
        let edge = last_solid_item_bottom.unwrap_or(resolved_content_box_inset.top);
        for item in items.iter_mut().rev() {
            if item.position.is_out_of_flow() {
                item.static_position.y = edge;
                continue;
            }
            #[cfg(feature = "float_layout")]
            if item.float.is_floated() {
                continue;
            }
            let inset_offset = resolve_relative_offset(item, relpos_parent_size, direction, tree);
            let collapsed_through = item.can_be_collapsed_through;
            let Some(layout) = item.final_layout.as_mut() else { continue };
            layout.margin.bottom = 0.0;
            if !collapsed_through {
                // pyro: the margins that collapse through this item's bottom edge from its own last
                // children are trimmed too, and its self-collapsing last children move up to the
                // bottom of its last one that is not collapsed through. Laid out again with the trim:
                // the item's size does not change (those margins are outside it). Not when the BFC
                // has floats, which the second layout would place again.
                #[cfg(feature = "float_layout")]
                let relayout_places_floats = block_ctx.has_floats();
                #[cfg(not(feature = "float_layout"))]
                let relayout_places_floats = false;
                if let Some((inputs, y_offset, insets)) = item.trim_relayout.filter(|_| !relayout_places_floats) {
                    let mut child_block_ctx = block_ctx.sub_context(y_offset, insets);
                    child_block_ctx.set_trims_block_end(true);
                    tree.compute_block_child_layout(item.node_id, inputs, Some(&mut child_block_ctx));
                }
                break;
            }
            layout.location.y = edge + inset_offset.y;
            layout.margin.top = 0.0;
        }
        if last_solid_item_bottom.is_none() {
            first_child_top_margin_set = CollapsibleMarginSet::ZERO;
        }
        active_collapsible_margin_set = CollapsibleMarginSet::ZERO;
        active_margin_set_has_clearance = false;
    }

    // The margins of a self-collapsing element with clearance do not collapse with the bottom
    // margin of the parent block: they extend the parent's content height instead of escaping it
    let last_child_bottom_margin_set =
        if active_margin_set_has_clearance { CollapsibleMarginSet::ZERO } else { active_collapsible_margin_set };
    let bottom_y_margin_offset = if active_margin_set_has_clearance {
        active_collapsible_margin_set.resolve()
    } else if own_margins_collapse_with_children.end
        || (is_collapsing_with_first_margin_set && own_margins_collapse_with_children.start)
    {
        0.0
    } else {
        last_child_bottom_margin_set.resolve()
    };

    committed_y_offset += resolved_content_box_inset.bottom + bottom_y_margin_offset;
    let content_height = f32_max(0.0, committed_y_offset);
    (inflow_overflow_rect, content_height, first_child_top_margin_set, last_child_bottom_margin_set, first_baseline, last_baseline, inline_last_baseline, dominant_baselines)
}
