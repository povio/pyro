//! Alignment of tracks and final positioning of items
use super::types::GridTrack;
use crate::compute::common::alignment::{
    apply_alignment_fallback, child_first_baseline, compute_alignment_offset, resolve_self_alignment_safety,
};
use crate::geometry::{InBothAbsAxis, Line, Point, Rect, Size};
use crate::style::{
    AlignContent, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace, CoreStyle, Dimension, GridItemStyle,
    LengthPercentageAuto, Overflow, Position,
};
use crate::style_helpers::TaffyAuto;
use crate::tree::{Layout, LayoutPartialTreeExt, NodeId, OofCandidates, SizingMode};
use crate::util::sys::f32_max;
use crate::util::{MaybeMath, MaybeResolve, ResolveOrZero};

#[cfg(feature = "content_size")]
use crate::compute::common::scrollable_overflow::{
    compute_scrollable_overflow_contribution, ScrollableOverflowContainer,
};
use crate::compute::common::sizing_keyword::{resolve_sizing_keyword, SizingKeywordResolution};
use crate::{AbsoluteAxis, BoxSizing, Direction, LayoutGridContainer};

/// Align the grid tracks within the grid according to the align-content (rows) or
/// justify-content (columns) property. This only does anything if the size of the
/// grid is not equal to the size of the grid container in the axis being aligned.
pub(super) fn align_tracks(
    grid_container_content_box_size: f32,
    padding: Line<f32>,
    border: Line<f32>,
    tracks: &mut [GridTrack],
    track_alignment_style: AlignContent,
    axis_is_reversed: bool,
) {
    let used_size: f32 = tracks.iter().map(|track| track.base_size).sum();
    let free_space = grid_container_content_box_size - used_size;
    let origin = padding.start + border.start;

    // Count the number of non-collapsed tracks (not counting gutters)
    let num_tracks = tracks.iter().skip(1).step_by(2).filter(|track| !track.is_collapsed).count();

    // Grid layout treats gaps as full tracks rather than applying them at alignment so we
    // simply pass zero here. Grid layout is never reversed.
    let gap = 0.0;
    let layout_is_reversed = false;
    let track_alignment = apply_alignment_fallback(free_space, num_tracks, track_alignment_style);
    let track_alignment = if axis_is_reversed { track_alignment.reversed() } else { track_alignment };

    // If every track is collapsed then no track receives the alignment offset below, but the
    // grid's lines should still be aligned within the container (e.g. at the inline-start edge
    // for RTL), so apply the offset to the origin instead.
    let empty_grid_offset = if num_tracks == 0 {
        compute_alignment_offset(free_space, num_tracks, gap, track_alignment, layout_is_reversed, true)
    } else {
        0.0
    };

    // Compute offsets. Tracks are stored in logical order; when the axis is reversed (RTL)
    // physical offsets are assigned right-to-left by iterating the tracks in reverse.
    let mut total_offset = origin + empty_grid_offset;
    let mut seen_non_collapsed_track = false;
    let mut position_track = |i: usize, track: &mut GridTrack| {
        // Odd tracks are gutters (but slices are zero-indexed, so odd tracks have even indices)
        let is_gutter = i % 2 == 0;
        let is_non_collapsed_track = !is_gutter && !track.is_collapsed;

        // Alignment offsets should be applied only to non-collapsed tracks.
        let is_first = is_non_collapsed_track && !seen_non_collapsed_track;

        let offset = if is_non_collapsed_track {
            compute_alignment_offset(free_space, num_tracks, gap, track_alignment, layout_is_reversed, is_first)
        } else {
            0.0
        };

        track.offset = total_offset + offset;
        total_offset = total_offset + offset + track.base_size;
        if is_non_collapsed_track {
            seen_non_collapsed_track = true;
        }
    };
    if axis_is_reversed {
        tracks.iter_mut().rev().enumerate().for_each(|(i, track)| position_track(i, track));
    } else {
        tracks.iter_mut().enumerate().for_each(|(i, track)| position_track(i, track));
    }
}

/// pyro: an item's baseline alignment in `align_and_position_item`
#[derive(Debug, Clone, Copy)]
pub(super) struct ItemBaselineAlignment {
    /// The baseline shims, as extra margins on the physical sides
    pub shim: Rect<f32>,
    /// Extra intrinsic padding on physical sides from `align-content: baseline` / `last baseline`
    pub extra_padding: Rect<f32>,
    /// Per axis (`width`: inline, `height`: block) in which the item is baseline-aligned, whether its group
    /// aligns to the end
    pub end: Size<Option<bool>>,
}

/// Align and size a grid item into it's final position
#[allow(clippy::too_many_arguments)]
pub(super) fn align_and_position_item(
    tree: &mut impl LayoutGridContainer,
    node: NodeId,
    order: u32,
    grid_area: Rect<f32>,
    // Percentage basis for the item's styles. Grid passes the grid area size; grid lanes (css-grid-3) items
    // have the container's content box as their containing block in the stacking axis.
    containing_block_size: Size<f32>,
    container_alignment_styles: InBothAbsAxis<AlignItems>,
    // pyro: the item's baseline shims (physical sides) and, per axis it is baseline-aligned in, whether its
    // baseline-sharing group aligns to the end (`baseline::resolve_baseline_shims`)
    baseline: ItemBaselineAlignment,
    // pyro: a fixed table's cell, as wide as its columns (`GridItem::width_unfloored`)
    width_unfloored: bool,
    // pyro: the axes in which the item is a subgrid (`GridItem::subgrid`): it fills its area there
    subgrid: Size<bool>,
    direction: Direction,
    flow_reversed: Size<bool>,
    #[cfg(feature = "content_size")] padding_box_inset: Rect<f32>,
    #[cfg(feature = "content_size")] overflow_container: &ScrollableOverflowContainer,
    bubbled_candidates: &mut OofCandidates,
) -> PositionedItem {
    let grid_area_size = Size { width: grid_area.right - grid_area.left, height: grid_area.bottom - grid_area.top };

    // pyro: a `min-content`/`max-content` minimum or maximum size (`keyword_size`)
    let (keyword_min_width, keyword_min_height, keyword_max_width, keyword_max_height) = {
        let style = tree.get_grid_child_style(node);
        let min_kw = style.grid_min_size_keyword();
        let max_kw = style.grid_max_size_keyword();
        drop(style);
        let parent = containing_block_size.map(Some);
        (
            if subgrid.width { None } else { super::types::keyword_min_width(tree, node, min_kw.width, parent) },
            if subgrid.height { None } else { super::types::keyword_size(tree, node, min_kw.height, AbsoluteAxis::Vertical, parent) },
            if subgrid.width { None } else { super::types::keyword_size(tree, node, max_kw.width, AbsoluteAxis::Horizontal, parent) },
            if subgrid.height { None } else { super::types::keyword_size(tree, node, max_kw.height, AbsoluteAxis::Vertical, parent) },
        )
    };

    let style = tree.get_grid_child_style(node);

    let overflow = style.overflow();
    #[cfg(feature = "content_size")]
    let contain = style.contain();
    let scrollbar_gutter_size = style.scrollbar_gutter_size();
    // pyro: a subgrid is stretched in its subgridded axes, whatever its alignment, size, minimum and
    // maximum size and aspect ratio say (css-grid-2 §9); an `auto` margin is zero there.
    let is_subgrid = subgrid.width || subgrid.height;
    let aspect_ratio = if is_subgrid { None } else { style.aspect_ratio() };
    let is_replaced = style.is_replaced();
    // Fall back to the container's justify-items/align-items if unset (`None`), and then resolve
    // writing-mode-relative self-start/self-end keywords against the item's own direction.
    // The horizontal axis is the inline axis (Taffy only supports horizontal-tb); the vertical
    // (block) axis resolves them to plain start/end.
    let resolve_flow = |alignment: AlignSelf, reversed: bool| match alignment.keyword {
        AlignItemsKeyword::FlowStart | AlignItemsKeyword::FlexStart => AlignSelf {
            keyword: if reversed { AlignItemsKeyword::End } else { AlignItemsKeyword::Start },
            safety: alignment.safety,
        },
        AlignItemsKeyword::FlowEnd | AlignItemsKeyword::FlexEnd => AlignSelf {
            keyword: if reversed { AlignItemsKeyword::Start } else { AlignItemsKeyword::End },
            safety: alignment.safety,
        },
        _ => alignment,
    };
    let item_direction = style.direction();
    let justify_self = resolve_flow(
        style.justify_self().unwrap_or(container_alignment_styles.horizontal).resolve_self_relative(
            item_direction,
            direction,
            true,
        ),
        flow_reversed.width,
    );
    let align_self = resolve_flow(
        style.align_self().unwrap_or(container_alignment_styles.vertical).resolve_self_relative(
            item_direction,
            direction,
            false,
        ),
        flow_reversed.height,
    );

    let position = style.position();
    let inset_horizontal = style
        .inset()
        .horizontal_components()
        .map(|size| size.resolve_to_option(containing_block_size.width, |val, basis| tree.calc(val, basis)));
    let inset_vertical = style
        .inset()
        .vertical_components()
        .map(|size| size.resolve_to_option(containing_block_size.height, |val, basis| tree.calc(val, basis)));
    let padding = style
        .padding()
        .map(|p| p.resolve_or_zero(Some(containing_block_size.width), |val, basis| tree.calc(val, basis)))
        + baseline.extra_padding;
    let border = style
        .border()
        .map(|p| p.resolve_or_zero(Some(containing_block_size.width), |val, basis| tree.calc(val, basis)));
    let padding_border_size = (padding + border).sum_axes();

    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_size } else { Size::ZERO };

    let mut size_style = style.size();
    let mut min_size_style = style.min_size();
    let mut max_size_style = style.max_size();
    if subgrid.width {
        (size_style.width, min_size_style.width, max_size_style.width) =
            (Dimension::AUTO, LengthPercentageAuto::AUTO, LengthPercentageAuto::AUTO);
    }
    if subgrid.height {
        (size_style.height, min_size_style.height, max_size_style.height) =
            (Dimension::AUTO, LengthPercentageAuto::AUTO, LengthPercentageAuto::AUTO);
    }
    // pyro: `min-*`/`max-*` sizing keywords, which `min_size`/`max_size` read as `auto` (a `stretch`
    // one is applied once the grid area is known, below)
    let mut min_keyword = style.grid_min_size_keyword();
    let mut max_keyword = style.grid_max_size_keyword();
    if subgrid.width {
        (min_keyword.width, max_keyword.width) = (Dimension::AUTO, Dimension::AUTO);
    }
    if subgrid.height {
        (min_keyword.height, max_keyword.height) = (Dimension::AUTO, Dimension::AUTO);
    }
    let inherent_size = size_style
        .maybe_resolve(containing_block_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let mut min_size = min_size_style
        .maybe_resolve(containing_block_size, |val, basis| tree.calc(val, basis))
        .maybe_add(box_sizing_adjustment)
        .or(padding_border_size.map(Some))
        .maybe_max(padding_border_size)
        .maybe_apply_aspect_ratio(aspect_ratio);
    if width_unfloored {
        min_size.width = None;
    }
    if let Some(width) = keyword_min_width {
        min_size.width = min_size.width.maybe_max(Some(width)).or(Some(width));
    }
    if let Some(height) = keyword_min_height {
        min_size.height = min_size.height.maybe_max(Some(height)).or(Some(height));
    }
    let mut max_size = max_size_style
        .maybe_resolve(containing_block_size, |val, basis| tree.calc(val, basis))
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    if let Some(width) = keyword_max_width {
        max_size.width = max_size.width.maybe_min(Some(width)).or(Some(width));
    }
    if let Some(height) = keyword_max_height {
        max_size.height = max_size.height.maybe_min(Some(height)).or(Some(height));
    }

    // Resolve `normal` alignment (the default if alignment is set on neither the parent or the node itself)
    // Note: if the child has a preferred aspect ratio but neither width or height are set, then the width is stretched
    // and the then height is calculated from the width according the aspect ratio
    // Replaced elements are not stretched: they are sized as for `start`.
    // See: https://www.w3.org/TR/css-grid-1/#grid-item-sizing
    let justify_self = if subgrid.width { AlignSelf::STRETCH } else { justify_self };
    let align_self = if subgrid.height { AlignSelf::STRETCH } else { align_self };
    let alignment_styles = InBothAbsAxis {
        horizontal: match justify_self.keyword {
            AlignItemsKeyword::Normal => {
                if inherent_size.width.is_some() || size_style.width.is_sizing_keyword() || is_replaced {
                    AlignSelf::START
                } else {
                    AlignSelf::STRETCH
                }
            }
            _ => justify_self,
        },
        vertical: match align_self.keyword {
            AlignItemsKeyword::Normal => {
                if inherent_size.height.is_some()
                    || size_style.height.is_sizing_keyword()
                    || aspect_ratio.is_some()
                    || is_replaced
                {
                    AlignSelf::START
                } else {
                    AlignSelf::STRETCH
                }
            }
            _ => align_self,
        },
    };
    // pyro: a baseline-aligned item is aligned to its group's side, its shim in the margin there
    let to_side = |alignment: AlignSelf, is_end: Option<bool>| match is_end {
        Some(true) => AlignSelf::END,
        Some(false) => AlignSelf::START,
        None => alignment,
    };
    let alignment_styles = InBothAbsAxis {
        horizontal: to_side(alignment_styles.horizontal, baseline.end.width),
        vertical: to_side(alignment_styles.vertical, baseline.end.height),
    };

    // Note: This is not a bug. It is part of the CSS spec that both horizontal and vertical margins
    // resolve against the WIDTH of the grid area.
    let mut margin = style
        .margin()
        .map(|margin| margin.resolve_to_option(containing_block_size.width, |val, basis| tree.calc(val, basis)));
    if subgrid.width {
        (margin.left, margin.right) = (margin.left.or(Some(0.0)), margin.right.or(Some(0.0)));
    }
    if subgrid.height {
        (margin.top, margin.bottom) = (margin.top.or(Some(0.0)), margin.bottom.or(Some(0.0)));
    }

    drop(style);

    let grid_area_minus_item_margins_size = Size {
        width: (grid_area_size.width.maybe_sub(margin.left).maybe_sub(margin.right)
            - baseline.shim.left
            - baseline.shim.right)
            .max(0.0),
        height: (grid_area_size.height.maybe_sub(margin.top).maybe_sub(margin.bottom)
            - baseline.shim.top
            - baseline.shim.bottom)
            .max(0.0),
    };

    // pyro: a `min-*`/`max-*` of `stretch` (or `-webkit-fill-available`) is the stretch-fit size: the grid
    // area less the item's margins, a border-box size whatever `box-sizing` says (css-sizing-4 §3.1). It is
    // not resolved during track sizing (`CoreStyle::min_size`/`max_size` say `auto` for it), so a
    // `max-*: stretch` in an auto track resolves to the size the item gave that track. An absolutely
    // positioned item resolves its own (`oof.rs`). (WPT css-sizing
    // stretch/stretch-{min,max}-{block,inline}-size-001)
    if !position.is_out_of_flow() {
        let stretch = grid_area_minus_item_margins_size;
        if min_keyword.width.is_stretch() {
            min_size.width = min_size.width.maybe_max(Some(stretch.width)).or(Some(stretch.width));
        }
        if min_keyword.height.is_stretch() {
            min_size.height = min_size.height.maybe_max(Some(stretch.height)).or(Some(stretch.height));
        }
        if max_keyword.width.is_stretch() {
            max_size.width = Some(stretch.width.max(padding_border_size.width));
        }
        if max_keyword.height.is_stretch() {
            max_size.height = Some(stretch.height.max(padding_border_size.height));
        }
    }

    // pyro: an item with a preferred aspect ratio and an explicit `stretch` alignment. In an axis
    // with an `auto` size, `stretch` fills the grid area whatever the ratio would give that axis
    // (both axes stretched: the ratio is not kept); the other axis, if `auto` and not stretched,
    // follows the stretched one through the ratio instead of filling its own (css-grid-1 §6.2,
    // css-sizing-4 §5; WPT `grid-aspect-ratio-018`, `-029`, `-032` to `-037`).
    let inherent_size = match aspect_ratio {
        Some(ratio) if !is_replaced && !position.is_out_of_flow() => {
            let stretches = Size {
                width: justify_self.keyword == AlignItemsKeyword::Stretch
                    && size_style.width.is_auto()
                    && margin.left.is_some()
                    && margin.right.is_some(),
                height: align_self.keyword == AlignItemsKeyword::Stretch
                    && size_style.height.is_auto()
                    && margin.top.is_some()
                    && margin.bottom.is_some(),
            };
            let area = grid_area_minus_item_margins_size;
            match (stretches.width, stretches.height) {
                (true, true) => area.map(Some),
                (true, false) => Size {
                    width: Some(area.width),
                    height: if size_style.height.is_auto() { Some(area.width / ratio) } else { inherent_size.height },
                },
                (false, true) => Size {
                    width: if size_style.width.is_auto() { Some(area.height * ratio) } else { inherent_size.width },
                    height: Some(area.height),
                },
                (false, false) => inherent_size,
            }
        }
        _ => inherent_size,
    };

    // A size that is a sizing keyword (min-content, max-content, fit-content,
    // fit-content(...), stretch) either resolves to an exact size or is resolved
    // by measuring the item under the corresponding available space constraint
    let keyword_width = inherent_size.width.is_none().then(|| {
        resolve_sizing_keyword(
            size_style.width,
            Some(grid_area_minus_item_margins_size.width),
            Some(containing_block_size.width),
            |val, basis| tree.calc(val, basis),
        )
    });
    let keyword_height = inherent_size.height.is_none().then(|| {
        resolve_sizing_keyword(
            size_style.height,
            Some(grid_area_minus_item_margins_size.height),
            Some(containing_block_size.height),
            |val, basis| tree.calc(val, basis),
        )
    });

    // If both axes need to be measured then resolve them with a single measure call
    let keyword_measured_size: Size<Option<f32>> = match (&keyword_width, &keyword_height) {
        (
            Some(Some(SizingKeywordResolution::Measure(available_width))),
            Some(Some(SizingKeywordResolution::Measure(available_height))),
        ) if !position.is_out_of_flow() => tree
            .measure_child_size_both(
                node,
                Size::NONE,
                containing_block_size.map(Option::Some),
                Size { width: *available_width, height: *available_height },
                SizingMode::InherentSize,
                Line::FALSE,
            )
            .map(Option::Some),
        _ => Size::NONE,
    };

    // If node is absolutely positioned and width is not set explicitly, then deduce it
    // from left, right and container_content_box if both are set.
    let width = inherent_size.width.or_else(|| {
        // Apply width derived from both the left and right properties of an absolutely
        // positioned element being set
        if position.is_out_of_flow() {
            if let (Some(left), Some(right)) = (inset_horizontal.start, inset_horizontal.end) {
                return Some(f32_max(grid_area_minus_item_margins_size.width - left - right, 0.0));
            }
        }

        if let Some(Some(resolution)) = keyword_width {
            return Some(match resolution {
                SizingKeywordResolution::Exact(width) => width,
                SizingKeywordResolution::Measure(available_width) => keyword_measured_size.width.unwrap_or_else(|| {
                    tree.measure_child_size(
                        node,
                        Size::NONE,
                        containing_block_size.map(Option::Some),
                        Size {
                            width: available_width,
                            height: AvailableSpace::Definite(grid_area_minus_item_margins_size.height),
                        },
                        SizingMode::InherentSize,
                        AbsoluteAxis::Horizontal,
                        Line::FALSE,
                    )
                }),
            });
        }

        // Apply width based on stretch alignment if:
        //  - Alignment style is "stretch"
        //  - The node is not absolutely positioned
        //  - The node does not have auto margins in this axis.
        if margin.left.is_some()
            && margin.right.is_some()
            && alignment_styles.horizontal == AlignSelf::STRETCH
            && !position.is_out_of_flow()
        {
            return Some(grid_area_minus_item_margins_size.width);
        }

        None
    });

    // Reapply aspect ratio after stretch and absolute position width adjustments
    let Size { width, height } = Size { width, height: inherent_size.height }.maybe_apply_aspect_ratio(aspect_ratio);

    let height = height.or_else(|| {
        if position.is_out_of_flow() {
            if let (Some(top), Some(bottom)) = (inset_vertical.start, inset_vertical.end) {
                return Some(f32_max(grid_area_minus_item_margins_size.height - top - bottom, 0.0));
            }
        }

        if let Some(Some(resolution)) = keyword_height {
            return Some(match resolution {
                SizingKeywordResolution::Exact(height) => height,
                SizingKeywordResolution::Measure(available_height) => {
                    keyword_measured_size.height.unwrap_or_else(|| {
                        tree.measure_child_size(
                            node,
                            Size { width, height: None },
                            containing_block_size.map(Option::Some),
                            Size {
                                width: width
                                    .map(AvailableSpace::Definite)
                                    .unwrap_or(AvailableSpace::Definite(grid_area_minus_item_margins_size.width)),
                                height: available_height,
                            },
                            SizingMode::InherentSize,
                            AbsoluteAxis::Vertical,
                            Line::FALSE,
                        )
                    })
                }
            });
        }

        // Apply height based on stretch alignment if:
        //  - Alignment style is "stretch"
        //  - The node is not absolutely positioned
        //  - The node does not have auto margins in this axis.
        if margin.top.is_some()
            && margin.bottom.is_some()
            && alignment_styles.vertical == AlignSelf::STRETCH
            && !position.is_out_of_flow()
        {
            return Some(grid_area_minus_item_margins_size.height);
        }

        None
    });
    // Reapply aspect ratio after stretch and absolute position height adjustments
    let Size { width, height } = Size { width, height }.maybe_apply_aspect_ratio(aspect_ratio);

    // Clamp size by min and max width/height
    let Size { width, height } = Size { width, height }.maybe_clamp(min_size, max_size);

    // Layout node
    let size = if position.is_out_of_flow() && (width.is_none() || height.is_none()) {
        tree.measure_child_size_both(
            node,
            Size { width, height },
            containing_block_size.map(Option::Some),
            grid_area_minus_item_margins_size.map(AvailableSpace::Definite),
            SizingMode::InherentSize,
            Line::FALSE,
        )
        .map(Some)
    } else {
        Size { width, height }
    };

    let mut layout_output = tree.perform_child_layout_with_extra_padding(
        node,
        size,
        containing_block_size.map(Option::Some),
        grid_area_minus_item_margins_size.map(AvailableSpace::Definite),
        SizingMode::InherentSize,
        Line::FALSE,
        baseline.extra_padding,
    );

    // Resolve final size
    let mut resolved = size.unwrap_or(layout_output.size).maybe_clamp(min_size, max_size);
    if size_style.height.is_auto() && aspect_ratio.is_some() && layout_output.size.height > resolved.height {
        resolved.height = layout_output.size.height;
    }
    let Size { width, height } = resolved;

    let (x, x_margin, _) = align_item_within_area(
        Line { start: grid_area.left, end: grid_area.right },
        alignment_styles.horizontal,
        width,
        position,
        inset_horizontal,
        margin.horizontal_components(),
        Line { start: baseline.shim.left, end: baseline.shim.right },
        direction,
    );
    let (y_without_relative_offset, y_margin, y_offset) = align_item_within_area(
        Line { start: grid_area.top, end: grid_area.bottom },
        alignment_styles.vertical,
        height,
        position,
        inset_vertical,
        margin.vertical_components(),
        Line { start: baseline.shim.top, end: baseline.shim.bottom },
        Direction::Ltr,
    );
    // A relative offset moves the item, but does not affect the container's baseline (which is computed from the
    // returned y position, without the offset)
    let x = x + relative_offset(position, inset_horizontal, direction);
    let y_relative = relative_offset(position, inset_vertical, Direction::Ltr);
    let y = y_without_relative_offset + y_relative;

    let scrollbar_size = scrollbar_gutter_size;

    let resolved_margin = Rect { left: x_margin.start, right: x_margin.end, top: y_margin.start, bottom: y_margin.end };

    // Bubble out-of-flow candidates from the item's subtree, translating anchors from
    // item-relative to container-relative coordinates
    let mut item_candidates = layout_output.oof_candidates.take();
    if !item_candidates.is_empty() {
        item_candidates.translate(Point { x, y });
        bubbled_candidates.append(&mut item_candidates);
    }

    let layout = Layout {
        order,
        location: Point { x, y },
        size: Size { width, height },
        #[cfg(feature = "content_size")]
        scrollable_overflow_rect: layout_output.scrollable_overflow_rect,
        scrollbar_size,
        padding,
        border,
        margin: resolved_margin,
    };
    tree.set_unrounded_layout(node, &layout);

    let mut positioned = PositionedItem {
        contribution: Rect::ZERO,
        y_position: y_without_relative_offset,
        height,
        baseline: child_first_baseline(layout_output.baselines.first, height, overflow.y),
        last_baseline: child_first_baseline(layout_output.baselines.last, height, overflow.y),
        dominant_baseline: layout_output.baselines.dominant_first.filter(|_| !overflow.y.is_scroll_container()),
        dominant_last_baseline: layout_output.baselines.dominant_last.filter(|_| !overflow.y.is_scroll_container()),
        layout,
        area: grid_area,
        y_offset,
        y_relative,
        #[cfg(feature = "content_size")]
        padding_box_inset: Point { x: padding_box_inset.left, y: padding_box_inset.top },
        #[cfg(feature = "content_size")]
        overflow,
        #[cfg(feature = "content_size")]
        contain,
        #[cfg(feature = "content_size")]
        overflow_container: *overflow_container,
    };
    positioned.contribution = positioned.compute_contribution();
    positioned
}

/// pyro: an item as `align_and_position_item` positioned it, with what positioning it again in
/// an area of the same size elsewhere takes (`TableGridState`): only its block position changes.
#[derive(Debug, Clone, Copy)]
pub(super) struct PositionedItem {
    /// Its contribution to the container's scrollable overflow
    pub contribution: Rect<f32>,
    /// Its block position without its relative offset, its height and its first baseline
    pub y_position: f32,
    pub height: f32,
    pub baseline: Option<f32>,
    /// pyro: its last baseline
    pub last_baseline: Option<f32>,
    /// pyro: see `GridItem::dominant_baseline`
    pub dominant_baseline: Option<f32>,
    /// pyro: see `GridItem::dominant_last_baseline`
    pub dominant_last_baseline: Option<f32>,
    /// The layout it was given, and the grid area it was positioned in
    pub layout: Layout,
    pub area: Rect<f32>,
    /// Its block offset within the area (`align_item_within_area`) and its relative offset
    pub y_offset: f32,
    pub y_relative: f32,
    /// The container's padding box offset its overflow contribution is measured from
    #[cfg(feature = "content_size")]
    padding_box_inset: Point<f32>,
    #[cfg(feature = "content_size")]
    overflow: Point<Overflow>,
    #[cfg(feature = "content_size")]
    contain: crate::style::Contain,
    #[cfg(feature = "content_size")]
    overflow_container: ScrollableOverflowContainer,
}

impl PositionedItem {
    #[cfg(feature = "content_size")]
    fn compute_contribution(&self) -> Rect<f32> {
        compute_scrollable_overflow_contribution(
            Point {
                x: self.layout.location.x - self.padding_box_inset.x,
                y: self.layout.location.y - self.padding_box_inset.y,
            },
            self.layout.size,
            self.layout.scrollable_overflow_rect.rect(),
            self.layout.border,
            self.overflow,
            self.contain,
            &self.overflow_container,
            self.layout.margin,
        )
    }

    #[cfg(not(feature = "content_size"))]
    fn compute_contribution(&self) -> Rect<f32> {
        Rect::ZERO
    }

    /// The item positioned as `align_and_position_item` positions it in `area`, the same size as
    /// the area it was positioned in, at another block position: the same arithmetic.
    pub fn moved_to(&self, area: Rect<f32>) -> Self {
        let y_position = area.top + self.y_offset;
        let mut moved = *self;
        moved.area = area;
        moved.y_position = y_position;
        moved.layout.location.y = y_position + self.y_relative;
        moved.contribution = moved.compute_contribution();
        moved
    }
}

/// Align and size a grid item along a single axis
#[allow(clippy::too_many_arguments)]
pub(super) fn align_item_within_area(
    grid_area: Line<f32>,
    alignment_style: AlignSelf,
    resolved_size: f32,
    position: Position,
    inset: Line<Option<f32>>,
    margin: Line<Option<f32>>,
    baseline_shim: Line<f32>,
    direction: Direction,
) -> (f32, Line<f32>, f32) {
    // Calculate grid area dimension in the axis
    let non_auto_margin = Line {
        start: margin.start.unwrap_or(0.0) + baseline_shim.start,
        end: margin.end.unwrap_or(0.0) + baseline_shim.end,
    };
    let grid_area_size = f32_max(grid_area.end - grid_area.start, 0.0);
    let free_space = f32_max(grid_area_size - resolved_size - non_auto_margin.sum(), 0.0);

    // Expand auto margins to fill available space
    let auto_margin_count = margin.start.is_none() as u8 + margin.end.is_none() as u8;
    let auto_margin_size = if auto_margin_count > 0 { free_space / auto_margin_count as f32 } else { 0.0 };
    let resolved_margin = Line {
        start: margin.start.unwrap_or(auto_margin_size) + baseline_shim.start,
        end: margin.end.unwrap_or(auto_margin_size) + baseline_shim.end,
    };

    let overflows = resolved_size + non_auto_margin.sum() > grid_area_size;
    let alignment_keyword = resolve_self_alignment_safety(alignment_style, overflows);

    // Compute offset in the axis
    let alignment_based_offset = match alignment_keyword {
        // pyro: a baseline-aligned item comes as `start` or `end` (its group's side); these are the
        // fallbacks of an item that takes no part in baseline alignment.
        AlignItemsKeyword::Start
        | AlignItemsKeyword::FlexStart
        | AlignItemsKeyword::FlowStart
        | AlignItemsKeyword::Baseline
        | AlignItemsKeyword::Stretch => {
            if direction.is_rtl() {
                grid_area_size - resolved_size - resolved_margin.end
            } else {
                resolved_margin.start
            }
        }
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd | AlignItemsKeyword::FlowEnd | AlignItemsKeyword::LastBaseline => {
            if direction.is_rtl() {
                resolved_margin.start
            } else {
                grid_area_size - resolved_size - resolved_margin.end
            }
        }
        AlignItemsKeyword::Center => {
            (grid_area_size - resolved_size + resolved_margin.start - resolved_margin.end) / 2.0
        }
        // Normal is resolved, and SelfStart/SelfEnd are resolved to Start/End against
        // the item's own direction, in `align_and_position_item`.
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => unreachable!(),
    };

    let offset_within_area = if position.is_out_of_flow() {
        match (inset.start, inset.end) {
            (Some(start), Some(end)) => {
                if direction.is_rtl() {
                    grid_area_size - end - resolved_size - non_auto_margin.end
                } else {
                    start + non_auto_margin.start
                }
            }
            (Some(start), None) => start + non_auto_margin.start,
            (None, Some(end)) => grid_area_size - end - resolved_size - non_auto_margin.end,
            (None, None) => alignment_based_offset,
        }
    } else {
        alignment_based_offset
    };

    (grid_area.start + offset_within_area, resolved_margin, offset_within_area)
}

/// The offset applied to an item in a single axis by its `inset` if it is `position: relative`
fn relative_offset(position: Position, inset: Line<Option<f32>>, direction: Direction) -> f32 {
    if position != Position::Relative {
        return 0.0;
    }
    let relative_inset = if direction.is_rtl() {
        inset.end.map(|pos| -pos).or(inset.start)
    } else {
        inset.start.or(inset.end.map(|pos| -pos))
    };
    relative_inset.unwrap_or(0.0)
}
