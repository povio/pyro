//! CSS vertical writing modes (`writing-mode` feature).
//!
//! Taffy is a horizontal-tb engine: `width`/x is the inline axis and `height`/+y the block axis.
//! Blitz runs each box's layout algorithm in the axes of the box's own writing mode and translates at
//! the boundary (see [`stylo_taffy::writing_mode`] for the axis mapping):
//!
//! - Style getters: a box's own algorithm reads its style in its own writing mode
//!   (`get_core_container_style`); the algorithm laying it out reads it in *that* algorithm's writing mode
//!   (`get_*_child_style`, `get_oof_item_style`, [`BaseDocument::child_layout_style`]).
//!   [`LayoutPassState::layout_wm`] tracks the writing mode of the running algorithm.
//! - Orthogonal flows ([`compute_child_layout_in_own_wm`]): when a box's writing mode differs from its
//!   parent's, the `LayoutInput` is transposed into the box's axes, its auto inline size is
//!   resolved to fit-content (css-writing-modes-3 §7.3.1), and the `LayoutOutput` is transposed
//!   back. Percentage padding on such a box resolves against the containing block's inline size
//!   ([`LayoutPassState::orthogonal_percent_basis`]).
//! - Geometry: `unrounded_layout` is written by the placing algorithm in *its* writing mode.
//!   [`physicalise_and_round_layout`] converts every layout to physical coordinates (mirroring
//!   the block axis for `*-rl` modes) and rounds it, replacing `taffy::round_layout`.
//!
//! [`compute_child_layout_in_own_wm`]: LayoutPassState::compute_child_layout_in_own_wm
//! [`physicalise_and_round_layout`]: LayoutPassState::physicalise_and_round_layout

use super::{BlockContext, LayoutPassState, resolve_calc_value};
use crate::document::BaseDocument;
use crate::dom_node_id;
use crate::node::Node;
use stylo_taffy::WritingMode;
use stylo_taffy::WritingModeExt;
use taffy::{
    AvailableSpace, AxisStaticEdge, AxisStaticPosition, CoreStyle, Layout, LayoutInput,
    LayoutOutput, NodeId, Point, ResolveOrZero, RoundTree, RunMode, Size, TraversePartialTree,
};

impl BaseDocument {
    /// The writing mode in which the root element's layout algorithm runs: the HTML special case of
    /// css-writing-modes-3 §8 uses the `writing-mode` of its `<body>` child instead of its own.
    pub(crate) fn root_layout_wm(&self, root_id: crate::NodeId) -> WritingMode {
        let root = &self.nodes[root_id];
        let wm = root.writing_mode();
        if root.has_containment() {
            return wm;
        }
        root.children
            .iter()
            .map(|&child| &self.nodes[child])
            .find(|child| {
                child
                    .data
                    .downcast_element()
                    .is_some_and(|el| *el.name.local == *"body")
            })
            .filter(|body| !body.has_containment())
            .map(|body| body.writing_mode())
            .unwrap_or(wm)
    }
}

/// pyro: see [`LayoutPassState::orthogonal_inline_constraints`].
#[derive(Default, Clone, Copy)]
struct InlineConstraints {
    size: Option<f32>,
    min: Option<f32>,
    max: Option<f32>,
}

impl LayoutPassState<'_> {
    /// The writing mode in which `node_id`'s layout algorithm runs (the root's is resolved once per
    /// pass by [`BaseDocument::root_layout_wm`]).
    #[inline]
    pub(crate) fn layout_wm_of(&self, node_id: crate::NodeId) -> WritingMode {
        if Some(node_id) == self.root_id {
            return self.root_wm;
        }
        if self.root_id.is_some_and(|root| {
            let node = &self.nodes[node_id];
            node.is_anonymous()
                && node.layout_parent.get() == Some(root)
                && self.nodes[root].before() != Some(node_id)
                && self.nodes[root].after() != Some(node_id)
        }) {
            // pyro: an anonymous box of the root (its own text, a run of its inline children;
            // not its `::before` or `::after`, which have computed values of their own)
            // takes the root's used writing mode, the principal one (css-writing-modes-3 §8:
            // the root's direct content follows `<body>`'s writing mode).
            return self.root_wm;
        }
        // pyro: an inline box split around block-level content lays its pieces out as the block
        // container around it does (CSS 2.1 § 9.2.1.1; its anonymous blocks inherit from that
        // container too, `create_anonymous_block`): in that container's direction, which places
        // its floats' and clearances' `inline-start`/`inline-end` (WPT css-logical
        // `logical-values-float-clear-reftest`).
        let mut id = node_id;
        while self.nodes[id].is_split_inline() {
            match self.nodes[id].parent {
                Some(parent) if self.nodes[parent].primary_styles().is_some() => {
                    if Some(parent) == self.root_id {
                        return self.root_wm;
                    }
                    id = parent;
                }
                _ => break,
            }
        }
        self.nodes[id].writing_mode()
    }

    /// pyro: whether `node_id` is measured by a grid whose writing mode is orthogonal to that of its own
    /// layout parent: an item of an orthogonal subgrid sizing that grid's tracks (its parent's is the one
    /// its layout cache holds).
    pub(crate) fn measured_across_orthogonal_parent(&self, node_id: NodeId) -> bool {
        let Some(parent) = self.nodes[dom_node_id(node_id)].layout_parent.get() else {
            return false;
        };
        self.layout_wm.is_vertical() != self.layout_wm_of(parent).is_vertical()
    }

    /// Lay out `node_id`, translating between the parent's writing mode and the node's own at an
    /// orthogonal-flow boundary.
    pub(crate) fn compute_child_layout_in_own_wm(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        let node_wm = self.layout_wm_of(dom_node_id(node_id));
        let parent_wm = core::mem::replace(&mut self.layout_wm, node_wm);
        // Set by `dispatch_child_layout` when the node turns out to be a column flex container.
        let parent_align_axis_is_inline =
            core::mem::replace(&mut self.current_align_axis_is_inline, false);

        let mut output = if node_wm.is_vertical() == parent_wm.is_vertical() {
            let mut inputs = inputs;
            if node_wm.is_vertical() && node_wm.is_vertical_lr() != parent_wm.is_vertical_lr() {
                core::mem::swap(&mut inputs.extra_padding.top, &mut inputs.extra_padding.bottom);
            }
            let mut output = self.compute_child_layout_in_current_wm(node_id, inputs, block_ctx);
            if node_wm.is_vertical() && node_wm.is_vertical_lr() != parent_wm.is_vertical_lr() {
                core::mem::swap(&mut output.top_margin, &mut output.bottom_margin);
                // Parallel writing modes with opposite block directions (`vertical-lr` in `vertical-rl`
                // or vice versa) share Taffy's axes but run the block axis the other way.
                let extent = output.size.height;
                for candidate in output.oof_candidates.as_mut_slice() {
                    candidate.static_position.y =
                        mirror_static_position(candidate.static_position.y, extent);
                }
            }
            output
        } else {
            self.compute_orthogonal_child_layout(node_id, inputs, parent_wm)
        };

        let node_block_reversed = node_wm.block_left_is_end();
        let parent_block_reversed = parent_wm.block_left_is_end();
        let mirror_x = node_block_reversed && !parent_wm.is_vertical();
        let mirror_y = (node_block_reversed && parent_wm.is_vertical()) ^ parent_block_reversed;
        if mirror_x || mirror_y {
            self.mirror_child_overflow(node_id, inputs, parent_wm, &mut output, mirror_x, mirror_y);
        }

        self.layout_wm = parent_wm;
        self.current_align_axis_is_inline = parent_align_axis_is_inline;
        output
    }

    /// pyro: kept out of the frame of `compute_child_layout_in_own_wm`, which is on the
    /// stack once per tree level of a recursive layout.
    #[inline(never)]
    fn mirror_child_overflow(
        &self,
        node_id: NodeId,
        inputs: LayoutInput,
        parent_wm: WritingMode,
        output: &mut LayoutOutput,
        mirror_x: bool,
        mirror_y: bool,
    ) {
        let style = self.nodes[dom_node_id(node_id)].layout_style_in(parent_wm);
        let border = style
            .border()
            .resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let client_size = output.size - border.sum_axes();
        let overflow = style.overflow();
        let is_scroll_container =
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
        output.scrollable_overflow_rect = mirror_overflow(
            output.scrollable_overflow_rect,
            client_size,
            Point {
                x: mirror_x,
                y: mirror_y,
            },
            is_scroll_container,
        );
    }

    /// pyro: the content block size of the grid container `node_id` is an item of, when its
    /// `height` (in its own axes) is a length: the space an orthogonal item has in its inline axis
    /// while the grid's rows are not sized yet (used for inline-axis measurement when rows are
    /// unsized, e.g. `grid-self-baseline-not-applied-if-sizing-cyclic-dependency-002`).
    fn grid_parent_definite_block_size(&self, node_id: NodeId) -> Option<f32> {
        let parent = self.nodes[dom_node_id(node_id)].layout_parent.get()?;
        let parent_node = &self.nodes[parent];
        if parent_node.taffy_display() != taffy::Display::Grid {
            return None;
        }
        let style = parent_node.layout_style_in(self.layout_wm_of(parent));
        let height = taffy::CoreStyle::size(&style).height.into_raw();
        if height.tag() != taffy::CompactLength::LENGTH_TAG {
            return None;
        }
        let edges = taffy::CoreStyle::padding(&style).resolve_or_zero(None, resolve_calc_value).vertical_axis_sum()
            + taffy::CoreStyle::border(&style).resolve_or_zero(None, resolve_calc_value).vertical_axis_sum();
        Some(match taffy::CoreStyle::box_sizing(&style) {
            taffy::BoxSizing::BorderBox => (height.value() - edges).max(0.0),
            taffy::BoxSizing::ContentBox => height.value(),
        })
    }

    /// pyro: whether the in-flow block-level box `node_id` resolves its `justify-self` to `stretch`
    /// in its block container (`auto` takes the container's `justify-items`), as Taffy's block
    /// layout resolves it from the same styles (`justify_self.unwrap_or(justify_items)`).
    fn block_child_justify_self_is_stretch(&self, node_id: NodeId) -> bool {
        let node = &self.nodes[dom_node_id(node_id)];
        let Some(parent) = node.layout_parent.get() else {
            return false;
        };
        // Read as the container's block layout reads them: the item's style in the container's
        // writing mode, the container's in its own.
        let parent_wm = self.layout_wm_of(parent);
        let justify_self = taffy::BlockItemStyle::justify_self(&node.layout_style_in(parent_wm)).unwrap_or_else(|| {
            taffy::BlockContainerStyle::justify_items(&self.nodes[parent].layout_style_in(parent_wm))
        });
        justify_self.keyword == taffy::AlignItemsKeyword::Stretch
    }

    #[inline(never)]
    fn compute_orthogonal_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        parent_wm: WritingMode,
    ) -> LayoutOutput {
        let cb_inline = inputs.parent_size.width;
        let percent_basis = self.orthogonal_percent_basis.replace((
            dom_node_id(node_id),
            inputs.parent_size.width.unwrap_or(0.0),
        ));

        let mut inputs = inputs.transpose();
        if self.layout_wm.block_left_is_end() {
            core::mem::swap(&mut inputs.extra_padding.top, &mut inputs.extra_padding.bottom);
        }

        // pyro: css-writing-modes-3 §7.3: where the containing block's size in the orthogonal
        // box's inline axis (its block size) is indefinite, the box's percentages in that axis
        // resolve against the initial containing block's (nearest fixed-size scroll container not
        // implemented), as its auto inline size does below. Block flow only (below).
        let icb_inline = {
            let viewport = self.stylist.device().au_viewport_size();
            if parent_wm.is_vertical() { viewport.width.to_f32_px() } else { viewport.height.to_f32_px() }
        };

        // A block container stretches its in-flow children's inline size and passes it as a known
        // dimension. For an orthogonal child that is its block size, which is content-sized.
        // (An out-of-flow box's known dimensions come from its insets and are kept.)
        let node = &self.nodes[dom_node_id(node_id)];
        let placed_by_block_container = !self.is_out_of_flow(node_id)
            && node
                .layout_parent
                .get()
                // pyro: a flow root too (`inline-block`, `flow-root`: a block container).
                .map(|parent| matches!(self.nodes[parent].taffy_display(), taffy::Display::Block | taffy::Display::FlowRoot))
                .unwrap_or(true);
        // (Only in block flow: a grid or flex item's containing block is its area, whose size an
        // intrinsic sizing pass leaves unknown on purpose, and an out-of-flow box's is definite.)
        let cb_block_definite = inputs.parent_size.width;
        if placed_by_block_container && inputs.parent_size.width.is_none() {
            inputs.parent_size.width = Some(icb_inline);
        }
        // pyro: unless the box is stretched in that axis (`justify-self: stretch`, or `auto` taking
        // the container's `justify-items: stretch`): its block size is then the stretched size the
        // container passes (css-align-3 §6.1.1; WPT css-align `blocks/justify-self-htb-ltr-vrl`).
        if placed_by_block_container
            && taffy::CoreStyle::size(&node.layout_style())
                .height
                .is_auto()
            && !self.block_child_justify_self_is_stretch(node_id)
        {
            inputs.known_dimensions.height = None;
            inputs.known_dimensions_are_definite.height = false;
        }

        let is_intrinsic_inline_measurement = inputs.axis == taffy::RequestedAxis::Horizontal
            && matches!(
                inputs.available_space.width,
                AvailableSpace::MinContent | AvailableSpace::MaxContent
            );

        // pyro: the box's own sizes in its inline axis, from its computed style (a table cell's
        // layout style has no height or max-height: in a horizontal table they are its row's).
        let own_inline = self.orthogonal_inline_constraints(node_id, inputs.parent_size.width, cb_inline);
        if inputs.run_mode != RunMode::PerformHiddenLayout
            && inputs.known_dimensions.width.is_none()
            && is_intrinsic_inline_measurement
            && !placed_by_block_container
            && !(inputs.sizing_mode == taffy::SizingMode::ContentSize
                && self.nodes[dom_node_id(node_id)].flags.is_table_root())
        {
            // pyro: the parent measures the box in its own block axis, the box's inline axis (a
            // table's row heights, a grid's or a flex row's cross sizes): the box contributes the
            // inline size it is laid out at (§7.3.1), not its max-content size.
            if let Some(size) = own_inline.size {
                inputs.known_dimensions.width = Some(size);
                inputs.known_dimensions_are_definite.width = true;
            } else if let Some(max) = own_inline.max {
                let measure_inputs = LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    known_dimensions: Size { width: None, ..inputs.known_dimensions },
                    ..inputs
                };
                let natural = self.compute_child_layout_in_current_wm(node_id, measure_inputs, None).size.width;
                if natural > max {
                    inputs.known_dimensions.width = Some(max.max(own_inline.min.unwrap_or(0.0)));
                    inputs.known_dimensions_are_definite.width = true;
                }
            }
        }
        if inputs.run_mode != RunMode::PerformHiddenLayout
            && inputs.known_dimensions.width.is_none()
            && !is_intrinsic_inline_measurement
            && !(inputs.known_dimensions.height.is_some()
                && self.nodes[dom_node_id(node_id)]
                    .element_data()
                    .is_some_and(crate::layout::replaced::is_replaced))
        {
            let inline_size_is_auto =
                taffy::CoreStyle::size(&self.nodes[dom_node_id(node_id)].layout_style())
                    .width
                    .is_auto();
            if let Some(size) = own_inline.size.filter(|_| inline_size_is_auto) {
                // pyro: a definite inline size the layout style lost (a table cell's `height`).
                inputs.known_dimensions.width = Some(size);
                inputs.known_dimensions_are_definite.width = true;
            } else if inline_size_is_auto {
                // css-writing-modes-3 §7.3.1: an auto inline size in an orthogonal flow is
                // fit-content against the available space in that axis: the containing block's
                // block size if definite, else the initial containing block (nearest fixed-size
                // scroll container not implemented).
                // pyro: in block flow, an indefinite containing block's own `max-` block size
                // (floored by its `min-` block size) limits it, up to the initial containing
                // block's (WPT css-writing-modes `available-size-*`).
                // (An `auto` block size its `min-` and `max-` sizes fix is not definite either.)
                let cb_limit = if placed_by_block_container {
                    self.containing_block_block_limit(node_id, parent_wm)
                } else {
                    None
                };
                let scroller_limit = if placed_by_block_container {
                    let child_wm = self.layout_wm_of(dom_node_id(node_id));
                    self.nearest_scroll_container_inline_limit(node_id, child_wm, icb_inline)
                } else {
                    None
                };
                let cb_block_definite = cb_block_definite
                    .filter(|_| cb_limit.is_none() && !(placed_by_block_container && self.containing_block_size_contained_auto(node_id, parent_wm)));
                let available = match (inputs.available_space.width, cb_block_definite) {
                    (AvailableSpace::Definite(size), _) => size,
                    (AvailableSpace::MinContent, _)
                        if !placed_by_block_container
                            && (inputs.axis != taffy::RequestedAxis::Vertical
                                || self.grid_parent_definite_block_size(node_id).is_none())
                            && (inputs.run_mode == RunMode::PerformLayout
                                || (cb_block_definite.is_none()
                                    && cb_limit.is_none()
                                    && scroller_limit.is_none())) =>
                    {
                        0.0
                    }
                    (_, Some(size)) => scroller_limit.map_or(size, |limit| limit.min(size)),
                    _ => cb_limit
                        .or(scroller_limit)
                        .map_or_else(
                            || {
                                if inputs.axis != taffy::RequestedAxis::Vertical {
                                    self.grid_parent_definite_block_size(node_id).unwrap_or(icb_inline)
                                } else {
                                    icb_inline
                                }
                            },
                            |limit| limit.min(icb_inline),
                        ),
                };
                // pyro: in block flow, less the box's margins in that axis (percentages of the
                // containing block's inline size; `auto` is zero), as a block's stretched size is
                // (an out-of-flow box's available space is already its inset-modified containing
                // block less its margins).
                use taffy::MaybeResolve as _;
                let margin = taffy::CoreStyle::margin(&self.nodes[dom_node_id(node_id)].layout_style());
                let basis = Some(cb_inline.unwrap_or(0.0));
                let margins = margin.left.maybe_resolve(basis, resolve_calc_value).unwrap_or(0.0)
                    + margin.right.maybe_resolve(basis, resolve_calc_value).unwrap_or(0.0);
                let available = if placed_by_block_container { (available - margins).max(0.0) } else { available };
                let measure = |doc: &mut Self, available_space: AvailableSpace| {
                    let measure_inputs = LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        axis: taffy::RequestedAxis::Horizontal,
                        known_dimensions: Size {
                            width: None,
                            height: inputs.known_dimensions.height,
                        },
                        available_space: Size {
                            width: available_space,
                            height: inputs.available_space.height,
                        },
                        ..inputs
                    };
                    doc.compute_child_layout_in_current_wm(node_id, measure_inputs, None)
                        .size
                        .width
                };
                let max_content = measure(self, AvailableSpace::MaxContent);
                let min_content = measure(self, AvailableSpace::MinContent);
                let mut width = available.min(max_content).max(min_content);
                // pyro: an inline size the preferred aspect ratio gives from the block size is no
                // smaller than the content's min-content size when `min-inline-size` is `auto`
                // (the automatic minimum size, css-sizing-4 § 5.1; WPT css-sizing
                // `aspect-ratio/block-aspect-ratio-017`).
                let style = self.nodes[dom_node_id(node_id)].layout_style();
                let overflow = taffy::CoreStyle::overflow(&style);
                if taffy::CoreStyle::aspect_ratio(&style).is_some()
                    && inputs.known_dimensions.height.is_some()
                    && taffy::CoreStyle::min_size(&style).width.is_auto()
                    && !overflow.x.is_scroll_container()
                    && !overflow.y.is_scroll_container()
                {
                    let max_width = taffy::CoreStyle::max_size(&style).width;
                    drop(style);
                    let content_inputs = LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: taffy::SizingMode::ContentSize,
                        axis: taffy::RequestedAxis::Horizontal,
                        known_dimensions: Size::NONE,
                        available_space: Size {
                            width: AvailableSpace::MinContent,
                            height: inputs.available_space.height,
                        },
                        ..inputs
                    };
                    let content =
                        self.compute_child_layout_in_current_wm(node_id, content_inputs, None).size.width;
                    use taffy::MaybeMath as _;
                    let content = content
                        .maybe_min(max_width.maybe_resolve(inputs.parent_size.width, resolve_calc_value));
                    width = width.max(content);
                }
                // pyro: then clamped by its own `max-` and `min-` inline sizes (§7.3.1).
                let width = own_inline.max.map_or(width, |max| width.min(max));
                let width = own_inline.min.map_or(width, |min| width.max(min));
                inputs.known_dimensions.width = Some(width);
                inputs.known_dimensions_are_definite.width = true;
            }
        }

        let mut output = self.compute_child_layout_in_current_wm(node_id, inputs, None);
        self.orthogonal_percent_basis = percent_basis;
        transpose_static_positions(&mut output, self.layout_wm, parent_wm);
        output.transpose()
    }

    /// pyro: whether the box's layout parent has size containment and an `auto` block size: its
    /// block size (that of no content) is then no definite basis for an orthogonal child's inline size.
    fn containing_block_size_contained_auto(&self, node_id: NodeId, parent_wm: WritingMode) -> bool {
        let Some(parent) = self.nodes[dom_node_id(node_id)].layout_parent.get() else { return false };
        let Some(computed) = self.nodes[parent].primary_styles() else { return false };
        let position = computed.get_position();
        let block_size = if parent_wm.is_vertical() { &position.width } else { &position.height };
        matches!(block_size, style::values::computed::Size::Auto)
            && computed.get_box().used_containment().intersects(style::values::computed::Contain::SIZE | style::values::computed::Contain::BLOCK_SIZE)
    }

    /// pyro: the limit an indefinite containing block (the box's layout parent) puts on an
    /// orthogonal box's available inline space: its `max-` block size as a content-box length,
    /// floored by its `min-` block size (css-writing-modes-3 §7.3.1), when its block size is `auto`.
    /// Lengths only.
    fn containing_block_block_limit(&self, node_id: NodeId, parent_wm: WritingMode) -> Option<f32> {
        use taffy::MaybeResolve as _;
        let parent = self.nodes[dom_node_id(node_id)].layout_parent.get()?;
        let style = self.nodes[parent].layout_style_in(parent_wm);
        if !taffy::CoreStyle::size(&style).height.is_auto() {
            return None;
        }
        let max = taffy::CoreStyle::max_size(&style).height.maybe_resolve(None, resolve_calc_value)?;
        let min = taffy::CoreStyle::min_size(&style).height.maybe_resolve(None, resolve_calc_value).unwrap_or(0.0);
        let limit = max.max(min);
        if taffy::CoreStyle::box_sizing(&style) == taffy::BoxSizing::BorderBox {
            let pb = taffy::CoreStyle::padding(&style).resolve_or_zero(None, resolve_calc_value)
                + taffy::CoreStyle::border(&style).resolve_or_zero(None, resolve_calc_value);
            return Some((limit - pb.top - pb.bottom).max(0.0));
        }
        Some(limit)
    }

    /// pyro: the available inline space from the nearest ancestor scroll container (css-writing-modes-3
    /// §7.3.1) with a definite size or max-size constraint in the orthogonal box's inline axis,
    /// as a content-box length capped by `icb_inline`.
    fn nearest_scroll_container_inline_limit(&self, node_id: NodeId, box_wm: WritingMode, icb_inline: f32) -> Option<f32> {
        use style::values::computed::Overflow;
        use taffy::MaybeResolve as _;
        let vertical = box_wm.is_vertical();
        let mut cur = self.nodes[dom_node_id(node_id)].layout_parent.get();
        while let Some(anc) = cur {
            let node = &self.nodes[anc];
            if let Some(computed) = node.primary_styles() {
                let b = computed.get_box();
                let overflow = if vertical { b.overflow_y } else { b.overflow_x };
                if matches!(overflow, Overflow::Hidden | Overflow::Scroll | Overflow::Auto) {
                    let style = node.layout_style_in(WritingMode::empty());
                    let (sz, min_sz, max_sz, pb_a, pb_b) = if vertical {
                        let pb = taffy::CoreStyle::padding(&style).resolve_or_zero(None, resolve_calc_value)
                            + taffy::CoreStyle::border(&style).resolve_or_zero(None, resolve_calc_value);
                        (
                            taffy::CoreStyle::size(&style).height.maybe_resolve(None, resolve_calc_value),
                            taffy::CoreStyle::min_size(&style).height.maybe_resolve(None, resolve_calc_value),
                            taffy::CoreStyle::max_size(&style).height.maybe_resolve(None, resolve_calc_value),
                            pb.top,
                            pb.bottom,
                        )
                    } else {
                        let pb = taffy::CoreStyle::padding(&style).resolve_or_zero(None, resolve_calc_value)
                            + taffy::CoreStyle::border(&style).resolve_or_zero(None, resolve_calc_value);
                        (
                            taffy::CoreStyle::size(&style).width.maybe_resolve(None, resolve_calc_value),
                            taffy::CoreStyle::min_size(&style).width.maybe_resolve(None, resolve_calc_value),
                            taffy::CoreStyle::max_size(&style).width.maybe_resolve(None, resolve_calc_value),
                            pb.left,
                            pb.right,
                        )
                    };
                    if sz.is_some() || max_sz.is_some() {
                        let mut limit = sz.unwrap_or(f32::INFINITY);
                        if let Some(m) = max_sz {
                            limit = limit.min(m);
                        }
                        if let Some(m) = min_sz {
                            limit = limit.max(m);
                        }
                        if taffy::CoreStyle::box_sizing(&style) == taffy::BoxSizing::BorderBox {
                            limit = (limit - pb_a - pb_b).max(0.0);
                        }
                        return Some(limit.max(0.0).min(icb_inline));
                    }
                    return None;
                }
            }
            cur = node.layout_parent.get();
        }
        None
    }

    /// pyro: an orthogonal box's `size`, `min-` and `max-` sizes in its inline axis as border-box
    /// lengths, from its computed style (`basis`: their percentages' basis, if definite;
    /// `padding_basis`: the containing block's inline size, for percentage padding).
    fn orthogonal_inline_constraints(&self, node_id: NodeId, basis: Option<f32>, padding_basis: Option<f32>) -> InlineConstraints {
        use taffy::MaybeResolve as _;
        let node = &self.nodes[dom_node_id(node_id)];
        let Some(computed) = node.primary_styles() else { return InlineConstraints::default() };
        let position = computed.get_position();
        let (size, min, max) = if computed.writing_mode.is_vertical() {
            (
                stylo_taffy::convert::dimension(&position.height),
                stylo_taffy::convert::dimension(&position.min_height),
                stylo_taffy::convert::max_size(&position.max_height),
            )
        } else {
            (
                stylo_taffy::convert::dimension(&position.width),
                stylo_taffy::convert::dimension(&position.min_width),
                stylo_taffy::convert::max_size(&position.max_width),
            )
        };
        let style = node.layout_style();
        // (Percentage padding resolves against the containing block's inline size, css-writing-modes-3 §7.3.)
        let pb = taffy::CoreStyle::padding(&style).resolve_or_zero(padding_basis, resolve_calc_value)
            + taffy::CoreStyle::border(&style).resolve_or_zero(padding_basis, resolve_calc_value);
        let extra = pb.left + pb.right;
        let border_box = |value: Option<f32>| {
            value.map(|value| match taffy::CoreStyle::box_sizing(&style) {
                taffy::BoxSizing::ContentBox => value + extra,
                taffy::BoxSizing::BorderBox => value.max(extra),
            })
        };
        let size = border_box(size.maybe_resolve(basis, resolve_calc_value));
        let min = border_box(min.maybe_resolve(basis, resolve_calc_value));
        let max = border_box(max.maybe_resolve(basis, resolve_calc_value));
        let min = min.filter(|&min| min > extra);
        let size = size.map(|size| size.max(min.unwrap_or(0.0)).min(max.unwrap_or(f32::INFINITY).max(min.unwrap_or(0.0))));
        InlineConstraints { size, min, max }
    }

    /// Convert every `unrounded_layout` (written in the writing mode of the box that placed it) to
    /// physical coordinates and round it into `final_layout`, replacing `taffy::round_layout`.
    /// Subtrees whose rounding cannot have changed are skipped (see [`RoundTree::rounded_unchanged`]).
    pub(crate) fn physicalise_and_round_layout(&mut self, root: NodeId) {
        let viewport = self.stylist.device().au_viewport_size();
        let viewport = Size {
            width: viewport.width.to_f32_px(),
            height: viewport.height.to_f32_px(),
        };
        let root_wm = self.layout_wm_of(dom_node_id(root));
        self.round_counts = (0, 0);
        self.physicalise_and_round_inner(root, root_wm, viewport, Point::ZERO);
        crate::resolve::phase_profile::rounded(self.round_counts);
        #[cfg(debug_assertions)]
        self.assert_rounding_is_current(root, root_wm, viewport, Point::ZERO);
    }

    /// pyro: round newly appended hoisted children of `placer` when `placer` itself was already
    /// rounded earlier in the pass (e.g. top-layer elements escaping an SVG `<foreignObject>`).
    pub(crate) fn physicalise_and_round_hoisted(&mut self, placer: NodeId, hoisted: &[NodeId]) {
        if hoisted.is_empty() {
            return;
        }
        let viewport = self.stylist.device().au_viewport_size();
        let viewport = Size {
            width: viewport.width.to_f32_px(),
            height: viewport.height.to_f32_px(),
        };
        let placer_wm = self.layout_wm_of(dom_node_id(placer));
        let unrounded = physical_layout(self.get_unrounded_layout(placer), placer_wm, viewport, false);
        let (_, frac) = rounded_layout(unrounded, Point::ZERO);
        for &child in hoisted {
            self.physicalise_and_round_inner(child, placer_wm, unrounded.size, frac);
            #[cfg(debug_assertions)]
            self.assert_rounding_is_current(child, placer_wm, unrounded.size, frac);
        }
    }

    /// `parent_frac` is the fractional part (in `[0, 1)`) of the parent's unrounded absolute
    /// position: all the rounding of a box and its subtree depends on besides their own layouts
    /// (see [`rounded_layout`]).
    fn physicalise_and_round_inner(
        &mut self,
        node_id: NodeId,
        placer_wm: WritingMode,
        placer_size: Size<f32>,
        parent_frac: Point<f32>,
    ) {
        // pyro: a node without a box (a text or comment node left among the layout children: a
        // `display: contents` option's text in a list box) has no layout to round; it panicked
        // (WPT selection/crashtests `selection-modify-extend-forward-on-option`).
        if !matches!(
            self.doc.nodes[dom_node_id(node_id)].data,
            crate::NodeData::Element(_) | crate::NodeData::AnonymousBlock(_) | crate::NodeData::Document(_)
        ) {
            return;
        }
        // pyro: only a vertical placer reads it (`physical_layout`).
        let is_scroll_container = placer_wm.is_vertical() && {
            let overflow = self.doc.nodes[dom_node_id(node_id)].layout_style().overflow();
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container()
        };
        let unrounded = physical_layout(
            self.get_unrounded_layout(node_id),
            placer_wm,
            placer_size,
            is_scroll_container,
        );
        self.round_counts.0 += 1;

        // Keyed on the physical layout: a `*-rl` box's x depends on its placer's size. That, the
        // parent's fractional offset and the subtree's unrounded layouts, whose changes are damage,
        // are all the rounding below reads: a subtree moved by whole pixels rounds as it did.
        if self.rounded_unchanged(node_id, &unrounded, parent_frac.x, parent_frac.y) {
            self.round_counts.1 += 1;
            return;
        }
        self.record_rounded(node_id, &unrounded, parent_frac.x, parent_frac.y);

        let (layout, frac) = rounded_layout(unrounded, parent_frac);
        let size = unrounded.size;

        // `unrounded_layout` is left in the placer's writing mode: Taffy's cache may skip re-placing
        // this node on a later layout, and only `final_layout` is read downstream.
        self.set_final_layout(node_id, &layout);

        let wm = self.layout_wm_of(dom_node_id(node_id));
        // pyro: `content_box_subpixel_offset` (upstream #1382) stays zero: screenshots keep
        // text at the whole-pixel content box, and print moves text to its layout-unit x itself
        // (`fractional_text_x` in blitz-paint).
        self.node_from_id_mut(node_id).layout_data_mut().writing_mode = wm;
        // pyro: a table where it was rounds again only the cells its grid placed since:
        // the others' layouts and offsets, all their rounding reads, are the same.
        let table_cells = (self.nodes[dom_node_id(node_id)].flags.is_table_root() && !wm.is_vertical())
            .then(|| crate::layout::table::table_cells_to_round(self, dom_node_id(node_id), frac))
            .flatten();
        if let Some(cells) = table_cells {
            let node = &self.nodes[dom_node_id(node_id)];
            let pseudos = [node.before(), node.after()];
            for child in cells.into_iter().chain(pseudos.into_iter().flatten()) {
                let child = crate::taffy_node_id(child);
                if !self.is_out_of_flow(child) {
                    crate::util::ensure_stack(|| self.physicalise_and_round_inner(child, wm, size, frac));
                }
            }
            for index in 0..self.hoisted_child_count(node_id) {
                let child = self.get_hoisted_child_id(node_id, index);
                crate::util::ensure_stack(|| self.physicalise_and_round_inner(child, wm, size, frac));
            }
            return;
        }
        for index in 0..self.child_count(node_id) {
            let child = self.get_child_id(node_id, index);
            if !self.is_out_of_flow(child) {
                crate::util::ensure_stack(|| self.physicalise_and_round_inner(child, wm, size, frac));
            }
        }
        for index in 0..self.hoisted_child_count(node_id) {
            let child = self.get_hoisted_child_id(node_id, index);
            crate::util::ensure_stack(|| self.physicalise_and_round_inner(child, wm, size, frac));
        }
        for child in self.annotation_in_flow_children(node_id) {
            crate::util::ensure_stack(|| self.physicalise_and_round_inner(child, wm, size, Point::ZERO));
        }
    }

    fn annotation_in_flow_children(&self, node_id: NodeId) -> Vec<NodeId> {
        let Some(inline_layout) = self.doc.nodes[dom_node_id(node_id)]
            .element_data()
            .and_then(|el| el.inline_layout_data.as_ref())
        else {
            return Vec::new();
        };
        if inline_layout.annotations.is_empty() {
            return Vec::new();
        }
        let mut children = Vec::new();
        for ann in &inline_layout.annotations {
            for ibox in ann.layout.inline_boxes() {
                if ibox.kind == parley::InlineBoxKind::InFlow {
                    let cid = crate::taffy_node_id(crate::NodeId::from_u64(ibox.id));
                    if !children.contains(&cid) {
                        children.push(cid);
                    }
                }
            }
        }
        children
    }

    /// Rounds the whole tree without the skip and without writing: what the skip left in place must
    /// be what this computes. Geometry that goes stale silently is the failure this guards against.
    #[cfg(debug_assertions)]
    fn assert_rounding_is_current(
        &self,
        node_id: NodeId,
        placer_wm: WritingMode,
        placer_size: Size<f32>,
        parent_frac: Point<f32>,
    ) {
        // (No box to round: `physicalise_and_round_inner`.)
        if !matches!(
            self.doc.nodes[dom_node_id(node_id)].data,
            crate::NodeData::Element(_) | crate::NodeData::AnonymousBlock(_) | crate::NodeData::Document(_)
        ) {
            return;
        }
        let is_scroll_container = placer_wm.is_vertical() && {
            let overflow = self.doc.nodes[dom_node_id(node_id)].layout_style().overflow();
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container()
        };
        let unrounded = physical_layout(self.get_unrounded_layout(node_id), placer_wm, placer_size, is_scroll_container);
        let (layout, frac) = rounded_layout(unrounded, parent_frac);
        let node = self.node_from_id(node_id);
        // Formatted, as NaNs (never equal) must not fail this.
        let current = node.final_layout();
        assert!(
            *current == layout || format!("{current:?}") == format!("{layout:?}"),
            "incremental rounding left a stale layout on {:?} ({:?}): {current:?}, should be {layout:?}",
            node.id,
            node.data.downcast_element().map(|el| &el.name.local),
        );
        let wm = self.layout_wm_of(dom_node_id(node_id));
        assert_eq!(node.layout_data().writing_mode, wm, "stale writing mode on {:?}", node.id);
        for index in 0..self.child_count(node_id) {
            let child = self.get_child_id(node_id, index);
            if !self.is_out_of_flow(child) {
                crate::util::ensure_stack(|| self.assert_rounding_is_current(child, wm, unrounded.size, frac));
            }
        }
        for index in 0..self.hoisted_child_count(node_id) {
            let child = self.get_hoisted_child_id(node_id, index);
            crate::util::ensure_stack(|| self.assert_rounding_is_current(child, wm, unrounded.size, frac));
        }
        for child in self.annotation_in_flow_children(node_id) {
            crate::util::ensure_stack(|| self.assert_rounding_is_current(child, wm, unrounded.size, Point::ZERO));
        }
    }
}

/// Rounds half up (`-2.5` to `-2`, as Blink's `LayoutUnit::Round`): the only rounding that moves
/// with the pixel grid, `round(k + v) == k + round(v)` for every integer `k`, which `f32::round`
/// (half away from zero) is not across zero. Exact for `f32` values.
#[inline]
fn round_half_up(v: f32) -> f32 {
    let rounded = v.round();
    if v - rounded == 0.5 { rounded + 1.0 } else { rounded }
}

/// `unrounded` (physical) rounded, as in `taffy::round_layout`: the box's outer edges are rounded in
/// absolute coordinates and every inner edge is rounded relative to them, so adjacent boxes never
/// overlap or gap.
///
/// pyro: the absolute coordinates are kept modulo whole pixels. `parent_frac` is the
/// fractional part of the parent's absolute position; the box's position in the pixel grid is
/// `parent_frac + location`, rounded half up, and the parent's is `parent_frac` rounded. Moving the
/// parent by whole pixels changes nothing here (the arithmetic never sees the whole pixels), so
/// a subtree moved that way needs no rounding again (`RoundTree::rounded_unchanged`), and the
/// sums are taken near zero, where `f32` is finest. Also returns the box's fractional offset, for
/// its children.
fn rounded_layout(unrounded: Layout, parent_frac: Point<f32>) -> (Layout, Point<f32>) {
    let pos = Point {
        x: parent_frac.x + unrounded.location.x,
        y: parent_frac.y + unrounded.location.y,
    };
    let size = unrounded.size;
    let rounded_pos = Point {
        x: round_half_up(pos.x),
        y: round_half_up(pos.y),
    };
    let rounded_end = Point {
        x: round_half_up(pos.x + size.width),
        y: round_half_up(pos.y + size.height),
    };
    let from_left = |v: f32| round_half_up(pos.x + v) - rounded_pos.x;
    let from_top = |v: f32| round_half_up(pos.y + v) - rounded_pos.y;
    let from_right = |v: f32| rounded_end.x - round_half_up(pos.x + size.width - v);
    let from_bottom = |v: f32| rounded_end.y - round_half_up(pos.y + size.height - v);

    let mut layout = unrounded;
    layout.location = Point {
        x: rounded_pos.x - round_half_up(parent_frac.x),
        y: rounded_pos.y - round_half_up(parent_frac.y),
    };
    layout.size = Size {
        width: rounded_end.x - rounded_pos.x,
        height: rounded_end.y - rounded_pos.y,
    };
    layout.scrollbar_size = unrounded.scrollbar_size.map(f32::round);
    layout.border = taffy::Rect {
        left: from_left(unrounded.border.left),
        right: from_right(unrounded.border.right),
        top: from_top(unrounded.border.top),
        bottom: from_bottom(unrounded.border.bottom),
    };
    layout.padding = taffy::Rect {
        left: from_left(unrounded.padding.left),
        right: from_right(unrounded.padding.right),
        top: from_top(unrounded.padding.top),
        bottom: from_bottom(unrounded.padding.bottom),
    };
    let overflow = unrounded.scrollable_overflow_rect.rect();
    layout.scrollable_overflow_rect = taffy::ScrollableOverflow::new(
        taffy::Rect {
            left: from_left(overflow.left),
            right: from_left(overflow.right),
            top: from_top(overflow.top),
            bottom: from_top(overflow.bottom),
        },
        unrounded.scrollable_overflow_rect.is_reversed(),
    );
    // The box's fractional offset: `pos` less its whole pixels (exact in `f32`).
    let frac = Point {
        x: pos.x - pos.x.floor(),
        y: pos.y - pos.y.floor(),
    };
    (layout, frac)
}

/// Map the static positions of `output`'s out-of-flow candidates (relative to the border box of a
/// node laid out in `child_wm`) into `parent_wm`, ahead of [`LayoutOutput::transpose`],
/// which leaves them untouched. The block axis of `vertical-rl` runs against Taffy's
/// coordinate, so that coordinate is mirrored within the node's size.
fn transpose_static_positions(
    output: &mut LayoutOutput,
    child_wm: WritingMode,
    parent_wm: WritingMode,
) {
    if output.oof_candidates.is_empty() {
        return;
    }
    let vertical_wm = if child_wm.is_vertical() {
        child_wm
    } else {
        parent_wm
    };
    let mirror_block = !vertical_wm.is_vertical_lr();
    let size = output.size;
    for candidate in output.oof_candidates.as_mut_slice() {
        let Point { mut x, mut y } = candidate.static_position;
        if mirror_block {
            if child_wm.is_vertical() {
                y = mirror_static_position(y, size.height);
            } else {
                x = mirror_static_position(x, size.width);
            }
        }
        // pyro: the `safe` overflow position stays with its logical axis (inline or block) instead of its physical
        // one, as in Blink: a vertical flex container's `align-self: safe` falls back in the containing block's
        // axis of the same name (WPT css-flexbox `abspos/flex-abspos-align-self-safe-outer-cb-001/002`)
        let (x_safety, y_safety) = (x.align.safety, y.align.safety);
        let (mut new_x, mut new_y) = (y, x);
        for (axis, safety) in [(&mut new_x, x_safety), (&mut new_y, y_safety)] {
            if axis.align.safety != safety {
                axis.align.safety = safety;
                axis.align.fallback = if safety == taffy::AlignmentSafety::Safe { AxisStaticEdge::Start } else { axis.align.keyword };
            }
        }
        candidate.static_position = Point { x: new_x, y: new_y };
    }
}

fn mirror_static_position(position: AxisStaticPosition, extent: f32) -> AxisStaticPosition {
    let flip = |edge: AxisStaticEdge| match edge {
        AxisStaticEdge::Start => AxisStaticEdge::End,
        AxisStaticEdge::End => AxisStaticEdge::Start,
        AxisStaticEdge::Center => AxisStaticEdge::Center,
    };
    AxisStaticPosition {
        area: taffy::Line {
            start: extent - position.area.end,
            end: extent - position.area.start,
        },
        align: taffy::AxisStaticAlign {
            keyword: flip(position.align.keyword),
            fallback: flip(position.align.fallback),
            ..position.align
        },
        safe_area: position.safe_area.map(|l| taffy::Line {
            start: extent - l.end,
            end: extent - l.start,
        }),
    }
}

fn mirror_overflow(
    overflow: taffy::ScrollableOverflow,
    client_size: Size<f32>,
    axes: Point<bool>,
    is_scroll_container: bool,
) -> taffy::ScrollableOverflow {
    let mut rect = overflow.rect();
    let mut reversed = overflow.is_reversed();
    if axes.x {
        let left = client_size.width - rect.right;
        rect.right = (client_size.width - rect.left).max(0.0);
        rect.left = left.min(0.0);
        reversed.x = is_scroll_container && !reversed.x;
    }
    if axes.y {
        let top = client_size.height - rect.bottom;
        rect.bottom = (client_size.height - rect.top).max(0.0);
        rect.top = top.min(0.0);
        reversed.y = is_scroll_container && !reversed.y;
    }
    taffy::ScrollableOverflow::new(rect, reversed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrored_overflow_preserves_both_sides_and_scroll_container_flags() {
        for is_scroll_container in [false, true] {
            let original = taffy::ScrollableOverflow::new(
                taffy::Rect {
                    left: -96.0,
                    right: 204.0,
                    top: -20.0,
                    bottom: 150.0,
                },
                Point { x: false, y: false },
            );
            let size = Size {
                width: 100.0,
                height: 80.0,
            };
            let axes = Point { x: true, y: true };
            let mirrored = mirror_overflow(original, size, axes, is_scroll_container);
            assert_eq!(
                mirrored.rect(),
                taffy::Rect {
                    left: -104.0,
                    right: 196.0,
                    top: -70.0,
                    bottom: 100.0
                }
            );
            assert_eq!(
                mirrored.is_reversed(),
                Point {
                    x: is_scroll_container,
                    y: is_scroll_container
                }
            );
            assert_eq!(
                mirror_overflow(mirrored, size, axes, is_scroll_container),
                original
            );
        }
    }

    #[test]
    fn empty_overflow_remains_without_scrollable_extent_when_mirrored() {
        let size = Size {
            width: 100.0,
            height: 80.0,
        };
        let overflow = mirror_overflow(
            taffy::ScrollableOverflow::ZERO,
            size,
            Point { x: true, y: true },
            true,
        );
        let layout = Layout {
            size,
            scrollable_overflow_rect: overflow,
            ..Layout::new()
        };
        assert_eq!((layout.scroll_width(), layout.scroll_height()), (0.0, 0.0));
    }
}

/// `logical`, written by a placing algorithm running in `placer_wm` within a box of physical size
/// `placer_size`, in physical coordinates.
/// pyro: whether `node` is a scroll container, for CSSOM geometry queries. These reach
/// boxes outside the layout tree too (below a `display: none` element, which have no styles), and
/// an unstyled box is not one.
fn is_styled_scroll_container(node: &Node) -> bool {
    node.primary_styles().is_some_and(|style| {
        let b = style.get_box();
        b.overflow_x.is_scrollable() || b.overflow_y.is_scrollable()
    })
}

fn physical_layout(
    logical: Layout,
    placer_wm: WritingMode,
    placer_size: Size<f32>,
    is_scroll_container: bool,
) -> Layout {
    if !placer_wm.is_vertical() {
        return logical;
    }
    let mut overflow = logical.scrollable_overflow_rect.transpose();
    if !placer_wm.is_vertical_lr() {
        // pyro: across the padding box, as `mirror_child_overflow` mirrors it: the frame of a
        // layout's overflow (a grid's start-edge classic gutter is in it). Chrome: an `overflow:
        // scroll` vertical-rl grid in a vertical-rl box has scrollWidth 60 at 75px wide.
        let client_width = logical.size.height
            - logical.border.top
            - logical.border.bottom;
        overflow = mirror_overflow(
            overflow,
            Size {
                width: client_width,
                height: 0.0,
            },
            Point { x: true, y: false },
            is_scroll_container,
        );
    }
    Layout {
        location: Point {
            x: if placer_wm.is_vertical_lr() {
                logical.location.y
            } else {
                placer_size.width - logical.location.y - logical.size.height
            },
            y: logical.location.x,
        },
        size: logical.size.transpose(),
        scrollbar_size: logical.scrollbar_size.transpose(),
        scrollable_overflow_rect: overflow,
        border: placer_wm.physical_rect(logical.border),
        padding: placer_wm.physical_rect(logical.padding),
        margin: placer_wm.physical_rect(logical.margin),
        ..logical
    }
}

impl BaseDocument {
    /// `node_id`'s unrounded layout in physical coordinates (`unrounded_layout` is in the writing
    /// mode of the box that placed it).
    pub fn physical_unrounded_layout(&self, node_id: crate::NodeId) -> Layout {
        let node = &self.nodes[node_id];
        let vertical = |node: &Node| node.layout_data().writing_mode.is_vertical();
        if vertical(node) || node.containing_block().is_some_and(|parent| vertical(&self.nodes[parent])) {
            self.physical_unrounded_geometry(node_id).1
        } else {
            *node.unrounded_layout()
        }
    }

    /// `node_id`'s document-relative position and unrounded layout in physical coordinates, for
    /// CSSOM geometry. `unrounded_layout` itself is left in the placing algorithm's writing mode (see
    /// [`LayoutPassState::physicalise_and_round_layout`]), so the containing-block chain is
    /// physicalised root-down in a single descent, each box in its placer's writing mode and size.
    pub fn physical_unrounded_geometry(
        &self,
        node_id: crate::NodeId,
    ) -> (crate::util::Point<f32>, Layout) {
        // Without a vertical box on the containing-block chain there is nothing to physicalise.
        let mut pos = crate::util::Point { x: 0.0, y: 0.0 };
        let mut rel_accum = crate::util::Point { x: 0.0f32, y: 0.0 };
        let mut has_vertical = false;
        let mut current = Some(node_id);
        while let Some(id) = current {
            let node = &self.nodes[id];
            pos.x += node.unrounded_layout().location.x - node.scroll_offset().x as f32;
            pos.y += node.unrounded_layout().location.y - node.scroll_offset().y as f32;
            if let Some(cb_id) = node.containing_block()
                && !node.is_out_of_flow()
                && let Some(style) = node.primary_styles()
                && style.get_box().position == style::computed_values::position::T::Relative
            {
                let cb_size = self.nodes[cb_id].unrounded_layout().size;
                let rel = super::inline::relative::relative_offset(&style, cb_size, false);
                rel_accum.x += rel.x;
                rel_accum.y += rel.y;
            }
            has_vertical |= node.layout_data().writing_mode.is_vertical();
            current = node.containing_block();
            // pyro: out of a multi-column container's strip into its columns (`layout::multicol`).
            if let Some(containing) = current
                && self.nodes[containing].column_fragments().is_some()
            {
                let strip = crate::util::Point { x: pos.x - rel_accum.x, y: pos.y - rel_accum.y };
                let mapped = self.nodes[containing].strip_to_columns(strip);
                pos = crate::util::Point { x: mapped.x + rel_accum.x, y: mapped.y + rel_accum.y };
                rel_accum = crate::util::Point { x: 0.0, y: 0.0 };
            }
        }
        if !has_vertical {
            return (pos, *self.nodes[node_id].unrounded_layout());
        }

        let root_id = self.try_root_element().map(|root| root.id);
        let node = &self.nodes[node_id];
        let (mut pos, placer_wm, placer_size) = self.placer_geometry(node, node_id, root_id);
        let layout = physical_layout(
            *node.unrounded_layout(),
            placer_wm,
            placer_size,
            is_styled_scroll_container(node),
        );
        pos.x += layout.location.x - node.scroll_offset().x as f32;
        pos.y += layout.location.y - node.scroll_offset().y as f32;
        (pos, layout)
    }

    /// Document-relative position, writing mode and physical size of the box that places `node`.
    ///
    /// pyro: a loop over the containing-block chain, outermost first, instead of a
    /// recursion per level (which overflowed the stack on deep vertical trees).
    fn placer_geometry(
        &self,
        node: &Node,
        node_id: crate::NodeId,
        root_id: Option<crate::NodeId>,
    ) -> (crate::util::Point<f32>, WritingMode, Size<f32>) {
        // `node`'s placers, innermost first.
        let mut placers = Vec::new();
        let (mut current, mut current_id) = (node, node_id);
        while let Some(placer_id) = current.containing_block().filter(|_| Some(current_id) != root_id) {
            placers.push(placer_id);
            (current, current_id) = (&self.nodes[placer_id], placer_id);
        }

        let viewport = self.stylist.device().au_viewport_size();
        let mut size = Size {
            width: viewport.width.to_f32_px(),
            height: viewport.height.to_f32_px(),
        };
        let mut wm = root_id.map_or(WritingMode::empty(), |root| {
            self.nodes[root].layout_data().writing_mode
        });
        let mut pos = crate::util::Point { x: 0.0, y: 0.0 };
        for &placer_id in placers.iter().rev() {
            let placer = &self.nodes[placer_id];
            let logical = placer.unrounded_layout();
            let (location, placer_size) = if wm.is_vertical() {
                let physical = physical_layout(*logical, wm, size, is_styled_scroll_container(placer));
                (physical.location, physical.size)
            } else {
                (logical.location, logical.size)
            };
            pos.x += location.x - placer.scroll_offset().x as f32;
            pos.y += location.y - placer.scroll_offset().y as f32;
            wm = placer.layout_data().writing_mode;
            size = placer_size;
        }
        (pos, wm, size)
    }
}
