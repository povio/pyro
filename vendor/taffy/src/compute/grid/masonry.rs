//! pyro: grid lanes layout (css-grid-3, "masonry"; <https://drafts.csswg.org/css-grid-3/>).
//!
//! A grid lanes container has tracks in one axis (the grid axis), which are sized as a grid's are, but with
//! every auto-placed item contributing to every track it could be placed in (§3.4). In the other axis (the
//! stacking axis) the items stack one after another in their tracks: each auto-placed item goes into the
//! tracks where it ends up highest, ties within `fit-tolerance` broken by the order of the tracks from the
//! auto-placement cursor (§4.4).
//!
//! The stacking axis is laid out as a single track the size of the stacking range, so that the out-of-flow
//! positioning pass and the detailed grid info see a grid with lines 1 and 2 there (§8).
use super::alignment::{align_and_position_item, align_tracks, ItemBaselineAlignment};
use super::explicit_grid::{compute_explicit_grid_size_in_axis, initialize_grid_tracks, AutoRepeatStrategy};
use super::subgrid;
use super::track_sizing::{
    determine_if_item_crosses_flexible_or_intrinsic_tracks, resolve_item_track_indexes, track_sizing_algorithm,
};
use super::types::{GridItem, GridTrack, NamedLineResolver, TrackCounts};
use super::{
    compute_container_constants, resolve_static_position_grid_area, DetailedGridInfo, DetailedGridItemsInfo,
    DetailedGridTracksInfo, GridContainerConstants, OriginZeroLine, MAX_OZ_LINE, MIN_OZ_LINE,
};
#[cfg(feature = "content_size")]
use crate::compute::common::scrollable_overflow::{finalize_scrollable_overflow, ScrollableOverflowContainer};
use crate::compute::common::alignment::{apply_alignment_fallback, compute_alignment_offset};
use crate::geometry::{AbsoluteAxis, AbstractAxis, InBothAbsAxis, Line, Point, Rect, Size};
use crate::style::{
    AlignContent, AlignContentKeyword, AvailableSpace, CoreStyle, GridLanes, LengthPercentage, MaxTrackSizingFunction,
    MinTrackSizingFunction,
};
use crate::tree::{
    AxisStaticPosition, Baselines, Layout, LayoutInput, LayoutOutput, LayoutPartialTreeExt, NodeId, OofCandidate,
    OofCandidates, OofPositioningArea, RunMode, SizingMode,
};
use crate::util::sys::{f32_max, GridTrackVec, Vec};
use crate::util::{MaybeMath, MaybeResolve, ResolveOrZero};
use crate::style_helpers::{TaffyAuto, TaffyMaxContent, TaffyZero};
use crate::{AlignItemsKeyword, BoxGenerationMode, GridContainerStyle, GridItemStyle, LayoutGridContainer, RequestedAxis};

/// An in-flow item of a grid lanes container
#[derive(Clone)]
struct LaneItem {
    /// The item, its lines in the grid axis set once it is placed (and in the stacking axis, the single track)
    item: GridItem,
    /// Its lines in the grid axis when they are definite (origin-zero)
    definite: Option<Line<OriginZeroLine>>,
    /// The number of grid-axis tracks it spans
    span: u16,
    /// Its tracks in the grid axis once placed (indexes of tracks, not of the track vector)
    tracks: Line<usize>,
    /// Its margin box's start in the stacking axis, from the start of the stacking range (unreversed)
    position: f32,
    /// Its outer size in the stacking axis (not floored)
    outer: f32,
}

/// `size` with `value` in `axis`
#[inline(always)]
fn with_abs<T: Copy>(mut size: Size<T>, axis: AbsoluteAxis, value: T) -> Size<T> {
    match axis {
        AbsoluteAxis::Horizontal => size.width = value,
        AbsoluteAxis::Vertical => size.height = value,
    }
    size
}

/// The abstract axis of a physical one (Taffy lays out in the container's horizontal writing mode)
#[inline(always)]
fn abstract_axis(axis: AbsoluteAxis) -> AbstractAxis {
    match axis {
        AbsoluteAxis::Horizontal => AbstractAxis::Inline,
        AbsoluteAxis::Vertical => AbstractAxis::Block,
    }
}

/// A free space left in a track by an item placed below the track's running position (for `dense` packing)
#[derive(Clone, Copy, Debug)]
struct FreeSpace {
    start: f32,
    end: f32,
}

/// Grid lanes layout of `node` (css-grid-3)
pub(super) fn compute_grid_lanes_layout<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    node: NodeId,
    inputs: LayoutInput,
    lanes: GridLanes,
) -> LayoutOutput {
    let LayoutInput { known_dimensions, run_mode, .. } = inputs;
    let style = tree.get_grid_container_style(node);
    let constants = compute_container_constants(tree, &style, inputs);
    let GridContainerConstants {
        direction,
        contain,
        containing_block_claims,
        padding,
        border,
        padding_border_size,
        min_size,
        max_size,
        preferred_size,
        height_from_ratio,
        scrollbar_gutter,
        #[cfg(feature = "content_size")]
        is_scroll_container,
        content_box_inset,
        align_content: _,
        justify_content: _,
        align_items,
        justify_items,
        available_grid_space,
        outer_node_size,
        inner_min_size,
        inner_max_size,
        mut inner_node_size,
    } = constants;

    let saxis = lanes.stacking_axis;
    let gaxis = saxis.other_axis();
    let g_abstract = abstract_axis(gaxis);
    let rtl = direction.is_rtl();

    // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
    // is ComputeSize (and thus the container's size is all that we're interested in)
    if run_mode == RunMode::ComputeSize {
        if let Size { width: Some(width), height: Some(height) } = outer_node_size {
            return LayoutOutput::from_outer_size(Size { width, height });
        }
        if inputs.axis == RequestedAxis::Horizontal {
            if let Some(width) = outer_node_size.width {
                return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
            }
        }
    }

    // The grid axis's content distribution works as a grid's (`normal` is `stretch`); the stacking axis's
    // aligns the stacking range as a whole (§6.3).
    let resolve_flow_content = |alignment: AlignContent, reversed: bool| {
        let keyword = match alignment.keyword {
            AlignContentKeyword::FlowStart | AlignContentKeyword::FlexStart => {
                if reversed { AlignContentKeyword::End } else { AlignContentKeyword::Start }
            }
            AlignContentKeyword::FlowEnd | AlignContentKeyword::FlexEnd => {
                if reversed { AlignContentKeyword::Start } else { AlignContentKeyword::End }
            }
            other => other,
        };
        AlignContent { keyword, safety: alignment.safety }
    };
    let own_subgrid = subgrid::own_context(tree, node, &style);
    let own_subgrid_g = own_subgrid.as_ref().and_then(|context| context.axis(gaxis));
    let grid_axis_alignment = if own_subgrid_g.is_some() {
        AlignContent::START
    } else {
        resolve_flow_content(style.grid_align_content(g_abstract), lanes.track_reverse)
    };
    let stacking_alignment = match saxis {
        AbsoluteAxis::Horizontal => style.justify_content(),
        AbsoluteAxis::Vertical => style.align_content(),
    };
    let stacking_alignment = AlignContent {
        keyword: match stacking_alignment.keyword {
            AlignContentKeyword::Normal | AlignContentKeyword::Stretch => AlignContentKeyword::FlowStart,
            other => other,
        },
        safety: stacking_alignment.safety,
    };
    let stacking_alignment = resolve_flow_content(stacking_alignment, lanes.fill_reverse);

    // 1. The explicit grid in the grid axis
    let auto_fit_container_size = outer_node_size
        .or(max_size)
        .or(min_size)
        .maybe_clamp(min_size, max_size)
        .maybe_max(padding_border_size)
        .maybe_sub(content_box_inset.sum_axes());
    let has_aspect_ratio = style.aspect_ratio().is_some();
    let auto_repeat_fit_strategy = || match outer_node_size.or(max_size).get_abs(gaxis) {
        Some(_) => AutoRepeatStrategy::MaxRepetitionsThatDoNotOverflow,
        None if gaxis == AbsoluteAxis::Vertical && has_aspect_ratio && min_size.height.is_some() => {
            AutoRepeatStrategy::MaxRepetitionsThatDoNotOverflow
        }
        None => AutoRepeatStrategy::MinRepetitionsThatDoOverflow,
    };
    drop(style);
    let subgrid_g_count = subgrid::subgrid_track_count(own_subgrid.as_ref(), gaxis);
    let (g_auto_repetitions, g_template_count) = match subgrid_g_count {
        Some(count) => (0, count),
        None => {
            // A `repeat(auto-fill|auto-fit)` of intrinsic tracks is resolved from a hypothetical layout (§3.1.1)
            let intrinsic_repetitions = intrinsic_auto_repetitions(
                tree,
                node,
                gaxis,
                auto_fit_container_size.get_abs(gaxis),
                matches!(auto_repeat_fit_strategy(), AutoRepeatStrategy::MaxRepetitionsThatDoNotOverflow),
                IntrinsicSizingInputs {
                    inner_min_size,
                    inner_max_size,
                    available_grid_space,
                    inner_node_size,
                    alignment: grid_axis_alignment,
                },
            );
            let style = tree.get_grid_container_style(node);
            intrinsic_repetitions.unwrap_or_else(|| {
                compute_explicit_grid_size_in_axis(
                    &style,
                    auto_fit_container_size.get_abs(gaxis),
                    auto_repeat_fit_strategy(),
                    |val, basis| tree.calc(val, basis),
                    gaxis,
                )
            })
        }
    };
    let style = tree.get_grid_container_style(node);
    let (col_repetitions, row_repetitions) = match gaxis {
        AbsoluteAxis::Horizontal => (g_auto_repetitions, 0),
        AbsoluteAxis::Vertical => (0, g_auto_repetitions),
    };
    let mut name_resolver = NamedLineResolver::new(&style, col_repetitions, row_repetitions);
    let g_explicit = subgrid_g_count
        .unwrap_or_else(|| match gaxis {
            AbsoluteAxis::Horizontal => g_template_count.max(name_resolver.area_column_count()),
            AbsoluteAxis::Vertical => g_template_count.max(name_resolver.area_row_count()),
        })
        .min(super::MAX_GRID_TRACKS);
    // The stacking axis has a single explicit track (the stacking range)
    let (explicit_col_count, explicit_row_count) = match gaxis {
        AbsoluteAxis::Horizontal => (g_explicit, 1),
        AbsoluteAxis::Vertical => (1, g_explicit),
    };
    name_resolver.set_explicit_column_count(explicit_col_count);
    name_resolver.set_explicit_row_count(explicit_row_count);
    if let Some(context) = &own_subgrid {
        subgrid::add_subgrid_line_names(&mut name_resolver, &style, context);
    }
    let mut detailed_column_line_names = name_resolver.detailed_line_names(AbsoluteAxis::Horizontal);
    let mut detailed_row_line_names = name_resolver.detailed_line_names(AbsoluteAxis::Vertical);

    // 2. The items, with their placement in the grid axis
    let mut lane_items: Vec<LaneItem> = Vec::with_capacity(tree.child_count(node));
    for (index, child_node) in tree.child_ids(node).enumerate() {
        let child_style = tree.get_grid_child_style(child_node);
        if child_style.box_generation_mode() == BoxGenerationMode::None || child_style.position().is_out_of_flow() {
            continue;
        }
        let (placement, child_subgrid) = super::subgrid::child_placement(
            &*tree,
            child_node,
            &child_style,
            &name_resolver,
            Size { width: explicit_col_count, height: explicit_row_count },
        );
        let grid_placement = placement.get(gaxis);
        let definite = grid_placement
            .is_definite()
            .then(|| grid_placement.resolve_definite_grid_lines())
            .map(|lines| match subgrid_g_count {
                Some(count) => subgrid::clamp_to_subgrid(lines, count),
                None => lines,
            });
        let span = match definite {
            Some(lines) => (lines.end.0 - lines.start.0).max(1) as u16,
            None => grid_placement.indefinite_span().max(1),
        };
        let span = match subgrid_g_count {
            Some(count) => span.min(count.max(1)),
            None => span,
        };
        let mut item = GridItem::new_with_style_and_order(child_node, child_style, align_items, justify_items, index as u16);
        item.subgrid = child_subgrid;
        lane_items.push(LaneItem {
            item,
            definite,
            span,
            tracks: Line { start: 0, end: 0 },
            position: 0.0,
            outer: 0.0,
        });
    }

    // 3. The implicit grid in the grid axis: the definite placements' tracks, and the largest automatic span
    let (min_line, max_line) = if let Some(count) = subgrid_g_count {
        (0i32, count as i32)
    } else {
        let mut min_line: i32 = 0;
        let mut max_line: i32 = g_explicit as i32;
        for lane_item in lane_items.iter() {
            if let Some(lines) = lane_item.definite {
                min_line = min_line.min(lines.start.0 as i32);
                max_line = max_line.max(lines.end.0 as i32);
            }
        }
        for lane_item in lane_items.iter().filter(|item| item.definite.is_none()) {
            max_line = max_line.max(min_line + lane_item.span as i32);
        }
        let min_line = min_line.max(MIN_OZ_LINE as i32);
        let max_line = max_line.min(MAX_OZ_LINE as i32).max(min_line);
        (min_line, max_line)
    };
    let g_counts = TrackCounts::from_raw(
        (-min_line) as u16,
        g_explicit,
        (max_line - g_explicit as i32).max(0) as u16,
    );
    let track_count = g_counts.len();
    let s_counts = TrackCounts::from_raw(0, 1, 0);
    let (col_counts, row_counts) = match gaxis {
        AbsoluteAxis::Horizontal => (g_counts, s_counts),
        AbsoluteAxis::Vertical => (s_counts, g_counts),
    };

    // Clamp the definite placements to the grid (they can only fall outside it when clamped above)
    let to_track = |line: OriginZeroLine| (line.0 as i32 - min_line).clamp(0, track_count as i32) as usize;
    for lane_item in lane_items.iter_mut() {
        if let Some(lines) = lane_item.definite {
            let start = to_track(lines.start);
            let end = to_track(lines.end).max(start + 1).min(track_count.max(1));
            lane_item.tracks = Line { start: start.min(end.saturating_sub(1)), end };
        }
        lane_item.span = lane_item.span.min(track_count.max(1) as u16);
    }

    // `repeat(auto-fit)`: the tracks considered occupied (§3.3.1): those of definite placements, and as many
    // others as the spans of the auto-placed items sum to
    let mut occupied = alloc_vec(track_count, false);
    for lane_item in lane_items.iter().filter(|item| item.definite.is_some()) {
        for track in lane_item.tracks.start..lane_item.tracks.end {
            occupied[track] = true;
        }
    }
    let mut auto_spans: usize = lane_items.iter().filter(|item| item.definite.is_none()).map(|item| item.span as usize).sum();
    for track in occupied.iter_mut() {
        if auto_spans == 0 {
            break;
        }
        *track = true;
        auto_spans -= 1;
    }

    // 4. The tracks
    let mut g_tracks: GridTrackVec<GridTrack> = GridTrackVec::new();
    initialize_grid_tracks(&mut g_tracks, g_counts, &style, gaxis, g_auto_repetitions, |index| {
        occupied.get(index).copied().unwrap_or(false)
    });
    if let Some(axis) = own_subgrid_g {
        subgrid::subgrid_tracks(&mut g_tracks, axis);
    }
    let mut s_tracks: GridTrackVec<GridTrack> = GridTrackVec::new();
    s_tracks.push(GridTrack::gutter(LengthPercentage::ZERO));
    s_tracks.push(GridTrack::new(MinTrackSizingFunction::AUTO, MaxTrackSizingFunction::AUTO));
    s_tracks.push(GridTrack::gutter(LengthPercentage::ZERO));
    let collapsed = |g_tracks: &[GridTrack], track: usize| g_tracks[2 * track + 1].is_collapsed;

    let gap_style = style.gap();
    let own_gap = {
        let calc = |val, basis| tree.calc(val, basis);
        Size {
            width: own_subgrid
                .as_ref()
                .and_then(|context| context.columns.as_ref())
                .map_or_else(|| gap_style.width.resolve_or_zero(inner_node_size.width, calc), |context| context.gap),
            height: own_subgrid
                .as_ref()
                .and_then(|context| context.rows.as_ref())
                .map_or_else(|| gap_style.height.resolve_or_zero(inner_node_size.height, calc), |context| context.gap),
        }
    };
    let aspect_ratio = style.aspect_ratio().map(|ratio| {
        let adjustment = if style.box_sizing() == crate::BoxSizing::ContentBox { padding_border_size } else { Size::ZERO };
        let overflow = style.overflow();
        let content_minimum = style.min_size().get_abs(saxis).is_auto()
            && !overflow.x.is_scroll_container()
            && !overflow.y.is_scroll_container();
        (ratio, adjustment, content_minimum)
    });
    let baseline_synthesis = style.baseline_synthesis();
    drop(style);

    // 5. Grid axis track sizing (§3.4): definitely placed items in their tracks, auto-placed ones at every
    // position they could take. Subgrid children give their virtual items in their place (§3.4.1).
    let stacking_line = Line { start: OriginZeroLine(0), end: OriginZeroLine(1) };
    let set_lines = |item: &mut GridItem, lines: Line<OriginZeroLine>| match gaxis {
        AbsoluteAxis::Horizontal => {
            item.column = lines;
            item.row = stacking_line;
        }
        AbsoluteAxis::Vertical => {
            item.row = lines;
            item.column = stacking_line;
        }
    };
    let subgrid_parent = subgrid::SubgridParent {
        names: &name_resolver,
        gap: own_gap,
        direction,
        percent_basis: inner_node_size.width,
    };
    let mut has_subgrid_items = false;
    let mut sizing_items: Vec<GridItem> = Vec::new();
    for lane_item in lane_items.iter_mut() {
        let subgrid_in_g = lane_item.item.subgrid.get_abs(gaxis);
        let subgrid_in_s = lane_item.item.subgrid.get_abs(saxis);
        if !subgrid_in_g {
            tree.set_subgrid_context(lane_item.item.node, None);
        }
        if subgrid_in_g {
            has_subgrid_items = true;
            let axes = with_abs(Size { width: false, height: false }, gaxis, true);
            let maps = subgrid::axis_maps(&tree.get_grid_child_style(lane_item.item.node));
            let mut virtual_items = Vec::new();
            if lane_item.definite.is_some() {
                let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                let g_lines = Line { start, end };
                let area = match gaxis {
                    AbsoluteAxis::Horizontal => InBothAbsAxis { horizontal: g_lines, vertical: stacking_line },
                    AbsoluteAxis::Vertical => InBothAbsAxis { horizontal: stacking_line, vertical: g_lines },
                };
                let context = subgrid::child_context(tree, lane_item.item.node, axes, area, &subgrid_parent, maps);
                tree.set_subgrid_context(lane_item.item.node, Some(context.clone()));
                subgrid::stretch_subgrid_item(&mut lane_item.item, axes);
                subgrid::collect_virtual_items(
                    tree,
                    lane_item.item.node,
                    &context,
                    area,
                    axes,
                    Rect::ZERO,
                    &subgrid_parent,
                    maps,
                    &mut virtual_items,
                    Size { width: true, height: true },
                );
            } else {
                collect_auto_placed_subgrid_virtual_items(
                    tree,
                    &mut lane_item.item,
                    lane_item.span as usize,
                    gaxis,
                    stacking_line,
                    track_count,
                    min_line,
                    &g_tracks,
                    &subgrid_parent,
                    &mut virtual_items,
                );
            }
            for mut vitem in virtual_items {
                match gaxis {
                    AbsoluteAxis::Horizontal => vitem.row = stacking_line,
                    AbsoluteAxis::Vertical => vitem.column = stacking_line,
                }
                sizing_items.push(vitem);
            }
            continue;
        }
        if lane_item.definite.is_some() {
            let mut item = lane_item.item.clone();
            let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
            let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
            set_lines(&mut item, Line { start, end });
            sizing_items.push(item);
        } else {
            let span = lane_item.span as usize;
            for start in 0..=(track_count.saturating_sub(span)) {
                if track_count == 0 || (start..start + span).any(|track| collapsed(&g_tracks, track)) {
                    continue;
                }
                let mut item = lane_item.item.clone();
                let lines = Line {
                    start: OriginZeroLine((start as i32 + min_line) as i16),
                    end: OriginZeroLine((start as i32 + span as i32 + min_line) as i16),
                };
                set_lines(&mut item, lines);
                sizing_items.push(item);
            }
        }
    }
    resolve_item_track_indexes(&mut sizing_items, col_counts, row_counts);
    {
        let (columns, rows) = match gaxis {
            AbsoluteAxis::Horizontal => (&g_tracks, &s_tracks),
            AbsoluteAxis::Vertical => (&s_tracks, &g_tracks),
        };
        determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut sizing_items, columns, rows, None);
    }
    if has_subgrid_items {
        let mut standalone_buf: Vec<GridItem> = Vec::new();
        for lane_item in lane_items.iter() {
            if lane_item.item.subgrid.get_abs(gaxis) && !lane_item.item.subgrid.get_abs(saxis) {
                let mut owner = lane_item.item.clone();
                owner.excluded = with_abs(Size { width: false, height: false }, gaxis, true);
                let g_lines = if lane_item.definite.is_some() {
                    Line {
                        start: OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16),
                        end: OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16),
                    }
                } else {
                    Line {
                        start: OriginZeroLine(min_line as i16),
                        end: OriginZeroLine((min_line + lane_item.span as i32) as i16),
                    }
                };
                set_lines(&mut owner, g_lines);
                standalone_buf.push(owner);
            }
        }
        resolve_subgrid_standalone_sizes(
            tree,
            gaxis,
            col_counts,
            row_counts,
            &mut s_tracks,
            inner_node_size,
            &subgrid_parent,
            standalone_buf,
            &mut sizing_items,
        );
    }
    let has_baseline_aligned_item = sizing_items
        .iter()
        .any(|item| item.participates_in_baseline_alignment_in(g_abstract));
    let baseline_params = |other_axis_known: bool| {
        has_baseline_aligned_item.then_some(super::track_sizing::BaselineParams {
            synthesis: baseline_synthesis,
            direction,
            other_axis_known,
        })
    };
    let size_grid_axis = |tree: &mut Tree,
                          g_tracks: &mut GridTrackVec<GridTrack>,
                          s_tracks: &mut GridTrackVec<GridTrack>,
                          sizing_items: &mut Vec<GridItem>,
                          inner_node_size: Size<Option<f32>>| {
        track_sizing_algorithm(
            tree,
            g_abstract,
            inner_min_size.get(g_abstract),
            inner_max_size.get(g_abstract),
            grid_axis_alignment,
            AlignContent::START,
            available_grid_space,
            inner_node_size,
            g_tracks,
            s_tracks,
            sizing_items,
            |_track: &GridTrack, parent_size: Option<f32>, _tree: &Tree| parent_size,
            baseline_params(inner_node_size.get_abs(saxis).is_some()),
            None,
            None,
            None,
            None,
        );
    };
    if !sizing_items.is_empty() || track_count > 0 {
        size_grid_axis(tree, &mut g_tracks, &mut s_tracks, &mut sizing_items, inner_node_size);
    }
    let initial_grid_sum: f32 = g_tracks.iter().map(|track| track.base_size).sum();

    // The container's size in the grid axis
    let resolved_style_size = known_dimensions.or(preferred_size);
    let grid_axis_inset = content_box_inset.grid_axis_sum(gaxis);
    let default_grid_sum = if gaxis == AbsoluteAxis::Vertical && lane_items.is_empty() && g_auto_repetitions > 0 {
        0.0
    } else {
        initial_grid_sum
    };
    let grid_border_box = resolved_style_size
        .get_abs(gaxis)
        .unwrap_or(default_grid_sum + grid_axis_inset)
        .maybe_clamp(min_size.get_abs(gaxis), max_size.get_abs(gaxis))
        .max(padding_border_size.get_abs(gaxis));
    if run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal && gaxis == AbsoluteAxis::Horizontal {
        return LayoutOutput::from_outer_size(Size { width: grid_border_box, height: 0.0 });
    }
    let definite_gaxis = resolved_style_size.get_abs(gaxis).is_some();
    let explicit_stacking = if saxis == AbsoluteAxis::Vertical && height_from_ratio && known_dimensions.height.is_none() {
        None
    } else {
        resolved_style_size.get_abs(saxis)
    };
    let unconstrain_intrinsic_gaxis =
        saxis == AbsoluteAxis::Horizontal && explicit_stacking.is_none() && !definite_gaxis;
    let grid_content_size = f32_max(0.0, grid_border_box - grid_axis_inset);
    // Percentage tracks and fractional flex tracks (< 1fr total) against an indefinite size are sized again against the size they gave
    let fractional_flex = |tracks: &[GridTrack]| {
        let sum: f32 = tracks.iter().filter(|track| track.is_flexible()).map(|track| track.flex_factor()).sum();
        sum > 0.0 && sum < 1.0
    };
    if inner_node_size.get_abs(gaxis).is_none()
        && (g_tracks.iter().any(|track| track.uses_percentage()) || fractional_flex(&g_tracks))
    {
        inner_node_size = with_abs(inner_node_size, gaxis, Some(grid_content_size));
        sizing_items.iter_mut().for_each(|item| {
            item.grid_area_size_cache = None;
            item.known_dimensions_cache = None;
            item.min_content_contribution_cache = Size::NONE;
            item.max_content_contribution_cache = Size::NONE;
            item.minimum_contribution_cache = Size::NONE;
        });
        size_grid_axis(tree, &mut g_tracks, &mut s_tracks, &mut sizing_items, inner_node_size);
    }
    inner_node_size = with_abs(inner_node_size, gaxis, Some(grid_content_size));
    drop(sizing_items);
    if has_subgrid_items {
        let mut definite_subgrids: Vec<GridItem> = lane_items
            .iter()
            .filter(|lane_item| lane_item.definite.is_some() && lane_item.item.subgrid.get_abs(gaxis))
            .map(|lane_item| {
                let mut item = lane_item.item.clone();
                let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                set_lines(&mut item, Line { start, end });
                item
            })
            .collect();
        if !definite_subgrids.is_empty() {
            resolve_item_track_indexes(&mut definite_subgrids, col_counts, row_counts);
            subgrid::update_subgrid_track_sizes(tree, &definite_subgrids, gaxis, &g_tracks, false, &subgrid_parent);
        }
    }

    // 6. Placement and layout in the stacking axis (§4.4)
    let calc = |val: *const (), basis: f32| tree.calc(val, basis);
    let stacking_inner = inner_node_size.get_abs(saxis);
    let stacking_gap = gap_style.get_abs(saxis).resolve_or_zero(stacking_inner, calc);
    let tolerance = lanes.tolerance.map(|tolerance| tolerance.resolve_or_zero(Some(grid_content_size), calc));
    let tie = |position: f32, highest: f32| match tolerance {
        Some(tolerance) => position - highest <= tolerance + 0.01,
        None => true,
    };
    let track_size = |g_tracks: &[GridTrack], tracks: Line<usize>| -> f32 {
        let mut size = 0.0;
        for track in tracks.start..tracks.end {
            size += g_tracks[2 * track + 1].base_size;
            if track + 1 < tracks.end {
                size += g_tracks[2 * track + 2].base_size;
            }
        }
        size
    };
    // `track-reverse`: auto-placement runs from the last track
    let reverse_tracks = lanes.track_reverse;
    let real_tracks = |virtual_start: usize, span: usize| -> Line<usize> {
        if reverse_tracks {
            Line { start: track_count - virtual_start - span, end: track_count - virtual_start }
        } else {
            Line { start: virtual_start, end: virtual_start + span }
        }
    };
    let place_lanes = |tree: &mut Tree, lane_items: &mut [LaneItem], unconstrain_gaxis: bool| {
        let mut running: Vec<f32> = alloc_vec(track_count, 0.0);
        let mut free_spaces: Vec<Vec<FreeSpace>> = (0..track_count).map(|_| Vec::new()).collect();
        let mut cursor: usize = 0;
        let mut track_items: Vec<Vec<usize>> = (0..track_count).map(|_| Vec::new()).collect();
        for index in 0..lane_items.len() {
            if track_count == 0 {
                break;
            }
            let span = lane_items[index].span as usize;
            let (tracks, auto_virtual_start) = match lane_items[index].definite {
                Some(_) => (lane_items[index].tracks, None),
                None => {
                    let mut candidates: Vec<(usize, f32)> = Vec::new();
                    for virtual_start in 0..=(track_count - span) {
                        let tracks = real_tracks(virtual_start, span);
                        if (tracks.start..tracks.end).any(|track| collapsed(&g_tracks, track)) {
                            continue;
                        }
                        let max_pos = running[tracks.start..tracks.end].iter().copied().fold(0.0, f32::max);
                        candidates.push((virtual_start, max_pos));
                    }
                    if candidates.is_empty() {
                        candidates.push((0, running[real_tracks(0, span).start..real_tracks(0, span).end].iter().copied().fold(0.0, f32::max)));
                    }
                    let highest = candidates.iter().map(|candidate| candidate.1).fold(f32::INFINITY, f32::min);
                    let possible = || candidates.iter().filter(|candidate| tie(candidate.1, highest));
                    let chosen = possible()
                        .find(|candidate| candidate.0 >= cursor)
                        .or_else(|| possible().next())
                        .map(|candidate| candidate.0)
                        .unwrap_or(0);
                    (real_tracks(chosen, span), Some(chosen))
                }
            };
            let mut position = running[tracks.start..tracks.end].iter().copied().fold(0.0, f32::max);
            let mut min_start = 0.0f32;
            if saxis == AbsoluteAxis::Vertical && !lanes.fill_reverse {
                if let Some(floor) = tree.child_min_top(lane_items[index].item.node) {
                    let m_top = lane_items[index]
                        .item
                        .margin
                        .top
                        .resolve_or_zero(outer_node_size.width, |v, b| tree.resolve_calc_value(v, b));
                    min_start = (floor - content_box_inset.top - m_top).max(0.0);
                    position = position.max(min_start);
                }
            }
            let area = track_size(&g_tracks, tracks);
            if !unconstrain_gaxis
                && lane_items[index].definite.is_none()
                && lane_items[index].item.subgrid.get_abs(gaxis)
            {
                let start = OriginZeroLine((tracks.start as i32 + min_line) as i16);
                let end = OriginZeroLine((tracks.end as i32 + min_line) as i16);
                set_lines(&mut lane_items[index].item, Line { start, end });
                resolve_item_track_indexes(core::slice::from_mut(&mut lane_items[index].item), col_counts, row_counts);
                subgrid::update_subgrid_track_sizes(
                    tree,
                    core::slice::from_ref(&lane_items[index].item),
                    gaxis,
                    &g_tracks,
                    false,
                    &subgrid_parent,
                );
            }
            let outer = measure_stacking_size(
                tree,
                &mut lane_items[index].item,
                gaxis,
                area,
                stacking_inner,
                unconstrain_gaxis,
            );
            let advance = (outer + stacking_gap).max(0.0);

            // `dense`: the highest earlier space it fits in, in tracks of the same total size
            let mut dense_placement: Option<(Line<usize>, f32)> = None;
            if lanes.dense {
                let fits_in_tracks = |cand: Line<usize>, start: f32| {
                    // Must actually fill an earlier gap in at least one track (not just beat fit-tolerance on open tracks)
                    start + 0.01 >= min_start
                        && (cand.start..cand.end).any(|track| start + 0.01 < running[track])
                        && (cand.start..cand.end).all(|track| {
                            start + 0.01 >= running[track]
                                || free_spaces[track]
                                    .iter()
                                    .any(|space| space.start <= start + 0.01 && start + advance <= space.end + 0.01)
                        })
                };
                if lane_items[index].definite.is_some() {
                    let mut best: Option<f32> = None;
                    for track in tracks.start..tracks.end {
                        for start in free_spaces[track]
                            .iter()
                            .flat_map(|space| [space.start, space.start.max(min_start)])
                            .chain(core::iter::once(running[track].max(min_start)))
                        {
                            if start >= position - 0.01 {
                                continue;
                            }
                            if fits_in_tracks(tracks, start) && best.map_or(true, |b| start < b) {
                                best = Some(start);
                            }
                        }
                    }
                    dense_placement = best.map(|start| (tracks, start));
                } else {
                    let mut best: Option<(usize, Line<usize>, f32)> = None;
                    for virtual_start in 0..=(track_count - span) {
                        let candidate = real_tracks(virtual_start, span);
                        if (candidate.start..candidate.end).any(|track| collapsed(&g_tracks, track)) {
                            continue;
                        }
                        if (track_size(&g_tracks, candidate) - area).abs() > 0.01 {
                            continue;
                        }
                        // The starts of the spaces in these tracks (or a track's open running end) are where it could go
                        let can_beat_auto = |virtual_start: usize, start: f32| {
                            start < position - 0.01
                                || (start <= position + 0.01 && auto_virtual_start.is_some_and(|auto_v| virtual_start < auto_v))
                        };
                        for track in candidate.start..candidate.end {
                            for start in free_spaces[track].iter().map(|space| space.start).chain(core::iter::once(running[track])) {
                                if !can_beat_auto(virtual_start, start) || !fits_in_tracks(candidate, start) {
                                    continue;
                                }
                                let better = match best {
                                    None => true,
                                    Some((best_virtual, _, best_start)) => {
                                        if tie(best_start, start) && tie(start, best_start) {
                                            virtual_start < best_virtual
                                        } else {
                                            start < best_start
                                        }
                                    }
                                };
                                if better {
                                    best = Some((virtual_start, candidate, start));
                                }
                            }
                        }
                    }
                    // Ties within the threshold of the highest go to the start-most
                    if let Some((_, _, highest)) = best {
                        let mut chosen: Option<(usize, Line<usize>, f32)> = None;
                        for virtual_start in 0..=(track_count - span) {
                            let candidate = real_tracks(virtual_start, span);
                            if (candidate.start..candidate.end).any(|track| collapsed(&g_tracks, track)) {
                                continue;
                            }
                            if (track_size(&g_tracks, candidate) - area).abs() > 0.01 {
                                continue;
                            }
                            let can_beat_auto = |virtual_start: usize, start: f32| {
                                start < position - 0.01
                                    || (start <= position + 0.01 && auto_virtual_start.is_some_and(|auto_v| virtual_start < auto_v))
                            };
                            for track in candidate.start..candidate.end {
                                for start in free_spaces[track].iter().map(|space| space.start).chain(core::iter::once(running[track])) {
                                    if !can_beat_auto(virtual_start, start) || !tie(start, highest) || !fits_in_tracks(candidate, start) {
                                        continue;
                                    }
                                    if chosen.map_or(true, |chosen: (usize, Line<usize>, f32)| virtual_start < chosen.0) {
                                        chosen = Some((virtual_start, candidate, start));
                                    }
                                }
                            }
                        }
                        dense_placement = chosen.map(|(_, tracks, start)| (tracks, start));
                    }
                }
            }

            let lane_item = &mut lane_items[index];
            lane_item.outer = outer;
            match dense_placement {
                Some((dense_tracks, start)) => {
                    lane_item.tracks = dense_tracks;
                    lane_item.position = start;
                    let end = start + advance;
                    for track in dense_tracks.start..dense_tracks.end {
                        if start + 0.01 >= running[track] {
                            if start - running[track] > 0.01 {
                                free_spaces[track].push(FreeSpace { start: running[track], end: start });
                            }
                            running[track] = end;
                            continue;
                        }
                        let spaces = core::mem::take(&mut free_spaces[track]);
                        for space in spaces {
                            if space.start <= start + 0.01 && end <= space.end + 0.01 {
                                if start - space.start > 0.01 {
                                    free_spaces[track].push(FreeSpace { start: space.start, end: start });
                                }
                                if space.end - end > 0.01 {
                                    free_spaces[track].push(FreeSpace { start: end, end: space.end });
                                }
                            } else {
                                free_spaces[track].push(space);
                            }
                        }
                    }
                }
                None => {
                    lane_item.tracks = tracks;
                    lane_item.position = position;
                    for track in tracks.start..tracks.end {
                        if position - running[track] > 0.01 {
                            free_spaces[track].push(FreeSpace { start: running[track], end: position });
                        }
                        running[track] = position + advance;
                    }
                    if let Some(virtual_start) = auto_virtual_start {
                        cursor = virtual_start + span;
                    }
                }
            }
            for track in lane_item.tracks.start..lane_item.tracks.end {
                track_items[track].push(index);
            }
        }
        track_items
    };
    let mut container_stacking_range: Option<f32> = None;
    let mut track_items = if unconstrain_intrinsic_gaxis {
        if run_mode == RunMode::ComputeSize {
            place_lanes(tree, &mut lane_items, true)
        } else {
            let mut intrinsic_items = lane_items.to_vec();
            let _ = place_lanes(tree, &mut intrinsic_items, true);
            container_stacking_range = Some(
                intrinsic_items
                    .iter()
                    .map(|lane_item| lane_item.position + lane_item.outer.max(0.0))
                    .fold(0.0, f32::max),
            );
            place_lanes(tree, &mut lane_items, false)
        }
    } else {
        place_lanes(tree, &mut lane_items, false)
    };

    // Collapse any `auto-fit` tracks that ended up empty after placement
    let has_auto_fit = g_auto_repetitions > 0
        && tree
            .get_grid_container_style(node)
            .grid_template_tracks(gaxis)
            .is_some_and(|mut template| {
                use crate::GenericRepetition;
                template.any(|c| {
                    matches!(
                        c,
                        crate::GenericGridTemplateComponent::Repeat(r)
                            if r.count() == crate::RepetitionCount::AutoFit
                    )
                })
            });
    if has_auto_fit && track_items.iter().enumerate().any(|(t, items)| items.is_empty() && !collapsed(&g_tracks, t)) {
        let style = tree.get_grid_container_style(node);
        let mut rebuilt: GridTrackVec<GridTrack> = GridTrackVec::new();
        initialize_grid_tracks(&mut rebuilt, g_counts, &style, gaxis, g_auto_repetitions, |index| {
            track_items.get(index).is_some_and(|items| !items.is_empty())
        });
        drop(style);
        let newly_collapsed = (0..track_count).any(|t| rebuilt[2 * t + 1].is_collapsed && !g_tracks[2 * t + 1].is_collapsed);
        if newly_collapsed {
            g_tracks = rebuilt;
            let mut placed_items: Vec<GridItem> = lane_items
                .iter()
                .map(|lane_item| {
                    let mut item = lane_item.item.clone();
                    let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                    let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                    set_lines(&mut item, Line { start, end });
                    item
                })
                .collect();
            resolve_item_track_indexes(&mut placed_items, col_counts, row_counts);
            {
                let (columns, rows) = match gaxis {
                    AbsoluteAxis::Horizontal => (&g_tracks, &s_tracks),
                    AbsoluteAxis::Vertical => (&s_tracks, &g_tracks),
                };
                determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut placed_items, columns, rows, None);
            }
            size_grid_axis(tree, &mut g_tracks, &mut s_tracks, &mut placed_items, inner_node_size);
        }
    }

    // Stacking-axis content baseline alignment (css-align-3 §9 / css-grid-3): align first items in
    // tracks that use `align-content: baseline` along the stacking axis.
    let s_abstract = abstract_axis(saxis);
    let mut stacking_content_baseline_padding: Vec<(usize, Rect<f32>)> = Vec::new();
    if track_count > 0 && !lane_items.is_empty() {
        let mut seen = vec![false; lane_items.len()];
        let first_indices: Vec<usize> = track_items
            .iter()
            .filter_map(|items| items.first().copied())
            .filter(|&idx| {
                let first_time = !seen[idx];
                seen[idx] = true;
                first_time
                    && lane_items[idx].position <= 0.01
                    && lane_items[idx].item.participates_via_content_baseline(s_abstract)
                    && lane_items[idx].item.align_content.keyword == AlignContentKeyword::Baseline
            })
            .collect();
        if first_indices.len() >= 2 {
            let mut resolved_items: Vec<GridItem> = first_indices
                .iter()
                .map(|&idx| {
                    let lane_item = &lane_items[idx];
                    let mut item = lane_item.item.clone();
                    let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                    let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                    set_lines(&mut item, Line { start, end });
                    item
                })
                .collect();
            resolve_item_track_indexes(&mut resolved_items, col_counts, row_counts);
            let (columns_ref, rows_ref) = match gaxis {
                AbsoluteAxis::Horizontal => (Some(g_tracks.as_slice()), None),
                AbsoluteAxis::Vertical => (None, Some(g_tracks.as_slice())),
            };
            super::baseline::resolve_baseline_shims(
                tree,
                s_abstract,
                &mut resolved_items,
                columns_ref,
                rows_ref,
                inner_node_size,
                baseline_synthesis,
                direction,
                None,
            );
            let mut track_pushed_end: Vec<Option<f32>> = vec![None; track_count];
            for (&idx, resolved) in first_indices.iter().zip(resolved_items.iter()) {
                let pad = resolved.content_baseline_padding;
                let added = pad.grid_axis_sum(saxis);
                if added > 0.0 {
                    stacking_content_baseline_padding.push((idx, pad));
                    let lane_item = &mut lane_items[idx];
                    lane_item.outer += added;
                    let new_end = lane_item.position + lane_item.outer + stacking_gap;
                    for track in lane_item.tracks.start..lane_item.tracks.end.min(track_count) {
                        track_pushed_end[track] = Some(track_pushed_end[track].map_or(new_end, |e| e.max(new_end)));
                    }
                }
            }
            if !stacking_content_baseline_padding.is_empty() {
                let mut order: Vec<usize> = (0..lane_items.len()).collect();
                order.sort_by(|&a, &b| {
                    lane_items[a].position.partial_cmp(&lane_items[b].position).unwrap_or(core::cmp::Ordering::Equal)
                });
                for idx in order {
                    if lane_items[idx].position <= 0.01 {
                        continue;
                    }
                    let tracks = lane_items[idx].tracks;
                    let mut min_pos = lane_items[idx].position;
                    let mut pushed = false;
                    for track in tracks.start..tracks.end.min(track_count) {
                        if let Some(end) = track_pushed_end[track] {
                            min_pos = min_pos.max(end);
                            pushed = true;
                        }
                    }
                    if pushed && min_pos > lane_items[idx].position {
                        lane_items[idx].position = min_pos;
                        let end = lane_items[idx].position + lane_items[idx].outer + stacking_gap;
                        for track in tracks.start..tracks.end.min(track_count) {
                            track_pushed_end[track] = Some(track_pushed_end[track].map_or(end, |e| e.max(end)));
                        }
                    }
                }
            }
        }
    }

    // The stacking range: from the start to the endmost outer edge of the last items of the tracks
    let stacking_range = lane_items
        .iter()
        .map(|lane_item| lane_item.position + lane_item.outer.max(0.0))
        .fold(0.0, f32::max);

    // 7. The container's size
    let stacking_inset = content_box_inset.grid_axis_sum(saxis);
    let content_stacking = container_stacking_range.unwrap_or(stacking_range) + stacking_inset;
    let auto_stacking = match aspect_ratio {
        Some((ratio, adjustment, content_minimum)) => {
            let from_grid = match gaxis {
                AbsoluteAxis::Horizontal => (grid_border_box - adjustment.width).max(0.0) / ratio + adjustment.height,
                AbsoluteAxis::Vertical => (grid_border_box - adjustment.height).max(0.0) * ratio + adjustment.width,
            };
            if content_minimum { from_grid.max(content_stacking) } else { from_grid }
        }
        None => content_stacking,
    };
    let stacking_border_box = explicit_stacking
        .unwrap_or(auto_stacking)
        .maybe_clamp(min_size.get_abs(saxis), max_size.get_abs(saxis))
        .max(padding_border_size.get_abs(saxis));
    let container_border_box = match gaxis {
        AbsoluteAxis::Horizontal => Size { width: grid_border_box, height: stacking_border_box },
        AbsoluteAxis::Vertical => Size { width: stacking_border_box, height: grid_border_box },
    };
    if run_mode == RunMode::ComputeSize {
        return LayoutOutput::from_outer_size(container_border_box);
    }
    let container_content_box = Size {
        width: f32_max(0.0, container_border_box.width - content_box_inset.horizontal_axis_sum()),
        height: f32_max(0.0, container_border_box.height - content_box_inset.vertical_axis_sum()),
    };
    let stacking_content = container_content_box.get_abs(saxis);

    // 8. Alignment: the grid axis's tracks as a grid's; the stacking range as a whole (§6.3)
    let inline_size_without_scrollbar = f32_max(container_border_box.width - padding_border_size.width, 0.0);
    let inline_scrollbar_gutter_for_alignment = scrollbar_gutter.x.min(inline_size_without_scrollbar);
    let padding_line = |axis: AbsoluteAxis| match axis {
        AbsoluteAxis::Horizontal => Line {
            start: padding.left + if rtl { inline_scrollbar_gutter_for_alignment } else { 0.0 },
            end: padding.right + if rtl { 0.0 } else { inline_scrollbar_gutter_for_alignment },
        },
        AbsoluteAxis::Vertical => Line { start: padding.top, end: padding.bottom },
    };
    let border_line = |axis: AbsoluteAxis| match axis {
        AbsoluteAxis::Horizontal => Line { start: border.left, end: border.right },
        AbsoluteAxis::Vertical => Line { start: border.top, end: border.bottom },
    };
    let used_grid_size: f32 = g_tracks.iter().map(|track| track.base_size).sum();
    let grid_free_space = container_content_box.get_abs(gaxis) - used_grid_size;
    let overflow = tree.get_grid_container_style(node).overflow();
    let is_grid_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let effective_grid_alignment = if lanes.track_reverse
        && is_grid_scroll_container
        && grid_free_space < 0.0
        && matches!(grid_axis_alignment.keyword, AlignContentKeyword::Normal | AlignContentKeyword::Stretch)
    {
        AlignContent { keyword: AlignContentKeyword::End, safety: crate::style::AlignmentSafety::Unsafe }
    } else {
        grid_axis_alignment
    };
    align_tracks(
        container_content_box.get_abs(gaxis),
        padding_line(gaxis),
        border_line(gaxis),
        &mut g_tracks,
        effective_grid_alignment,
        rtl && gaxis == AbsoluteAxis::Horizontal,
    );
    if let Some(axis) = own_subgrid_g {
        let content_start = match gaxis {
            AbsoluteAxis::Horizontal => border.left + padding.left + if rtl { scrollbar_gutter.x } else { 0.0 },
            AbsoluteAxis::Vertical => border.top + padding.top,
        };
        subgrid::place_subgrid_tracks(
            &mut g_tracks,
            axis,
            content_start,
            container_content_box.get_abs(gaxis),
            rtl && gaxis == AbsoluteAxis::Horizontal,
        );
    }
    if has_subgrid_items {
        let mut subgrid_items: Vec<GridItem> = lane_items
            .iter()
            .filter(|lane_item| lane_item.item.subgrid.get_abs(gaxis))
            .map(|lane_item| {
                let mut item = lane_item.item.clone();
                let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                set_lines(&mut item, Line { start, end });
                item
            })
            .collect();
        if !subgrid_items.is_empty() {
            resolve_item_track_indexes(&mut subgrid_items, col_counts, row_counts);
            subgrid::update_subgrid_track_sizes(tree, &subgrid_items, gaxis, &g_tracks, true, &subgrid_parent);
        }
    }
    // Baseline shims in the grid axis (§6.5)
    if has_baseline_aligned_item {
        let mut resolved_items: Vec<GridItem> = lane_items
            .iter()
            .map(|lane_item| {
                let mut item = lane_item.item.clone();
                let start = OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16);
                let end = OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16);
                set_lines(&mut item, Line { start, end });
                if item.subgrid.get_abs(gaxis) {
                    item.excluded = with_abs(Size { width: false, height: false }, gaxis, true);
                }
                item
            })
            .collect();
        if has_subgrid_items {
            let axes = with_abs(Size { width: false, height: false }, gaxis, true);
            for lane_item in lane_items.iter() {
                if !lane_item.item.subgrid.get_abs(gaxis) {
                    continue;
                }
                let Some(context) = tree.subgrid_context(lane_item.item.node) else { continue };
                let maps = subgrid::axis_maps(&tree.get_grid_child_style(lane_item.item.node));
                let g_lines = Line {
                    start: OriginZeroLine((lane_item.tracks.start as i32 + min_line) as i16),
                    end: OriginZeroLine((lane_item.tracks.end as i32 + min_line) as i16),
                };
                let area = match gaxis {
                    AbsoluteAxis::Horizontal => InBothAbsAxis { horizontal: g_lines, vertical: stacking_line },
                    AbsoluteAxis::Vertical => InBothAbsAxis { horizontal: stacking_line, vertical: g_lines },
                };
                let mut vitems = Vec::new();
                subgrid::collect_virtual_items(
                    tree,
                    lane_item.item.node,
                    &context,
                    area,
                    axes,
                    Rect::ZERO,
                    &subgrid_parent,
                    maps,
                    &mut vitems,
                    Size { width: true, height: true },
                );
                for mut vitem in vitems {
                    match gaxis {
                        AbsoluteAxis::Horizontal => vitem.row = stacking_line,
                        AbsoluteAxis::Vertical => vitem.column = stacking_line,
                    }
                    resolved_items.push(vitem);
                }
            }
        }
        resolve_item_track_indexes(&mut resolved_items, col_counts, row_counts);
        let mut synthesis = baseline_synthesis;
        if let Some(parent_synthesis) = own_subgrid_g.and_then(|sub| sub.baseline_synthesis) {
            synthesis.set(g_abstract, parent_synthesis);
        }
        {
            let (columns_ref, rows_ref) = match gaxis {
                AbsoluteAxis::Horizontal => (&g_tracks, &s_tracks),
                AbsoluteAxis::Vertical => (&s_tracks, &g_tracks),
            };
            determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut resolved_items, columns_ref, rows_ref, None);
            let parent_baselines = own_subgrid_g.and_then(|sub| sub.baselines.clone());
            super::baseline::resolve_baseline_shims(
                tree,
                g_abstract,
                &mut resolved_items,
                Some(columns_ref),
                Some(rows_ref),
                inner_node_size,
                synthesis,
                direction,
                parent_baselines.as_deref(),
            );
        }
        if has_subgrid_items {
            subgrid::record_subgrid_baselines(tree, &resolved_items, g_abstract, synthesis.get(g_abstract), direction);
        }
        for (lane_item, resolved) in lane_items.iter_mut().zip(resolved_items.into_iter()) {
            lane_item.item.baseline_shim = resolved.baseline_shim;
            lane_item.item.baseline_shim_block_end = resolved.baseline_shim_block_end;
            lane_item.item.baseline_shim_inline = resolved.baseline_shim_inline;
            lane_item.item.baseline_participates = resolved.baseline_participates;
            lane_item.item.content_baseline_padding = resolved.content_baseline_padding;
            lane_item.item.crosses_flexible_column = resolved.crosses_flexible_column;
            lane_item.item.crosses_intrinsic_column = resolved.crosses_intrinsic_column;
            lane_item.item.crosses_flexible_row = resolved.crosses_flexible_row;
            lane_item.item.crosses_intrinsic_row = resolved.crosses_intrinsic_row;
        }
    }
    for (idx, pad) in stacking_content_baseline_padding {
        let dst = &mut lane_items[idx].item.content_baseline_padding;
        match saxis {
            AbsoluteAxis::Vertical => {
                dst.top = pad.top;
                dst.bottom = pad.bottom;
            }
            AbsoluteAxis::Horizontal => {
                dst.left = pad.left;
                dst.right = pad.right;
            }
        }
    }
    let stacking_free = stacking_content - stacking_range;
    let stacking_keyword = if lanes.fill_reverse
        && stacking_free < 0.0
        && stacking_alignment.safety == crate::style::AlignmentSafety::Safe
    {
        AlignContentKeyword::End
    } else {
        apply_alignment_fallback(stacking_free, 1, stacking_alignment)
    };
    // Physically reversed: `fill-reverse`, and a stacking axis that is the inline axis of an rtl container (whose
    // start is the right edge). `compute_alignment_offset` is in logical order, so only rtl flips it.
    let physical_reverse = lanes.fill_reverse != (saxis == AbsoluteAxis::Horizontal && rtl);
    let stacking_offset = compute_alignment_offset(stacking_free, 1, 0.0, stacking_keyword, false, true);
    let stacking_offset = if saxis == AbsoluteAxis::Horizontal && rtl {
        stacking_free - stacking_offset
    } else {
        stacking_offset
    };
    let stacking_origin = padding_line(saxis).start + border_line(saxis).start;
    // The single stacking track spans the stacking range
    s_tracks[0].offset = stacking_origin;
    s_tracks[1].base_size = stacking_range;
    s_tracks[1].offset = stacking_origin + stacking_offset;
    s_tracks[2].offset = s_tracks[1].offset + stacking_range;

    // 9. Item layout and positioning
    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let mut item_overflow_rect = Rect::ZERO;
    let mut oof_candidates = OofCandidates::new();
    let container_alignment_styles = InBothAbsAxis { horizontal: justify_items, vertical: align_items };
    let padding_box_inset = border
        + Rect {
            left: if rtl { scrollbar_gutter.x } else { 0.0 },
            right: if rtl { 0.0 } else { scrollbar_gutter.x },
            top: 0.0,
            bottom: scrollbar_gutter.y,
        };
    #[cfg(feature = "content_size")]
    let overflow_reversed = Point {
        x: (saxis == AbsoluteAxis::Horizontal && physical_reverse)
            || (gaxis == AbsoluteAxis::Horizontal && (rtl != lanes.track_reverse)),
        y: (saxis == AbsoluteAxis::Vertical && lanes.fill_reverse)
            || (gaxis == AbsoluteAxis::Vertical && lanes.track_reverse),
    };
    #[cfg(feature = "content_size")]
    let overflow_container = ScrollableOverflowContainer {
        parent_is_scroll_container: is_scroll_container,
        parent_size: Size {
            width: container_border_box.width - padding_box_inset.horizontal_axis_sum(),
            height: container_border_box.height - padding_box_inset.vertical_axis_sum(),
        },
        reversed: overflow_reversed,
        padding,
    };
    let range_start = s_tracks[1].offset;
    // Stacking-axis self-alignment (§6.4): an item followed by a gap in its tracks (before a spanning item, or
    // as the last item) is aligned in its margin box plus that gap, the last items' down to the end of the
    // stacking range
    for items in track_items.iter_mut() {
        items.sort_by(|&a, &b| {
            lane_items[a].position.partial_cmp(&lane_items[b].position).unwrap_or(core::cmp::Ordering::Equal)
        });
    }
    let stretch_to_container = stacking_alignment.keyword
        == if lanes.fill_reverse { AlignContentKeyword::End } else { AlignContentKeyword::Start };
    let container_end = if stretch_to_container { stacking_range.max(stacking_content) } else { stacking_range };
    let alignment_ends: Vec<f32> = (0..lane_items.len())
        .map(|index| {
            let lane_item = &lane_items[index];
            let own_end = lane_item.position + lane_item.outer;
            let mut end = f32::INFINITY;
            for track in lane_item.tracks.start..lane_item.tracks.end.min(track_count) {
                let items = &track_items[track];
                let next = items.iter().position(|&other| other == index).and_then(|at| items.get(at + 1));
                let track_end = match next {
                    Some(&next) => lane_items[next].position - stacking_gap,
                    None => container_end,
                };
                end = end.min(track_end);
            }
            if end.is_finite() { end.max(own_end) } else { own_end }
        })
        .collect();
    let flow_reversed = match gaxis {
        AbsoluteAxis::Horizontal => Size { width: lanes.track_reverse, height: lanes.fill_reverse },
        AbsoluteAxis::Vertical => Size { width: lanes.fill_reverse, height: lanes.track_reverse },
    };
    for (index, lane_item) in lane_items.iter_mut().enumerate() {
        let tracks = lane_item.tracks;
        if track_count == 0 {
            break;
        }
        let (g_start, g_end) = if rtl && gaxis == AbsoluteAxis::Horizontal {
            (g_tracks[2 * tracks.end - 1].offset, g_tracks[2 * tracks.start].offset)
        } else {
            (g_tracks[2 * tracks.start + 1].offset, g_tracks[2 * tracks.end].offset)
        };
        let alignment_end = {
            // `normal` behaves as `start` in the stacking axis: the item keeps its size
            let alignment = match saxis {
                AbsoluteAxis::Horizontal => lane_item.item.justify_self,
                AbsoluteAxis::Vertical => lane_item.item.align_self,
            };
            if alignment.keyword == AlignItemsKeyword::Normal {
                lane_item.position + lane_item.outer
            } else {
                alignment_ends[index]
            }
        };
        let (s_start, s_end) = if physical_reverse {
            (range_start + stacking_range - alignment_end, range_start + stacking_range - lane_item.position)
        } else {
            (range_start + lane_item.position, range_start + alignment_end)
        };
        let grid_area = match gaxis {
            AbsoluteAxis::Horizontal => Rect { left: g_start, right: g_end, top: s_start, bottom: s_end },
            AbsoluteAxis::Vertical => Rect { left: s_start, right: s_end, top: g_start, bottom: g_end },
        };
        let containing_block_size = match gaxis {
            AbsoluteAxis::Horizontal => Size { width: g_end - g_start, height: stacking_inner.unwrap_or(stacking_content) },
            AbsoluteAxis::Vertical => Size { width: stacking_inner.unwrap_or(stacking_content), height: g_end - g_start },
        };
        let item = &mut lane_item.item;
        let item_subgrid = with_abs(Size { width: false, height: false }, gaxis, item.subgrid.get_abs(gaxis));
        let baseline = ItemBaselineAlignment {
            shim: Rect {
                left: item.baseline_shim_inline.start,
                right: item.baseline_shim_inline.end,
                top: item.baseline_shim,
                bottom: item.baseline_shim_block_end,
            },
            extra_padding: item.content_baseline_padding,
            end: Size {
                width: (gaxis == AbsoluteAxis::Horizontal
                    && has_baseline_aligned_item
                    && item.baseline_participates.width
                    && !item.participates_via_content_baseline(AbstractAxis::Inline))
                .then(|| item.baseline_group_is_end(AbstractAxis::Inline)),
                height: (gaxis == AbsoluteAxis::Vertical
                    && has_baseline_aligned_item
                    && item.baseline_participates.height
                    && !item.participates_via_content_baseline(AbstractAxis::Block))
                .then(|| item.baseline_group_is_end(AbstractAxis::Block)),
            },
        };
        let placed = align_and_position_item(
            tree,
            item.node,
            index as u32,
            grid_area,
            containing_block_size,
            container_alignment_styles,
            baseline,
            false,
            item_subgrid,
            direction,
            flow_reversed,
            #[cfg(feature = "content_size")]
            padding_box_inset,
            #[cfg(feature = "content_size")]
            &overflow_container,
            &mut item.oof_candidates,
        );
        item.y_position = placed.y_position;
        item.height = placed.height;
        item.baseline = placed.baseline;
        item.last_baseline = placed.last_baseline;
        item.dominant_baseline = placed.dominant_baseline;
        item.dominant_last_baseline = placed.dominant_last_baseline;
        // Its area for the detailed grid info
        let start = OriginZeroLine((tracks.start as i32 + min_line) as i16);
        let end = OriginZeroLine((tracks.end as i32 + min_line) as i16);
        set_lines(item, Line { start, end });
        #[cfg(feature = "content_size")]
        {
            item_overflow_rect = item_overflow_rect.union(placed.contribution);
        }
    }

    // Out-of-flow and hidden children
    let mut order = lane_items.len() as u32;
    let mut in_flow = lane_items.iter_mut().peekable();
    let (columns, rows) = match gaxis {
        AbsoluteAxis::Horizontal => (&g_tracks, &s_tracks),
        AbsoluteAxis::Vertical => (&s_tracks, &g_tracks),
    };
    (0..tree.child_count(node)).for_each(|index| {
        if let Some(lane_item) = in_flow.next_if(|lane_item| lane_item.item.source_order as usize == index) {
            oof_candidates.append(&mut lane_item.item.oof_candidates);
            return;
        }
        let child = tree.get_child_id(node, index);
        let child_style = tree.get_grid_child_style(child);
        if child_style.box_generation_mode() == BoxGenerationMode::None {
            drop(child_style);
            tree.set_unrounded_layout(child, &Layout::with_order(order));
            tree.perform_child_layout(child, Size::NONE, Size::NONE, Size::MAX_CONTENT, SizingMode::InherentSize, Line::FALSE);
            order += 1;
            return;
        }
        if child_style.position().is_out_of_flow() {
            let position = child_style.position();
            let item_direction = child_style.direction();
            let resolve_oof_flow = |alignment: crate::style::AlignSelf, reversed: bool| {
                let keyword = match alignment.keyword {
                    AlignItemsKeyword::Normal | AlignItemsKeyword::FlowStart | AlignItemsKeyword::FlexStart => {
                        if reversed { AlignItemsKeyword::End } else { AlignItemsKeyword::Start }
                    }
                    AlignItemsKeyword::FlowEnd | AlignItemsKeyword::FlexEnd => {
                        if reversed { AlignItemsKeyword::Start } else { AlignItemsKeyword::End }
                    }
                    other => other,
                };
                crate::style::AlignSelf { keyword, safety: alignment.safety }
            };
            let justify_self = resolve_oof_flow(
                child_style.justify_self().unwrap_or(justify_items).resolve_self_relative(item_direction, direction, true),
                flow_reversed.width,
            );
            let align_self = resolve_oof_flow(
                child_style.align_self().unwrap_or(align_items).resolve_self_relative(item_direction, direction, false),
                flow_reversed.height,
            );
            let is_cb = containing_block_claims.for_position(position);
            let area = if is_cb {
                resolve_static_position_grid_area(
                    &child_style,
                    &name_resolver,
                    row_counts,
                    col_counts,
                    rows,
                    columns,
                    direction,
                    border,
                    scrollbar_gutter,
                    container_border_box,
                )
            } else {
                Rect {
                    left: border.left + padding.left + if rtl { scrollbar_gutter.x } else { 0.0 },
                    right: container_border_box.width - border.right - padding.right - if rtl { 0.0 } else { scrollbar_gutter.x },
                    top: border.top + padding.top,
                    bottom: container_border_box.height - border.bottom - padding.bottom - scrollbar_gutter.y,
                }
            };
            drop(child_style);
            let mut x_sp = AxisStaticPosition::from_alignment(justify_self, Line { start: area.left, end: area.right }, rtl);
            let mut y_sp = AxisStaticPosition::from_alignment(align_self, Line { start: area.top, end: area.bottom }, false);
            if is_cb {
                x_sp = x_sp.with_safe_area(Line {
                    start: border.left + if rtl { scrollbar_gutter.x } else { 0.0 },
                    end: container_border_box.width - border.right - if rtl { 0.0 } else { scrollbar_gutter.x },
                });
                y_sp = y_sp.with_safe_area(Line {
                    start: border.top,
                    end: container_border_box.height - border.bottom - scrollbar_gutter.y,
                });
            }
            oof_candidates.push(OofCandidate {
                containing_block: None,
                node: child,
                order,
                position,
                static_position: Point { x: x_sp, y: y_sp },
            });
            order += 1;
        }
    });
    drop(in_flow);

    let absolute_position_area = container_border_box - padding_box_inset.sum_axes();
    let absolute_position_offset = Point { x: padding_box_inset.left, y: padding_box_inset.top };
    #[cfg(feature = "content_size")]
    let grid_area_rect = super::grid_area_overflow(
        columns,
        rows,
        Rect { left: border.left + if rtl { scrollbar_gutter.x } else { 0.0 }, ..border },
        padding,
        rtl,
    );

    // Baselines (§6.5): in the stacking axis, the highest first baseline of the first items of the tracks and the
    // lowest last baseline of their last items; in the grid axis (rows), the first and last rows' as a grid's
    let synth = baseline_synthesis.height;
    let item_baseline = |item: &GridItem| item.y_position + item.baseline.unwrap_or(item.height * synth);
    let item_last_baseline = |item: &GridItem| item.y_position + item.last_baseline.unwrap_or(item.height * synth);
    let baselines = if contain.suppresses_baseline() || lane_items.is_empty() || track_count == 0 {
        (None, None, None, None)
    } else if saxis == AbsoluteAxis::Vertical {
        let pick = |first: bool| {
            let find_real = |items: &[usize]| -> Option<(f32, Option<f32>)> {
                let get_b = |index: usize| {
                    let item = &lane_items[index].item;
                    let b = if first { item.baseline } else { item.last_baseline }?;
                    let dom = if first { item.dominant_baseline } else { item.dominant_last_baseline }
                        .map(|d| item.y_position + d);
                    Some((item.y_position + b, dom))
                };
                if first ^ lanes.fill_reverse {
                    items.iter().copied().find_map(get_b)
                } else {
                    items.iter().rev().copied().find_map(get_b)
                }
            };
            let track_best: Vec<(f32, Option<f32>)> = track_items.iter().filter_map(|items| find_real(items)).collect();
            let b = track_best.iter().map(|&(b, _)| b).reduce(if first { f32::min } else { f32::max });
            let dom = track_best.iter().filter_map(|&(_, d)| d).reduce(if first { f32::min } else { f32::max });
            (b, dom)
        };
        let (first, dom_first) = pick(true);
        let (last, dom_last) = pick(false);
        (first, last, dom_first, dom_last)
    } else {
        let first_row = track_items.iter().find(|items| !items.is_empty());
        let last_row = track_items.iter().rev().find(|items| !items.is_empty());
        let pick = |row: Option<&Vec<usize>>, last: bool| {
            let row = row?;
            let baseline_item = row.iter().find(|&&index| lane_items[index].item.participates_in_baseline_alignment());
            let index = baseline_item.or(row.first())?;
            let item = &lane_items[*index].item;
            let b = if last { item_last_baseline(item) } else { item_baseline(item) };
            let dom = if last {
                item.dominant_last_baseline.map(|d| item.y_position + d)
            } else {
                item.dominant_baseline.map(|d| item.y_position + d)
            };
            Some((b, dom))
        };
        let (first, dom_first) = pick(first_row, false).map_or((None, None), |(b, d)| (Some(b), d));
        let (last, dom_last) = pick(last_row, true).map_or((None, None), |(b, d)| (Some(b), d));
        (first, last, dom_first, dom_last)
    };

    let areas =
        name_resolver.populate_detailed_line_resolvers(&mut detailed_row_line_names, &mut detailed_column_line_names);
    let detailed_items: Vec<DetailedGridItemsInfo> = lane_items
        .iter_mut()
        .map(|lane_item| {
            resolve_item_track_indexes(core::slice::from_mut(&mut lane_item.item), col_counts, row_counts);
            DetailedGridItemsInfo::from_grid_item(&lane_item.item)
        })
        .collect();
    let (columns, rows) = match gaxis {
        AbsoluteAxis::Horizontal => (g_tracks, s_tracks),
        AbsoluteAxis::Vertical => (s_tracks, g_tracks),
    };
    let mut detailed_rows = DetailedGridTracksInfo::from_grid_tracks_and_track_count(row_counts, rows, detailed_row_line_names);
    let mut detailed_columns =
        DetailedGridTracksInfo::from_grid_tracks_and_track_count(col_counts, columns, detailed_column_line_names);
    detailed_rows.subgrid = own_subgrid.as_ref().is_some_and(|context| context.rows.is_some());
    detailed_columns.subgrid = own_subgrid.as_ref().is_some_and(|context| context.columns.is_some());
    tree.set_detailed_grid_info(
        node,
        DetailedGridInfo { rows: detailed_rows, columns: detailed_columns, items: detailed_items, areas },
    );

    #[cfg(feature = "content_size")]
    let scrollable_overflow_rect = {
        let client_width = (container_border_box.width - border.horizontal_axis_sum() - scrollbar_gutter.x).max(0.0);
        let overflow_rect = if is_scroll_container {
            item_overflow_rect
                .union(Rect {
                    left: if rtl { (client_width - padding.left).min(0.0) } else { 0.0 },
                    right: if rtl { client_width } else { padding.right },
                    top: 0.0,
                    bottom: padding.bottom,
                })
                .union(grid_area_rect)
        } else {
            item_overflow_rect.union(Rect { right: if rtl { client_width } else { 0.0 }, ..Rect::ZERO })
        };
        finalize_scrollable_overflow(
            overflow_rect,
            container_border_box - border.sum_axes() - Size { width: scrollbar_gutter.x, height: scrollbar_gutter.y },
            overflow_reversed,
            is_scroll_container,
        )
    };
    #[cfg(not(feature = "content_size"))]
    let scrollable_overflow_rect = crate::tree::ScrollableOverflow::ZERO;

    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_border_box,
        scrollable_overflow_rect,
        Baselines {
            dominant_first: baselines.2,
            dominant_last: baselines.3,
            ..Baselines::new(baselines.0, baselines.1)
        },
    );
    output.oof_candidates = oof_candidates;
    output.oof_positioning_area =
        Some(OofPositioningArea { size: absolute_position_area, offset: absolute_position_offset });
    output
}

/// A vector of `len` copies of `value`
fn alloc_vec<T: Clone>(len: usize, value: T) -> Vec<T> {
    let mut vec = Vec::with_capacity(len);
    vec.resize(len, value);
    vec
}

/// The outer size in the stacking axis of a grid lanes item whose grid area is `area` in the grid axis, its
/// containing block the container's content box in the stacking axis (`stacking_inner`, if definite) (§4.4.1)
fn measure_stacking_size<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    item: &mut GridItem,
    gaxis: AbsoluteAxis,
    area: f32,
    stacking_inner: Option<f32>,
    unconstrain_gaxis: bool,
) -> f32 {
    let saxis = gaxis.other_axis();
    let constrain_gaxis = !unconstrain_gaxis || item.is_replaced || item.aspect_ratio.is_some();
    let (area_opt, g_available) = if constrain_gaxis {
        (Some(area), AvailableSpace::Definite(area))
    } else {
        (None, AvailableSpace::MaxContent)
    };
    let s_available = stacking_inner.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite);
    let grid_area_size = with_abs(Size::NONE, gaxis, area_opt);
    let known = item.known_dimensions_in(tree, grid_area_size);
    // Margins resolve against the inline size of the containing block
    let inline_basis = if gaxis == AbsoluteAxis::Horizontal { area_opt } else { stacking_inner };
    let margin = item.margin.map(|margin| margin.resolve_or_zero(inline_basis, |val, basis| tree.calc(val, basis)));
    let (grid_margins, stacking_margins) = (margin.grid_axis_sum(gaxis), margin.grid_axis_sum(saxis));
    if let Some(size) = known.get_abs(saxis) {
        let exp = if saxis == AbsoluteAxis::Vertical && item.size.height.is_auto() {
            tree.child_column_expansion(item.node)
        } else {
            0.0
        };
        return size + exp + stacking_margins;
    }
    let parent_size = with_abs(grid_area_size, saxis, stacking_inner);
    let available = with_abs(
        with_abs(Size::MAX_CONTENT, gaxis, g_available.map_definite_value(|size| (size - grid_margins).max(0.0))),
        saxis,
        s_available.map_definite_value(|size| (size - stacking_margins).max(0.0)),
    );
    let available = item.keyword_adjusted_available_space(
        with_abs(grid_area_size, saxis, stacking_inner),
        available,
        tree,
    );
    let size = tree.measure_child_size(item.node, known, parent_size, available, SizingMode::InherentSize, saxis, Line::FALSE);
    size + stacking_margins
}

/// Collects the virtual items of an auto-placed subgrid item and places each non-excluded virtual
/// item at every uncollapsed position in the grid axis (`0..=(track_count - v_span)`).
#[allow(clippy::too_many_arguments)]
fn collect_auto_placed_subgrid_virtual_items<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    item: &mut GridItem,
    span: usize,
    gaxis: AbsoluteAxis,
    stacking_line: Line<OriginZeroLine>,
    track_count: usize,
    min_line: i32,
    g_tracks: &[GridTrack],
    subgrid_parent: &subgrid::SubgridParent<'_, Tree::CustomIdent>,
    out: &mut Vec<GridItem>,
) {
    let axes = with_abs(Size { width: false, height: false }, gaxis, true);
    let maps = subgrid::axis_maps(&tree.get_grid_child_style(item.node));
    let init_lines = Line { start: OriginZeroLine(0), end: OriginZeroLine(span as i16) };
    let init_area = match gaxis {
        AbsoluteAxis::Horizontal => InBothAbsAxis { horizontal: init_lines, vertical: stacking_line },
        AbsoluteAxis::Vertical => InBothAbsAxis { horizontal: stacking_line, vertical: init_lines },
    };
    let mut context = subgrid::child_context(tree, item.node, axes, init_area, subgrid_parent, maps);
    // Auto-placed subgrids don't inherit line names from their parent grid (§3.2)
    if let Some(sub) = context.axis_mut(maps.get(gaxis).own).as_mut() {
        for names in sub.line_names.iter_mut() {
            names.clear();
        }
    }
    tree.set_subgrid_context(item.node, Some(context.clone()));
    subgrid::stretch_subgrid_item(item, axes);
    if track_count == 0 {
        return;
    }
    let mut collected = Vec::new();
    subgrid::collect_virtual_items(
        tree,
        item.node,
        &context,
        init_area,
        axes,
        Rect::ZERO,
        subgrid_parent,
        maps,
        &mut collected,
        Size { width: true, height: true },
    );
    // An auto-placed subgrid's virtual items contribute at every valid position in the
    // grid-lanes container (css-grid-3 §3.4.1, csswg-drafts#10926).
    for vitem in collected {
        if vitem.excluded.get_abs(gaxis) {
            out.push(vitem);
            continue;
        }
        let v_span = match gaxis {
            AbsoluteAxis::Horizontal => vitem.column.span(),
            AbsoluteAxis::Vertical => vitem.row.span(),
        }
        .max(1) as usize;
        for start in 0..=(track_count.saturating_sub(v_span)) {
            if !g_tracks.is_empty() && (start..start + v_span).any(|track| g_tracks[2 * track + 1].is_collapsed) {
                continue;
            }
            let mut copy = vitem.clone();
            let lines = Line {
                start: OriginZeroLine((start as i32 + min_line) as i16),
                end: OriginZeroLine((start as i32 + v_span as i32 + min_line) as i16),
            };
            match gaxis {
                AbsoluteAxis::Horizontal => copy.column = lines,
                AbsoluteAxis::Vertical => copy.row = lines,
            }
            out.push(copy);
        }
    }
}

/// Resolves standalone sizes for virtual subgrid items whose owner only subgrids in `gaxis`.
#[allow(clippy::too_many_arguments)]
fn resolve_subgrid_standalone_sizes<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    gaxis: AbsoluteAxis,
    col_counts: TrackCounts,
    row_counts: TrackCounts,
    s_tracks: &mut GridTrackVec<GridTrack>,
    inner_node_size: Size<Option<f32>>,
    subgrid_parent: &subgrid::SubgridParent<'_, Tree::CustomIdent>,
    mut standalone_buf: Vec<GridItem>,
    sizing_items: &mut [GridItem],
) {
    let owner_count = standalone_buf.len();
    if owner_count == 0 {
        return;
    }
    resolve_item_track_indexes(&mut standalone_buf, col_counts, row_counts);
    standalone_buf.extend(sizing_items.iter().cloned());
    match gaxis {
        AbsoluteAxis::Horizontal => subgrid::resolve_standalone_heights(tree, &mut standalone_buf, owner_count, s_tracks),
        AbsoluteAxis::Vertical => {
            if let Some(s_width) = inner_node_size.width {
                let mut max_w = s_width;
                for item in standalone_buf[..owner_count].iter() {
                    if item.subgrid.height {
                        let min_w = tree.measure_child_size(
                            item.node,
                            Size::NONE,
                            Size::NONE,
                            Size { width: AvailableSpace::MinContent, height: AvailableSpace::MaxContent },
                            SizingMode::InherentSize,
                            AbsoluteAxis::Horizontal,
                            Line::FALSE,
                        );
                        let calc = |val, basis| tree.calc(val, basis);
                        let m = tree
                            .get_grid_child_style(item.node)
                            .margin()
                            .map(|m| m.resolve_or_zero(Some(s_width), calc))
                            .horizontal_axis_sum();
                        max_w = max_w.max(min_w + m);
                    }
                }
                s_tracks[1].base_size = max_w;
                subgrid::resolve_standalone_widths(tree, &mut standalone_buf, owner_count, Some(s_tracks), subgrid_parent);
                s_tracks[1].base_size = 0.0;
            } else {
                subgrid::resolve_standalone_widths(tree, &mut standalone_buf, owner_count, None, subgrid_parent);
            }
        }
    }
    for (dst, src) in sizing_items.iter_mut().zip(standalone_buf.into_iter().skip(owner_count)) {
        dst.standalone_size = src.standalone_size;
    }
}

/// What the hypothetical track sizing of `intrinsic_auto_repetitions` takes from the container
#[derive(Clone, Copy)]
struct IntrinsicSizingInputs {
    inner_min_size: Size<Option<f32>>,
    inner_max_size: Size<Option<f32>>,
    available_grid_space: Size<AvailableSpace>,
    inner_node_size: Size<Option<f32>>,
    alignment: AlignContent,
}

/// §3.1.1: the repetitions of a `repeat(auto-fill|auto-fit, ...)` with intrinsic tracks in the grid axis
/// `gaxis` (and the explicit track count they give), from a hypothetical layout: every item auto-placed, no
/// track collapsed, the listing repeated so that each item can take every position, and each repeated track
/// the largest of its copies. `None` if the template has no such repetition.
fn intrinsic_auto_repetitions<Tree: LayoutGridContainer>(
    tree: &mut Tree,
    node: NodeId,
    gaxis: AbsoluteAxis,
    container_size: Option<f32>,
    max_repetitions_that_fit: bool,
    inputs: IntrinsicSizingInputs,
) -> Option<(u16, u16)> {
    use crate::{GenericGridTemplateComponent, GenericRepetition, RepetitionCount};
    let style = tree.get_grid_container_style(node);
    let template = style.grid_template_tracks(gaxis)?;
    let mut non_repeating: usize = 0;
    let mut insertion: usize = 0;
    let mut repeat_len: usize = 0;
    let mut auto_repeats = 0;
    let mut intrinsic = false;
    for component in template {
        match component {
            GenericGridTemplateComponent::Single(_) => non_repeating += 1,
            GenericGridTemplateComponent::Repeat(repeat) => match repeat.count() {
                RepetitionCount::Count(count) => non_repeating += count as usize * repeat.track_count() as usize,
                RepetitionCount::AutoFit | RepetitionCount::AutoFill => {
                    auto_repeats += 1;
                    insertion = non_repeating;
                    repeat_len = repeat.track_count() as usize;
                    intrinsic = repeat.tracks().any(|track| !track.has_fixed_component());
                }
            },
        }
    }
    if auto_repeats != 1 || !intrinsic || repeat_len == 0 {
        return None;
    }
    let gap = style.gap().get_abs(gaxis);
    let own_gap = style.gap().resolve_or_zero(inputs.inner_node_size, |val, basis| tree.calc(val, basis));
    let direction = style.direction();

    // The items' spans (their placement is ignored)
    let (col_repetitions, row_repetitions) = match gaxis {
        AbsoluteAxis::Horizontal => (1, 0),
        AbsoluteAxis::Vertical => (0, 1),
    };
    let mut names = NamedLineResolver::new(&style, col_repetitions, row_repetitions);
    let explicit_one = (non_repeating + repeat_len).min(super::MAX_GRID_TRACKS as usize) as u16;
    match gaxis {
        AbsoluteAxis::Horizontal => {
            names.set_explicit_column_count(explicit_one);
            names.set_explicit_row_count(1);
        }
        AbsoluteAxis::Vertical => {
            names.set_explicit_column_count(1);
            names.set_explicit_row_count(explicit_one);
        }
    }
    let align_items = style.align_items();
    let justify_items = style.justify_items();
    let mut items: Vec<(GridItem, usize)> = Vec::with_capacity(tree.child_count(node));
    for (index, child_node) in tree.child_ids(node).enumerate() {
        let child_style = tree.get_grid_child_style(child_node);
        if child_style.box_generation_mode() == BoxGenerationMode::None || child_style.position().is_out_of_flow() {
            continue;
        }
        let explicit = match gaxis {
            AbsoluteAxis::Horizontal => Size { width: explicit_one, height: 1 },
            AbsoluteAxis::Vertical => Size { width: 1, height: explicit_one },
        };
        let (placement, child_subgrid) = super::subgrid::child_placement(&*tree, child_node, &child_style, &names, explicit);
        let grid_placement = placement.get(gaxis);
        let span = if grid_placement.is_definite() {
            let lines = grid_placement.resolve_definite_grid_lines();
            (lines.end.0 - lines.start.0).max(1) as usize
        } else {
            grid_placement.indefinite_span().max(1) as usize
        };
        let mut item = GridItem::new_with_style_and_order(child_node, child_style, align_items, justify_items, index as u16);
        item.subgrid = child_subgrid;
        items.push((item, span));
    }
    let largest_span = items.iter().map(|(_, span)| *span).max().unwrap_or(1);
    let repetitions = (2 + (largest_span as i64 - 2) / repeat_len as i64).max(1) as usize;
    let explicit = (non_repeating + repetitions * repeat_len).min(super::MAX_GRID_TRACKS as usize);
    let implicit = largest_span.saturating_sub(explicit);
    let counts = TrackCounts::from_raw(0, explicit as u16, implicit as u16);
    let track_count = counts.len();
    let mut tracks: GridTrackVec<GridTrack> = GridTrackVec::new();
    initialize_grid_tracks(&mut tracks, counts, &style, gaxis, repetitions as u16, |_| true);
    drop(style);
    let mut stacking: GridTrackVec<GridTrack> = GridTrackVec::with_capacity(3);
    stacking.push(GridTrack::gutter(LengthPercentage::ZERO));
    stacking.push(GridTrack::new(MinTrackSizingFunction::AUTO, MaxTrackSizingFunction::AUTO));
    stacking.push(GridTrack::gutter(LengthPercentage::ZERO));

    let saxis = gaxis.other_axis();
    let subgrid_parent = subgrid::SubgridParent {
        names: &names,
        gap: own_gap,
        direction,
        percent_basis: inputs.inner_node_size.width,
    };
    let stacking_line = Line { start: OriginZeroLine(0), end: OriginZeroLine(1) };
    let mut has_subgrid_items = false;
    let mut sizing_items: Vec<GridItem> = Vec::with_capacity(items.len());
    for (item, span) in items.iter_mut() {
        let span = (*span).min(track_count.max(1));
        if item.subgrid.get_abs(gaxis) {
            has_subgrid_items = true;
            let mut virtual_items = Vec::new();
            collect_auto_placed_subgrid_virtual_items(
                tree,
                item,
                span,
                gaxis,
                stacking_line,
                track_count,
                0,
                &[],
                &subgrid_parent,
                &mut virtual_items,
            );
            for mut vitem in virtual_items {
                match gaxis {
                    AbsoluteAxis::Horizontal => vitem.row = stacking_line,
                    AbsoluteAxis::Vertical => vitem.column = stacking_line,
                }
                sizing_items.push(vitem);
            }
            continue;
        }
        for start in 0..=(track_count.saturating_sub(span)) {
            let mut copy = item.clone();
            let lines = Line { start: OriginZeroLine(start as i16), end: OriginZeroLine((start + span) as i16) };
            match gaxis {
                AbsoluteAxis::Horizontal => {
                    copy.column = lines;
                    copy.row = stacking_line;
                }
                AbsoluteAxis::Vertical => {
                    copy.row = lines;
                    copy.column = stacking_line;
                }
            }
            sizing_items.push(copy);
        }
    }
    let s_counts = TrackCounts::from_raw(0, 1, 0);
    let (col_counts, row_counts) = match gaxis {
        AbsoluteAxis::Horizontal => (counts, s_counts),
        AbsoluteAxis::Vertical => (s_counts, counts),
    };
    resolve_item_track_indexes(&mut sizing_items, col_counts, row_counts);
    {
        let (columns, rows) = match gaxis {
            AbsoluteAxis::Horizontal => (&tracks, &stacking),
            AbsoluteAxis::Vertical => (&stacking, &tracks),
        };
        determine_if_item_crosses_flexible_or_intrinsic_tracks(&mut sizing_items, columns, rows, None);
    }
    if has_subgrid_items {
        let mut standalone_buf: Vec<GridItem> = Vec::new();
        for (item, span) in items.iter() {
            if item.subgrid.get_abs(gaxis) && !item.subgrid.get_abs(saxis) {
                let mut owner = item.clone();
                owner.excluded = with_abs(Size { width: false, height: false }, gaxis, true);
                let g_lines = Line { start: OriginZeroLine(0), end: OriginZeroLine((*span).min(track_count.max(1)) as i16) };
                match gaxis {
                    AbsoluteAxis::Horizontal => {
                        owner.column = g_lines;
                        owner.row = stacking_line;
                    }
                    AbsoluteAxis::Vertical => {
                        owner.row = g_lines;
                        owner.column = stacking_line;
                    }
                }
                standalone_buf.push(owner);
            }
        }
        resolve_subgrid_standalone_sizes(
            tree,
            gaxis,
            col_counts,
            row_counts,
            &mut stacking,
            inputs.inner_node_size,
            &subgrid_parent,
            standalone_buf,
            &mut sizing_items,
        );
    }
    let g_abstract = abstract_axis(gaxis);
    let hypothetical_available = with_abs(inputs.available_grid_space, gaxis, AvailableSpace::MaxContent);
    track_sizing_algorithm(
        tree,
        g_abstract,
        inputs.inner_min_size.get(g_abstract),
        inputs.inner_max_size.get(g_abstract),
        AlignContent::START,
        AlignContent::START,
        hypothetical_available,
        inputs.inner_node_size,
        &mut tracks,
        &mut stacking,
        &mut sizing_items,
        |_track: &GridTrack, parent_size: Option<f32>, _tree: &Tree| parent_size,
        None,
        None,
        None,
        None,
        None,
    );
    let size_of = |track: usize| tracks.get(2 * track + 1).map_or(0.0, |track| track.base_size);
    let repeated: Vec<f32> = (0..repeat_len)
        .map(|index| (0..repetitions).map(|copy| size_of(insertion + copy * repeat_len + index)).fold(0.0, f32::max))
        .collect();
    let non_repeating_sum: f32 = (0..insertion).chain(insertion + repetitions * repeat_len..explicit).map(size_of).sum();

    let one = |count: usize| ((count).min(super::MAX_GRID_TRACKS as usize)) as u16;
    let Some(available) = container_size else {
        return Some((1, one(non_repeating + repeat_len)));
    };
    let gap = gap.resolve_or_zero(Some(available), |val, basis| tree.calc(val, basis));
    let repeated_sum: f32 = repeated.iter().sum();
    let per_repetition: f32 = if repeated_sum <= 0.0 && gap <= 0.0 {
        repeat_len as f32
    } else {
        repeated_sum + repeat_len as f32 * gap
    };
    let first = if non_repeating_sum <= 0.0 && repeated_sum <= 0.0 && gap <= 0.0 {
        (non_repeating + repeat_len) as f32
    } else {
        non_repeating_sum + repeated_sum + (non_repeating + repeat_len).saturating_sub(1) as f32 * gap
    };
    let count = if first > available {
        1
    } else {
        let fit = (available - first) / per_repetition;
        let extra = if max_repetitions_that_fit { crate::util::sys::floor(fit) } else { crate::util::sys::ceil(fit) };
        1 + extra.max(0.0) as usize
    };
    let max_count = ((super::MAX_GRID_TRACKS as usize).saturating_sub(non_repeating) / repeat_len).max(1);
    let count = count.clamp(1, max_count);
    Some((count as u16, one(non_repeating + count * repeat_len)))
}
