//! Enable the dom to lay itself out using taffy
//!
//! In servo, style and layout happen together during traversal
//! However, in Blitz, we do a style pass then a layout pass.
//! This is slower, yes, but happens fast enough that it's not a huge issue.

use crate::node::{ComputedStyleRef, ImageData, NodeData, NodeFlags, SpecialElementData};
use crate::{document::BaseDocument, dom_node_id, node::Node, taffy_node_id};
use markup5ever::local_name;
use std::cell::Ref;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use style::Atom;
use style::values::computed::CSSPixelLength;
use style::values::computed::length_percentage::CalcLengthPercentage;
use stylo_taffy::CopyStyleGetters;
use stylo_taffy::TaffyStyloStyle;
use taffy::{
    AxisStaticEdge, AxisStaticPosition, BlockContext, CoreStyle as _, DetailedLayoutInfo,
    FlexDirection, LayoutContainingBlock, LayoutPartialTree, MaybeMath as _, NodeId, OofCandidate,
    ResolveOrZero, RoundTree, RunMode, TraversePartialTree, TraverseTree, compute_block_layout,
    compute_cached_layout, compute_flexbox_layout, compute_grid_layout, compute_leaf_layout,
    compute_oof_layout, prelude::*,
};

mod anchor;
pub(crate) mod anchor_index;
pub(crate) mod combined_text;
pub mod custom_layout;
pub(crate) mod construct;
pub(crate) mod counters;
mod quotes_table;
pub(crate) mod damage;
pub(crate) mod first_letter;
pub(crate) mod first_line;
pub(crate) mod hyphenate;
pub(crate) mod inline;
pub(crate) mod line_clamp;
pub(crate) mod list;
pub(crate) mod math;
pub mod multicol;
pub(crate) mod paint_tree;
pub(crate) mod replaced;
pub(crate) mod scroll_markers;
pub(crate) mod shape_outside;
pub mod table;
pub(crate) mod table_fixup;
pub(crate) mod text_box;
pub(crate) mod text_transform;
#[cfg(feature = "writing-mode")]
pub(crate) mod writing_mode;

use self::replaced::{
    IntrinsicSizes, ReplacedContext, compute_replaced_layout, is_image_input, is_replaced,
};
use self::table::TableTreeWrapper;

/// The default object size for replaced elements
/// (https://drafts.csswg.org/css-images/#default-object-size).
const DEFAULT_OBJECT_SIZE: taffy::Size<f32> = taffy::Size {
    width: 300.0,
    height: 150.0,
};

thread_local! {
    /// pyro: how many times `square_input_font` shaped its two probe glyphs on this thread (a miss of
    /// the document's record, `BaseDocument::square_fonts`).
    static SQUARE_FONT_SHAPINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// pyro: the probes `square_input_font` shaped on this thread so far; a font it knows is looked up,
/// not shaped again (a counter for tests: it counts work, not time).
pub fn square_font_shapings() -> u64 {
    SQUARE_FONT_SHAPINGS.with(std::cell::Cell::get)
}

/// The intrinsic dimensions and default object size for a replaced element
/// whose intrinsic dimensions are determined by its tag: an image (`<img>`,
/// or an `<input type=image>` image button) with no loaded resource has no
/// intrinsic dimensions and a zero default object size; a canvas has an
/// intrinsic size and aspect ratio given by its width/height attributes
/// (defaulting to 300x150); other replaced elements (video, iframe, embed)
/// have no intrinsic dimensions and the 300x150 default object size.
/// Natural size of a `content: cross-fade(...)` image (CSS Images 4 § 2.6).
fn cross_fade_natural_size(
    image: &style::values::computed::Image,
    images: &[Option<crate::node::ImageResourceData>],
    style: Option<&style::properties::ComputedValues>,
) -> Option<(f32, f32)> {
    use style::values::generics::Optional;
    use style::values::generics::image::{GenericCrossFadeImage, GenericImage};
    let GenericImage::CrossFade(cross_fade) = crate::util::unfiltered_image(image) else {
        return None;
    };
    let elements = &cross_fade.elements;
    let given: Vec<Option<f32>> = elements
        .iter()
        .map(|el| match &el.percent {
            Optional::Some(p) => Some(p.0.clamp(0.0, 1.0)),
            Optional::None => None,
        })
        .collect();
    let sum: f32 = given.iter().flatten().sum();
    let left_out = given.iter().filter(|w| w.is_none()).count();
    let share = if left_out > 0 { (1.0 - sum).max(0.0) / left_out as f32 } else { 0.0 };
    let weights: Vec<f32> = given.iter().map(|w| w.unwrap_or(share)).collect();
    let resolution = crate::util::image_resolution(image);
    let mut natural = (0.0f32, 0.0f32, 0.0f32);
    for (el, weight) in elements.iter().zip(&weights) {
        let GenericCrossFadeImage::Image(img) = &el.image else { continue };
        let data = match crate::util::unfiltered_image(img) {
            GenericImage::Url(style::values::computed::url::ComputedUrl::Valid(url, modifiers)) => {
                images.iter().flatten().find(|d| {
                    *d.url == **url && crate::net::asks_same_request(&d.options, modifiers.as_deref())
                })
            }
            _ => None,
        };
        let size = data.and_then(|d| match &d.image {
            crate::node::ImageData::Raster(raster) => {
                let unoriented = style.is_some_and(crate::util::image_unoriented) && raster.orientation != 1;
                let (w, h) = raster.shown_size(unoriented);
                let (dx, dy) = raster.shown_density(unoriented);
                Some((w as f32 / (resolution * dx), h as f32 / (resolution * dy)))
            }
            #[cfg(feature = "svg")]
            crate::node::ImageData::Svg(svg) => svg.intrinsic_width().zip(svg.intrinsic_height()),
            #[allow(unreachable_patterns)]
            _ => None,
        });
        if let Some((w, h)) = size.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            natural = (natural.0 + w * weight, natural.1 + h * weight, natural.2 + weight);
        }
    }
    (natural.2 > 0.0).then(|| (natural.0 / natural.2, natural.1 / natural.2))
}

fn tag_intrinsic_sizes(
    element: &crate::node::ElementData,
    attr_size: taffy::Size<Option<f32>>,
) -> (IntrinsicSizes, taffy::Size<f32>) {
    let tag_name = &element.name.local;
    if *tag_name == local_name!("audio") {
        let size = if element.attr(local_name!("controls")).is_some() {
            taffy::Size { width: 300.0, height: 54.0 }
        } else {
            taffy::Size::ZERO
        };
        return (IntrinsicSizes { width: Some(size.width), height: Some(size.height), ratio: None }, size);
    }
    if *tag_name == local_name!("img")
        || *tag_name == local_name!("svg")
        || is_image_input(element)
    {
        return (IntrinsicSizes::default(), taffy::Size::ZERO);
    }
    if *tag_name == local_name!("canvas") {
        let width = attr_size.width.unwrap_or(300.0);
        let height = attr_size.height.unwrap_or(150.0);
        return (
            IntrinsicSizes {
                width: Some(width),
                height: Some(height),
                ratio: Some(width / height),
            },
            DEFAULT_OBJECT_SIZE,
        );
    }
    (IntrinsicSizes::default(), DEFAULT_OBJECT_SIZE)
}

/// pyro: HTML's rules for parsing non-negative integers: leading ASCII white space, an
/// optional sign, then the digits up to the first other character; out of the reflected range
/// (over 2^31 - 1) is an error too (pyro-webapi `canvas_dimension`: the same rule).
fn parse_non_negative_integer(value: &str) -> Option<u32> {
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let end = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len());
    let digits = &value[..end];
    if digits.is_empty() {
        return None;
    }
    // (`-0` is 0; any other negative number is an error.)
    if negative {
        return digits.bytes().all(|d| d == b'0').then_some(0);
    }
    // A value over 2^31 - 1 is out of the reflected `unsigned long`'s range: the default applies,
    // as to `canvas.width` and the bitmap.
    digits.parse::<u32>().ok().filter(|&v| v <= i32::MAX as u32)
}

/// pyro: whether any sizing property (`width`/`height`/`min-*`/`max-*`) is `calc-size()`.
#[inline]
fn has_calc_size(styles: &style::properties::ComputedValues) -> bool {
    use style::values::computed::{MaxSize, Size};
    let is_calc_size = |size: &Size| {
        matches!(
            size.prepared_size(),
            Size::CalcSizeAuto(_) | Size::CalcSizeFitContent(_) | Size::CalcSizeMinContent(_) | Size::CalcSizeMaxContent(_)
            | Size::CalcSizeStretch(_) | Size::CalcSizePercentage(_) | Size::CalcSizeAny(_)
        )
    };
    let is_max_calc_size = |size: &MaxSize| matches!(size, MaxSize::Calculation(inner) if is_calc_size(inner));
    let position = styles.get_position();
    is_calc_size(&position.width)
        || is_calc_size(&position.height)
        || is_calc_size(&position.min_width)
        || is_calc_size(&position.min_height)
        || is_max_calc_size(&position.max_width)
        || is_max_calc_size(&position.max_height)
}

pub(crate) fn resolve_calc_value(calc_ptr: *const (), parent_size: f32) -> f32 {
    let calc = unsafe { &*(calc_ptr as *const CalcLengthPercentage) };
    let result = calc.resolve(CSSPixelLength::new(parent_size));
    result.px()
}

/// Per-pass layout state: wraps the document for the duration of a layout pass and carries
/// the Taffy tree trait implementations. Derefs to [`BaseDocument`].
pub(crate) struct LayoutPassState<'doc> {
    doc: &'doc mut BaseDocument,
    /// True while resolving top-layer OOFs that escaped `<foreignObject>` against the root ICB.
    pub(crate) resolving_top_layer_icb: bool,
    /// The writing mode of the box whose layout algorithm is currently running (see
    /// `layout::writing_mode`). Child styles read during that algorithm are expressed in its axes.
    #[cfg(feature = "writing-mode")]
    pub(crate) layout_wm: stylo_taffy::WritingMode,
    /// The root element and the writing mode its algorithm runs in (see `BaseDocument::root_layout_wm`).
    #[cfg(feature = "writing-mode")]
    root_id: Option<crate::NodeId>,
    #[cfg(feature = "writing-mode")]
    root_wm: stylo_taffy::WritingMode,
    /// Whether the node whose layout algorithm is running aligns its children's `align-self` in its
    /// inline axis (a column flex container).
    #[cfg(feature = "writing-mode")]
    pub(crate) current_align_axis_is_inline: bool,
    /// The box currently being laid out in an orthogonal flow and its containing block's inline
    /// size, against which its percentage padding resolves (see `layout::writing_mode`).
    #[cfg(feature = "writing-mode")]
    pub(crate) orthogonal_percent_basis: Option<(crate::NodeId, f32)>,
    /// pyro: the floats the running inline layout placed, with the top of each margin box
    /// (content-box relative, CSS px): `text-box-trim` moves them with its lines.
    pub(crate) inline_placed_floats: Vec<(crate::NodeId, f32)>,
    /// pyro: the block stretch target an embellished operator is measured again with (`layout::math::operator`).
    pub(crate) math_stretch: Option<math::operator::StretchTarget>,
    /// pyro: `LayoutConstraints.data` opaque IDs passed from parent `layout()` to child `layout()`.
    pub(crate) custom_layout_child_data: style::FxHashMap<crate::NodeId, u64>,
    /// This rounding pass's nodes reached and subtrees skipped (see `layout::writing_mode`).
    #[cfg(feature = "writing-mode")]
    pub(crate) round_counts: (u64, u64),
    /// pyro: the multi-column container whose strip is being laid out and its content box width,
    /// while it has column spanners (`layout::multicol`).
    pub(crate) column_spanners: Option<(crate::NodeId, f32)>,
    /// pyro: the sizes `calc_size_inputs` measured for boxes this pass (box, axis 0 width or 1
    /// height, size): a parent that hands one back as a known size hands back the result.
    calc_size_results: Vec<(NodeId, u8, f32, Option<f32>)>,
    try_styles: std::collections::HashMap<NodeId, style::servo_arc::Arc<style::properties::ComputedValues>>,
    /// pyro: `<fieldset>` whose flex/grid anonymous content box ignores outer `min-height`/`max-height`.
    fieldset_unconstrained: Option<NodeId>,
    /// pyro: the scrollable overflow rect of the scroll container whose out-of-flow boxes are being placed.
    oof_scrollable: Option<(NodeId, taffy::Rect<f32>)>,
    try_options: std::cell::RefCell<std::collections::HashMap<(Option<crate::NodeId>, usize), ([usize; 5], usize)>>,
    /// pyro: the multi-column container whose strip is being laid out and the border-box height
    /// its content's percentage heights resolve against (its column height, `layout::multicol`).
    pub(crate) multicol_percent_height: Option<(crate::NodeId, f32)>,
    /// pyro: multi-column containers nested in another's columns and the outer column height and
    /// their offset down their outer column (`layout::multicol`).
    pub(crate) nested_fragmentation: std::collections::HashMap<crate::NodeId, (f32, f32, usize, f32)>,
    /// pyro: column spanners pushed below the content that overflows the boxes before them, and
    /// the least top of each in its parent (`layout::multicol`, `block_child_min_top`).
    pub(crate) spanner_floors: std::collections::HashMap<crate::NodeId, f32>,
    spanner_border_heights: std::collections::HashMap<NodeId, (f32, f32)>,
    column_space_used: std::collections::HashMap<crate::NodeId, f32>,
    column_expansion: std::collections::HashMap<crate::NodeId, f32>,
    column_flex_expansion: std::collections::HashMap<crate::NodeId, f32>,
    parallel_monolithic_trims: std::collections::HashMap<crate::NodeId, f32>,
    pub(crate) parallel_bfc_inline_rects: std::collections::HashMap<crate::NodeId, Vec<(f32, f32, f32, f32)>>,
    pub(crate) line_shifts: std::collections::HashMap<crate::NodeId, Vec<f32>>,
    flex_line_lengths: std::collections::HashMap<crate::NodeId, Vec<usize>>,
    /// pyro: how many multi-column strips are being laid out (`block_container_is_fragmented`).
    pub(crate) multicol_strip_depth: u32,
    /// pyro: `(dom_id, content_top, fragmentainer_height)` of the active multicol strip when
    /// `fragmentainer` is definite (`block_container_fragmentainer`).
    pub(crate) active_multicol_fragmentainer: Option<(crate::NodeId, f32, f32)>,
    /// pyro: pending parent-BFC float exclusions in child border-box coordinates for a
    /// fragmentable BFC child (`set_parallel_exclusions` / `take_parallel_exclusions`).
    pub(crate) active_parallel_owner: Option<NodeId>,
    pub(crate) active_parallel_exclusions: Vec<(f32, f32, f32, f32, bool)>,
    /// pyro: `(first_col_end_rel, col_height)` of the active parallel exclusions.
    pub(crate) active_parallel_fragmentainer: Option<(f32, f32)>,
    /// pyro: see `multicol::COLUMN_FRAGMENT_BUDGET`.
    pub(crate) column_fragment_budget: usize,
    /// pyro: see `multicol::MEASURE_FRAGMENT_BUDGET`.
    pub(crate) column_measure_budget: usize,
    /// pyro: see `multicol::NESTED_PASS_BUDGET`.
    pub(crate) nested_pass_budget: usize,
    /// pyro: a table cell being laid out and the border-box height its children's percentage
    /// heights resolve against: its own length `height` (`table::TableTreeWrapper::definite_height`).
    pub(crate) cell_percent_height: Option<(crate::NodeId, f32)>,
    /// pyro: a table cell being laid out in a table of non-`auto` `height` (Blink's restricted block
    /// size table): its percentage-height scroll containers count as 0 when their percentage does not
    /// resolve (`block_container_restricts_percent_scrollers`).
    pub(crate) restricted_cell: Option<crate::NodeId>,
    /// pyro: the inline roots this pass marked `FINAL_LAYOUT_STALE` (`mark_final_layout_stale`).
    pub(crate) stale_lines: Vec<crate::NodeId>,
}

impl<'doc> LayoutPassState<'doc> {
    /// pyro: whether `node_id`'s writing mode differs from that of the algorithm laying it out
    /// (its `writing-mode` value, which `text-orientation` does not change; css-writing-modes-3 §3.2).
    fn establishes_writing_mode_root(&self, node_id: NodeId) -> bool {
        #[cfg(feature = "writing-mode")]
        {
            use stylo_taffy::WritingMode as Wm;
            let axes = Wm::VERTICAL | Wm::VERTICAL_LR | Wm::LINE_INVERTED | Wm::VERTICAL_SIDEWAYS;
            let own = self.layout_wm_of(dom_node_id(node_id));
            (own & axes) != (self.layout_wm & axes)
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = node_id;
            false
        }
    }

    /// The containing block's inline size when `dom_id` is the box currently laid out in an orthogonal
    /// flow: its percentage padding resolves against it (see `layout::writing_mode`).
    #[inline]
    fn orthogonal_percent_basis_of(&self, dom_id: crate::NodeId) -> Option<f32> {
        #[cfg(feature = "writing-mode")]
        {
            self.orthogonal_percent_basis
                .filter(|(node, _)| *node == dom_id)
                .map(|(_, basis)| basis)
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = dom_id;
            None
        }
    }

    pub(crate) fn new(doc: &'doc mut BaseDocument) -> Self {
        #[cfg(feature = "writing-mode")]
        let root_id = doc.try_root_element().map(|root| root.id);
        Self {
            #[cfg(feature = "writing-mode")]
            root_wm: root_id.map_or(stylo_taffy::WritingMode::empty(), |id| {
                doc.root_layout_wm(id)
            }),
            doc,
            resolving_top_layer_icb: false,
            #[cfg(feature = "writing-mode")]
            root_id,
            #[cfg(feature = "writing-mode")]
            layout_wm: stylo_taffy::WritingMode::empty(),
            #[cfg(feature = "writing-mode")]
            current_align_axis_is_inline: false,
            #[cfg(feature = "writing-mode")]
            orthogonal_percent_basis: None,
            inline_placed_floats: Vec::new(),
            math_stretch: None,
            custom_layout_child_data: Default::default(),
            #[cfg(feature = "writing-mode")]
            round_counts: (0, 0),
            column_spanners: None,
            calc_size_results: Vec::new(),
            try_styles: Default::default(),
            fieldset_unconstrained: None,
            oof_scrollable: None,
            try_options: Default::default(),
            multicol_percent_height: None,
            nested_fragmentation: std::collections::HashMap::new(),
            spanner_floors: std::collections::HashMap::new(),
            spanner_border_heights: std::collections::HashMap::new(),
            column_space_used: std::collections::HashMap::new(),
            column_expansion: std::collections::HashMap::new(),
            column_flex_expansion: std::collections::HashMap::new(),
            parallel_monolithic_trims: std::collections::HashMap::new(),
            parallel_bfc_inline_rects: std::collections::HashMap::new(),
            line_shifts: std::collections::HashMap::new(),
            flex_line_lengths: std::collections::HashMap::new(),
            multicol_strip_depth: 0,
            active_multicol_fragmentainer: None,
            active_parallel_owner: None,
            active_parallel_exclusions: Vec::new(),
            active_parallel_fragmentainer: None,
            column_fragment_budget: multicol::COLUMN_FRAGMENT_BUDGET,
            column_measure_budget: multicol::MEASURE_FRAGMENT_BUDGET,
            nested_pass_budget: multicol::NESTED_PASS_BUDGET,
            cell_percent_height: None,
            restricted_cell: None,
            stale_lines: Vec::new(),
        }
    }
}

impl Deref for LayoutPassState<'_> {
    type Target = BaseDocument;
    fn deref(&self) -> &BaseDocument {
        self.doc
    }
}

impl DerefMut for LayoutPassState<'_> {
    fn deref_mut(&mut self) -> &mut BaseDocument {
        self.doc
    }
}

impl LayoutPassState<'_> {
    fn node_from_id(&self, node_id: taffy::prelude::NodeId) -> &Node {
        &self.nodes[dom_node_id(node_id)]
    }
    fn node_from_id_mut(&mut self, node_id: taffy::prelude::NodeId) -> &mut Node {
        &mut self.nodes[dom_node_id(node_id)]
    }
}

impl LayoutPassState<'_> {
    /// Run the node's layout algorithm, then lay out the out-of-flow (absolute/fixed)
    /// boxes for which it is the containing block. Must be called inside the layout
    /// cache wrapper so that cache hits do not re-run the out-of-flow pass.
    fn compute_child_layout_internal(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        // pyro: every algorithm lays out its children through here (Taffy's
        // `compute_child_layout` and Blitz's block contexts alike), once per tree level, so a tree
        // of any depth lays out on a stack grown on demand instead of overflowing the thread's.
        // While it runs the box is `IN_LAYOUT` (see `mark_final_layout_stale`).
        let id = dom_node_id(node_id);
        let was_in_layout = self.nodes[id].flags.contains(NodeFlags::IN_LAYOUT);
        self.nodes[id].flags.insert(NodeFlags::IN_LAYOUT);
        let output = crate::util::ensure_stack(|| {
            #[cfg(feature = "writing-mode")]
            {
                self.compute_child_layout_in_own_wm(node_id, inputs, block_ctx)
            }
            #[cfg(not(feature = "writing-mode"))]
            {
                self.compute_child_layout_in_current_wm(node_id, inputs, block_ctx)
            }
        });
        self.nodes[id].flags.set(NodeFlags::IN_LAYOUT, was_in_layout);
        output
    }

    /// Lay out `node_id` in the writing mode of the currently running algorithm (its parent's)
    pub(crate) fn compute_child_layout_in_current_wm(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        // pyro: this runs once per tree level of a recursive layout; what is not part
        // of the recursion stays out of its frame (see `dispatch_child_layout`).
        let mut inputs = self.adjusted_child_inputs(node_id, inputs);
        // pyro: size containment (`Self::size_contained_size`) and inline-size containment
        // (`Self::inline_size_contained_width`)
        let (contain, calc_size) = match self.nodes[dom_node_id(node_id)].primary_styles() {
            Some(styles) => (Some(node_size_containment(&self.nodes[dom_node_id(node_id)], &styles)), has_calc_size(&styles)),
            None => (None, false),
        };
        // pyro: the scope of an element-scoped view transition keeps its size during the update
        // callback (`Self::view_transition_size`), whatever its contents.
        if let Some(size) = self.view_transition_size(node_id) {
            if inputs.run_mode != RunMode::PerformLayout {
                return taffy::tree::LayoutOutput::from_outer_size(size);
            }
            inputs.known_dimensions = size.map(Some);
        } else if contain.is_some_and(|contain| contain.contains(style::values::computed::Contain::BLOCK_SIZE)) {
            if let Some(size) = self.size_contained_size(node_id, inputs) {
                if inputs.run_mode != RunMode::PerformLayout {
                    return taffy::tree::LayoutOutput::from_outer_size(size);
                }
                inputs.known_dimensions = size.map(Some);
            }
        } else if inputs.known_dimensions.width.is_none()
            && contain.is_some_and(|contain| contain.contains(style::values::computed::Contain::INLINE_SIZE))
            && let Some(width) = self.inline_size_contained_width(node_id, inputs)
        {
            if inputs.run_mode == RunMode::ComputeSize && inputs.axis == taffy::RequestedAxis::Horizontal {
                return taffy::tree::LayoutOutput::from_outer_size(taffy::Size { width, height: 0.0 });
            }
            inputs.known_dimensions.width = Some(width);
        }
        // pyro: `width`/`height: calc-size(<basis>, <calculation>)` (`Self::calc_size_inputs`)
        if calc_size {
            inputs = self.calc_size_inputs(node_id, inputs);
        }
        // pyro: a box that clamps its lines ends at the clamp line, which its laid-out
        // content names (`layout::line_clamp`): a measuring run lays it out too, and what
        // that leaves on its content is not the layout a cached final run stands for.
        let line_clamp = self.line_clamp_of(dom_node_id(node_id));
        let mut block_ctx = block_ctx;
        let mut output = match line_clamp {
            Some(_) if inputs.run_mode == RunMode::ComputeSize => {
                let performed = taffy::tree::LayoutInput { run_mode: RunMode::PerformLayout, ..inputs };
                let output = self.dispatch_child_layout(node_id, performed, block_ctx.as_deref_mut());
                self.nodes[dom_node_id(node_id)].clear_layout_cache();
                output
            }
            _ => self.dispatch_child_layout(node_id, inputs, block_ctx.as_deref_mut()),
        };
        // pyro: a box of a known height with column spanners in it is that much taller in its
        // multi-column container's strip: the spanners are rows of their own, which take none of
        // its height (`layout::multicol`, Chromium; WPT css-multicol
        // `multicol-span-all-children-height-004a`).
        if line_clamp.is_none()
            && let Some((flow_height, border_height)) = self.spanner_extent_in(dom_node_id(node_id), inputs.known_dimensions.height)
        {
            let mut taller = inputs;
            taller.known_dimensions.height = Some(flow_height);
            output = self.dispatch_child_layout(node_id, taller, block_ctx.as_deref_mut());
            if inputs.run_mode == RunMode::PerformLayout {
                if flow_height > border_height {
                    self.spanner_border_heights.insert(node_id, (flow_height, border_height));
                } else {
                    self.spanner_border_heights.remove(&node_id);
                }
            }
        }
        if self.multicol_strip_depth > 0 && let Some(used) = self.column_space_used.get(&dom_node_id(node_id)) {
            output.size.height = (output.size.height - used).max(0.0);
        }
        if self.multicol_strip_depth > 0
            && let Some(&exp) = self.column_expansion.get(&dom_node_id(node_id))
        {
            if inputs.known_dimensions.height.is_none() {
                output.size.height += exp;
            } else if self.nodes[dom_node_id(node_id)]
                .primary_styles()
                .is_some_and(|s| s.get_position().height.is_auto())
            {
                let target = output.size.height + exp;
                output.size.height = output.size.height.max(output.scrollable_overflow_rect.bottom().min(target));
            }
        }
        match line_clamp {
            Some(max_lines) => self.clamp_lines(dom_node_id(node_id), max_lines, inputs, &mut output),
            None if self.nodes[dom_node_id(node_id)].flags.contains(NodeFlags::CLAMPS_LINES) => {
                self.unclamp_lines(dom_node_id(node_id))
            }
            None => {}
        }
        if inputs.run_mode == RunMode::PerformLayout {
            // pyro: a table cell aligned on its row's baseline has its content lower in its box.
            if self.nodes[dom_node_id(node_id)].flags.contains(crate::node::NodeFlags::HAS_TABLE_BASELINE_OFFSET) {
                table::shift_cell_content(self, dom_node_id(node_id), &mut output);
            }
            self.lay_out_out_of_flow_boxes(node_id, &mut output);
        }
        output
    }

    /// pyro: the inputs of a box whose `width` or `height` is `calc-size(<basis>, <calculation>)`
    /// (CSS Values 5 §6.1). Taffy lays the box out as its basis (`stylo_taffy::convert::dimension`);
    /// the size that gives (the size its parent resolved it to, else the box's own size measured
    /// with the basis) goes through the calculation, as the `box-sizing` box, and the result,
    /// between `min-*` and `max-*`, becomes a known size. In a horizontal writing mode only.
    #[inline(never)]
    fn calc_size_inputs(&mut self, node_id: NodeId, mut inputs: taffy::tree::LayoutInput) -> taffy::tree::LayoutInput {
        use style::values::computed::{LengthPercentage, Size as StyloSize};
        use taffy::{MaybeMath as _, MaybeResolve as _, ResolveOrZero as _};
        let node = &self.nodes[dom_node_id(node_id)];
        let Some(styles) = node.primary_styles() else { return inputs };
        if !styles.writing_mode.is_horizontal() {
            return inputs;
        }
        let calculation = |size: &StyloSize| -> Option<LengthPercentage> {
            match size.prepared_size() {
                StyloSize::CalcSizeAuto(lp)
                | StyloSize::CalcSizeStretch(lp)
                | StyloSize::CalcSizeFitContent(lp)
                | StyloSize::CalcSizeMinContent(lp)
                | StyloSize::CalcSizeMaxContent(lp) => Some(lp.0.clone()),
                _ => None,
            }
        };
        // An `auto` or `fit-content` basis shrinks to fit when its parent measures it.
        let width_is_fit_content = matches!(styles.get_position().width.prepared_size(), StyloSize::CalcSizeFitContent(_));
        let shrinks = matches!(styles.get_position().width.prepared_size(), StyloSize::CalcSizeAuto(_) | StyloSize::CalcSizeFitContent(_));
        let position = styles.get_position();
        let numeric_basis = |size: &StyloSize, parent: Option<f32>| match size.prepared_size() {
            StyloSize::CalcSizePercentage(_) | StyloSize::CalcSizeAny(_) => Some(parent),
            _ => None,
        };
        let numeric_width = numeric_basis(&position.width, inputs.parent_size.width);
        let numeric_height = numeric_basis(&position.height, inputs.parent_size.height);
        let any_height = match position.height.prepared_size() {
            StyloSize::CalcSizeAny(lp) if inputs.parent_size.height.is_none() => Some(lp.0.clone()),
            _ => None,
        };
        // Taffy's block and flexbox algorithms handle `min-*`/`max-*` `calc-size()` for normal
        // in-flow block/flex children; handle them here for out-of-flow and inline-level boxes.
        let handle_minmax_here = styles.get_box().get_position().is_absolutely_positioned()
            || styles.clone_display().outside() == style::values::specified::box_::DisplayOutside::Inline;
        let min_width_calc = handle_minmax_here
            .then(|| calculation(&position.min_width).map(|lp| (lp, matches!(position.min_width.prepared_size(), StyloSize::CalcSizeMinContent(_)), matches!(position.min_width.prepared_size(), StyloSize::CalcSizeMaxContent(_)), matches!(position.min_width.prepared_size(), StyloSize::CalcSizeAuto(_)))))
            .flatten();
        let min_height_calc = handle_minmax_here
            .then(|| calculation(&position.min_height).map(|lp| (lp, matches!(position.min_height.prepared_size(), StyloSize::CalcSizeMinContent(_)), matches!(position.min_height.prepared_size(), StyloSize::CalcSizeMaxContent(_)), matches!(position.min_height.prepared_size(), StyloSize::CalcSizeAuto(_)))))
            .flatten();
        let max_width_calc = handle_minmax_here
            .then(|| match &position.max_width {
                style::values::computed::MaxSize::Calculation(inner) => calculation(inner).map(|lp| (lp, matches!(inner.prepared_size(), StyloSize::CalcSizeMinContent(_)), matches!(inner.prepared_size(), StyloSize::CalcSizeMaxContent(_)), false)),
                _ => None,
            })
            .flatten();
        let max_height_calc = handle_minmax_here
            .then(|| match &position.max_height {
                style::values::computed::MaxSize::Calculation(inner) => calculation(inner).map(|lp| (lp, matches!(inner.prepared_size(), StyloSize::CalcSizeMinContent(_)), matches!(inner.prepared_size(), StyloSize::CalcSizeMaxContent(_)), false)),
                _ => None,
            })
            .flatten();
        let has_minmax_calc = min_width_calc.is_some() || min_height_calc.is_some() || max_width_calc.is_some() || max_height_calc.is_some();
        let mut functions = taffy::Size { width: calculation(&position.width), height: calculation(&position.height) };
        let mut measuring_flex_width = false;
        if inputs.sizing_mode == taffy::SizingMode::ContentSize
            && !styles.get_box().get_position().is_absolutely_positioned()
            && let Some(parent) = node.layout_parent.get().and_then(|parent| self.nodes[parent].primary_styles())
            && parent.clone_display().inside() == style::values::specified::box_::DisplayInside::Flex
        {
            let column = matches!(parent.get_position().flex_direction,
                style::computed_values::flex_direction::T::Column | style::computed_values::flex_direction::T::ColumnReverse);
            if column == parent.writing_mode.is_horizontal() {
                if inputs.known_dimensions.height.is_some() { functions.height = None; }
            } else if inputs.known_dimensions.width.is_some() {
                functions.width = None;
            } else {
                measuring_flex_width = true;
            }
        }
        if functions.width.is_none() && functions.height.is_none() && any_height.is_none() && !has_minmax_calc &&
            (inputs.run_mode != RunMode::PerformLayout || (numeric_width.is_none() && numeric_height.is_none())) {
            return inputs;
        }
        let content_box = styles.get_position().box_sizing == style::computed_values::box_sizing::T::ContentBox;
        drop(styles);
        let style = node.layout_style();
        let parent_width = inputs.parent_size.width;
        let padding_border = style.padding().resolve_or_zero(parent_width, resolve_calc_value).sum_axes()
            + style.border().resolve_or_zero(parent_width, resolve_calc_value).sum_axes();
        let box_inset = if content_box { padding_border } else { taffy::Size::ZERO };
        let mut min = style.min_size().maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(box_inset);
        let mut max = style.max_size().maybe_resolve(inputs.parent_size, resolve_calc_value).maybe_add(box_inset);
        drop(style);
        let apply = |function: &LengthPercentage, size: f32, inset: f32, percent: Option<f32>| -> f32 {
            let basis = (size - inset).max(0.0);
            function.resolve_size(CSSPixelLength::new(basis), CSSPixelLength::new(percent.unwrap_or_default())).px().max(0.0) + inset
        };
        if has_minmax_calc {
            let mut probe_axis = |avail_w: AvailableSpace, avail_h: AvailableSpace, known_w: Option<f32>| {
                let probe = taffy::tree::LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: taffy::SizingMode::ContentSize,
                    axis: taffy::RequestedAxis::Both,
                    known_dimensions: taffy::Size { width: known_w, height: None },
                    available_space: taffy::Size { width: avail_w, height: avail_h },
                    ..inputs
                };
                self.dispatch_child_layout(node_id, probe, None).size
            };
            let resolve_w_constraint = |(lp, is_min, is_max, is_auto_min): (LengthPercentage, bool, bool, bool), probe_axis: &mut dyn FnMut(AvailableSpace, AvailableSpace, Option<f32>) -> taffy::Size<f32>| {
                if is_auto_min {
                    return apply(&lp, 0.0, box_inset.width, inputs.parent_size.width);
                }
                let avail = if is_min { AvailableSpace::MinContent } else if is_max { AvailableSpace::MaxContent } else { inputs.available_space.width };
                let measured_w = probe_axis(avail, inputs.available_space.height, None).width;
                apply(&lp, measured_w, box_inset.width, inputs.parent_size.width)
            };
            if let Some(spec) = min_width_calc {
                min.width = Some(resolve_w_constraint(spec, &mut probe_axis));
            }
            if let Some(spec) = max_width_calc {
                max.width = Some(resolve_w_constraint(spec, &mut probe_axis));
            }
            let effective_w = inputs.known_dimensions.width.maybe_min(max.width).maybe_max(min.width);
            let resolve_h_constraint = |(lp, is_min, is_max, is_auto_min): (LengthPercentage, bool, bool, bool), probe_axis: &mut dyn FnMut(AvailableSpace, AvailableSpace, Option<f32>) -> taffy::Size<f32>| {
                if is_auto_min {
                    return apply(&lp, 0.0, box_inset.height, inputs.parent_size.height);
                }
                let avail = if is_min { AvailableSpace::MinContent } else if is_max { AvailableSpace::MaxContent } else { inputs.available_space.height };
                let measured_h = probe_axis(inputs.available_space.width, avail, effective_w).height;
                apply(&lp, measured_h, box_inset.height, inputs.parent_size.height)
            };
            if let Some(spec) = min_height_calc {
                min.height = Some(resolve_h_constraint(spec, &mut probe_axis));
            }
            if let Some(spec) = max_height_calc {
                max.height = Some(resolve_h_constraint(spec, &mut probe_axis));
            }
            if functions.width.is_none() && (min.width.is_some() || max.width.is_some()) {
                let base_w = inputs.known_dimensions.width.unwrap_or_else(|| {
                    let probe = taffy::tree::LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: taffy::SizingMode::InherentSize,
                        axis: taffy::RequestedAxis::Horizontal,
                        ..inputs
                    };
                    self.dispatch_child_layout(node_id, probe, None).size.width
                });
                let clamped = base_w.maybe_min(max.width).maybe_max(min.width).max(padding_border.width);
                if (clamped - base_w).abs() > 0.01 {
                    inputs.known_dimensions.width = Some(clamped);
                }
            }
            if functions.height.is_none() && (min.height.is_some() || max.height.is_some()) {
                let base_h = inputs.known_dimensions.height.unwrap_or_else(|| {
                    let probe = taffy::tree::LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: taffy::SizingMode::InherentSize,
                        axis: taffy::RequestedAxis::Vertical,
                        ..inputs
                    };
                    self.dispatch_child_layout(node_id, probe, None).size.height
                });
                let clamped = base_h.maybe_min(max.height).maybe_max(min.height).max(padding_border.height);
                if (clamped - base_h).abs() > 0.01 {
                    inputs.known_dimensions.height = Some(clamped);
                }
            }
        }
        if let Some(lp) = any_height {
            if inputs.known_dimensions.height.is_none() {
                let height = lp.resolve(CSSPixelLength::new(0.0)).px().max(0.0) + box_inset.height;
                let height = height.maybe_min(max.height).maybe_max(min.height).max(padding_border.height);
                inputs.known_dimensions.height = Some(height);
            }
        }
        let missing = inputs.known_dimensions.width.is_none() && functions.width.is_some()
            || inputs.known_dimensions.height.is_none() && functions.height.is_some();
        let measured = missing.then(|| {
            let probe = taffy::tree::LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Both,
                ..inputs
            };
            self.dispatch_child_layout(node_id, probe, None).size
        });
        let previous = |axis, known, has_function: bool| {
            if !has_function { return None; }
            self.calc_size_results.iter().rev().find_map(|&(id, recorded_axis, result, basis)| {
                (id == node_id && recorded_axis == axis && Some(result) == known).then_some(basis)
            })
        };
        let known_width = inputs.known_dimensions.width;
        let mut width_basis = None;
        let mut height_basis = None;
        if let Some(basis) = previous(0, known_width, functions.width.is_some()) {
            functions.width = None;
            width_basis = basis;
        }
        if let Some(basis) = previous(1, inputs.known_dimensions.height, functions.height.is_some()) {
            functions.height = None;
            height_basis = basis;
        }
        if let Some(function) = &functions.width {
            let size = inputs.known_dimensions.width.or(measured.map(|size| size.width)).unwrap_or(0.0);
            width_basis = Some(size);
            let mut width = apply(function, size, box_inset.width, inputs.parent_size.width);
            // A size measured in definite space is the box's fit-content size: for `fit-content`
            // basis (or flex measurement), apply the calculation to the fit-content size itself.
            if let (true, None, AvailableSpace::Definite(space)) =
                (shrinks, inputs.known_dimensions.width, inputs.available_space.width)
            {
                let mut content = |available: AvailableSpace| {
                    let probe = taffy::tree::LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: taffy::SizingMode::InherentSize,
                        axis: taffy::RequestedAxis::Both,
                        available_space: taffy::Size { width: available, ..inputs.available_space },
                        ..inputs
                    };
                    self.dispatch_child_layout(node_id, probe, None).size.width
                };
                let min_content = content(AvailableSpace::MinContent);
                let max_content = content(AvailableSpace::MaxContent).max(min_content);
                if measuring_flex_width || width_is_fit_content {
                    let fit = space.clamp(min_content, max_content);
                    width = apply(function, fit, box_inset.width, inputs.parent_size.width);
                    width_basis = Some(fit);
                } else {
                    let minimum = apply(function, min_content, box_inset.width, inputs.parent_size.width);
                    width = space.clamp(minimum, apply(function, max_content, box_inset.width, inputs.parent_size.width).max(minimum));
                    width_basis = None;
                }
            }
            let width = width.maybe_min(max.width).maybe_max(min.width);
            inputs.known_dimensions.width = Some(width.max(padding_border.width));
            if known_width.is_none() {
                self.calc_size_results.push((node_id, 0, width.max(padding_border.width), width_basis));
            }
        }
        if let Some(function) = &functions.height {
            let size = inputs.known_dimensions.height.or(measured.map(|size| size.height)).unwrap_or(0.0);
            height_basis = Some(size);
            let height = apply(function, size, box_inset.height, inputs.parent_size.height).maybe_min(max.height).maybe_max(min.height);
            if inputs.known_dimensions.height.is_none() {
                self.calc_size_results.push((node_id, 1, height.max(padding_border.height), height_basis));
                inputs.known_dimensions_are_definite.height = false;
            }
            inputs.known_dimensions.height = Some(height.max(padding_border.height));
        }
        if inputs.run_mode == RunMode::PerformLayout {
            let limits = |percent, intrinsic: Option<f32>, numeric: Option<Option<f32>>, inset: f32, padding: f32, minimum: Option<f32>, maximum: Option<f32>| {
                numeric.or_else(|| intrinsic.map(|size| Some((size - inset).max(0.0)))).map(|basis| {
                    (basis, percent, (minimum.unwrap_or(0.0).max(padding) - inset).max(0.0), maximum.map(|value| value - inset))
                })
            };
            self.nodes[dom_node_id(node_id)].layout_data_mut().calc_size_inputs = [
                limits(inputs.parent_size.width, width_basis, numeric_width, box_inset.width, padding_border.width, min.width, max.width),
                limits(inputs.parent_size.height, height_basis, numeric_height, box_inset.height, padding_border.height, min.height, max.height),
            ];
        }
        inputs
    }

    /// pyro: the border-box size the scope of an element-scoped view transition keeps until its
    /// update callback is done (`LayoutData::view_transition_size`, physical), in the axes of the
    /// running algorithm (as `Self::size_contained_size`).
    fn view_transition_size(&self, node_id: NodeId) -> Option<taffy::Size<f32>> {
        let node = &self.nodes[dom_node_id(node_id)];
        if !node.is_element() {
            return None;
        }
        let size = node.layout_data().view_transition_size?;
        #[cfg(feature = "writing-mode")]
        let vertical = self.layout_wm.is_vertical();
        #[cfg(not(feature = "writing-mode"))]
        let vertical = false;
        Some(if vertical { taffy::Size { width: size.height, height: size.width } } else { size })
    }

    /// pyro: the size of a box with size containment (`contain: size`, css-contain-2 §3.1): the
    /// size it has as an empty box whose content is `contain-intrinsic-size` (css-sizing-4 §4.1;
    /// `none` is zero, `auto <length>` the length: no size is remembered). Its content is then
    /// laid out in a box of that size and never changes it. `None`: the box has no size
    /// containment (a non-atomic inline box, a table, an internal table box).
    #[inline(never)]
    fn size_contained_size(&self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> Option<taffy::Size<f32>> {
        use style::values::computed::Contain;
        use style::values::generics::box_::ContainIntrinsicSize;
        use style::values::specified::box_::{DisplayInside, DisplayOutside};
        let node = &self.nodes[dom_node_id(node_id)];
        let content = {
            let styles = node.primary_styles()?;
            if !node_size_containment(node, &styles).contains(Contain::INLINE_SIZE | Contain::BLOCK_SIZE) {
                return None;
            }
            let display = styles.clone_display();
            // An inline replaced element is an atomic inline: it is contained (WPT css-sizing
            // `contain-intrinsic-size-012`, an `<img>`).
            // (And an `<object>` showing an image or a document: an atomic inline too.)
            let replaced = node
                .data
                .downcast_element()
                .is_some_and(|el| replaced::is_replaced(el) || replaced::is_inline_box(el));
            // pyro: a drop-down select is sized as an empty one, by its own leaf layout (its
            // line and arrow stay: `leaf_layout_or_algorithm`).
            let dropdown = node.data.downcast_element().is_some_and(|el| {
                el.name.local == local_name!("select") && !construct::select_is_listbox(el)
            });
            if dropdown {
                return None;
            }
            // pyro: a table caption is a block container (WPT css-contain `contain-paint-size-001`).
            let contained = match display.outside() {
                DisplayOutside::Inline => display.inside() != DisplayInside::Flow || replaced,
                DisplayOutside::Block | DisplayOutside::TableCaption => true,
                _ => false,
            } && display.inside() != DisplayInside::Table;
            if !contained {
                return None;
            }
            // pyro: `auto` takes the last remembered size in its axis when there is one and the
            // box skips its contents (CSS Sizing 4 § 5.1; `contain: size` alone keeps the
            // fallback: WPT css-sizing `contain-intrinsic-size/auto-004`, `auto-012`).
            let remembered = [remembered_intrinsic_size(node, &styles, true), remembered_intrinsic_size(node, &styles, false)];
            let length = |size: &style::values::computed::ContainIntrinsicSize, axis: usize| match (remembered[axis], size) {
                (Some(remembered), _) => remembered,
                (None, ContainIntrinsicSize::None | ContainIntrinsicSize::AutoNone) => 0.0,
                (None, ContainIntrinsicSize::Length(length) | ContainIntrinsicSize::AutoLength(length)) => length.0.px(),
            };
            let position = styles.get_position();
            let (mut width, mut height) =
                (length(&position.contain_intrinsic_width, 0), length(&position.contain_intrinsic_height, 1));
            #[cfg(feature = "writing-mode")]
            let vertical = self.layout_wm.is_vertical();
            #[cfg(not(feature = "writing-mode"))]
            let vertical = false;
            // pyro: "sized as if it had no contents" (css-contain-2 § 3.1) still counts what the
            // container itself lays out: for a grid container with no `contain-intrinsic-size` or
            // remembered size, run Taffy's grid sizing algorithm with zero children so `auto-fill`,
            // `auto-fit`, `minmax`, `min-content`/`max-content`, `min-size`/`max-size`, gaps, and
            // scrollbar gutters all match an empty grid (WPT css-contain `contain-size-grid-003`,
            // `-004`, `-006`).
            if !vertical {
                let none = |size: &style::values::computed::ContainIntrinsicSize| {
                    matches!(size, ContainIntrinsicSize::None | ContainIntrinsicSize::AutoNone)
                };
                if matches!(display.inside(), DisplayInside::Grid | DisplayInside::GridLanes)
                    && remembered[0].is_none()
                    && remembered[1].is_none()
                    && none(&position.contain_intrinsic_width)
                    && none(&position.contain_intrinsic_height)
                {
                    drop(styles);
                    let mut empty = EmptyGridContainer(self);
                    let out = compute_grid_layout(
                        &mut empty,
                        node_id,
                        taffy::tree::LayoutInput { run_mode: RunMode::ComputeSize, ..inputs },
                    );
                    return Some(out.size);
                }
                // (Measured for its min-content contribution, a multi-column container has its
                // min-content width: WPT css-contain `contain-size-multicol-003`.)
                let min_content = inputs.available_space.width == taffy::AvailableSpace::MinContent;
                let empty = empty_container_size(&styles, min_content);
                // (Not over a remembered size: WPT css-sizing `contain-intrinsic-size/auto-014`, a
                // multi-column container remembered 250px wide.)
                if remembered[0].is_none() && none(&position.contain_intrinsic_width) {
                    width = empty.width;
                }
                if remembered[1].is_none() && none(&position.contain_intrinsic_height) {
                    height = empty.height;
                }
            }
            if vertical { taffy::Size { width: height, height: width } } else { taffy::Size { width, height } }
        };
        let style = self.child_layout_style(node);
        // pyro: a replaced element has no natural aspect ratio here either (css-contain-2 § 3.1;
        // `BaseDocument::layout_style` leaves it out under size containment): only a preferred one,
        // `aspect-ratio: <ratio>` or the `auto <ratio>` its `width` and `height` attributes map
        // to, which the leaf layout applies to the axis `auto` (WPT css-flexbox
        // `canvas-contain-size`, css-contain `contain-size-replaced-007`; none: css-sizing
        // `contain-intrinsic-size-033`, `-logical-003`, where a size in one axis leaves the other 0).
        let preferred_ratio = taffy::CoreStyle::aspect_ratio(&style);
        let output = taffy::compute_leaf_layout(
            taffy::tree::LayoutInput { run_mode: RunMode::ComputeSize, ..inputs },
            &style,
            resolve_calc_value,
            |known_dimensions, _available_space| match (known_dimensions.width, known_dimensions.height, preferred_ratio) {
                // (a content-size measure drops the style's ratio, so a size in one axis gives the
                // other here: WPT css-flexbox `canvas-contain-size`, a flex item)
                (Some(width), None, Some(ratio)) => taffy::Size { width, height: width / ratio },
                (None, Some(height), Some(ratio)) => taffy::Size { width: height * ratio, height },
                (width, height, _) => taffy::Size {
                    width: width.unwrap_or(content.width),
                    height: height.unwrap_or(content.height),
                },
            },
        );
        Some(output.size)
    }

    /// pyro: the width of a box with inline-size containment (`contain: inline-size`,
    /// css-contain-2 §3.2) that its parent leaves to it (a shrink-to-fit box, or one measured for
    /// its min-content or max-content contribution): its width as an empty box whose content is
    /// `contain-intrinsic-width` wide (`none` is zero). Its content is then laid out at that width,
    /// and its height follows from it. A truncating `display: block` line with `contain:
    /// inline-size` in a column flex container (Tailwind's `[contain:inline-size]`, Danex's list
    /// cells) gives the container none of its width, as in Chrome. `None`: no inline-size
    /// containment applies (as for `size_contained_size`), replaced elements are left as they
    /// were, and so is a box laid out in another writing mode than its own. (In a vertical writing
    /// mode the logical width is its inline size, `contain-intrinsic-height`.)
    #[inline(never)]
    fn inline_size_contained_width(&self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> Option<f32> {
        use style::values::generics::box_::ContainIntrinsicSize;
        use style::values::specified::box_::{DisplayInside, DisplayOutside};
        let node = &self.nodes[dom_node_id(node_id)];
        if node.data.downcast_element().is_some_and(replaced::is_replaced) {
            return None;
        }
        let content_width = {
            let styles = node.primary_styles()?;
            // pyro: a vertical box laid out in its own writing mode too, whose inline size (this
            // logical width) is its physical height (WPT css-contain `contain-inline-size-intrinsic`).
            let vertical = styles.writing_mode.is_vertical();
            #[cfg(feature = "writing-mode")]
            if self.layout_wm.is_vertical() != vertical {
                return None;
            }
            #[cfg(not(feature = "writing-mode"))]
            if vertical {
                return None;
            }
            let display = styles.clone_display();
            let contained = match display.outside() {
                DisplayOutside::Inline => display.inside() != DisplayInside::Flow,
                DisplayOutside::Block => true,
                _ => false,
            } && display.inside() != DisplayInside::Table;
            if !contained {
                return None;
            }
            let position = styles.get_position();
            let inline = if vertical { &position.contain_intrinsic_height } else { &position.contain_intrinsic_width };
            match (remembered_intrinsic_size(node, &styles, !vertical), inline) {
                (Some(remembered), _) => remembered,
                (None, ContainIntrinsicSize::None | ContainIntrinsicSize::AutoNone) => 0.0,
                (None, ContainIntrinsicSize::Length(length) | ContainIntrinsicSize::AutoLength(length)) => length.0.px(),
            }
        };
        let style = self.child_layout_style(node);
        let output = taffy::compute_leaf_layout(
            taffy::tree::LayoutInput {
                run_mode: RunMode::ComputeSize,
                axis: taffy::RequestedAxis::Horizontal,
                ..inputs
            },
            &style,
            resolve_calc_value,
            |known_dimensions, _available_space| taffy::Size {
                width: known_dimensions.width.unwrap_or(content_width),
                height: known_dimensions.height.unwrap_or(0.0),
            },
        );
        Some(output.size.width)
    }

    #[inline(never)]
    fn lay_out_out_of_flow_boxes(&mut self, node_id: NodeId, output: &mut taffy::tree::LayoutOutput) {
        let dom_id = dom_node_id(node_id);
        // pyro: a box laid out hidden (`display: none`) has no positioning area, so Taffy's pass
        // returns without touching its hoisted list: the boxes it laid out before it was hidden
        // stayed listed, and rounding walked them, down to ones since dropped (`invalid SlotMap
        // key`, Danex lab canvas: the canvas stage hidden in the sync that removed a sheet's child).
        if output.oof_positioning_area.is_none()
            && self.nodes[dom_id].primary_styles().is_none_or(|style| style.get_box().display.is_none())
        {
            self.clear_hoisted_children(node_id);
            return;
        }
        // pyro: a positioned inline box split around block-level content (`NodeFlags::IS_SPLIT_INLINE`)
        // lays out no absolutely positioned box itself: their containing block is the box its
        // fragments bound, which the tail after its box ends, so its parent lays them out once both
        // are laid out (`split_inline_containing_block`).
        if self.nodes[dom_id].is_split_inline() {
            let claims = self.split_inline_claims(dom_id);
            if claims.absolute || claims.fixed {
                let mut child_held = Vec::new();
                let mut deferred = taffy::OofCandidates::new();
                for &candidate in output.oof_candidates.take().as_slice() {
                    let mut candidate = candidate;
                    if candidate.containing_block.is_none()
                        && let Some(span) = self.split_inline_holding(dom_id, dom_node_id(candidate.node), candidate.position)
                        && let Some(cb) = self.split_inline_containing_block(dom_id, span)
                    {
                        candidate.containing_block = Some(cb);
                        child_held.push(candidate);
                    } else if candidate.containing_block.is_none() && claims.for_position(candidate.position) {
                        deferred.push(candidate);
                    } else {
                        child_held.push(candidate);
                    }
                }
                if !child_held.is_empty()
                    && let Some(area) = output.oof_positioning_area
                {
                    let direction = self.get_core_container_style(node_id).direction();
                    let result = taffy::compute_oof_layout_for_area(
                        self,
                        node_id,
                        &child_held,
                        area,
                        direction,
                        taffy::ContainingBlockClaims::NONE,
                    );
                    self.add_hoisted_children(node_id, &result.hoisted);
                    let mut unclaimed = result.unclaimed;
                    deferred.append(&mut unclaimed);
                } else {
                    for c in child_held {
                        deferred.push(c);
                    }
                    self.clear_hoisted_children(node_id);
                }
                output.oof_candidates = deferred;
                return;
            }
        }
        let has_split_inline = !output.oof_candidates.is_empty() && self.has_positioned_split_inline_child(dom_id);
        let mut any_split_inline = false;
        if has_split_inline {
            for index in 0..output.oof_candidates.as_mut_slice().len() {
                let candidate = output.oof_candidates.as_mut_slice()[index];
                if candidate.containing_block.is_some() {
                    continue;
                }
                let Some(span) = self.split_inline_holding(dom_id, dom_node_id(candidate.node), candidate.position) else { continue };
                if let Some(cb) = self.split_inline_containing_block(dom_id, span) {
                    output.oof_candidates.as_mut_slice()[index].containing_block = Some(cb);
                    any_split_inline = true;
                }
            }
        }
        compute_oof_layout(self, node_id, output);
        if has_split_inline {
            let mut passes = 0;
            while !output.oof_candidates.is_empty() && passes < 8 {
                passes += 1;
                let mut any = false;
                for index in 0..output.oof_candidates.as_mut_slice().len() {
                    let candidate = output.oof_candidates.as_mut_slice()[index];
                    if candidate.containing_block.is_some() {
                        continue;
                    }
                    let Some(span) = self.split_inline_holding(dom_id, dom_node_id(candidate.node), candidate.position) else { continue };
                    if let Some(cb) = self.split_inline_containing_block(dom_id, span) {
                        output.oof_candidates.as_mut_slice()[index].containing_block = Some(cb);
                        any = true;
                        any_split_inline = true;
                    }
                }
                if !any {
                    break;
                }
                let Some(area) = output.oof_positioning_area else { break };
                let direction = self.get_core_container_style(node_id).direction();
                let candidates = output.oof_candidates.take();
                let result = taffy::compute_oof_layout_for_area(
                    self,
                    node_id,
                    candidates.as_slice(),
                    area,
                    direction,
                    taffy::ContainingBlockClaims::NONE,
                );
                self.add_hoisted_children(node_id, &result.hoisted);
                output.oof_candidates = result.unclaimed;
            }
        }
        if any_split_inline && self.nodes[dom_id].column_fragments().is_some() {
            self.extend_multicol_for_split_inline_oofs(dom_id);
        }
    }

    /// The inputs `node_id` is laid out with (see [`Self::compute_child_layout_in_current_wm`]).
    #[inline(never)]
    fn adjusted_child_inputs(&self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> taffy::tree::LayoutInput {
        let mut inputs = inputs;
        // pyro: a column spanner is as wide as its multi-column container (`layout::multicol`).
        if self.column_spanners.is_some() {
            inputs = self.column_spanner_inputs(dom_node_id(node_id), inputs);
        }
        // stylo_taffy cannot represent intrinsic keywords in min_size(), so
        // min-width:max-content reaches Taffy as auto. Its flex minimum-size
        // query consequently requests min-content. Preserve the authored
        // keyword here before measuring the node's descendants.
        if inputs.sizing_mode == taffy::SizingMode::ContentSize
            && inputs.axis == taffy::RequestedAxis::Horizontal
            && inputs.available_space.width == AvailableSpace::MinContent
            && self.nodes[dom_node_id(node_id)].primary_styles().is_some_and(|style| {
                !style.writing_mode.is_vertical()
                    && matches!(style.get_min_width(), style::values::computed::Size::MaxContent)
            })
        {
            inputs.available_space.width = AvailableSpace::MaxContent;
        }
        // pyro: a list box (`<select multiple>` or `size` > 1) with
        // an auto block-size is `size` rows (4 for `multiple`), however many
        // options it has, as in Chromium: its options scroll inside.
        // (`adjusted_child_inputs` runs in the child's own writing mode, so
        // `known_dimensions.height` is always the block axis.)
        if inputs.known_dimensions.height.is_none() {
            if let Some(block_size) = self.listbox_height(dom_node_id(node_id), inputs.parent_size.width) {
                inputs.known_dimensions.height = Some(block_size);
            }
        }
        if inputs.run_mode == RunMode::PerformLayout {
            let node = &self.nodes[dom_node_id(node_id)];
            let is_root = node.parent.is_some_and(|parent| self.nodes[parent].parent.is_none());
            crate::resolve::phase_profile::performed(is_root);
        }
        inputs
    }

    /// The border-box height of a list-box `<select>` whose height is auto:
    /// `size` rows (4 for `multiple`) of its first option's height (a line
    /// of the select's font with nothing to measure), plus its padding and
    /// border. Chromium's `LayoutListBox` sizing; `min-`/`max-height` clamp.
    fn listbox_height(&self, id: blitz_traits::NodeId, parent_width: Option<f32>) -> Option<f32> {
        let node = &self.nodes[id];
        let el = node.data.downcast_element()?;
        if el.name.local != local_name!("select") {
            return None;
        }
        let size = el.attr(local_name!("size")).and_then(|s| s.trim().parse::<u32>().ok());
        let rows = match (el.attr(local_name!("multiple")).is_some(), size) {
            (_, Some(n)) if n > 1 => n,
            (true, None | Some(0)) => 4,
            (true, Some(_)) => 1,
            (false, _) => return None,
        };
        let style = node.primary_styles()?;
        let vertical = style.writing_mode.is_vertical();
        let authored_block = if vertical {
            stylo_taffy::convert::dimension(&style.slow_clone_width())
        } else {
            stylo_taffy::convert::dimension(&style.slow_clone_height())
        };
        if authored_block.into_option().is_some() || construct::is_base_select_dropdown(node) {
            return None;
        }
        // pyro: `field-sizing: content` makes a list box as tall as its options, whatever `size` or
        // `multiple` say (CSS UI 4 § 6.2; WPT html/rendering/widgets `field-sizing-select`); but a
        // `multiple` one of `size=1` stays a single row, as Chromium renders it (WPT
        // html/semantics/forms/the-select-element `select-multiple-size-1`, a mismatch reftest
        // against `size=4`).
        if rows != 1 && style.get_ui().field_sizing == style::values::computed::FieldSizing::Content {
            return None;
        }
        let line = |s: &style::properties::ComputedValues| {
            use style::values::computed::font::LineHeight;
            let font_size = s.slow_clone_font_size().used_size().px();
            match s.clone_line_height() {
                // As the option's line box: whole pixels.
                LineHeight::Normal => (font_size * 1.2).round(),
                LineHeight::Number(num) => font_size * num.0,
                LineHeight::Length(value) => value.0.px(),
            }
        };
        let edges = |n: &Node| {
            let st = n.layout_style();
            let pb = st.padding().resolve_or_zero(parent_width, resolve_calc_value)
                + st.border().resolve_or_zero(parent_width, resolve_calc_value);
            if vertical { pb.horizontal_axis_sum() } else { pb.vertical_axis_sum() }
        };
        // The first option that is displayed, in an optgroup too (pyro: none in a size-contained
        // select, sized as if it had no options: css-contain-2 § 3.1).
        let mut first = None;
        let contained = effective_size_containment(&style)
            .contains(style::values::computed::Contain::INLINE_SIZE | style::values::computed::Contain::BLOCK_SIZE);
        // pyro: a size-contained list box whose `contain-intrinsic-height` is a length (or the last
        // remembered size it takes) is as tall as that, not its rows (css-sizing-4 § 4.1: the
        // override replaces the intrinsic size; `size_contained_size` gives it); `none` leaves the
        // rows of the empty select (WPT css-sizing `contain-intrinsic-size-009`, `auto-007`).
        if contained {
            use style::values::generics::box_::ContainIntrinsicSize;
            let ci_block = if vertical {
                &style.get_position().contain_intrinsic_width
            } else {
                &style.get_position().contain_intrinsic_height
            };
            if remembered_intrinsic_size(node, &style, vertical).is_some()
                || matches!(ci_block, ContainIntrinsicSize::Length(_) | ContainIntrinsicSize::AutoLength(_))
            {
                return None;
            }
        }
        let mut stack: Vec<blitz_traits::NodeId> =
            if contained { Vec::new() } else { node.children.iter().rev().copied().collect() };
        while let Some(c) = stack.pop() {
            let n = &self.nodes[c];
            let Some(e) = n.data.downcast_element() else { continue };
            if n.primary_styles().is_none_or(|s| s.get_box().display.is_none()) {
                continue;
            }
            if e.name.local == local_name!("option") {
                first = Some(c);
                break;
            }
            if e.name.local != local_name!("select") {
                stack.extend(n.children.iter().rev().copied());
            }
        }
        let item = match first {
            Some(o) => {
                let o = &self.nodes[o];
                let st = o.primary_styles()?;
                let min_s = o.layout_style().min_size();
                let min = (if vertical { min_s.width } else { min_s.height })
                    .resolve_or_zero(parent_width, resolve_calc_value);
                line(&st).max(min) + edges(o)
            }
            None => line(&style),
        };
        let block = rows as f32 * item + edges(node);
        let st = node.layout_style();
        let min_s = st.min_size();
        let min = (if vertical { min_s.width } else { min_s.height })
            .resolve_or_zero(parent_width, resolve_calc_value);
        let max_s = st.max_size();
        let max = if vertical { max_s.width } else { max_s.height };
        let max = if max.is_auto() { f32::INFINITY } else { max.resolve_or_zero(parent_width, resolve_calc_value) };
        Some(block.max(min).min(max))
    }

    /// The style of a node being laid out *by* the node whose algorithm is currently running,
    /// expressed in that node's writing mode (see `layout::writing_mode`).
    #[inline]
    pub(crate) fn child_layout_style<'a>(
        &'a self,
        node: &'a Node,
    ) -> stylo_taffy::TaffyStyloStyle<ComputedStyleRef<'a>> {
        #[cfg(feature = "writing-mode")]
        let mut style = {
            let mut style = node.layout_style_in(self.layout_wm);
            style.align_axis_is_inline = self.current_align_axis_is_inline;
            style
        };
        #[cfg(not(feature = "writing-mode"))]
        let mut style = node.layout_style();
        if !self.try_styles.is_empty() {
            if let Some(value) = self.try_styles.get(&taffy_node_id(node.id)) {
                style.style.use_fallback(value);
            }
        }
        style
    }

    /// pyro: the layout algorithms recurse through here once per tree level, so this
    /// frame is kept small: the leaf boxes (form controls, replaced elements) and tables are
    /// laid out by non-inlined functions whose (large) frames are gone before a container's
    /// algorithm runs, so a deep tree costs only the algorithms' own frames per level.
    fn dispatch_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        match self.leaf_layout_or_algorithm(node_id, inputs) {
            ChildLayout::Done(mut output) => {
                // pyro: HTML-in-Canvas: a canvas with content=drawable keeps its replaced box and
                // lays its children out inside it. Any other leaf returns its output as before.
                if inputs.run_mode == taffy::RunMode::PerformLayout
                    && self.nodes[dom_node_id(node_id)].element_data().is_some_and(|element| element.is_drawable_canvas())
                {
                    self.layout_drawable_canvas_children(node_id, &mut output);
                }
                output
            }
            ChildLayout::Block => self.block_or_empty_editing_layout(node_id, inputs, block_ctx, false),
            ChildLayout::FlowRoot => {
                if self.is_permission_element(dom_node_id(node_id)) {
                    self.permission_element_layout(node_id, inputs, false)
                } else {
                    self.block_or_empty_editing_layout(node_id, inputs, None, true)
                }
            }
            ChildLayout::Inline => {
                if self.is_permission_element(dom_node_id(node_id)) {
                    self.permission_element_layout(node_id, inputs, true)
                } else {
                    self.inline_layout(node_id, inputs, block_ctx)
                }
            }
            ChildLayout::Flex => self.flexbox_layout(node_id, inputs),
            ChildLayout::Grid => self.grid_layout(node_id, inputs),
            ChildLayout::CustomLayout => self.custom_layout(node_id, inputs),
            ChildLayout::Table => self.compute_table_root_layout(node_id, inputs),
            ChildLayout::Multicol { inline_root } => self.compute_multicol_layout(node_id, inputs, inline_root),
            ChildLayout::MathFraction => self.compute_math_fraction_layout(node_id, inputs),
            ChildLayout::MathBox => self.compute_math_layout(node_id, inputs),
        }
    }

    /// pyro: HTML-in-Canvas: lays out the children of a canvas with content=drawable (whose own
    /// box is the replaced one, `size`) in flow inside that box, as a block container (an inline
    /// root for inline content) of exactly that size. They paint only through
    /// `drawElementImage`, not in place (blitz-paint `render_element_clipped`). The
    /// absolutely positioned boxes among them go on `output` as its out-of-flow candidates, with
    /// the canvas's padding box as their positioning area, so `lay_out_out_of_flow_boxes` (which
    /// runs on the leaf output next) places them: the canvas claims those whose containing block
    /// it is (the UA sheet gives it `contain: layout`), the rest bubble up. Their results were
    /// dropped before, and such a box stayed 0x0.
    #[inline(never)]
    fn layout_drawable_canvas_children(&mut self, node_id: NodeId, output: &mut taffy::tree::LayoutOutput) {
        let size = output.size;
        let inputs = taffy::LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Both,
            known_dimensions: taffy::Size { width: Some(size.width), height: Some(size.height) },
            known_dimensions_are_definite: taffy::Size { width: true, height: true },
            parent_size: taffy::Size { width: Some(size.width), height: Some(size.height) },
            available_space: taffy::Size {
                width: taffy::AvailableSpace::Definite(size.width),
                height: taffy::AvailableSpace::Definite(size.height),
            },
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            extra_padding: taffy::Rect::ZERO,
        };
        let inner = if self.nodes[dom_node_id(node_id)].flags.is_inline_root() {
            self.inline_layout(node_id, inputs, None)
        } else {
            compute_block_layout(self, node_id, inputs, None)
        };
        output.oof_candidates = inner.oof_candidates;
        output.oof_positioning_area = inner.oof_positioning_area;
    }

    #[inline]
    fn is_permission_element(&self, dom_id: crate::NodeId) -> bool {
        self.nodes.get(dom_id).and_then(|n| n.element_data()).is_some_and(|e| {
            e.name.ns == markup5ever::ns!(html)
                && matches!(&*e.name.local, "geolocation" | "install" | "usermedia" | "camera" | "microphone")
        })
    }

    /// pyro: WICG PEPC permission element width bounds: `min-width >= fit-content`, and
    /// `max-width <= 3 * fit-content` unless all four borders are visible (`>= 1px`), opaque
    /// (`alpha == 1`), and have contrast ratio `>= 3.0` against the background color.
    #[inline(never)]
    fn permission_element_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        inline: bool,
    ) -> taffy::tree::LayoutOutput {
        let run = |this: &mut Self, inp: taffy::tree::LayoutInput| {
            if inline {
                this.inline_layout(node_id, inp, None)
            } else {
                compute_block_layout(this, node_id, inp, None)
            }
        };
        let out = run(self, inputs);
        let dom_id = dom_node_id(node_id);
        let (border_x, padding_x, min_border_h, max_border_h, unbounded) = {
            let Some(style) = self.nodes[dom_id].primary_styles() else { return out };
            use style::color::ColorSpace;
            use style::values::computed::{BorderStyle, BoxSizing, CSSPixelLength, Color, MaxSize, Size};
            let b = style.get_border();
            let p = style.get_padding();
            let current = style.clone_color();
            let bw = |w: f32, s: BorderStyle| if matches!(s, BorderStyle::None | BorderStyle::Hidden) { 0.0 } else { w };
            let bl = bw(b.border_left_width.0.to_f32_px(), b.border_left_style);
            let br = bw(b.border_right_width.0.to_f32_px(), b.border_right_style);
            let bt = bw(b.border_top_width.0.to_f32_px(), b.border_top_style);
            let bb = bw(b.border_bottom_width.0.to_f32_px(), b.border_bottom_style);
            let pl = p.padding_left.0.to_length().map_or(0.0, |l| l.px());
            let pr = p.padding_right.0.to_length().map_or(0.0, |l| l.px());
            let pt = p.padding_top.0.to_length().map_or(0.0, |l| l.px());
            let pb = p.padding_bottom.0.to_length().map_or(0.0, |l| l.px());
            let border_y = bt + bb;
            let padding_y = pt + pb;
            let pos = style.get_position();
            let em = style.get_font().font_size.computed_size().px();
            let min_h_val = match &pos.min_height {
                Size::LengthPercentage(lp) => lp.0.resolve(CSSPixelLength::new(0.0)).px(),
                _ => em,
            };
            let max_h_val = match &pos.max_height {
                MaxSize::LengthPercentage(lp) => lp.0.resolve(CSSPixelLength::new(0.0)).px(),
                _ => 3.0 * em,
            };
            let extra_y = if pos.box_sizing == BoxSizing::BorderBox { 0.0 } else { border_y + padding_y };
            let min_border_h = (min_h_val + extra_y).max(border_y + padding_y);
            let max_border_h = (max_h_val + extra_y).max(min_border_h);
            let to_srgb = |c: &Color| c.resolve_to_absolute(&current).to_color_space(ColorSpace::Srgb);
            let bg = to_srgb(&style.get_background().background_color);
            let bg_rgb = [
                bg.components.0 * bg.alpha + (1.0 - bg.alpha),
                bg.components.1 * bg.alpha + (1.0 - bg.alpha),
                bg.components.2 * bg.alpha + (1.0 - bg.alpha),
            ];
            let lum = |rgb: [f32; 3]| {
                let lin = |c: f32| {
                    let c = c.clamp(0.0, 1.0);
                    if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
                };
                0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
            };
            let bg_lum = lum(bg_rgb);
            let contrast_ok = |w: f32, c: &Color| {
                if w < 1.0 {
                    return false;
                }
                let s = to_srgb(c);
                if s.alpha < 0.999 {
                    return false;
                }
                let l = lum([s.components.0, s.components.1, s.components.2]);
                let (hi, lo) = if l > bg_lum { (l, bg_lum) } else { (bg_lum, l) };
                (hi + 0.05) / (lo + 0.05) >= 3.0
            };
            let unbounded = contrast_ok(bt, &b.border_top_color)
                && contrast_ok(br, &b.border_right_color)
                && contrast_ok(bb, &b.border_bottom_color)
                && contrast_ok(bl, &b.border_left_color);
            (bl + br, pl + pr, min_border_h, max_border_h, unbounded)
        };
        let measure_inputs = taffy::LayoutInput {
            run_mode: taffy::RunMode::ComputeSize,
            sizing_mode: taffy::SizingMode::ContentSize,
            axis: taffy::RequestedAxis::Horizontal,
            known_dimensions: taffy::Size::NONE,
            known_dimensions_are_definite: taffy::Size { width: false, height: false },
            parent_size: inputs.parent_size,
            available_space: taffy::Size {
                width: taffy::AvailableSpace::MaxContent,
                height: inputs.available_space.height,
            },
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            extra_padding: taffy::Rect::ZERO,
        };
        let fit_border_w = run(self, measure_inputs).size.width;
        let fit_content_w = (fit_border_w - border_x - padding_x).max(0.0);
        let min_border_w = fit_content_w + padding_x + border_x;
        let max_border_w = if unbounded { f32::INFINITY } else { 3.0 * fit_content_w + padding_x + border_x };
        let clamped_w = out.size.width.clamp(min_border_w, max_border_w);
        let clamped_h = out.size.height.clamp(min_border_h, max_border_h);
        if (clamped_w - out.size.width).abs() <= 0.01 && (clamped_h - out.size.height).abs() <= 0.01 {
            return out;
        }
        let mut clamped_inputs = inputs;
        clamped_inputs.sizing_mode = taffy::SizingMode::ContentSize;
        clamped_inputs.known_dimensions.width = Some(clamped_w);
        clamped_inputs.known_dimensions_are_definite.width = true;
        clamped_inputs.known_dimensions.height = Some(clamped_h);
        clamped_inputs.known_dimensions_are_definite.height = true;
        run(self, clamped_inputs)
    }

    // pyro: the algorithms other than block layout, not inlined into
    // `dispatch_child_layout` (whose frame every tree level pays).
    #[inline(never)]
    fn inline_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::tree::LayoutOutput {
        self.compute_inline_layout(dom_node_id(node_id), inputs, block_ctx)
    }

    #[inline(never)]
    fn flexbox_layout(&mut self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> taffy::tree::LayoutOutput {
        let mut output = self.fieldset_flex_or_grid_layout(node_id, inputs, |tree, inputs| {
            tree.quirky_fill_layout(node_id, inputs, |tree, inputs| compute_flexbox_layout(tree, node_id, inputs))
        });
        if self.multicol_strip_depth > 0
            && inputs.run_mode == taffy::RunMode::PerformLayout
            && !self.spanner_floors.is_empty()
        {
            self.apply_multicol_flex_or_grid_floors(dom_node_id(node_id), inputs, &mut output, true);
        }
        output
    }

    #[inline(never)]
    fn grid_layout(&mut self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> taffy::tree::LayoutOutput {
        let mut output = self.fieldset_flex_or_grid_layout(node_id, inputs, |tree, inputs| {
            tree.quirky_fill_layout(node_id, inputs, |tree, inputs| compute_grid_layout(tree, node_id, inputs))
        });
        if self.multicol_strip_depth > 0
            && inputs.run_mode == taffy::RunMode::PerformLayout
            && !self.spanner_floors.is_empty()
        {
            self.apply_multicol_flex_or_grid_floors(dom_node_id(node_id), inputs, &mut output, false);
        }
        output
    }

    /// pyro: HTML § 15.3.13: a `<fieldset>` with `display: flex`/`inline-flex`/`grid`/`inline-grid`
    /// still renders its rendered `<legend>` outside the anonymous fieldset content box (over the
    /// block-start border), rather than as a flex/grid item.
    fn fieldset_flex_or_grid_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        layout: impl Fn(&mut Self, taffy::tree::LayoutInput) -> taffy::tree::LayoutOutput,
    ) -> taffy::tree::LayoutOutput {
        use taffy::{BlockItemStyle, CoreStyle, MaybeMath, MaybeResolve};
        let dom_id = dom_node_id(node_id);
        if !self.nodes[dom_id].is_fieldset() {
            return layout(self, inputs);
        }

        let style = self.get_core_container_style(node_id);
        let border = style.border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let padding = style.padding().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let direction = style.direction();
        let bp_h = border.vertical_axis_sum() + padding.vertical_axis_sum();
        let content_box_adjust = if style.box_sizing() == taffy::BoxSizing::ContentBox { bp_h } else { 0.0 };
        let outer_min_h = style
            .min_size()
            .height
            .maybe_resolve(inputs.parent_size.height, resolve_calc_value)
            .map(|h| h + content_box_adjust);
        let outer_max_h = style
            .max_size()
            .height
            .maybe_resolve(inputs.parent_size.height, resolve_calc_value)
            .map(|h| h + content_box_adjust);
        drop(style);

        let removed = self.doc.fieldset_rendered_legend(dom_id).and_then(|legend_id| {
            // Temporarily detach the rendered legend (which `place_rendered_legend` placed at index 0)
            // so the flex/grid algorithm lays out only the fieldset's content items.
            let mut children = self.nodes[dom_id].layout_children.borrow_mut();
            let list = children.as_mut().unwrap();
            let idx = list.iter().position(|&c| c == legend_id);
            idx.map(|i| {
                list.remove(i);
                (legend_id, i)
            })
        });
        if removed.is_none() && outer_min_h.is_none() && outer_max_h.is_none() {
            return layout(self, inputs);
        }

        let prev_unconstrained = self.fieldset_unconstrained;
        self.fieldset_unconstrained = Some(node_id);
        let Some((legend_id, legend_idx)) = removed else {
            let mut output = layout(self, inputs);
            self.fieldset_unconstrained = prev_unconstrained;
            if inputs.known_dimensions.height.is_none() {
                output.size.height = output.size.height.maybe_clamp(outer_min_h, outer_max_h).max(bp_h);
            }
            return output;
        };
        let legend_taffy_id = taffy_node_id(legend_id);
        let legend_style = self.get_core_container_style(legend_taffy_id);
        let legend_margin_raw = legend_style.margin();
        let legend_border = legend_style.border().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let legend_padding = legend_style.padding().resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
        let legend_size_raw = legend_style.size();
        let legend_min_raw = legend_style.min_size();
        let legend_max_raw = legend_style.max_size();
        let legend_justify = legend_style.justify_self();
        drop(legend_style);

        let avail_inner_w = inputs
            .known_dimensions
            .width
            .or_else(|| inputs.available_space.width.into_option())
            .map(|w| (w - border.horizontal_axis_sum() - padding.horizontal_axis_sum()).max(0.0));
        let legend_margin = taffy::Rect {
            left: legend_margin_raw.left.maybe_resolve(avail_inner_w, resolve_calc_value),
            right: legend_margin_raw.right.maybe_resolve(avail_inner_w, resolve_calc_value),
            top: legend_margin_raw.top.maybe_resolve(avail_inner_w, resolve_calc_value),
            bottom: legend_margin_raw.bottom.maybe_resolve(avail_inner_w, resolve_calc_value),
        };
        let (ml, mr, mt, mb) = (
            legend_margin.left.unwrap_or(0.0),
            legend_margin.right.unwrap_or(0.0),
            legend_margin.top.unwrap_or(0.0),
            legend_margin.bottom.unwrap_or(0.0),
        );
        let legend_pb_w = legend_border.horizontal_axis_sum() + legend_padding.horizontal_axis_sum();
        let legend_parent = Size { width: avail_inner_w, height: None };
        let legend_w = match legend_size_raw.width.maybe_resolve(avail_inner_w, resolve_calc_value) {
            Some(w) => w,
            None => {
                let mut measure = |space: AvailableSpace| {
                    self.compute_child_layout(
                        legend_taffy_id,
                        taffy::LayoutInput {
                            run_mode: RunMode::ComputeSize,
                            sizing_mode: taffy::SizingMode::InherentSize,
                            axis: taffy::RequestedAxis::Horizontal,
                            known_dimensions: Size::NONE,
                            known_dimensions_are_definite: Size { width: false, height: false },
                            parent_size: legend_parent,
                            available_space: Size { width: space, height: AvailableSpace::MaxContent },
                            vertical_margins_are_collapsible: taffy::Line::FALSE,
                            extra_padding: taffy::Rect::ZERO,
                        },
                    )
                    .size
                    .width
                };
                let min_c = measure(AvailableSpace::MinContent);
                let max_c = measure(AvailableSpace::MaxContent);
                match avail_inner_w {
                    Some(aw) => max_c.min((aw - ml - mr).max(0.0)).max(min_c),
                    None => max_c,
                }
            }
        }
        .maybe_clamp(
            legend_min_raw.width.maybe_resolve(avail_inner_w, resolve_calc_value),
            legend_max_raw.width.maybe_resolve(avail_inner_w, resolve_calc_value),
        )
        .max(legend_pb_w);
        let legend_known_h = legend_size_raw.height.maybe_resolve(None, resolve_calc_value).maybe_clamp(
            legend_min_raw.height.maybe_resolve(None, resolve_calc_value),
            legend_max_raw.height.maybe_resolve(None, resolve_calc_value),
        );
        let legend_out = self.compute_child_layout(
            legend_taffy_id,
            taffy::LayoutInput {
                run_mode: inputs.run_mode,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Both,
                known_dimensions: Size { width: Some(legend_w), height: legend_known_h },
                known_dimensions_are_definite: Size { width: true, height: legend_known_h.is_some() },
                parent_size: legend_parent,
                available_space: Size { width: AvailableSpace::Definite(legend_w), height: AvailableSpace::MaxContent },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            },
        );
        let legend_outer_h = legend_out.size.height + mt + mb;
        let extra = (legend_outer_h - border.top).max(0.0);

        let mut inner_inputs = inputs;
        if extra > 0.0 {
            if let Some(h) = inner_inputs.known_dimensions.height {
                inner_inputs.known_dimensions.height = Some((h - extra).max(border.vertical_axis_sum() + padding.vertical_axis_sum()));
            }
            if let AvailableSpace::Definite(h) = inner_inputs.available_space.height {
                inner_inputs.available_space.height = AvailableSpace::Definite((h - extra).max(0.0));
            }
        }
        let mut output = layout(self, inner_inputs);
        self.fieldset_unconstrained = prev_unconstrained;

        let legend_min_outer_w = legend_out.size.width + ml + mr + border.horizontal_axis_sum() + padding.horizontal_axis_sum();
        if inputs.known_dimensions.width.is_none() && output.size.width < legend_min_outer_w {
            output.size.width = legend_min_outer_w;
        }
        if extra > 0.0 {
            output.size.height = match inputs.known_dimensions.height {
                Some(h) => h,
                None => output.size.height + extra,
            };
            output.baselines.first = output.baselines.first.map(|b| b + extra);
            output.baselines.last = output.baselines.last.map(|b| b + extra);
            output.baselines.inline_last = output.baselines.inline_last.map(|b| b + extra);
            output.baselines.dominant_first = output.baselines.dominant_first.map(|b| b + extra);
            output.baselines.dominant_last = output.baselines.dominant_last.map(|b| b + extra);
            if inputs.run_mode == RunMode::PerformLayout {
                let child_ids: Vec<crate::NodeId> = self.nodes[dom_id]
                    .layout_children
                    .borrow()
                    .as_ref()
                    .map(|c| c.to_vec())
                    .unwrap_or_default();
                for cid in child_ids {
                    let mut l = *self.nodes[cid].unrounded_layout();
                    l.location.y += extra;
                    self.set_unrounded_layout(taffy_node_id(cid), &l);
                }
            }
        }
        if inputs.run_mode == RunMode::PerformLayout {
            let final_inner_w = (output.size.width - border.horizontal_axis_sum() - padding.horizontal_axis_sum()).max(0.0);
            let free = (final_inner_w - legend_out.size.width - ml - mr).max(0.0);
            let rtl = direction == taffy::Direction::Rtl;
            let start_offset = match (legend_justify.map(|j| j.keyword), legend_margin.left.is_none(), legend_margin.right.is_none()) {
                (Some(taffy::AlignItemsKeyword::Center), _, _) => free / 2.0,
                (Some(taffy::AlignItemsKeyword::End | taffy::AlignItemsKeyword::FlexEnd | taffy::AlignItemsKeyword::SelfEnd), _, _) => {
                    if rtl { 0.0 } else { free }
                }
                (Some(taffy::AlignItemsKeyword::Start | taffy::AlignItemsKeyword::FlexStart | taffy::AlignItemsKeyword::SelfStart), _, _) => {
                    if rtl { free } else { 0.0 }
                }
                (_, true, true) => free / 2.0,
                (_, true, false) => free,
                (_, false, true) => 0.0,
                (_, false, false) if rtl => free,
                (_, false, false) => 0.0,
            };
            let box_end = border.top.max(legend_outer_h);
            let ideal_y = (border.top - legend_out.size.height) / 2.0;
            let location = taffy::Point {
                x: border.left + padding.left + ml + start_offset,
                y: ideal_y.clamp(mt, box_end - legend_out.size.height - mb),
            };
            self.set_unrounded_layout(
                legend_taffy_id,
                &taffy::Layout {
                    order: 0,
                    size: legend_out.size,
                    scrollable_overflow_rect: legend_out.scrollable_overflow_rect,
                    scrollbar_size: Size::ZERO,
                    location,
                    padding: legend_padding,
                    border: legend_border,
                    margin: taffy::Rect { left: ml, right: mr, top: mt, bottom: mb },
                },
            );
        }

        // Restore the rendered legend at its original index.
        if let Some(list) = self.nodes[dom_id].layout_children.borrow_mut().as_mut() {
            let idx = legend_idx.min(list.len());
            list.insert(idx, legend_id);
        }
        if inputs.known_dimensions.height.is_none() {
            output.size.height = output.size.height.maybe_clamp(outer_min_h, outer_max_h).max(bp_h + extra);
        }
        output
    }

    /// pyro: a flex or grid container that is the quirky html or body (`quirky_fill_height`): laid out
    /// again at its filled height when its content leaves it shorter (WPT css-flexbox `flexbox_quirks_body`).
    fn quirky_fill_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        layout: impl Fn(&mut Self, taffy::tree::LayoutInput) -> taffy::tree::LayoutOutput,
    ) -> taffy::tree::LayoutOutput {
        let fill = if inputs.sizing_mode == taffy::SizingMode::InherentSize && inputs.known_dimensions.height.is_none() {
            let quirky = self.quirky_fill_height(dom_node_id(node_id), inputs.parent_size);
            let line = self.doc.editable_empty_line_height(dom_node_id(node_id), inputs.parent_size.width);
            match (quirky, line) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            }
        } else {
            None
        };
        let output = layout(self, inputs);
        match fill {
            Some(fill) if output.size.height < fill => layout(
                self,
                taffy::tree::LayoutInput {
                    known_dimensions: Size { height: Some(fill), ..inputs.known_dimensions },
                    ..inputs
                },
            ),
            _ => output,
        }
    }

    /// pyro: an editable flex or grid container without in-flow children "has a line if empty"
    /// (as Blink): its border box is at least one line (its `line-height`) tall in its block axis,
    /// which is the height of its own algorithm (WPT css-flexbox
    /// `flex-container-line-if-empty-vertical-writing-mode`).
    fn editable_empty_line_height(&self, dom_id: crate::NodeId, parent_width: Option<f32>) -> Option<f32> {
        use style::values::computed::font::LineHeight;
        let node = &self.nodes[dom_id];
        let editable = node
            .element_data()?
            .attr(local_name!("contenteditable"))
            .is_some_and(|value| !value.eq_ignore_ascii_case("false"));
        if !editable {
            return None;
        }
        let in_flow = |id: &crate::NodeId| {
            let child = &self.nodes[*id];
            if child.is_text_node() {
                return !child.is_whitespace_node();
            }
            child.primary_styles().is_some_and(|style| {
                style.clone_display() != style::values::specified::box_::Display::None
                    && !style.get_box().position.is_absolutely_positioned()
            })
        };
        if node.children.iter().any(in_flow) {
            return None;
        }
        let style = node.primary_styles()?;
        let font_size = style.slow_clone_font_size().used_size().px();
        let line = match style.clone_line_height() {
            LineHeight::Normal => font_size * 1.2,
            LineHeight::Number(num) => font_size * num.0,
            LineHeight::Length(value) => value.0.px(),
        };
        drop(style);
        let layout_style = node.layout_style();
        // Only an `auto` height grows to the line (its `height` is the box's otherwise), and no
        // higher than its `max-height`.
        if !taffy::CoreStyle::size(&layout_style).height.is_auto() {
            return None;
        }
        let edges = layout_style.padding().resolve_or_zero(parent_width, resolve_calc_value).vertical_axis_sum()
            + layout_style.border().resolve_or_zero(parent_width, resolve_calc_value).vertical_axis_sum();
        let max = {
            use taffy::MaybeResolve as _;
            taffy::CoreStyle::max_size(&layout_style).height.maybe_resolve(None, resolve_calc_value).map(|max| {
                match taffy::CoreStyle::box_sizing(&layout_style) {
                    taffy::BoxSizing::ContentBox => max + edges,
                    taffy::BoxSizing::BorderBox => max.max(edges),
                }
            })
        };
        Some(max.map_or(line + edges, |max| (line + edges).min(max)))
    }

    /// Line height used when an editing host is empty (Blink's `HasLineIfEmpty`): normal uses
    /// the font's normal line height (`ascent + descent + gap`), matching `<div><br></div>`.
    fn empty_editing_host_line_height(&self, dom_id: crate::NodeId) -> Option<f32> {
        use style::device::servo::FontMetricsProvider as _;
        use style::values::computed::font::LineHeight;
        let style = self.nodes[dom_id].primary_styles()?;
        let computed = style.slow_clone_font_size().used_size();
        let font_size = computed.px();
        Some(match style.clone_line_height() {
            LineHeight::Normal => {
                let provider = crate::font_metrics::BlitzFontMetricsProvider {
                    font_ctx: self.font_ctx.clone(),
                };
                provider
                    .normal_line_height(style.get_font(), computed)
                    .map_or(font_size * 1.2, |l| l.px())
            }
            LineHeight::Number(num) => font_size * num.0,
            LineHeight::Length(value) => value.0.px(),
        })
    }

    /// Runs block layout and, for an auto-height empty editing host (e.g. one with only
    /// out-of-flow children), enforces at least one line of content height.
    fn block_or_empty_editing_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::tree::LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
        flow_root: bool,
    ) -> taffy::tree::LayoutOutput {
        let mut output = compute_block_layout(self, node_id, inputs, if flow_root { None } else { block_ctx });
        let dom_id = dom_node_id(node_id);
        if inputs.known_dimensions.height.is_none() && empty_editing_host(&self.nodes, dom_id) {
            let layout_style = self.nodes[dom_id].layout_style();
            if taffy::CoreStyle::size(&layout_style).height.is_auto() {
                let parent_width = inputs.parent_size.width;
                let pb = layout_style.padding().resolve_or_zero(parent_width, resolve_calc_value)
                    + layout_style.border().resolve_or_zero(parent_width, resolve_calc_value);
                let edges = pb.vertical_axis_sum();
                if output.size.height <= edges {
                    if let Some(line) = self.empty_editing_host_line_height(dom_id) {
                        use taffy::MaybeResolve as _;
                        let target = match taffy::CoreStyle::max_size(&layout_style)
                            .height
                            .maybe_resolve(inputs.parent_size.height, resolve_calc_value)
                        {
                            Some(max) => match taffy::CoreStyle::box_sizing(&layout_style) {
                                taffy::BoxSizing::ContentBox => (line + edges).min(max + edges),
                                taffy::BoxSizing::BorderBox => (line + edges).min(max.max(edges)),
                            },
                            None => line + edges,
                        };
                        output.size.height = output.size.height.max(target);
                    }
                }
            }
        }
        output
    }

    /// The layout of a leaf box (text, form controls, replaced elements, hidden boxes), or the
    /// algorithm that lays out the container (see [`Self::dispatch_child_layout`]).
    #[inline(never)]
    fn leaf_layout_or_algorithm(&mut self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> ChildLayout {
        let orthogonal_percent_basis = self.orthogonal_percent_basis_of(dom_node_id(node_id));
        let scale = self.doc.viewport.scale();
        // pyro: the longest option label of a drop-down select (the
        // control's intrinsic width; its options are not laid out).
        let select_label_chars = {
            let n = &self.nodes[dom_node_id(node_id)];
            n.data
                .downcast_element()
                .filter(|el| el.name.local == local_name!("select") && !construct::is_base_select(n))
                .map(|el| {
                let listbox = construct::select_is_listbox(el);
                // pyro: a size-contained select is sized as if it had no options (css-contain-2
                // § 3.1; `size_contained_size` leaves a drop-down to this).
                if n.primary_styles().is_some_and(|styles| {
                    effective_size_containment(&styles)
                        .contains(style::values::computed::Contain::INLINE_SIZE | style::values::computed::Contain::BLOCK_SIZE)
                }) {
                    return (listbox, 0);
                }
                let options = n
                    .children
                    .iter()
                    .map(|&c| &self.nodes[c])
                    .filter(|c| c.data.downcast_element().is_some_and(|e| e.name.local == local_name!("option")));
                let option_label_len = |c: &Node| -> usize {
                    if let Some(label) = c.element_data().and_then(|e| {
                        e.attrs()
                            .iter()
                            .find(|a| a.name.ns == markup5ever::ns!() && a.name.local == local_name!("label"))
                            .map(|a| a.value.as_str())
                            .filter(|v| !v.is_empty())
                    }) {
                        return label.chars().count();
                    }
                    c.text_content().trim().chars().count()
                };
                // pyro: HTML § 15.5.12: a first-child `<button>` in an `appearance: auto` drop-down
                // `<select>` supplies its label (with `<selectedcontent>` substituted by the option).
                if !listbox
                    && let Some(button_id) = construct::base_select_invoker_button_node(n)
                {
                    let mut static_len = 0usize;
                    let mut prev_space = true;
                    let mut has_selectedcontent = false;
                    let mut space_before_sc = false;
                    let mut stack = vec![button_id];
                    while let Some(id) = stack.pop() {
                        let node = &self.nodes[id];
                        if let Some(el) = node.element_data() {
                            if el.name.ns == markup5ever::ns!(html) {
                                if el.name.local == local_name!("script")
                                    || el.name.local == local_name!("style")
                                {
                                    continue;
                                }
                                if &*el.name.local == "selectedcontent" {
                                    has_selectedcontent = true;
                                    space_before_sc = prev_space;
                                    prev_space = false;
                                    continue;
                                }
                            }
                            for &c in node.children.iter().rev() {
                                stack.push(c);
                            }
                        } else if let NodeData::Text(t) = &node.data {
                            for ch in t.content.chars() {
                                if ch.is_ascii_whitespace() {
                                    if !prev_space {
                                        static_len += 1;
                                        prev_space = true;
                                    }
                                } else {
                                    static_len += 1;
                                    prev_space = false;
                                }
                            }
                        }
                    }
                    if !has_selectedcontent {
                        if prev_space && static_len > 0 {
                            static_len -= 1;
                        }
                        return (listbox, static_len);
                    }
                    let opt_len = if n.primary_styles().is_some_and(|styles| {
                        styles.get_ui().field_sizing == style::values::computed::FieldSizing::Content
                    }) {
                        let mut options = options.peekable();
                        let first = options.peek().map(|c| option_label_len(c));
                        let selected = options
                            .find(|c| c.data.downcast_element().is_some_and(|e| e.element_state.contains(style_dom::ElementState::CHECKED)))
                            .map(|c| option_label_len(c));
                        selected.or(first).unwrap_or(0)
                    } else {
                        options.map(option_label_len).max().unwrap_or(0)
                    };
                    if opt_len == 0 && (prev_space || space_before_sc) && static_len > 0 {
                        static_len -= 1;
                    }
                    return (listbox, static_len + opt_len);
                }
                // pyro: `field-sizing: content` sizes a drop-down by the label it shows, the
                // selected option's (the first when none is), not by its longest (CSS UI 4 § 6.2).
                if !listbox
                    && n.primary_styles().is_some_and(|styles| {
                        styles.get_ui().field_sizing == style::values::computed::FieldSizing::Content
                    })
                {
                    let mut options = options.peekable();
                    let first = options.peek().map(|c| option_label_len(c));
                    let selected = options
                        .find(|c| c.data.downcast_element().is_some_and(|e| e.element_state.contains(style_dom::ElementState::CHECKED)))
                        .map(|c| option_label_len(c));
                    return (listbox, selected.or(first).unwrap_or(0));
                }
                let longest = options.map(option_label_len).max().unwrap_or(0);
                (listbox, longest)
            })
        };
        // A drop-down select's text line (its font at `line-height: normal`):
        // the control's baseline is the line's, centred in the content box.
        let select_line = if matches!(select_label_chars, Some((false, _))) {
            let doc = &mut *self.doc;
            let dom_id = dom_node_id(node_id);
            let styles = doc.nodes[dom_id].primary_styles();
            let select_line = styles
                .as_ref()
                .filter(|styles| !styles.get_box().used_containment().contains(style::values::computed::Contain::LAYOUT))
                .and_then(|styles| {
                let parley_style = crate::stylo_to_parley::style(dom_id, styles);
                let mut font_ctx = doc.font_ctx.lock().unwrap();
                let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
                builder.push_text("x");
                let mut layout = builder.build().0;
                layout.break_all_lines(None);
                layout.lines().next().map(|line| *line.metrics())
            });
            // pyro: lay out the selected option's label so blitz-paint can draw it.
            if inputs.run_mode == taffy::RunMode::PerformLayout {
                let built = styles.as_ref().and_then(|styles| {
                    let raw = native_select_selected_label(&doc.nodes, dom_id)?;
                    let transform = text_transform::CaseTransform::from_style(styles);
                    let text = text_transform::TextTransformer::default().transform_alone(&raw, &transform);
                    if text.is_empty() {
                        return None;
                    }
                    let parley_style = crate::stylo_to_parley::style(dom_id, styles);
                    let mut font_ctx = doc.font_ctx.lock().unwrap();
                    let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
                    builder.push_text(&text);
                    let mut layout = builder.build().0;
                    layout.break_all_lines(None);
                    Some(Box::new(crate::node::SelectLabelLayout { text, layout }))
                });
                drop(styles);
                if let Some(el) = doc.nodes[dom_id].element_data_mut() {
                    if let Some(built) = built {
                        el.rare_mut().select_label_layout = Some(built);
                    } else {
                        el.clear_select_label_layout();
                    }
                }
            }
            select_line
        } else {
            None
        };
        // pyro: a text field set in a font whose every glyph is one em wide (an average character
        // width equal to its widest, as Ahem's): Chromium's default width is then exactly `size`
        // ems, rounded up (`size` x average character width, no allowance for a wider glyph:
        // `LayoutTextControlSingleLine::PreferredContentLogicalWidth`), not the 0.5em average
        // the estimate below assumes for text faces. Read on headless Chrome with Ahem at 13.333,
        // 16 and 30px, `size` 1, 2, 10, 20 and 40 (`field-sizing-placeholder-stretch`).
        //
        // This is the one-em, fixed-pitch case of Chromium's general rule (`size` x the font's average
        // character width, plus its allowance for a wider glyph); other fonts are unchanged here. The
        // target for a later general rule, `getBoundingClientRect().width` of an `<input size=N>` with
        // no padding or border on headless Chrome (macOS), at 16px / 30px:
        //   N            1         10          20          40
        //   Helvetica    9 / 17    89 / 167    178 / 334   356 / 668
        //   Times        8 / 15    80 / 150    160 / 300   320 / 600
        //   Courier New  13 / 25   103 / 188   203 / 368   403 / 728
        //   Menlo        15 / 28   105 / 191   205 / 372   405 / 733
        //   Verdana      16 / 30   102 / 192   196 / 372   386 / 732
        //   Ahem         16 / 30   160 / 300   320 / 600   640 / 1200   (what this branch gives)
        // (Arial and `system-ui` give 166 / 312 and 175 / 296 at N=20: the estimate below.)
        let square_input_font = {
            let n = &self.nodes[dom_node_id(node_id)];
            let text_field = n.data.downcast_element().is_some_and(|e| {
                e.name.local == local_name!("input")
                    && e.attr(local_name!("type")).is_none_or(|t| {
                        matches!(
                            t.to_ascii_lowercase().as_str(),
                            "text" | "search" | "tel" | "url" | "email" | "password" | "number" | ""
                        )
                    })
            });
            if text_field {
                let doc = &mut *self.doc;
                let styles = doc.nodes[dom_node_id(node_id)].primary_styles();
                styles.map(|styles| {
                    let parley_style = crate::stylo_to_parley::style(dom_node_id(node_id), &styles);
                    let font_size = styles.slow_clone_font_size().used_size().px();
                    let key = (format!("{:?}", styles.get_font().font_family), font_size.to_bits(), styles.get_font().font_weight.value().to_bits());
                    // (The record is the document's own: a family name means the fonts THIS document
                    // registered, and says nothing about another document's font of the same name.)
                    if let Some(known) = doc.square_fonts.get(&key).copied() {
                        return known;
                    }
                    SQUARE_FONT_SHAPINGS.with(|n| n.set(n.get() + 1));
                    let mut font_ctx = doc.font_ctx.lock().unwrap();
                    let mut advance = |text: &str| {
                        let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
                        builder.push_text(text);
                        let mut layout = builder.build().0;
                        layout.break_all_lines(None);
                        layout.width() / scale
                    };
                    let (narrow, wide) = (advance("i"), advance("W"));
                    drop(font_ctx);
                    let square = font_size > 0.0 && (narrow - wide).abs() < 0.01 && (wide - font_size).abs() < 0.01;
                    if doc.square_fonts.len() > 64 {
                        doc.square_fonts.clear();
                    }
                    doc.square_fonts.insert(key, square);
                    square
                })
            } else {
                None
            }
        };
        // pyro: an editing host with no content keeps one line (Chromium's `HasLineIfEmpty`):
        // the caret's, using Parley's strut height so it matches `<div><br></div>`.
        let empty_editing_host = empty_editing_host(&self.nodes, dom_node_id(node_id));
        let empty_leaf_editing_host = empty_editing_host && {
            let n = &self.nodes[dom_node_id(node_id)];
            n.before().is_none()
                && n.after().is_none()
                && n.children.iter().all(|&c| self.nodes[c].element_data().is_none())
        };
        let empty_host_line_height = empty_leaf_editing_host
            .then(|| self.empty_editing_host_line_height(dom_node_id(node_id)))
            .flatten();
        // pyro: the nonce engine attributes are checked against (`crate::engine_marked`).
        let frames = self.frames.clone();
        let is_layout_child = self.nodes[dom_node_id(node_id)]
            .parent
            .is_some_and(|p| self.is_custom_layout_registered(p));
        let node = &mut self.nodes[dom_node_id(node_id)];

        let font_styles = node.primary_styles().map(|style| {
            use style::values::computed::font::LineHeight;

            let font_size = style.slow_clone_font_size().used_size().px();
            let line_height = match style.clone_line_height() {
                LineHeight::Normal => font_size * 1.2,
                LineHeight::Number(num) => font_size * num.0,
                LineHeight::Length(value) => value.0.px(),
            };

            (font_size, line_height)
        });
        let font_size = font_styles.map(|s| s.0);
        // In system-ui (SF Text on macOS) Chromium's width is
        // exactly ceil(0.525em x size) + round(0.4375em) (measured
        // at 10-16px; SF Display from 20px measures otherwise).
        let system_ui = cfg!(target_os = "macos")
            && node.primary_styles().is_some_and(|s| {
                use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
                match s.get_font().font_family.families.iter().next() {
                    Some(SingleFontFamily::Generic(GenericFontFamily::SystemUi)) => true,
                    Some(SingleFontFamily::FamilyName(name)) => matches!(
                        name.name.as_ref(),
                        "ui-sans-serif" | "-apple-system" | "BlinkMacSystemFont"
                    ),
                    _ => false,
                }
            });
        let resolved_line_height = font_styles.map(|s| s.1);
        let compressible_min_content = if inputs.available_space.width == AvailableSpace::MinContent
            && inputs.parent_size.width.is_none()
            && inputs.known_dimensions.width.is_none()
        {
            let style = node.layout_style();
            let width = style.size().width;
            use taffy::style::ExpandedDimension::{Calc, Percent};
            matches!(width.expand(), Percent(_) | Calc(_)).then(|| {
                let edges = if style.box_sizing() == taffy::BoxSizing::BorderBox {
                    style.padding().resolve_or_zero(None, resolve_calc_value).horizontal_axis_sum()
                        + style.border().resolve_or_zero(None, resolve_calc_value).horizontal_axis_sum()
                } else {
                    0.0
                };
                (width.resolve_or_zero(Some(0.0), resolve_calc_value) - edges).max(0.0)
            })
        } else {
            None
        };

        // pyro: the root `<svg>` of an SVG document keeps usvg's size (see the `Svg` arm below).
        let is_root_element = node.is_root_element();
        let content_sized = node.primary_styles().is_some_and(|style| {
            style.get_ui().field_sizing == style::values::computed::FieldSizing::Content
        });
        let (max_content_w, max_content_h) = {
            let s = node.layout_style();
            (
                s.size().width.tag() == CompactLength::MAX_CONTENT_TAG,
                s.size().height.tag() == CompactLength::MAX_CONTENT_TAG,
            )
        };
        // pyro: the physical axes (width, height) `frame-sizing` sizes from the content: `content-width`,
        // `content-height`, or a logical value in the iframe's own writing mode (see the iframe step below)
        let frame_sizing_axes = node.primary_styles().map_or((false, false), |style| {
            use style::values::computed::FrameSizing;
            let vertical = style.writing_mode.is_vertical();
            match style.get_position().frame_sizing {
                FrameSizing::Auto => (false, false),
                FrameSizing::ContentWidth => (true, false),
                FrameSizing::ContentHeight => (false, true),
                FrameSizing::ContentBlockSize => (vertical, !vertical),
                FrameSizing::ContentInlineSize => (!vertical, vertical),
            }
        });
        match &mut node.data {
            NodeData::Text(data) => {
                // With the new "inline context" architecture all text nodes should be wrapped in an "inline layout context"
                // and should therefore never be measured individually.
                #[cfg(feature = "tracing")]
                tracing::error!(
                    node_id = ?dom_node_id(node_id),
                    data = ?data,
                    "Tried to lay out text node individually",
                );

                #[cfg(not(feature = "tracing"))]
                let _ = data;

                ChildLayout::Done(taffy::LayoutOutput::HIDDEN)
                // unreachable!();

                // compute_leaf_layout(inputs, &node.style, |known_dimensions, available_space| {
                //     let context = TextContext {
                //         text_content: &data.content.trim(),
                //         writing_mode: WritingMode::Horizontal,
                //     };
                //     let font_metrics = FontMetrics {
                //         char_width: 8.0,
                //         char_height: 16.0,
                //     };
                //     text_measure_function(
                //         known_dimensions,
                //         available_space,
                //         &context,
                //         &font_metrics,
                //     )
                // })
            }
            NodeData::Element(element_data) | NodeData::AnonymousBlock(element_data) => {
                // TODO: deduplicate with single-line text input
                if *element_data.name.local == *"textarea" {
                    // pyro: HTML § 4.10.11 "the textarea element": `rows` and `cols` are
                    // non-negative integers greater than zero, else their defaults (2 rows of 20
                    // characters): `rows="-1"` or `rows="0"` is 2 rows, not none.
                    let rows = element_data
                        .attr(local_name!("rows"))
                        .and_then(positive_html_integer)
                        .map_or(2.0, |rows| rows as f32);

                    // pyro: 20 when absent or not a valid positive integer (HTML § 4.10.11 "the
                    // textarea element": the default character width), not a fixed 300px.
                    let cols = Some(
                        element_data
                            .attr(local_name!("cols"))
                            .and_then(positive_html_integer)
                            .map_or(20.0, |cols| cols as f32),
                    );

                    // `field-sizing: content` (or `width`/`height: max-content`) measures the editor's
                    // shaped text (or its placeholder), not the HTML rows/cols hints. Use a private
                    // layout for intrinsic measurement: a min-content probe must not change the editor
                    // that paint and caret geometry share.
                    let mut content_layout = (content_sized || max_content_w || max_content_h)
                        .then(|| {
                            element_data.text_input_data().and_then(|input| {
                                if content_sized {
                                    input.shown_placeholder().map(|p| p.layout.clone())
                                        .or_else(|| input.editor.try_layout().cloned())
                                } else {
                                    input.editor.try_layout().cloned()
                                }
                            })
                        })
                        .flatten();
                    // pyro: classic scrollbars: a textarea's natural width has room for its
                    // vertical scrollbar whether or not it shows (Blink's
                    // `TextAreaIntrinsicInlineSize`), less a gutter its layout reserves already.
                    let scrollbar_room = {
                        let style = node.layout_style();
                        let thickness = taffy::CoreStyle::scrollbar_width(&style);
                        let scrolls = node.primary_styles().is_some_and(|s| {
                            use style::values::computed::Overflow;
                            let o = if s.writing_mode.is_vertical() { s.clone_overflow_x() } else { s.clone_overflow_y() };
                            matches!(o, Overflow::Auto | Overflow::Scroll)
                        });
                        if scrolls { (thickness - taffy::CoreStyle::scrollbar_gutter_size(&style).width).max(0.0) } else { 0.0 }
                    };
                    let mut output = compute_leaf_layout(
                        inputs,
                        &node.layout_style(),
                        resolve_calc_value,
                        |known_size, available_space| {
                            let line_height = resolved_line_height.unwrap_or(16.0);
                            if content_sized {
                                if let Some(layout) = content_layout.as_mut() {
                                    let width = match available_space.width {
                                        taffy::AvailableSpace::Definite(width) => Some(width.max(0.0) * scale),
                                        taffy::AvailableSpace::MinContent => Some(0.0),
                                        taffy::AvailableSpace::MaxContent => None,
                                    };
                                    layout.break_all_lines(width);
                                    return taffy::Size {
                                        width: (layout.width() / scale).max(1.0),
                                        height: (layout.height() / scale).max(line_height),
                                    };
                                }
                                return taffy::Size { width: 1.0, height: line_height };
                            }
                            let cols_char_ratio = if node.primary_styles().is_some_and(|s| {
                                s.get_font()
                                    .font_family
                                    .families
                                    .iter()
                                    .next()
                                    .is_some_and(|f| {
                                        use style::values::computed::font::SingleFontFamily;
                                        matches!(f, SingleFontFamily::FamilyName(name) if str::eq_ignore_ascii_case(&name.name, "ahem"))
                                    })
                            }) {
                                1.0
                            } else {
                                0.6
                            };
                            let default_cols_width =
                                cols.map(|cols| cols * font_size.unwrap_or(16.0) * cols_char_ratio).unwrap_or(300.0);
                            let default_width = compressible_min_content.unwrap_or(default_cols_width + scrollbar_room);
                            let default_height = line_height * rows;
                            if (max_content_w || max_content_h)
                                && let Some(layout) = content_layout.as_mut()
                            {
                                let width = if max_content_w {
                                    layout.break_all_lines(None);
                                    (layout.width() / scale).max(1.0) + scrollbar_room
                                } else {
                                    default_width
                                };
                                let height = if max_content_h {
                                    if !max_content_w {
                                        let wrap_w = known_size.width.unwrap_or(default_cols_width).max(0.0) * scale;
                                        layout.break_all_lines(Some(wrap_w));
                                    }
                                    (layout.lines().count() as f32 * line_height).max(line_height)
                                } else {
                                    default_height
                                };
                                return taffy::Size { width, height };
                            }
                            taffy::Size {
                                width: default_width,
                                height: default_height,
                            }
                        },
                    );
                    if inputs.run_mode == RunMode::PerformLayout {
                        let pb = {
                            let style = node.layout_style();
                            style
                                .padding()
                                .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                                + style
                                    .border()
                                    .resolve_or_zero(inputs.parent_size.width, resolve_calc_value)
                        };
                        // pyro: less its inline-axis scrollbar gutters (classic scrollbars).
                        let gutter = taffy::CoreStyle::scrollbar_gutter_size(&node.layout_style()).width;
                        let content_width = (output.size.width - pb.horizontal_axis_sum() - gutter).max(0.0);
                        let content_height = (output.size.height - pb.vertical_axis_sum()).max(0.0);
                        let suppresses_baseline = node.layout_style().contain().suppresses_baseline();
                        let doc = &mut *self.doc;
                        let scale = doc.viewport.scale();
                        let node = &mut doc.nodes[dom_node_id(node_id)];
                        let style = node.primary_styles().map(|style| style::servo_arc::Arc::clone(&*style));
                        let _is_vertical = style.as_deref().is_some_and(|s| s.writing_mode.is_vertical());
                        if let Some(input) = node
                            .data
                            .downcast_element_mut()
                            .and_then(|el| el.text_input_data_mut())
                        {
                            input.editor.set_width(Some(content_width * scale));
                            let mut font_ctx = doc.font_ctx.lock().unwrap();
                            input.editor.refresh_layout(&mut font_ctx, &mut doc.layout_ctx);
                            input.layout_dirty = false;
                            // pyro: its value shown in its `text-transform` (WPT css-text
                            // `text-transform-upperlower-108`).
                            let display = style.as_deref().and_then(|style| {
                                crate::layout::text_transform::display_text(input.editor.raw_text(), style)
                            });
                            input.editor.set_display_text(display, &mut font_ctx, &mut doc.layout_ctx);
                            drop(font_ctx);
                            // pyro: the placeholder wraps at the same width.
                            if let Some(placeholder) = input.placeholder.as_deref_mut() {
                                placeholder.break_lines(Some(content_width * scale));
                            }
                            // pyro: lines that do not wrap (`white-space: nowrap`, `wrap=off`)
                            // are the control's scrollable overflow: it scrolls to them.
                            let text_width = input.editor.try_layout().map_or(0.0, |layout| layout.width() / scale);
                            // pyro: and lines below its content box (Chrome scrolls a textarea
                            // to them: a classic `overflow: auto` scrollbar shows).
                            let text_height = input.editor.try_layout().map_or(0.0, |layout| layout.height() / scale);
                            // pyro: a textarea's first baseline is its first line's (the placeholder's while
                            // it shows), clamped into its border box as a scroll container's is; it has no
                            // last baseline (Chrome; WPT css-inline `baseline-source-first-textarea-001`, `-003`).
                            if !suppresses_baseline {
                                let wm = style.as_deref().map(|s| s.writing_mode).unwrap_or(style::logical_geometry::WritingMode::empty());
                                let placeholder_metrics = input
                                    .placeholder
                                    .as_deref()
                                    .filter(|_| input.editor.raw_text().is_empty())
                                    .and_then(|placeholder| {
                                        placeholder.layout.lines().next().map(|line| {
                                            let m = line.metrics();
                                            (m.baseline, m.block_max_coord - m.block_min_coord)
                                        })
                                    });
                                let first_metrics = placeholder_metrics.or_else(|| {
                                    input.editor.try_layout().and_then(|layout| {
                                        layout.lines().next().map(|line| {
                                            let m = line.metrics();
                                            (m.baseline, m.block_max_coord - m.block_min_coord)
                                        })
                                    })
                                });
                                if let Some((baseline_px, line_h_px)) = first_metrics {
                                    if !wm.is_vertical() {
                                        let baseline = (pb.top + baseline_px / scale).clamp(0.0, output.size.height);
                                        output.baselines = taffy::Baselines::new(Some(baseline), None);
                                    } else if !wm.is_sideways() {
                                        let line_h = line_h_px / scale;
                                        let dominant = (pb.top + line_h / 2.0).clamp(0.0, output.size.height);
                                        output.baselines = taffy::Baselines {
                                            dominant_first: Some(dominant),
                                            ..taffy::Baselines::new(Some(dominant), None)
                                        };
                                    }
                                }
                            }
                            if text_width > content_width || text_height > content_height + 0.5 {
                                let mut output = output;
                                let overflow = output.scrollable_overflow_rect;
                                let mut rect = overflow.rect();
                                // pyro: in Taffy's logical coordinates, content overflowing into
                                // padding-inline-end / padding-block-end only creates scrollable
                                // overflow when it extends past the padding box itself.
                                rect.right = rect.right.max(pb.left + text_width);
                                rect.bottom = rect.bottom.max(pb.top + text_height);
                                output.scrollable_overflow_rect =
                                    taffy::ScrollableOverflow::new(rect, overflow.is_reversed());
                                return ChildLayout::Done(output);
                            }
                        }
                    }
                    return ChildLayout::Done(output);
                }

                // pyro: a drop-down select is an atomic box: its
                // longest option's label (about half an em per character)
                // plus the arrow, and, as Chromium's menu list, a line of
                // the control's font (`line-height: normal`) plus 2px tall,
                // the line half of that lower (rounded down), its baseline
                // the select's. Chromium's own control font (the UA's
                // `system-ui, sans-serif` here) is a pixel shorter than
                // `system-ui`: 1px there. Without this it had no box at all
                // (its options are hidden).
                if let Some((false, chars)) = select_label_chars {
                    // pyro: an open customizable select's picker (`construct::is_open_base_select`).
                    let open_picker = construct::is_open_base_select(node);
                    let font_size = font_size.unwrap_or(13.333);
                    let style = node.layout_style();
                    let line_height = select_line.map(|line| line.line_height / scale);
                    let extra = if node.primary_styles().is_some_and(|st| {
                        *st.get_box().get_appearance() == style::computed_values::appearance::T::None
                    }) {
                        0.0
                    } else if node.primary_styles().is_some_and(|st| {
                        use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
                        let list = &st.get_font().font_family.families;
                        let names: Vec<_> = list.iter().collect();
                        matches!(
                            names.as_slice(),
                            [SingleFontFamily::Generic(GenericFontFamily::SystemUi), SingleFontFamily::Generic(GenericFontFamily::SansSerif)]
                        )
                    }) {
                        1.0
                    } else {
                        2.0
                    };
                    let mut content = taffy::Size {
                        width: compressible_min_content.unwrap_or_else(|| (chars as f32 * 0.5 * font_size + 21.0).ceil()),
                        height: line_height.map_or((font_size * 1.25).ceil(), |h| h + extra),
                    };
                    // pyro: a size-contained drop-down is as large as its `contain-intrinsic-size` in an
                    // axis where that is a length (or the last remembered size it takes), the size of
                    // the empty select in one where it is `none` (css-sizing-4 § 4.1; WPT css-sizing
                    // `contain-intrinsic-size-032`, `auto-007`). A vertical one is left as it was.
                    if let Some(styles) = node.primary_styles().filter(|styles| !styles.writing_mode.is_vertical()) {
                        use style::values::computed::Contain;
                        use style::values::generics::box_::ContainIntrinsicSize;
                        if node_size_containment(node, &styles).contains(Contain::INLINE_SIZE | Contain::BLOCK_SIZE) {
                            let position = styles.get_position();
                            let axis = |size: &style::values::computed::ContainIntrinsicSize, width: bool| {
                                match (remembered_intrinsic_size(node, &styles, width), size) {
                                    (Some(remembered), _) => Some(remembered),
                                    (None, ContainIntrinsicSize::Length(length) | ContainIntrinsicSize::AutoLength(length)) => {
                                        Some(length.0.px())
                                    }
                                    (None, _) => None,
                                }
                            };
                            if let Some(width) = axis(&position.contain_intrinsic_width, true) {
                                content.width = width;
                            }
                            if let Some(height) = axis(&position.contain_intrinsic_height, false) {
                                content.height = height;
                            }
                        }
                    }
                    let mut output =
                        compute_leaf_layout(inputs, &style, resolve_calc_value, |_known_size, _available_space| content);
                    // pyro: a width the preferred aspect ratio gives is no narrower than the
                    // content's while `min-width` is `auto` (the automatic minimum size,
                    // css-sizing-4 § 5.1; WPT css-sizing `aspect-ratio/select-element-001`).
                    if inputs.known_dimensions.width.is_none()
                        && taffy::CoreStyle::aspect_ratio(&style).is_some()
                        && taffy::CoreStyle::size(&style).width.is_auto()
                        && taffy::CoreStyle::min_size(&style).width.is_auto()
                    {
                        let parent = inputs.parent_size.width;
                        let inset = style.padding().resolve_or_zero(parent, resolve_calc_value).horizontal_axis_sum()
                            + style.border().resolve_or_zero(parent, resolve_calc_value).horizontal_axis_sum();
                        let width = content.width + inset;
                        if width > output.size.width {
                            let wider = taffy::tree::LayoutInput {
                                // (Its height stays the one its own `height` or the ratio gave.)
                                known_dimensions: taffy::Size { width: Some(width), height: Some(output.size.height) },
                                ..inputs
                            };
                            output = compute_leaf_layout(wider, &style, resolve_calc_value, |_known_size, _available_space| content);
                        }
                    }
                    // pyro: layout containment leaves it no baseline (css-contain-2 § 3.2; WPT
                    // css-contain `contain-layout-suppress-baseline-002`).
                    if let Some(line) = select_line.filter(|_| !style.contain().suppresses_baseline()) {
                        let parent = inputs.parent_size.width;
                        let padding = style.padding().resolve_or_zero(parent, resolve_calc_value);
                        let border = style.border().resolve_or_zero(parent, resolve_calc_value);
                        let content_height = output.size.height - padding.vertical_axis_sum() - border.vertical_axis_sum();
                        let free = content_height - line.line_height / scale;
                        let align_content = taffy::BlockContainerStyle::align_content(&style);
                        let offset = if align_content.keyword() == taffy::AlignContentKeyword::Normal {
                            (free / 2.0).floor().max(0.0)
                        } else {
                            taffy::compute_block_align_content_offset(align_content, free)
                        };
                        let baseline = padding.top + border.top + offset + line.baseline / scale;
                        output.baselines = taffy::Baselines::new(Some(baseline), Some(baseline));
                    }
                    if open_picker {
                        drop(style);
                        self.lay_out_select_picker(dom_node_id(node_id), inputs, &mut output);
                    }
                    return ChildLayout::Done(output);
                }

                if *element_data.name.local == *"input" {
                    let is_switch_attr = element_data.attrs().iter().any(|a| &*a.name.local == "switch");
                    match construct::input_type_keyword(element_data.attr(local_name!("type"))) {
                        // if the input type is hidden, hide it
                        Some("hidden") => {
                            return ChildLayout::Done(taffy::LayoutOutput::HIDDEN);
                        }
                        // pyro: a checkbox or radio is 13x13 by nature (Blink's theme size), not by
                        // the UA sheet's `width`/`height`: a flex parent stretches it and a percentage
                        // sizes it (WPT css-flexbox `stretch-flex-item-checkbox-input`). The 13x13 is the
                        // border box: the content is what padding and border leave of it (the UA sheet's
                        // `input` padding and border would otherwise make a checkbox 21x19 and a radio 17x15).
                        // pyro: a range is 129x16 by nature (Blink's slider theme size), as its
                        // border box (blitz-paint `draw_bar_widget` paints it).
                        kind @ Some("checkbox" | "radio" | "range") => {
                            // `appearance: none` leaves a checkbox or radio no natural size (Chrome: 0x0).
                            let appearance = node.primary_styles().map(|s| *s.get_box().get_appearance());
                            let none = appearance == Some(style::computed_values::appearance::T::None);
                            let base = appearance == Some(style::computed_values::appearance::T::Base);
                            // pyro: when `appearance: none` or `base` has `::before`/`::checkmark`/`::after`
                            // layout children, lay them out as normal CSS content rather than an empty leaf.
                            if (none || base)
                                && kind != Some("range")
                                && node.layout_children.borrow().as_ref().is_some_and(|c| !c.is_empty())
                            {
                                use style::values::specified::box_::DisplayInside;
                                return match node.primary_styles().map(|s| s.clone_display().inside()) {
                                    Some(DisplayInside::Flex) => {
                                        let is_col = node.is_column_flex_container();
                                        #[cfg(feature = "writing-mode")]
                                        {
                                            self.current_align_axis_is_inline = is_col;
                                        }
                                        let _ = is_col;
                                        ChildLayout::Flex
                                    }
                                    Some(DisplayInside::Grid) => ChildLayout::Grid,
                                    _ => ChildLayout::Block,
                                };
                            }
                            let style = node.layout_style();
                            let parent = inputs.parent_size.width;
                            let padding = style.padding().resolve_or_zero(parent, resolve_calc_value);
                            let border = style.border().resolve_or_zero(parent, resolve_calc_value);
                            let is_switch = kind == Some("checkbox") && is_switch_attr;
                            let (w, h): (f32, f32) = match kind {
                                Some("range") => (129.0, 16.0),
                                _ if none => (0.0, 0.0),
                                _ if is_switch => (26.0, 14.0),
                                _ => (13.0, 13.0),
                            };
                            // pyro: scaled by CSS `zoom` (the theme size is in the element's own px; WPT
                            // css-viewport `zoom/widget`).
                            let zoom: f32 = node.primary_styles().map_or(1.0, |style| style.effective_zoom.value());
                            let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
                            let (w, h) = (w * zoom, h * zoom);
                            // pyro: a range whose `width` is a percentage has no
                            // min-content width (Blink, as its text controls; CSS Sizing 3
                            // § 5.2.1 compressible; WPT css-sizing `range-percent-intrinsic-size-1`):
                            // measured with no basis for the percentage in a definite space (a
                            // shrink-to-fit inline formatting context), it fits that space.
                            let percent_width = kind == Some("range")
                                && inputs.known_dimensions.width.is_none()
                                && style.size().width.into_raw().uses_percentage();
                            let w = match inputs.available_space.width {
                                AvailableSpace::MinContent if percent_width => 0.0,
                                AvailableSpace::Definite(space) if percent_width && inputs.parent_size.width.is_none() => {
                                    w.min(space.max(padding.horizontal_axis_sum() + border.horizontal_axis_sum()))
                                }
                                _ => w,
                            };
                            let percent_height = kind == Some("range")
                                && inputs.known_dimensions.height.is_none()
                                && (style.size().height.into_raw().uses_percentage()
                                    || style.max_size().height.into_raw().uses_percentage());
                            let h = match inputs.available_space.height {
                                AvailableSpace::MinContent if percent_height && inputs.parent_size.height.is_some() => 0.0,
                                AvailableSpace::Definite(space) if percent_height && inputs.parent_size.height.is_none() => {
                                    h.min(space.max(padding.vertical_axis_sum() + border.vertical_axis_sum()))
                                }
                                _ => h,
                            };
                            // pyro: `min-width`/`min-height: min-content` / `max-content` floor it at that size,
                            // whatever its `max-*` (the minimum wins; the keyword is no `min_size`): its natural
                            // size, none for the min-content size of a percentage size (WPT css-sizing
                            // `range-percent-intrinsic-size-1`, `range-percent-intrinsic-size-2`)
                            let keyword_min_width = match taffy::BlockItemStyle::min_size_keyword(&style).width.tag() {
                                CompactLength::MIN_CONTENT_TAG if kind == Some("range") && !style.size().width.into_raw().uses_percentage() => Some(w),
                                CompactLength::MAX_CONTENT_TAG if kind == Some("range") => Some(w),
                                _ => None,
                            };
                            let keyword_min_height = match taffy::BlockItemStyle::min_size_keyword(&style).height.tag() {
                                CompactLength::MIN_CONTENT_TAG
                                    if kind == Some("range")
                                        && !style.size().height.into_raw().uses_percentage()
                                        && !style.max_size().height.into_raw().uses_percentage() =>
                                {
                                    Some(h)
                                }
                                CompactLength::MAX_CONTENT_TAG if kind == Some("range") => Some(h),
                                _ => None,
                            };
                            let natural = taffy::Size {
                                width: compressible_min_content.filter(|_| kind == Some("range")).unwrap_or_else(|| {
                                    (w - padding.horizontal_axis_sum() - border.horizontal_axis_sum()).max(0.0)
                                }),
                                height: (h - padding.vertical_axis_sum() - border.vertical_axis_sum()).max(0.0),
                            };
                            let mut out = compute_leaf_layout(
                                inputs,
                                &style,
                                resolve_calc_value,
                                |_known_size, _available_space| natural,
                            );
                            // (Also over a known width: the leaf layout clamps one by `max-width`, and inline
                            // layout hands an atomic inline with a keyword minimum its bounded width as one.
                            // Not over one an aspect ratio gave: block layout resolves the keyword against
                            // that ratio, CSS Sizing 4 § 5.1.)
                            let known_from_ratio = inputs.known_dimensions.width.is_some() && style.aspect_ratio().is_some();
                            if let Some(min) = keyword_min_width.filter(|_| !known_from_ratio) {
                                out.size.width = out.size.width.max(min);
                            }
                            let known_from_ratio_h = inputs.known_dimensions.height.is_some() && style.aspect_ratio().is_some();
                            if let Some(min) = keyword_min_height.filter(|_| !known_from_ratio_h) {
                                out.size.height = out.size.height.max(min);
                            }
                            return ChildLayout::Done(out);
                        }
                        // pyro: a number field too (it was laid out as an empty box; WPT css-pseudo
                        // `placeholder-input-number`); `size` does not apply to it.
                        kind @ (None
                        | Some(
                            "text" | "password" | "email" | "tel" | "url" | "search" | "time" | "number" | "date"
                                | "month" | "week" | "datetime-local",
                        )) => {
                            // Chromium's intrinsic width: `size` (default 20) average
                            // characters plus a max-char allowance, about
                            // (size / 2 + 0.4)em (166px for 16px Arial). It does not
                            // shrink to the available space: inputs keep it in flex rows
                            // unless given `min-width: 0`.
                            let size = element_data
                                .attr(local_name!("size"))
                                .filter(|_| !matches!(kind, Some("number" | "date" | "month" | "week" | "time" | "datetime-local")))
                                .and_then(|val| val.trim().parse::<u32>().ok())
                                .filter(|&size| size > 0)
                                .unwrap_or(20) as f32;
                            let font_size = font_size.unwrap_or(13.333);
                            let width = if square_input_font == Some(true) {
                                (size * font_size).ceil()
                            } else if system_ui && font_size < 20.0 {
                                (0.525 * font_size * size).ceil() + (0.4375 * font_size).round()
                            } else {
                                (size * 0.5 + 0.4) * font_size
                            };
                            let line = element_data
                                .text_input_data()
                                .and_then(|input| input.editor.try_layout())
                                .and_then(|layout| layout.lines().next())
                                .map(|line| *line.metrics());
                            // pyro: `field-sizing: content` (CSS UI 4 § 6.2) sizes a text field to
                            // its shaped content, the shown placeholder when the value is empty, at
                            // least a caret wide; the `size` attribute no longer counts. (Only the
                            // types that show their text as typed: not the date and time fields.)
                            let content_text = content_sized
                                && matches!(
                                    kind,
                                    None | Some("text" | "password" | "email" | "tel" | "url" | "search" | "number")
                                );
                            let max_content_width = max_content_w
                                && matches!(
                                    kind,
                                    None | Some("text" | "password" | "email" | "tel" | "url" | "search" | "number")
                                );
                            let shown = (content_text || max_content_width)
                                .then(|| {
                                    element_data.text_input_data().and_then(|input| match input.shown_placeholder().filter(|_| content_text) {
                                        Some(placeholder) => {
                                            // (A private copy broken at its own line breaks only: the
                                            // placeholder the control paints keeps its wrapping.)
                                            let mut layout = placeholder.layout.clone();
                                            layout.break_all_lines(None);
                                            let height = layout
                                                .lines()
                                                .next()
                                                .map_or(layout.height(), |line| line.metrics().line_height);
                                            Some((layout.width() / scale, height / scale))
                                        }
                                        None => input.editor.try_layout().map(|layout| (layout.full_width() / scale, 0.0)),
                                    })
                                })
                                .flatten();
                            let style = node.layout_style();
                            let contribution_width = if content_text || max_content_width {
                                shown.map_or(1.0, |(text_width, _)| text_width.max(1.0))
                            } else {
                                compressible_min_content.unwrap_or(width)
                            };
                            // pyro: as tall as its text's line, which is `normal`
                            // for a line height of no more than the font size (HTML rendering:
                            // `line-height` smaller than `normal` behaves as `normal`, matching
                            // `resolved_line_height` for `LineHeight::Normal`; WPT `input-line-height.html`).
                            let line_height = if node.primary_styles().is_some_and(|s| {
                                matches!(
                                    *s.get_box().get_appearance(),
                                    style::computed_values::appearance::T::Base
                                        | style::computed_values::appearance::T::None
                                ) && construct::input_line_is_normal(&s)
                            }) {
                                line.map(|m| m.line_height / scale).or(resolved_line_height)
                            } else if node.primary_styles().is_some_and(|s| construct::input_line_is_normal(&s)) {
                                Some(font_size * 1.2)
                            } else {
                                resolved_line_height
                            };
                            // pyro: a content-sized field is as tall as the taller of its own line
                            // and its shown placeholder's (a larger placeholder grows it, a smaller
                            // one does not: WPT html/rendering/widgets `field-sizing-input-text`).
                            let line_height = match shown {
                                Some((_, placeholder_height)) if placeholder_height > 0.0 => {
                                    Some(line_height.unwrap_or(16.0).max(placeholder_height))
                                }
                                _ => line_height,
                            };
                            let mut output = compute_leaf_layout(
                                inputs,
                                &style,
                                resolve_calc_value,
                                |_known_size, _available_space| taffy::Size {
                                    width: contribution_width,
                                    height: line_height.unwrap_or(16.0),
                                },
                            );
                            // Its baseline is its text's, the line centred in the content
                            // box (Chromium), not its bottom edge.
                            // (None with layout containment.)
                            if let Some(line) = line.filter(|_| !style.contain().suppresses_baseline()) {
                                let parent = inputs.parent_size.width;
                                let padding = style.padding().resolve_or_zero(parent, resolve_calc_value);
                                let border = style.border().resolve_or_zero(parent, resolve_calc_value);
                                let content_top = padding.top + border.top;
                                let content_height =
                                    output.size.height - content_top - padding.bottom - border.bottom;
                                let (line_height, baseline) = (line.line_height / scale, line.baseline / scale);
                                let baseline = content_top + (content_height - line_height) / 2.0 + baseline;
                                output.baselines = taffy::Baselines::new(Some(baseline), Some(baseline));
                            }
                            return ChildLayout::Done(output);
                        }
                        _ => {}
                    }
                }

                if is_replaced(element_data) {
                    // Width/height attributes are presentational hints mapped to the CSS
                    // width/height properties by
                    // `synthesize_presentational_hints_for_legacy_attributes`, so they
                    // are already part of the style. They are only read here for the
                    // elements whose attributes determine their *intrinsic* size
                    // (canvas, and custom widgets on canvas tags).
                    // pyro: a canvas's are unsigned integers (HTML's rules for parsing
                    // non-negative integers: `40px` is 40); other elements' keep their numbers.
                    let is_canvas = element_data.name.local == local_name!("canvas");
                    let parse_attr = |val: &str| {
                        if is_canvas { parse_non_negative_integer(val).map(|v| v as f32) } else { val.parse::<f32>().ok() }
                    };
                    let attr_size = taffy::Size {
                        width: element_data.attr(local_name!("width")).and_then(parse_attr),
                        height: element_data.attr(local_name!("height")).and_then(parse_attr),
                    };

                    // Get the element's intrinsic dimensions and default object size
                    let (intrinsic_sizes, default_object_size) = match &element_data.special_data {
                        SpecialElementData::Image(image_data) => match &**image_data {
                            ImageData::Raster(image) => {
                                let (dx, dy) = image.shown_density(false);
                                let (width, height) = (image.width as f32 / dx, image.height as f32 / dy);
                                (
                                    IntrinsicSizes {
                                        width: Some(width),
                                        height: Some(height),
                                        ratio: Some(width / height),
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            }
                            #[cfg(feature = "svg")]
                            ImageData::InlineSvgPending(dims) => {
                                let mut width = dims.intrinsic_width();
                                let mut height = dims.intrinsic_height();
                                let ratio = if is_root_element {
                                    if width.is_none()
                                        && height.is_none()
                                        && let (Some(w), Some(h)) = (inputs.parent_size.width, inputs.parent_size.height)
                                    {
                                        width = Some(w);
                                        height = Some(h);
                                        None
                                    } else {
                                        if width.is_none() && height.is_none() && dims.viewbox_aspect_ratio().is_none() {
                                            width = Some(100.0);
                                            height = Some(100.0);
                                        }
                                        Some(dims.aspect_ratio())
                                    }
                                } else {
                                    match (width, height) {
                                        (Some(width), Some(height)) if width > 0.0 && height > 0.0 => {
                                            Some(width / height)
                                        }
                                        _ => dims.viewbox_aspect_ratio(),
                                    }
                                };
                                (IntrinsicSizes { width, height, ratio }, DEFAULT_OBJECT_SIZE)
                            }
                            #[cfg(feature = "svg")]
                            ImageData::Svg(svg) => {
                                // pyro: an SVG's natural width and height are its root's
                                // absolute `width` and `height`, and its ratio theirs or else its
                                // `viewBox`'s; what it does not declare it does not have, and the
                                // default object size (300x150) stands in, as in browsers (usvg's
                                // resolved size of an SVG without them stood in before). Not for
                                // the root `<svg>` of an SVG document, which fills the viewport in
                                // browsers: it keeps usvg's size until that is done.
                                let dpr = if svg.density > 0.0 { svg.density } else { 1.0 };
                                let mut width = svg.intrinsic_width().map(|w| w / dpr);
                                let mut height = svg.intrinsic_height().map(|h| h / dpr);
                                let ratio = if is_root_element {
                                    // pyro: a root `<svg>` with neither an absolute `width` nor an
                                    // absolute `height` (100% by default) fills the viewport, the
                                    // initial containing block, as in browsers (Chrome: 800x600, not
                                    // usvg's size stretched to the width by its ratio, 800x800; WPT
                                    // css-masking clip-path-svg-content/*, mask-svg-content/*, whose
                                    // overflow showed with classic scrollbars).
                                    if width.is_none()
                                        && height.is_none()
                                        && let (Some(w), Some(h)) = (inputs.parent_size.width, inputs.parent_size.height)
                                    {
                                        width = Some(w);
                                        height = Some(h);
                                        None
                                    } else {
                                        if width.is_none() && height.is_none() && svg.viewbox_aspect_ratio().is_none() {
                                            let size = svg.tree.size();
                                            width = Some(size.width());
                                            height = Some(size.height());
                                        }
                                        Some(svg.aspect_ratio())
                                    }
                                } else {
                                    match (width, height) {
                                        (Some(width), Some(height)) if width > 0.0 && height > 0.0 => {
                                            Some(width / height)
                                        }
                                        _ => svg.viewbox_aspect_ratio(),
                                    }
                                };
                                (IntrinsicSizes { width, height, ratio }, DEFAULT_OBJECT_SIZE)
                            }
                            // pyro: a `<video>` whose poster did not load
                            // keeps the default object size.
                            ImageData::None
                                if element_data.name.local == local_name!("video") =>
                            {
                                tag_intrinsic_sizes(element_data, attr_size)
                            }
                            ImageData::None => (IntrinsicSizes::default(), taffy::Size::ZERO),
                        },
                        SpecialElementData::SubDocument(sub_doc)
                            if matches!(&*element_data.name.local, "embed" | "object") =>
                        {
                            if let Some(sizes) = replaced::subdoc_svg_intrinsic_sizes(sub_doc.as_ref()) {
                                (sizes, DEFAULT_OBJECT_SIZE)
                            } else {
                                tag_intrinsic_sizes(element_data, attr_size)
                            }
                        }
                        SpecialElementData::Canvas(_)
                        | SpecialElementData::SubDocument(_)
                        | SpecialElementData::None => {
                            let stylo_guard = element_data.stylo_element_data.get();
                            let style_ref = stylo_guard.as_ref().and_then(|d| d.styles.get_primary()).map(|s| &**s);
                            if element_data.content_cross_fade()
                                && let Some(cf) = style_ref.and_then(crate::util::content_cross_fade)
                                && let Some((w, h)) = cross_fade_natural_size(cf, element_data.content_cross_fade_images(), style_ref)
                            {
                                (IntrinsicSizes { width: Some(w), height: Some(h), ratio: Some(w / h) }, DEFAULT_OBJECT_SIZE)
                            } else if let Some((w, h)) = element_data.canvas_data().and_then(|c| c.placeholder_size) {
                                let (w, h) = (w as f32, h as f32);
                                (
                                    IntrinsicSizes {
                                        width: Some(w),
                                        height: Some(h),
                                        ratio: (w > 0.0 && h > 0.0).then_some(w / h),
                                    },
                                    DEFAULT_OBJECT_SIZE,
                                )
                            } else {
                                tag_intrinsic_sizes(element_data, attr_size)
                            }
                        }
                        #[cfg(feature = "custom-widget")]
                        SpecialElementData::CustomWidget(widget_data) => {
                            let (fallback, default_object_size) =
                                tag_intrinsic_sizes(element_data, attr_size);
                            // A canvas's content attributes determine its intrinsic size,
                            // overriding the widget-reported one; the widget-reported size
                            // in turn overrides the tag's fallback.
                            let attr_intrinsic =
                                if *element_data.name.local == local_name!("canvas") {
                                    attr_size
                                } else {
                                    taffy::Size::NONE
                                };
                            let attr_ratio = match (attr_intrinsic.width, attr_intrinsic.height) {
                                (Some(w), Some(h)) => Some(w / h),
                                _ => None,
                            };
                            let widget_sizes = widget_data.widget.intrinsic_sizes();
                            (
                                IntrinsicSizes {
                                    width: attr_intrinsic
                                        .width
                                        .or(widget_sizes.width)
                                        .or(fallback.width),
                                    height: attr_intrinsic
                                        .height
                                        .or(widget_sizes.height)
                                        .or(fallback.height),
                                    ratio: attr_ratio.or(widget_sizes.ratio).or(fallback.ratio),
                                },
                                default_object_size,
                            )
                        }
                        _ => unreachable!(),
                    };

                    // pyro: an image (`<img>` or `<input type=image>`)
                    // the embedder has loaded but Blitz has not (yet) reports
                    // its natural size through the render tree's state
                    // attribute (`natural=W,H`).
                    let loaded = matches!(&element_data.special_data, SpecialElementData::Image(d) if !matches!(&**d, ImageData::None));
                    let is_image = *element_data.name.local == *"img"
                        || is_image_input(element_data)
                        || replaced::is_image_object(element_data);
                    // A `<video>` with known metadata is sized by its video
                    // track, whatever its poster's size.
                    let is_video = element_data.name.local == local_name!("video");
                    // pyro: `ReplacedContext::svg_root`.
                    let svg_root = element_data.name.local == local_name!("svg");
                    // The token is the density-corrected natural size (a `srcset` candidate's `2x`),
                    // which a loaded raster image's pixel size is not.
                    let raster = matches!(&element_data.special_data, SpecialElementData::Image(d) if matches!(&**d, ImageData::Raster(_)));
                    // pyro: a loaded SVG image takes it too: HTML's density-corrected intrinsic width and
                    // height (`<img srcset="a.svg 2x">`) are the image's own dimensions divided by the
                    // density, which the SVG's own intrinsic size does not know. The token is only there
                    // when the SVG states a dimension (the embedder parsed it).
                    #[cfg(feature = "svg")]
                    let svg_image = matches!(&element_data.special_data, SpecialElementData::Image(d) if matches!(&**d, ImageData::Svg(_) | ImageData::InlineSvgPending(_)));
                    #[cfg(not(feature = "svg"))]
                    let svg_image = false;
                    // The token also carries the default object size's 300 or 150 for the dimension the SVG
                    // leaves out, and the SVG's ratio exists only with a `viewBox` or both dimensions: so a
                    // loaded SVG takes the token's value only for a dimension its own intrinsic size has,
                    // and keeps its own ratio (`<svg width=200>` with no `viewBox` has no ratio: an `<img
                    // width=100>` of it is 150 tall, not 75; WPT html/rendering svg-embedded-sizing).
                    let snap_svg_px = |px: f32| if px.round() > 0.0 && (px - px.round()).abs() < 1e-4 { px.round() } else { px };
                    let (intrinsic_sizes, default_object_size) = match pyro_natural_size(element_data) {
                        Some((width, height)) if svg_image && is_image && loaded && !raster => (
                            IntrinsicSizes {
                                width: intrinsic_sizes.width.map(|_| snap_svg_px(width)),
                                height: intrinsic_sizes.height.map(|_| snap_svg_px(height)),
                                ratio: intrinsic_sizes.ratio,
                            },
                            default_object_size,
                        ),
                        Some((width, height)) if (is_video && !loaded) || (is_image && (!loaded || raster)) => (
                            IntrinsicSizes {
                                width: Some(width),
                                height: Some(height),
                                ratio: (height > 0.0).then_some(width / height),
                            },
                            DEFAULT_OBJECT_SIZE,
                        ),
                        _ if is_image
                            && !loaded
                            && element_data.content_image().is_none()
                            && (element_data.image_failed() || is_image_input(element_data))
                            && element_data.attr(local_name!("alt")).is_none() =>
                        {
                            // HTML rendering: a broken <img> or unloaded <input type=image> with
                            // no `alt` attribute displays a broken-image icon (16x16), unlike
                            // `alt=""` which has intrinsic size 0.
                            (
                                intrinsic_sizes,
                                taffy::Size {
                                    width: 16.0,
                                    height: 16.0,
                                },
                            )
                        }
                        _ => (intrinsic_sizes, default_object_size),
                    };

                    // pyro: an iframe of `frame-sizing: content-height` (`content-width`, or a logical value)
                    // showing a responsively embedded document takes its content's size on that axis
                    // (css-sizing-4; the size, width and height, comes from pyro through the render tree's
                    // `data-pyro-frame-content-size`; WPT css-sizing `responsive-iframe/*`). The other axis
                    // keeps the default object size.
                    let (intrinsic_sizes, default_object_size) = match element_data
                        .reserved_attr("data-pyro-frame-content-size")
                        .filter(|_| crate::engine_marked(&frames.nonce, element_data))
                        .and_then(|value| {
                            let (width, height) = value.split_once(',')?;
                            Some((width.parse::<f32>().ok()?, height.parse::<f32>().ok()?))
                        }) {
                        Some((width, height))
                            if element_data.name.local == local_name!("iframe")
                                && (frame_sizing_axes.0 || frame_sizing_axes.1) =>
                        {
                            (
                                IntrinsicSizes {
                                    width: frame_sizing_axes.0.then_some(width.max(0.0)),
                                    height: frame_sizing_axes.1.then_some(height.max(0.0)),
                                    ratio: None,
                                },
                                default_object_size,
                            )
                        }
                        _ => (intrinsic_sizes, default_object_size),
                    };

                    // pyro: an image of generated content or of the element's `content` at the
                    // resolution of its `image-set()` option.
                    let intrinsic_sizes = match element_data.content_image() {
                        Some((_, density)) if raster && *density > 0.0 && *density != 1.0 => IntrinsicSizes {
                            width: intrinsic_sizes.width.map(|w| w / density),
                            height: intrinsic_sizes.height.map(|h| h / density),
                            ratio: intrinsic_sizes.ratio,
                        },
                        _ => intrinsic_sizes,
                    };

                    // pyro: `image-orientation: none`: a raster image whose EXIF orientation turned
                    // it a quarter has its sides as stored.
                    let quarter_turned = matches!(&element_data.special_data,
                        SpecialElementData::Image(image) if matches!(&**image,
                            ImageData::Raster(raster) if (5..=8).contains(&raster.orientation)));
                    let intrinsic_sizes = if quarter_turned
                        && node.primary_styles().is_some_and(|style| crate::util::image_unoriented(&style))
                    {
                        IntrinsicSizes {
                            width: intrinsic_sizes.height,
                            height: intrinsic_sizes.width,
                            ratio: intrinsic_sizes.ratio.map(|ratio| 1.0 / ratio),
                        }
                    } else {
                        intrinsic_sizes
                    };

                    // pyro: `object-view-box`: the view box is the content's natural size.
                    let intrinsic_sizes = match (intrinsic_sizes.width, intrinsic_sizes.height, node.primary_styles()) {
                        (Some(width), Some(height), Some(style)) => {
                            match crate::util::object_view_box(&style, width, height) {
                                Some((_, _, view_width, view_height)) => IntrinsicSizes {
                                    width: Some(view_width),
                                    height: Some(view_height),
                                    ratio: Some(view_width / view_height),
                                },
                                None => intrinsic_sizes,
                            }
                        }
                        _ => intrinsic_sizes,
                    };

                    #[cfg(feature = "writing-mode")]
                    let (intrinsic_sizes, default_object_size) =
                        if node.writing_mode().is_vertical() {
                            // Intrinsic sizes are physical; the element's algorithm runs in its own writing mode
                            (
                                crate::layout::replaced::IntrinsicSizes {
                                    width: intrinsic_sizes.height,
                                    height: intrinsic_sizes.width,
                                    ratio: intrinsic_sizes.ratio.map(|ratio| 1.0 / ratio),
                                },
                                default_object_size.transpose(),
                            )
                        } else {
                            (intrinsic_sizes, default_object_size)
                        };

                    let mut intrinsic_sizes = intrinsic_sizes;
                    let mut default_object_size = default_object_size;
                    // pyro: CSS `zoom` scales the natural size of a replaced element (an image of 1x1
                    // is 4x4 in a `zoom: 4` box, a canvas's default 300x150 too; the ratio stays;
                    // WPT cssom-view `image-x-y-zoom`).
                    let zoom: f32 = node.primary_styles().map_or(1.0, |style| style.effective_zoom.value());
                    if zoom != 1.0 && zoom.is_finite() && zoom > 0.0 {
                        intrinsic_sizes.width = intrinsic_sizes.width.map(|w| w * zoom);
                        intrinsic_sizes.height = intrinsic_sizes.height.map(|h| h * zoom);
                        default_object_size = taffy::Size {
                            width: default_object_size.width * zoom,
                            height: default_object_size.height * zoom,
                        };
                    }
                    if let Some(styles) = node.primary_styles() {
                        use style::values::computed::Contain;
                        use style::values::generics::box_::ContainIntrinsicSize;
                        let contain = node_size_containment(node, &styles);
                        if contain.contains(Contain::INLINE_SIZE) && !contain.contains(Contain::BLOCK_SIZE) {
                            let position = styles.get_position();
                            let vertical = styles.writing_mode.is_vertical();
                            let override_size = if vertical { &position.contain_intrinsic_height } else { &position.contain_intrinsic_width };
                            intrinsic_sizes.width = Some(match (remembered_intrinsic_size(node, &styles, !vertical), override_size) {
                                (Some(remembered), _) => remembered,
                                (None, ContainIntrinsicSize::Length(length) | ContainIntrinsicSize::AutoLength(length)) => length.0.px(),
                                _ => 0.0,
                            });
                            intrinsic_sizes.height.get_or_insert(default_object_size.height);
                            intrinsic_sizes.ratio = None;
                        }
                    }
                    let ratio_in_box_sizing_box = node
                        .primary_styles()
                        .is_some_and(|style| !style.get_position().aspect_ratio.auto);
                    let video_no_media = node
                        .element_data()
                        .is_some_and(|e| e.name.local == local_name!("video"))
                        && intrinsic_sizes.width.is_none()
                        && intrinsic_sizes.height.is_none()
                        && intrinsic_sizes.ratio.is_none();
                    let replaced_context = ReplacedContext {
                        intrinsic_sizes,
                        default_object_size,
                        ratio_in_box_sizing_box,
                        svg_root,
                        video_no_media,
                    };

                    let mut style = node.layout_style();
                    style.set_percent_basis(orthogonal_percent_basis);
                    return ChildLayout::Done(compute_replaced_layout(
                        inputs,
                        &style,
                        resolve_calc_value,
                        &replaced_context,
                    ));
                }

                // pyro: a fixed-layout table with a percentage width asks to be as wide as possible:
                // its max-content width is Blink's `kTableMaxWidth` (flex items holding such tables
                // share the line evenly; WPT css-flexbox
                // `fixed-table-layout-with-percentage-width-in-flex-item`). Empty tables too, which
                // are laid out as blocks.
                if inputs.run_mode == RunMode::ComputeSize
                    && inputs.axis == taffy::RequestedAxis::Horizontal
                    && inputs.known_dimensions.width.is_none()
                    && inputs.available_space.width == AvailableSpace::MaxContent
                    && node.primary_styles().is_some_and(|style| {
                        style.clone_display().inside() == style::values::specified::box_::DisplayInside::Table
                            && style.get_table().table_layout
                                == style::computed_values::table_layout::T::Fixed
                            && matches!(
                                &style.get_position().width,
                                style::values::computed::Size::LengthPercentage(lp) if lp.0.has_percentage()
                            )
                    })
                {
                    return ChildLayout::Done(taffy::LayoutOutput::from_outer_size(taffy::Size {
                        width: 1_000_000.0,
                        height: 0.0,
                    }));
                }

                if node.flags.is_table_root() {
                    return ChildLayout::Table;
                }

                // pyro: an ordinary MathML fraction, built as one (`math::construct_fraction`).
                if node.flags.contains(NodeFlags::IS_MATH_FRACTION) {
                    return ChildLayout::MathFraction;
                }
                // pyro: any other MathML box with a layout of its own (`math::construct_math`).
                if node.flags.contains(NodeFlags::IS_MATH_BOX) {
                    return ChildLayout::MathBox;
                }

                if node.flags.is_inline_root() {
                    return match multicol::is_multicol_node(node) {
                        true => ChildLayout::Multicol { inline_root: true },
                        false => ChildLayout::Inline,
                    };
                }

                if node.primary_styles().is_some_and(|s| s.get_box().display.inside() == style::values::specified::box_::DisplayInside::Layout) {
                    return ChildLayout::CustomLayout;
                }

                // The default CSS file will set
                match node.taffy_display() {
                    // pyro: a multi-column container (`layout::multicol`).
                    Display::Block | Display::FlowRoot if multicol::is_multicol_node(node) => {
                        ChildLayout::Multicol { inline_root: false }
                    }
                    Display::Block | Display::FlowRoot if empty_leaf_editing_host => {
                        let line_height = empty_host_line_height.unwrap_or(16.0);
                        ChildLayout::Done(compute_leaf_layout(
                            inputs,
                            &node.layout_style(),
                            resolve_calc_value,
                            |_, _| taffy::Size { width: 0.0, height: line_height },
                        ))
                    }
                    // pyro: a fieldset establishes a block formatting context (HTML rendering
                    // §15.3.13): it contains its floats (WPT `fieldset-block-formatting-context`).
                    Display::Block if node.is_fieldset() || is_layout_child => ChildLayout::FlowRoot,
                    Display::Block => ChildLayout::Block,
                    Display::FlowRoot => ChildLayout::FlowRoot,
                    Display::Flex => {
                        #[cfg(feature = "writing-mode")]
                        {
                            self.current_align_axis_is_inline = node.is_column_flex_container();
                        }
                        ChildLayout::Flex
                    }
                    Display::Grid => ChildLayout::Grid,
                    Display::None => ChildLayout::Done(taffy::LayoutOutput::HIDDEN),
                }
            }
            NodeData::Document(_) => ChildLayout::FlowRoot,

            _ => ChildLayout::Done(taffy::LayoutOutput::HIDDEN),
        }
    }

    /// A table root's layout (see [`Self::dispatch_child_layout`]).
    #[inline(never)]
    fn compute_table_root_layout(&mut self, node_id: NodeId, inputs: taffy::tree::LayoutInput) -> taffy::LayoutOutput {
        // The space available to an absolutely positioned table never exceeds
        // the size of its containing block (less the table's margins), even
        // when negative insets would otherwise add to it
        // (https://drafts.csswg.org/css-tables-3/#abspos).
        let mut inputs = inputs;
        if self.nodes[dom_node_id(node_id)].is_out_of_flow() {
            let margin = self.nodes[dom_node_id(node_id)]
                .layout_style()
                .margin()
                .resolve_or_zero(inputs.parent_size.width, resolve_calc_value);
            let max_available_space = inputs
                .parent_size
                .maybe_sub(margin.sum_axes())
                .maybe_max(taffy::Size::ZERO);
            inputs.available_space =
                inputs.available_space.maybe_min(max_available_space);
        }

        let SpecialElementData::TableRoot(context) = &self.nodes[dom_node_id(node_id)]
            .data
            .downcast_element()
            .unwrap()
            .special_data
        else {
            panic!("Node marked as table root but doesn't have TableContext");
        };
        let context = Arc::clone(context);
        // pyro: a table is at least as wide as its captions' min-content widths.
        let caption_min = if context.captions.is_empty() {
            None
        } else {
            Some(self.table_captions_min_width(&context, inputs))
        };

        // pyro: whether the table's height is definite: then its cells' percentage-height children
        // resolve against the cells' stretched heights (`TableTreeWrapper::definite_height`).
        let restricted = !context.style.size.height.is_auto();
        let definite_height = inputs.known_dimensions.height.is_some() || {
            use taffy::MaybeResolve as _;
            context.style.size.height.maybe_resolve(inputs.parent_size.height, resolve_calc_value).is_some()
        };
        let mut table_wrapper = TableTreeWrapper {
            doc: self,
            ctx: context,
            style: None,
            definite_height,
            restricted,
            grid_width: None,
            ignore_cell_min_width: false,
            known_min_width: None,
        };
        table_wrapper.style = table_wrapper.auto_column_widths(&inputs);
        // pyro: a table's content size (a flex item's flex base size) is the width its columns give
        // it (the grid's preferred width, which a content-size grid would drop: WPT css-flexbox
        // `table-as-item-percent-width-cell-001`) and the height of its rows, its own `height` and
        // `min-height` aside (Blink; WPT css-flexbox `table-as-item-min-height-1`)
        let mut inputs = inputs;
        if inputs.sizing_mode == taffy::SizingMode::ContentSize {
            let styled = table_wrapper.style.take();
            let vertical_oof_min_floor = styled.is_none()
                && !table_wrapper.ctx.is_fixed
                && inputs.known_dimensions.width.is_none()
                && table_wrapper.doc.layout_wm.is_vertical()
                && table_wrapper.doc.nodes[dom_node_id(node_id)].is_out_of_flow()
                && !table_wrapper.ctx.style.size.width.is_auto();
            let mut style = styled.unwrap_or_else(|| table_wrapper.ctx.style.clone());
            style.size.height = taffy::Dimension::auto();
            style.min_size.height = taffy::LengthPercentageAuto::auto();
            if vertical_oof_min_floor {
                style.size.width = taffy::Dimension::auto();
                style.min_size.width = taffy::LengthPercentageAuto::auto();
                style.grid_template_columns = style
                    .grid_template_columns
                    .iter()
                    .map(|_| taffy::style_helpers::min_content())
                    .collect();
                inputs.available_space.width = taffy::AvailableSpace::MinContent;
                table_wrapper.ignore_cell_min_width = true;
            } else if !table_wrapper.ctx.is_fixed
                && inputs.known_dimensions.width.is_none()
                && inputs.available_space.width == taffy::AvailableSpace::MinContent
            {
                style.size.width = taffy::Dimension::auto();
                style.min_size.width = taffy::LengthPercentageAuto::auto();
            }
            table_wrapper.style = Some(style);
            inputs.sizing_mode = taffy::SizingMode::InherentSize;
        }
        let mut output = table_wrapper.layout_grid(node_id, inputs);
        if let Some(min) = caption_min.filter(|min| *min > output.size.width) {
            if inputs.known_dimensions.width.is_none() {
                let wider = taffy::tree::LayoutInput {
                    known_dimensions: taffy::Size { width: Some(min), height: inputs.known_dimensions.height },
                    ..inputs
                };
                table_wrapper.style = table_wrapper.auto_column_widths(&wider);
                output = table_wrapper.layout_grid(node_id, wider);
            }
        }
        // pyro: nor does its `max-width` make it narrower than its min-content width (CSS 2.1
        // § 17.5.2: the used width is at least the minimum width; WPT css-tables
        // `table-intrinsic-size-002`): measured without the maximum and its `width`, the table
        // takes that width.
        if inputs.known_dimensions.width.is_none()
            && !table_wrapper
                .known_min_width
                .is_some_and(|min| min <= output.size.width + 0.01)
        {
            let base = table_wrapper.style.clone().unwrap_or_else(|| table_wrapper.ctx.style.clone());
            if !base.max_size.width.is_auto() {
                let mut unbounded = base.clone();
                unbounded.max_size.width = taffy::style_helpers::auto();
                unbounded.size.width = taffy::style_helpers::auto();
                let saved = table_wrapper.style.replace(unbounded);
                let measuring = taffy::tree::LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    available_space: taffy::Size {
                        width: taffy::AvailableSpace::MinContent,
                        height: inputs.available_space.height,
                    },
                    ..inputs
                };
                let min = table_wrapper.layout_grid(node_id, measuring).size.width;
                table_wrapper.style = saved;
                if min > output.size.width + 0.01 {
                    let wider = taffy::tree::LayoutInput {
                        known_dimensions: taffy::Size { width: Some(min), height: inputs.known_dimensions.height },
                        ..inputs
                    };
                    table_wrapper.style = table_wrapper.auto_column_widths(&wider);
                    let mut style = table_wrapper.style.clone().unwrap_or_else(|| table_wrapper.ctx.style.clone());
                    style.max_size.width = taffy::style_helpers::auto();
                    table_wrapper.style = Some(style);
                    output = table_wrapper.layout_grid(node_id, wider);
                }
            }
        }

        // pyro: a height a flex or grid parent gives a table is its wrapper box's, captions included
        // (css-flexbox-1 §4.1): the grid gets what the captions leave. The table's own `height` is its
        // grid's, as in block flow (WPT `css/css-flexbox/table-as-item-stretch-cross-size*`).
        if let (Some(height), false) = (inputs.known_dimensions.height, table_wrapper.ctx.captions.is_empty()) {
            let own = {
                use taffy::MaybeResolve;
                let style = &table_wrapper.ctx.style;
                let parent = inputs.parent_size;
                style.size.height.maybe_resolve(parent.height, resolve_calc_value).map(|own| match style.box_sizing {
                    taffy::BoxSizing::BorderBox => own,
                    taffy::BoxSizing::ContentBox => {
                        own + style.padding.resolve_or_zero(parent.width, resolve_calc_value).vertical_axis_sum()
                            + style.border.resolve_or_zero(parent.width, resolve_calc_value).vertical_axis_sum()
                    }
                })
            };
            // An inflexible item of a column flex container has its definite flex basis as its height: the
            // table box's, as `height` is (WPT `table-as-item-inflexible-in-column-2`).
            let inflexible_in_column = {
                let node = &table_wrapper.doc.nodes[dom_node_id(node_id)];
                let column_parent = node.layout_parent.get().is_some_and(|parent| {
                    table_wrapper.doc.nodes[parent].primary_styles().is_some_and(|style| {
                        style.clone_display().inside() == style::values::specified::box_::DisplayInside::Flex
                            && matches!(
                                style.get_position().flex_direction,
                                style::computed_values::flex_direction::T::Column
                                    | style::computed_values::flex_direction::T::ColumnReverse
                            )
                    })
                });
                column_parent
                    && node.primary_styles().is_some_and(|style| {
                        style.get_position().flex_grow.0 == 0.0 && style.get_position().flex_shrink.0 == 0.0
                    })
            };
            if !inflexible_in_column && own.is_none_or(|own| (own - height).abs() > 0.01) {
                let context = Arc::clone(&table_wrapper.ctx);
                let mut scratch = output.clone();
                let grid = scratch.size.height;
                let measuring = taffy::tree::LayoutInput { run_mode: RunMode::ComputeSize, ..inputs };
                table_wrapper.doc.lay_out_table_captions(&context, measuring, &mut scratch);
                let captions = scratch.size.height - grid;
                if captions > 0.0 {
                    let inner = taffy::tree::LayoutInput {
                        known_dimensions: taffy::Size {
                            width: inputs.known_dimensions.width,
                            height: Some((height - captions).max(0.0)),
                        },
                        ..inputs
                    };
                    table_wrapper.style = table_wrapper.auto_column_widths(&inner);
                    output = table_wrapper.layout_grid(node_id, inner);
                }
            }
        }

        // Absolutely positioned children take no part in the table grid. Their
        // static position is the top-left of the table's content box.
        let context = table_wrapper.ctx;
        // pyro: the captions above and below the grid.
        let caption_top = if context.captions.is_empty() {
            0.0
        } else {
            self.lay_out_table_captions(&context, inputs, &mut output)
        };
        if inputs.run_mode == RunMode::PerformLayout && !context.oof_children.is_empty()
        {
            let style = &context.style;
            let parent_width = inputs.parent_size.width;
            let padding = style
                .padding
                .resolve_or_zero(parent_width, resolve_calc_value);
            let border = style
                .border
                .resolve_or_zero(parent_width, resolve_calc_value);
            let base_x = padding.left + border.left;
            let base_y = caption_top + padding.top + border.top;
            let in_flow_count = context.cells.len();
            for (idx, (child_id, position, row_idx)) in context.oof_children.iter().enumerate() {
                let row_y = if *row_idx > 0 {
                    context
                        .cells
                        .iter()
                        .filter(|c| c.row >= *row_idx)
                        .map(|c| self.nodes[c.node_id].unrounded_layout().location.y)
                        .reduce(f32::min)
                        .or_else(|| {
                            context
                                .cells
                                .iter()
                                .filter(|c| c.row < *row_idx)
                                .map(|c| {
                                    let l = self.nodes[c.node_id].unrounded_layout();
                                    l.location.y + l.size.height
                                })
                                .reduce(f32::max)
                        })
                        .unwrap_or(base_y)
                } else {
                    base_y
                };
                let static_position = taffy::Point { x: base_x, y: row_y }
                    .map(|pos| AxisStaticPosition::from_edge(pos, AxisStaticEdge::Start));
                output.oof_candidates.push(OofCandidate { containing_block: None,
                    node: taffy_node_id(*child_id),
                    order: (in_flow_count + idx) as u32,
                    position: *position,
                    static_position,
                });
            }
        }

        // pyro: an absolutely positioned box whose containing block is a positioned row or row
        // group of this table (they have no boxes of their own) is laid out here, against the
        // part's box moved by its relative offset (`table_part_containing_block`).
        if inputs.run_mode == RunMode::PerformLayout && !output.oof_candidates.is_empty() {
            let table_id = dom_node_id(node_id);
            for candidate in output.oof_candidates.as_mut_slice() {
                if candidate.containing_block.is_some() {
                    continue;
                }
                candidate.containing_block = self.table_part_containing_block(
                    table_id,
                    &context,
                    dom_node_id(candidate.node),
                    candidate.position,
                );
            }
        }

        // HACK: Cap scrollable overflow at node size to prevent scrolling (except inside multicol,
        // where cell overflow determines which later columns paint the table's continuations).
        if self.multicol_strip_depth == 0 {
            let overflow = output.scrollable_overflow_rect;
            output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(
                taffy::Rect {
                    left: 0.0,
                    top: 0.0,
                    right: overflow.right().min(output.size.width),
                    bottom: overflow.bottom().min(output.size.height),
                },
                output.scrollable_overflow_rect.is_reversed(),
            );
        }

        output
    }
}

impl LayoutPassState<'_> {
    /// pyro: lays out the open picker of a customizable select (`construct::is_open_base_select`),
    /// whose own box is the leaf `output`: its options, groups and separators (its layout
    /// children) stacked below its border box, each as wide as the widest of them and at least
    /// the select, as Chromium's `::picker(select)` popover anchored under its select. The
    /// select's scrollable overflow takes them in, so that they are hit and painted with it.
    #[inline(never)]
    fn lay_out_select_picker(
        &mut self,
        select: blitz_traits::NodeId,
        inputs: taffy::tree::LayoutInput,
        output: &mut taffy::LayoutOutput,
    ) {
        let children: Vec<blitz_traits::NodeId> =
            self.nodes[select].layout_children.borrow().as_ref().map(|c| c.to_vec()).unwrap_or_default();
        if children.is_empty() {
            return;
        }
        let horizontal = |node: &Node| {
            let margin = node.layout_style().margin().resolve_or_zero(None, resolve_calc_value);
            margin.left + margin.right
        };
        let mut width = output.size.width;
        for &child in &children {
            if self.nodes[child].primary_styles().is_none() {
                continue;
            }
            let margins = horizontal(&self.nodes[child]);
            let measure = taffy::tree::LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Horizontal,
                known_dimensions: taffy::Size::NONE,
                known_dimensions_are_definite: taffy::Size { width: true, height: true },
                parent_size: taffy::Size::NONE,
                available_space: taffy::Size {
                    width: taffy::AvailableSpace::MaxContent,
                    height: taffy::AvailableSpace::MaxContent,
                },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            };
            width = width.max(self.compute_child_layout(taffy_node_id(child), measure).size.width + margins);
        }
        let mut y = output.size.height;
        for (order, &child) in children.iter().enumerate() {
            if self.nodes[child].primary_styles().is_none() {
                continue;
            }
            let margin = self.nodes[child].layout_style().margin().resolve_or_zero(Some(width), resolve_calc_value);
            let inner = (width - margin.left - margin.right).max(0.0);
            let child_inputs = taffy::tree::LayoutInput {
                run_mode: inputs.run_mode,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Both,
                known_dimensions: taffy::Size { width: Some(inner), height: None },
                known_dimensions_are_definite: taffy::Size { width: true, height: true },
                parent_size: taffy::Size { width: Some(width), height: None },
                available_space: taffy::Size {
                    width: taffy::AvailableSpace::Definite(inner),
                    height: taffy::AvailableSpace::MaxContent,
                },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            };
            let out = self.compute_child_layout(taffy_node_id(child), child_inputs);
            if inputs.run_mode == RunMode::PerformLayout {
                let (border, padding) = {
                    let style = self.nodes[child].layout_style();
                    (
                        style.border().resolve_or_zero(Some(width), resolve_calc_value),
                        style.padding().resolve_or_zero(Some(width), resolve_calc_value),
                    )
                };
                let layout = taffy::Layout {
                    order: order as u32,
                    location: taffy::Point { x: margin.left, y: y + margin.top },
                    size: out.size,
                    scrollable_overflow_rect: out.scrollable_overflow_rect,
                    scrollbar_size: taffy::Size::ZERO,
                    border,
                    padding,
                    margin,
                };
                self.set_unrounded_layout(taffy_node_id(child), &layout);
            }
            y += margin.top + out.size.height + margin.bottom;
        }
        let rect = output.scrollable_overflow_rect.rect();
        output.scrollable_overflow_rect = taffy::ScrollableOverflow::new(
            taffy::Rect {
                left: rect.left.min(0.0),
                top: rect.top.min(0.0),
                right: rect.right.max(width),
                bottom: rect.bottom.max(y),
            },
            taffy::Point { x: false, y: false },
        );
    }

    /// pyro: the containing block of the absolutely positioned box `box_id` when it is a
    /// positioned row or row group of the table `table_id` (the nearest positioned ancestor of the
    /// box below the table): the part's box (rows span every column; a row group spans its rows),
    /// moved by the relative offsets of it and of its row group, as `(size, offset)` from the
    /// table's border box.
    #[inline(never)]
    fn table_part_containing_block(
        &self,
        table_id: crate::NodeId,
        context: &crate::layout::table::TableContext,
        box_id: crate::NodeId,
        position: taffy::Position,
    ) -> Option<(taffy::Size<f32>, taffy::Point<f32>)> {
        let doc: &BaseDocument = self;
        let part = doc.containing_block_below_table(table_id, box_id, position)?;
        let rows: Vec<usize> = context
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.node_id == part || row.group == Some(part))
            .map(|(index, _)| index)
            .collect();
        let (&first, &last) = (rows.first()?, rows.last()?);
        let grid = context.computed_grid_info.borrow();
        let grid = grid.as_ref()?;
        let top = context.grid_box.borrow().map_or(0.0, |(top, _)| top);
        let row_lines = &grid.rows.positions;
        let column_lines = &grid.columns.positions;
        let (Some(first_row), Some(last_row)) = (row_lines.get(first), row_lines.get(last)) else { return None };
        let x0 = column_lines.iter().map(|line| line.start.min(line.end)).fold(f32::INFINITY, f32::min);
        let x1 = column_lines.iter().map(|line| line.start.max(line.end)).fold(f32::NEG_INFINITY, f32::max);
        if !x0.is_finite() || !x1.is_finite() {
            return None;
        }
        let (y0, y1) = (first_row.start.min(last_row.start), first_row.end.max(last_row.end));
        // Its relative offset, and its row group's for a row.
        let table_parent = Some(table_id);
        let group = context.rows[first].group.filter(|&group| group != part);
        let mut offset = taffy::Point::ZERO;
        let own_parent = if group.is_some() { group } else { table_parent };
        for (id, parent) in [(Some(part), own_parent), (group, table_parent)] {
            if let Some(own) = id.and_then(|id| crate::layout::table::table_part_relative_offset(doc, id, parent)) {
                offset.x += own.x;
                offset.y += own.y;
            }
        }
        Some((
            taffy::Size { width: (x1 - x0).max(0.0), height: (y1 - y0).max(0.0) },
            taffy::Point { x: x0 + offset.x, y: top + y0 + offset.y },
        ))
    }

    /// pyro: a table caption's margins in the table's axes (the table box lays its captions out
    /// along its own axes, `lay_out_table_captions`), as physical margins resolved against `basis`.
    /// A caption in an orthogonal writing mode has its `margin-*` physical sides on the same
    /// physical edges all the same: its block-start margin sits at the table's block-start edge
    /// whatever the caption's own flow (WPT css-tables `caption-orthogonal-block-start-margin`,
    /// `caption-orthogonal-margin-in-table-block-axis`; as Chrome).
    #[inline(never)]
    fn caption_margin(&self, caption: crate::NodeId, basis: Option<f32>) -> taffy::Rect<f32> {
        let node = &self.nodes[caption];
        #[cfg(feature = "writing-mode")]
        let style = {
            let table_wm = node
                .layout_parent
                .get()
                .or(node.parent)
                .map_or_else(|| node.writing_mode(), |table| self.nodes[table].writing_mode());
            node.layout_style_in(table_wm)
        };
        #[cfg(not(feature = "writing-mode"))]
        let style = node.layout_style();
        style.margin().resolve_or_zero(basis, resolve_calc_value)
    }

    /// pyro: the widest min-content width of a table's captions, with their margins.
    #[inline(never)]
    fn table_captions_min_width(
        &mut self,
        context: &crate::layout::table::TableContext,
        inputs: taffy::tree::LayoutInput,
    ) -> f32 {
        let mut widest = 0.0f32;
        for &caption in &context.captions {
            if self.nodes[caption].primary_styles().is_none() {
                continue;
            }
            let margin = self.caption_margin(caption, None);
            let measure = taffy::tree::LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Horizontal,
                known_dimensions: taffy::Size::NONE,
                known_dimensions_are_definite: taffy::Size { width: true, height: true },
                parent_size: taffy::Size { width: None, height: inputs.parent_size.height },
                available_space: taffy::Size {
                    width: taffy::AvailableSpace::MinContent,
                    height: taffy::AvailableSpace::MaxContent,
                },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            };
            let width = self.compute_child_layout(taffy_node_id(caption), measure).size.width;
            widest = widest.max(width + margin.left + margin.right);
        }
        widest
    }

    /// pyro: lays out a table's captions (`TableContext::captions`) above (`caption-side: top`)
    /// and below its grid, each a block as wide as the grid less its margins: the table's box is
    /// then its wrapper box, the grid (`output`, laid out) moved down by the captions above it, as
    /// its cells (whose positions the grid set). Returns the height of the captions above.
    /// (In the table's axes: above is its block-start side, the left of a `vertical-lr` table.)
    #[inline(never)]
    fn lay_out_table_captions(
        &mut self,
        context: &crate::layout::table::TableContext,
        inputs: taffy::tree::LayoutInput,
        output: &mut taffy::LayoutOutput,
    ) -> f32 {
        use style::values::specified::table::CaptionSide;
        let width = output.size.width;
        let grid_height = output.size.height;
        // (caption, above the grid, its margins, its layout)
        let mut laid_out = Vec::with_capacity(context.captions.len());
        for &caption in &context.captions {
            let Some(style) = self.nodes[caption].primary_styles() else { continue };
            let above = !matches!(style.slow_clone_caption_side(), CaptionSide::Bottom);
            drop(style);
            let margin = self.caption_margin(caption, Some(width));
            let inner = (width - margin.left - margin.right).max(0.0);
            // pyro: a caption with a `width` of its own is that wide, not stretched across the
            // table (as Chromium; WPT CSS2 `floats/floats-wrap-bfc-006`).
            // (Not an orthogonal caption's: its layout style is in its own axes, its `width`
            // there its inline size, its physical `height`; WPT css-writing-modes
            // `line-box-direction-vlr-018`, `block-flow-direction-vrl-019`.)
            let orthogonal = {
                let node = &self.nodes[caption];
                let parent_vertical = node
                    .layout_parent
                    .get()
                    .or(node.parent)
                    .is_some_and(|parent| self.nodes[parent].writing_mode().is_vertical());
                node.writing_mode().is_vertical() != parent_vertical
            };
            let own_width = (!orthogonal).then(|| {
                use taffy::{MaybeMath as _, MaybeResolve as _};
                let style = self.nodes[caption].layout_style();
                let parent = Some(width);
                let pb = style.padding().resolve_or_zero(parent, resolve_calc_value).horizontal_axis_sum()
                    + style.border().resolve_or_zero(parent, resolve_calc_value).horizontal_axis_sum();
                let adjust = if style.box_sizing() == taffy::BoxSizing::ContentBox { pb } else { 0.0 };
                style.size().width.maybe_resolve(parent, resolve_calc_value).map(|w| {
                    let min = style.min_size().width.maybe_resolve(parent, resolve_calc_value).maybe_add(adjust);
                    let max = style.max_size().width.maybe_resolve(parent, resolve_calc_value).maybe_add(adjust);
                    (w + adjust).maybe_min(max).maybe_max(min).max(pb)
                })
            })
            .flatten();
            let orthogonal_min_content = orthogonal
                && self.nodes[caption]
                    .layout_style_in(self.layout_wm_of(caption))
                    .size()
                    .width
                    .into_raw()
                    .tag()
                    == taffy::CompactLength::MIN_CONTENT_TAG;
            let caption_inputs = taffy::tree::LayoutInput {
                run_mode: inputs.run_mode,
                sizing_mode: taffy::SizingMode::InherentSize,
                axis: taffy::RequestedAxis::Both,
                known_dimensions: taffy::Size {
                    width: if orthogonal { None } else { Some(own_width.unwrap_or(inner)) },
                    height: None,
                },
                known_dimensions_are_definite: taffy::Size { width: true, height: true },
                parent_size: taffy::Size { width: Some(width), height: None },
                available_space: taffy::Size {
                    width: taffy::AvailableSpace::Definite(inner),
                    height: if orthogonal_min_content {
                        taffy::AvailableSpace::MinContent
                    } else {
                        taffy::AvailableSpace::MaxContent
                    },
                },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
                extra_padding: taffy::Rect::ZERO,
            };
            let caption_output = self.compute_child_layout(taffy_node_id(caption), caption_inputs);
            // pyro: the `auto` margins of a caption narrower than the table share the room (CSS 2.1
            // § 10.3.3 for the table wrapper's block-level caption; also orthogonal captions whose
            // laid-out size along the table's inline axis is `caption_output.size.width`); WPT
            // css-tables `tentative/caption` and `caption-writing-mode-001`.
            let mut margin = margin;
            if own_width.is_some() || orthogonal {
                let free = width - margin.left - margin.right - caption_output.size.width;
                #[cfg(feature = "writing-mode")]
                let auto = {
                    let table_wm = self.nodes[caption]
                        .layout_parent
                        .get()
                        .or(self.nodes[caption].parent)
                        .map_or_else(|| self.nodes[caption].writing_mode(), |table| self.nodes[table].writing_mode());
                    let style = self.nodes[caption].layout_style_in(table_wm);
                    (style.margin().left.is_auto(), style.margin().right.is_auto())
                };
                #[cfg(not(feature = "writing-mode"))]
                let auto = {
                    let style = self.nodes[caption].layout_style();
                    (style.margin().left.is_auto(), style.margin().right.is_auto())
                };
                if free > 0.0 {
                    match auto {
                        (true, true) => {
                            margin.left += free / 2.0;
                            margin.right += free / 2.0;
                        }
                        (true, false) => margin.left += free,
                        (false, true) => margin.right += free,
                        (false, false) => {}
                    }
                }
            }
            laid_out.push((caption, above, margin, caption_output));
        }
        let extent = |above: bool| -> f32 {
            laid_out
                .iter()
                .filter(|(_, a, _, _)| *a == above)
                .map(|(_, _, margin, out)| margin.top + out.size.height + margin.bottom)
                .sum()
        };
        let (top, bottom) = (extent(true), extent(false));
        if inputs.run_mode == RunMode::PerformLayout {
            // The grid moves down by the captions above it: so do its cells.
            if top != 0.0 {
                for cell in &context.cells {
                    self.nodes[cell.node_id].update_unrounded_layout(|layout| layout.location.y += top);
                }
            }
            let (mut y_above, mut y_below) = (0.0, top + grid_height);
            for (order, (caption, above, margin, out)) in laid_out.iter_mut().enumerate() {
                let y = if *above { &mut y_above } else { &mut y_below };
                // pyro: the out-of-flow boxes in a caption whose containing block is further up
                // (the table, or past it) are the table's to pass on, from where the caption is.
                if !out.oof_candidates.is_empty() {
                    let mut candidates = out.oof_candidates.take();
                    candidates.translate(taffy::Point { x: margin.left, y: *y + margin.top });
                    output.oof_candidates.append(&mut candidates);
                }
                // pyro: a relatively positioned caption is moved by its insets (CSS 2.1 § 9.4.3;
                // WPT `position-relative-table-caption`), percentages against the table's width
                // and given height.
                let relative = {
                    let style = self.nodes[*caption].layout_style();
                    if style.position() == taffy::Position::Relative {
                        let inset = style.inset();
                        let left = taffy::MaybeResolve::maybe_resolve(inset.left, Some(width), resolve_calc_value);
                        let right = taffy::MaybeResolve::maybe_resolve(inset.right, Some(width), resolve_calc_value);
                        let top = taffy::MaybeResolve::maybe_resolve(inset.top, inputs.known_dimensions.height, resolve_calc_value);
                        let bottom = taffy::MaybeResolve::maybe_resolve(inset.bottom, inputs.known_dimensions.height, resolve_calc_value);
                        let x = match context.style.direction {
                            taffy::Direction::Rtl => right.map(|right| -right).or(left),
                            taffy::Direction::Ltr => left.or(right.map(|right| -right)),
                        };
                        taffy::Point {
                            x: x.unwrap_or(0.0),
                            y: top.or(bottom.map(|bottom| -bottom)).unwrap_or(0.0),
                        }
                    } else {
                        taffy::Point::ZERO
                    }
                };
                let layout = taffy::Layout {
                    order: (context.cells.len() + context.oof_children.len() + order) as u32,
                    location: taffy::Point { x: margin.left + relative.x, y: *y + margin.top + relative.y },
                    size: out.size,
                    scrollable_overflow_rect: out.scrollable_overflow_rect,
                    scrollbar_size: taffy::Size::ZERO,
                    border: self.nodes[*caption]
                        .layout_style()
                        .border()
                        .resolve_or_zero(Some(width), resolve_calc_value),
                    padding: self.nodes[*caption]
                        .layout_style()
                        .padding()
                        .resolve_or_zero(Some(width), resolve_calc_value),
                    margin: *margin,
                };
                *y += margin.top + out.size.height + margin.bottom;
                self.set_unrounded_layout(taffy_node_id(*caption), &layout);
            }
            *context.grid_box.borrow_mut() = Some((top, grid_height));
        }
        output.size.height = top + grid_height + bottom;
        output.baselines.first = output.baselines.first.map(|baseline| baseline + top);
        output.baselines.last = output.baselines.last.map(|baseline| baseline + top);
        output.baselines.inline_last = output.baselines.inline_last.map(|baseline| baseline + top);
        output.baselines.dominant_first = output.baselines.dominant_first.map(|baseline| baseline + top);
        output.baselines.dominant_last = output.baselines.dominant_last.map(|baseline| baseline + top);
        top
    }
}

/// pyro: what [`LayoutPassState::dispatch_child_layout`] runs for a box.
enum ChildLayout {
    /// A leaf box, laid out.
    Done(taffy::LayoutOutput),
    Block,
    /// A block container that establishes its own formatting context (or the document).
    FlowRoot,
    Inline,
    Flex,
    Grid,
    CustomLayout,
    Table,
    /// pyro: a multi-column container, whose content is a block or (`inline_root`) an inline
    /// formatting context.
    Multicol { inline_root: bool },
    /// pyro: an ordinary MathML fraction (`layout::math`).
    MathFraction,
    /// pyro: a MathML box of the class `ElementData::math_kind` (`layout::math`).
    MathBox,
}

impl TraversePartialTree for LayoutPassState<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow(); //.unwrap().as_ref();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}
impl TraverseTree for LayoutPassState<'_> {}

impl LayoutPartialTree for LayoutPassState<'_> {
    type CoreContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn child_min_top(&self, child_node_id: NodeId) -> Option<f32> {
        if self.spanner_floors.is_empty() {
            return None;
        }
        self.spanner_floors.get(&dom_node_id(child_node_id)).copied()
    }

    fn child_column_space_used(&self, child_node_id: NodeId) -> f32 {
        if self.multicol_strip_depth == 0 || self.column_space_used.is_empty() {
            return 0.0;
        }
        self.column_space_used.get(&dom_node_id(child_node_id)).copied().unwrap_or(0.0)
    }

    fn child_column_expansion(&self, child_node_id: NodeId) -> f32 {
        if self.multicol_strip_depth == 0 || self.column_flex_expansion.is_empty() {
            return 0.0;
        }
        self.column_flex_expansion.get(&dom_node_id(child_node_id)).copied().unwrap_or(0.0)
    }

    fn take_flex_parallel_exclusions(&mut self, node_id: NodeId) -> Vec<(f32, f32, f32, f32, bool)> {
        if self.active_parallel_owner == Some(node_id) {
            std::mem::take(&mut self.active_parallel_exclusions)
        } else {
            Vec::new()
        }
    }

    fn take_parallel_fragmentainer(&mut self, node_id: NodeId) -> Option<(f32, f32)> {
        if self.active_parallel_owner == Some(node_id) {
            self.active_parallel_fragmentainer.take()
        } else {
            None
        }
    }

    fn stored_flex_line_lengths(&self, node_id: NodeId) -> Option<Vec<usize>> {
        if self.multicol_strip_depth == 0 {
            return None;
        }
        self.flex_line_lengths.get(&dom_node_id(node_id)).cloned()
    }

    fn store_flex_line_lengths(&mut self, node_id: NodeId, lengths: Vec<usize>) {
        if self.multicol_strip_depth > 0 {
            self.flex_line_lengths.entry(dom_node_id(node_id)).or_insert(lengths);
        }
    }

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        #[cfg(feature = "writing-mode")]
        let mut style = {
            // Container styles are read by the node's own algorithm (or, for the containing block
            // of an out-of-flow box, by that box's algorithm) and are expressed in the node's writing mode.
            let dom_id = dom_node_id(node_id);
            let mut style = self.nodes[dom_id].layout_style_in(self.layout_wm_of(dom_id));
            style.set_percent_basis(self.orthogonal_percent_basis_of(dom_id));
            style
        };
        #[cfg(not(feature = "writing-mode"))]
        let mut style = self.node_from_id(node_id).layout_style();
        if !self.try_styles.is_empty() {
            if let Some(value) = self.try_styles.get(&node_id) {
                style.style.use_fallback(value);
            }
        }
        if self.fieldset_unconstrained == Some(node_id) {
            style.flags.insert(stylo_taffy::StyleFlags::IGNORE_BLOCK_MIN_MAX);
        }
        style
    }

    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        let border_height = self.column_spanners.and_then(|_| self.spanner_border_heights.get(&node_id))
            .filter(|(flow, _)| layout.size.height == *flow).map(|(_, border)| *border);
        // A parent's resize can relayout an otherwise style-clean child: this marks the existing
        // damage traversal flags (no restyle/reconstruction damage), so unchanged layouts continue to
        // reuse their cached overflow and rounding.
        self.node_from_id_mut(node_id)
            .update_unrounded_layout(|unrounded| {
                *unrounded = *layout;
                if let Some(height) = border_height { unrounded.size.height = height; }
            });
    }

    fn resolve_size_calculation(&self, calc_ptr: *const (), size: f32, percent: f32) -> f32 {
        let calc = unsafe { &*(calc_ptr as *const CalcLengthPercentage) };
        calc.resolve_size(CSSPixelLength::new(size), CSSPixelLength::new(percent)).px()
    }

    fn resolve_calc_value(&self, calc_ptr: *const (), parent_size: f32) -> f32 {
        resolve_calc_value(calc_ptr, parent_size)
    }

    #[inline(always)]
    fn block_item_intrinsic_width_override(&self, node_id: NodeId) -> Option<f32> {
        // pyro: a column spanner while its container measures its columns without spanners
        // (`layout::multicol`, a negative width in `column_spanners`).
        // pyro: and a fieldset's rendered legend, a row of its own above the columns (WPT
        // css-overflow `scroll-markers/column-scroll-marker-004`).
        self.column_spanners
            .filter(|&(_, width)| width < 0.0)
            .filter(|&(container, _)| {
                let id = dom_node_id(node_id);
                self.is_current_column_spanner(id) || self.is_measured_rendered_legend(container, id)
            })
            .map(|_| 0.0)
    }

    fn compute_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
    ) -> taffy::LayoutOutput {
        // pyro: the item of a subgrid measured by a grid whose block axis is not its layout parent's (the
        // items of an orthogonal subgrid size that grid's tracks: Taffy's virtual items) is measured in that
        // grid's axes, which the node's cache (kept in its parent's) does not tell apart.
        #[cfg(feature = "writing-mode")]
        if inputs.run_mode != taffy::RunMode::PerformLayout && self.measured_across_orthogonal_parent(node_id) {
            return self.compute_child_layout_internal(node_id, inputs, None);
        }
        compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, None)
        })
    }
}

impl LayoutContainingBlock for LayoutPassState<'_> {
    type OofItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_oof_item_style(&self, node_id: NodeId) -> Self::OofItemStyle<'_> {
        // pyro: the box is laid out: it records the anchors it resolves anew (`touch_cv_anchor_uses`).
        if self.uses_anchor_queries(node_id) {
            self.touch_cv_anchor_uses(dom_node_id(node_id));
        }
        let mut style = self.child_layout_style(self.node_from_id(node_id));
        if !self.try_styles.is_empty() {
            if let Some(value) = self.try_styles.get(&node_id) { style.style.use_fallback(value); }
        }
        style
    }

    fn set_oof_scrollable_size(&mut self, id: NodeId, rect: Option<taffy::Rect<f32>>) {
        self.oof_scrollable = rect.map(|rect| (id, rect));
    }

    /// css-position-4 scrollable containing block: a box with a valid default anchor, whose containing
    /// block is a scroll container, is contained by the container's scrollable overflow rectangle.
    fn oof_scrollable_area(&self, id: NodeId, container: NodeId, area: taffy::Size<f32>, offset: taffy::Point<f32>) -> Option<(taffy::Size<f32>, taffy::Point<f32>)> {
        let (owner, rect) = self.oof_scrollable?;
        if owner != container { return None; }
        let (node, container) = (self.node_from_id(id), self.node_from_id(container));
        let style = node.primary_styles()?;
        let pos = style.get_box().position;
        if !pos.is_absolutely_positioned() { return None; }
        if node.taffy_position() == taffy::Position::Fixed && self.oof_is_viewport(taffy_node_id(container.id)) {
            return None;
        }
        self.default_anchor_rect(node, container, &style)?;
        Some((
            taffy::Size {
                width: (rect.right - rect.left).max(area.width),
                height: (rect.bottom - rect.top).max(area.height),
            },
            taffy::Point {
                x: offset.x + rect.left.min(0.0),
                y: offset.y + rect.top.min(0.0),
            },
        ))
    }

    fn position_try_options(&self, id: NodeId) -> ([usize; 5], usize, Option<bool>) {
        use style::values::specified::position::PositionTryOrder::*;
        let node = self.node_from_id(id);
        if !node.flags.contains(NodeFlags::POSITION_TRY_OPTIONS) { return ([0;5],0,None); }
        let Some(style) = node.primary_styles() else { return ([0;5],0,None) };
        let pos = style.get_position();
        let list = &pos.position_try_fallbacks;
        let key = (list.scope.get_shadow_root_for_scoped(node).map(|root| root.id), list.value.0.as_ptr() as usize);
        let (indices,count) = *self.try_options.borrow_mut().entry(key).or_insert_with(|| {
            let mut indices = [0;5];
            let mut count = 0;
            for (index,item) in list.value.0.iter().enumerate() {
                self.anchor_list_visits.set(self.anchor_list_visits.get().saturating_add(1));
                if let style::values::specified::position::PositionTryFallbacksItem::IdentAndOrTactic(item) = item
                    && !item.ident.is_empty() && self.stylist.lookup_position_try(&item.ident.0,list.scope,node).is_none() { continue; }
                indices[count] = index;
                count += 1;
                if count == indices.len() { break; }
            }
            (indices,count)
        });
        (indices,count, match pos.position_try_order {
            Normal => None,
            MostWidth => Some(!self.layout_wm.is_vertical()), MostHeight => Some(self.layout_wm.is_vertical()),
            MostInlineSize => Some(true), MostBlockSize => Some(false),
        })
    }

    fn uses_anchor_queries(&self,id: NodeId) -> bool { self.node_from_id(id).flags.contains(NodeFlags::ANCHOR_QUERIES) }
    fn preferred_scroll_option(&self, id: NodeId, container: NodeId) -> Option<usize> {
        if let Some(index) = self.anchor_rendered_options.get(&dom_node_id(id)) { return Some(*index); }
        if !self.anchor_scroll_dirty.contains(&dom_node_id(container)) { return None; }
        let (index, previous) = self.anchor_last_option.get(&dom_node_id(id))?;
        let current = self.node_from_id(id).primary_styles()?;
        style::servo_arc::Arc::ptr_eq(previous, &*current).then_some(*index)
    }

    fn selected_option_this_flush(&self, id: NodeId) -> Option<Option<usize>> {
        let selected = self.anchor_flush_choices.get(&dom_node_id(id))?;
        let index = selected.and_then(|index| {
            let (_, previous) = self.anchor_last_option.get(&dom_node_id(id))?;
            let current = self.node_from_id(id).primary_styles()?;
            let old = &previous.get_position().position_try_fallbacks;
            let new = &current.get_position().position_try_fallbacks;
            (old.scope == new.scope && old.value.0.get(index)? == new.value.0.get(index)?).then_some(index)
        });
        Some(index)
    }

    fn record_fitting_option(&mut self, id: NodeId, option: Option<usize>) {
        let id = dom_node_id(id);
        self.doc.anchor_flush_choices.insert(id, option);
        if option != self.doc.anchor_rendered_options.get(&id).copied() { self.doc.anchor_pending_options.insert(id); }
        if let Some(index) = option {
            let style = self.nodes[id].primary_styles().map(|style| (*style).clone());
            if let Some(style) = style { self.doc.anchor_last_option.insert(id,(index,style)); }
        } else { self.doc.anchor_last_option.remove(&id); }
    }
    fn checks_position_overflow(&self,id: NodeId) -> bool { self.node_from_id(id).flags.contains(NodeFlags::POSITION_VISIBILITY_CHECK) }

    /// pyro: the fit test of `position-try-fallbacks` runs in the out-of-flow pass's axes, which a
    /// vertical container's writing mode transposes (`oof_anchor_insets`, `oof_position_area`): its
    /// physical scroll offset is mapped the same way, or a horizontal scroll moves the box along the
    /// block axis (WPT `anchor-scroll-position-try-007` to `-010`).
    fn position_try_scroll_offset_in_layout_axes(&self, candidate: NodeId, container: NodeId) -> taffy::Point<f32> {
        use stylo_taffy::WritingModeExt;
        let offset = self.position_try_scroll_offset(candidate, container);
        self.node_from_id(container).primary_styles().map_or(offset, |style| {
            let wm = style.writing_mode;
            let mut logical = wm.logical_point(offset);
            if wm.swaps_axes() && !wm.is_vertical_lr() {
                logical.y = -logical.y;
            }
            logical
        })
    }

    fn anchor_center_scroll_offset(&self, candidate: NodeId, container: NodeId, trial: bool) -> taffy::Point<f32> {
        if !trial {
            if let Some(&(_, snap)) = self.anchor_area_snapshots.borrow().get(&dom_node_id(candidate)) {
                use stylo_taffy::WritingModeExt;
                return self.node_from_id(container).primary_styles().map_or(snap, |style| {
                    let wm = style.writing_mode;
                    let mut logical = wm.logical_point(snap);
                    if wm.swaps_axes() && !wm.is_vertical_lr() {
                        logical.y = -logical.y;
                    }
                    logical
                });
            }
        }
        self.position_try_scroll_offset_in_layout_axes(candidate, container)
    }

    fn uses_calc_size(&self, id: NodeId) -> bool {
        self.node_from_id(id).primary_styles().is_some_and(|styles| has_calc_size(&styles))
    }

    fn position_try_scroll_offset(&self, candidate: NodeId, container: NodeId) -> taffy::Point<f32> {
        let node = self.node_from_id(container);
        let is_viewport = self.oof_is_viewport(container) && self.node_from_id(candidate).taffy_position() != taffy::Position::Fixed;
        let offset = self.timeline_scroll.as_ref().map_or_else(|| {
            let point = if is_viewport { node.tree().viewport_scroll() } else { *node.scroll_offset() };
            (point.x, point.y)
        }, |(map, vp)| if is_viewport { *vp } else { map.get(&node.id).copied().unwrap_or_default() });
        let shift = self.node_from_id(candidate).anchor_scroll_offset_in(Some(node.id), |id| {
            if let Some((map, viewport)) = self.timeline_scroll.as_ref() {
                let (x,y) = id.map_or(*viewport, |id| map.get(&id).copied().unwrap_or_default());
                crate::Point { x,y }
            } else { id.map_or_else(||node.tree().viewport_scroll(), |id|*self.nodes[id].scroll_offset()) }
        });
        taffy::Point { x: (offset.0-shift.x) as f32, y: (offset.1-shift.y) as f32 }
    }

    fn oof_anchor_center(&self, id: NodeId, container: NodeId) -> taffy::Point<Option<f32>> {
        use style::values::specified::{align::AlignFlags,position::PositionAreaTrack};
        let none = taffy::Point { x:None,y:None };
        // pyro: a `::before` / `::after` has its originating element as implicit anchor (css-anchor-position-1
        // § 2.3), which needs no `anchor-name` or popover invoker: `position-area` spanning an axis centres on it
        // (WPT `position-anchor-auto-pseudo-element-implicit-001`, `pseudo-element-implicit-anchor-center`).
        let implicit = { let node = self.node_from_id(id); node.parent.is_some_and(|host| self.nodes[host].before() == Some(node.id) || self.nodes[host].after() == Some(node.id)) };
        if !self.has_anchor_sources() && !implicit { return none; }
        let item = self.get_oof_item_style(id);
        let pos = item.style.get_position();
        let container = self.node_from_id(container);
        let Some(cb) = container.primary_styles() else { return none };
        let area = pos.position_area.to_physical(cb.writing_mode,item.style.writing_mode);
        let (inline,block) = (pos.justify_self.0.value(),pos.align_self.0.value());
        let (x,y) = if cb.writing_mode.is_vertical() {(block,inline)} else {(inline,block)};
        let center = |value, track, both_same| {
            value == AlignFlags::ANCHOR_CENTER
                || ((value == AlignFlags::NORMAL || value == AlignFlags::AUTO)
                    && track == Some(PositionAreaTrack::SpanAll)
                    && both_same)
        };
        let (x, y) = (
            center(x, area.first.track(), pos.left.is_auto() == pos.right.is_auto()),
            center(y, area.second.track(), pos.top.is_auto() == pos.bottom.is_auto()),
        );
        if !x && !y {return none;}
        let node = self.node_from_id(id);
        let Some((anchor,point,extent)) = self.default_anchor_rect(node,container,&item.style) else {return none};
        let old = node.anchor_scroll_axes();
        node.set_anchor_scroll_axes((if x {Some(anchor)} else {old.0}, if y {Some(anchor)} else {old.1}));
        use stylo_taffy::WritingModeExt;
        let wm = cb.writing_mode;
        let center_x = point.x + extent.width * 0.5;
        let center_x = if wm.swaps_axes() && !wm.is_vertical_lr() { self.anchor_physical_size(container).width - center_x } else { center_x };
        wm.logical_point(taffy::Point { x:x.then_some(center_x), y:y.then_some(point.y+extent.height*0.5) })
    }

    fn set_position_overflow(&mut self, id: NodeId, overflow: bool) {
        let node = self.node_from_id(id);
        if node.flags.contains(NodeFlags::POSITION_VISIBILITY_CHECK) {
            if overflow { node.tree().anchor_hiding.store(true, std::sync::atomic::Ordering::Relaxed); }
            node.set_anchor_hidden(overflow);
        }
    }

    fn set_anchor_trial(&mut self, trial: bool) {
        self.in_anchor_trial = trial;
    }

    fn prepare_oof_children(&mut self, id: NodeId) {
        use style::computed_value_flags::ComputedValueFlags;
        use style::values::computed::{CSSPixelLength, LengthPercentage, length::{MaxSize, Size}, position::Inset};
        use style::values::generics::NonNegative;
        let dom_id = dom_node_id(id);
        let Some(px) = self.anchor_used.borrow().get(&dom_id).copied() else {
            return;
        };
        let Some(parent_style) = self
            .try_styles
            .get(&id)
            .cloned()
            .or_else(|| self.nodes.get(dom_id)?.primary_styles().map(|s| (*s).clone()))
        else {
            return;
        };
        let children: Vec<crate::NodeId> = self
            .nodes
            .get(dom_id)
            .map(|n| n.children.to_vec())
            .unwrap_or_default();
        let parent_pos = parent_style.get_position();
        let is_anchor_inset = |v: &Inset| {
            matches!(
                v,
                Inset::AnchorFunction(_) | Inset::AnchorSizeFunction(_) | Inset::AnchorContainingCalcFunction(_)
            )
        };
        let is_anchor_size = |v: &Size| {
            matches!(v, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_))
        };
        let is_anchor_max = |v: &MaxSize| {
            matches!(v, MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_))
        };
        for cid in children {
            let child_tid = taffy_node_id(cid);
            let Some(base_child) = self
                .try_styles
                .get(&child_tid)
                .cloned()
                .or_else(|| self.nodes.get(cid)?.primary_styles().map(|s| (*s).clone()))
            else {
                continue;
            };
            if !base_child.flags.contains(ComputedValueFlags::INHERITS_RESET_STYLE) {
                continue;
            }
            let cpos = base_child.get_position();
            let mut changed = false;
            let mut updated = base_child.clone();
            {
                let pos = style::servo_arc::Arc::make_mut(&mut updated).mutate_position();
                let mut set_inset = |slot: usize, cur: &Inset, par: &Inset, assign: &mut Inset| {
                    if let Some(val) = px[slot]
                        && is_anchor_inset(cur)
                        && cur == par
                    {
                        *assign = Inset::LengthPercentage(LengthPercentage::new_length(CSSPixelLength::new(val)));
                        changed = true;
                    }
                };
                set_inset(0, &cpos.left, &parent_pos.left, &mut pos.left);
                set_inset(1, &cpos.right, &parent_pos.right, &mut pos.right);
                set_inset(2, &cpos.top, &parent_pos.top, &mut pos.top);
                set_inset(3, &cpos.bottom, &parent_pos.bottom, &mut pos.bottom);
                let mut set_size = |slot: usize, cur: &Size, par: &Size, assign: &mut Size| {
                    if let Some(val) = px[slot]
                        && is_anchor_size(cur)
                        && cur == par
                    {
                        *assign = Size::LengthPercentage(NonNegative(LengthPercentage::new_length(
                            CSSPixelLength::new(val.max(0.0)),
                        )));
                        changed = true;
                    }
                };
                set_size(4, &cpos.width, &parent_pos.width, &mut pos.width);
                set_size(5, &cpos.height, &parent_pos.height, &mut pos.height);
                set_size(6, &cpos.min_width, &parent_pos.min_width, &mut pos.min_width);
                set_size(7, &cpos.min_height, &parent_pos.min_height, &mut pos.min_height);
                let mut set_max = |slot: usize, cur: &MaxSize, par: &MaxSize, assign: &mut MaxSize| {
                    if let Some(val) = px[slot]
                        && is_anchor_max(cur)
                        && cur == par
                    {
                        *assign = MaxSize::LengthPercentage(NonNegative(LengthPercentage::new_length(
                            CSSPixelLength::new(val.max(0.0)),
                        )));
                        changed = true;
                    }
                };
                set_max(8, &cpos.max_width, &parent_pos.max_width, &mut pos.max_width);
                set_max(9, &cpos.max_height, &parent_pos.max_height, &mut pos.max_height);
            }
            if changed {
                self.try_styles.insert(child_tid, updated);
                self.nodes[cid].clear_layout_cache();
            }
        }
    }

    fn set_position_try_option(&mut self, id: NodeId, index: Option<usize>) -> bool {
        let dom_id = dom_node_id(id);
        // Clear any previously inherited child fallback styles for this anchored element.
        let prev_children: Vec<crate::NodeId> = self
            .nodes
            .get(dom_id)
            .map(|n| n.children.to_vec())
            .unwrap_or_default();
        for &cid in &prev_children {
            if self.try_styles.remove(&taffy_node_id(cid)).is_some() {
                self.nodes[cid].clear_layout_cache();
            }
        }
        let Some(index) = index else { self.try_styles.remove(&id); return true };
        let computed = {
            let node = self.node_from_id(id);
            let Some(style) = node.primary_styles() else { return false };
            let list = &style.get_position().position_try_fallbacks;
            let guard = self.guard.read();
            self.anchor_try_visits.set(self.anchor_try_visits.get().saturating_add(1));
            let Some(item) = list.value.0.get(index) else { return false };
            self.stylist.resolve_position_try(&style, &style::shared_lock::StylesheetGuards::same(&guard), list.scope, node, item)
        };
        if let Some(value) = computed {
            // pyro: CSS Anchor Positioning 1: children with `inherit` on reset properties (e.g.
            // `height: inherit`) must inherit from the active `@position-try` fallback style
            // (WPT `inherit-height-from-fallback`).
            let mut inherited_children = Vec::new();
            {
                let guard = self.guard.read();
                let guards = style::shared_lock::StylesheetGuards::same(&guard);
                for &cid in &prev_children {
                    let Some(child) = self.nodes.get(cid) else { continue };
                    let Some(child_style) = child.primary_styles() else { continue };
                    if !child_style.flags.contains(style::computed_value_flags::ComputedValueFlags::INHERITS_RESET_STYLE) {
                        continue;
                    }
                    let inputs = style::context::CascadeInputs {
                        rules: child_style.rules.clone(),
                        visited_rules: None,
                        flags: Default::default(),
                        included_cascade_flags: Default::default(),
                    };
                    let child_computed = self.stylist.cascade_style_and_visited(
                        Some(child),
                        None,
                        &inputs,
                        &guards,
                        Some(&value),
                        Some(&value),
                        style::properties::FirstLineReparenting::No,
                        &Default::default(),
                        None,
                        &mut Default::default(),
                        &mut Default::default(),
                    );
                    inherited_children.push((cid, child_computed));
                }
            }
            for (cid, child_computed) in inherited_children {
                self.try_styles.insert(taffy_node_id(cid), child_computed);
                self.nodes[cid].clear_layout_cache();
            }
            self.try_styles.insert(id, value);
            true
        } else {
            false
        }
    }

    fn oof_anchor_sizes(&self, node: NodeId, container: NodeId, basis: taffy::Size<f32>) -> Option<([taffy::Size<Option<f32>>;3],taffy::Rect<Option<f32>>)> {
        use stylo_taffy::WritingModeExt;
        use style::values::computed::length::{Size,MaxSize,Margin};
        let node = self.node_from_id(node);
        let container = self.node_from_id(container);
        let item = self.get_oof_item_style(taffy_node_id(node.id));
        let pos = item.style.get_position();
        let margins = item.style.get_margin();
        let wm = container.primary_styles()?.writing_mode;
        let inline_basis = basis.width;
        let basis = wm.logical_size(basis);
        let calc = |lp:&style::values::computed::LengthPercentage,h,b| self.anchor_calc_size(lp,node,container,h,&item.style).map(|v|v.resolve(CSSPixelLength::new(b)).px());
        // pyro: an unresolvable anchor-size() continues with its fallback when that is itself an anchor query
        // (`anchor-size(--none height, anchor-size(--a width))`; WPT `anchor-query-fallback`).
        let size = |v:&Size,h| {
            let mut v = v;
            for _ in 0..64 {
                match v {
                    Size::AnchorSizeFunction(f) => {
                        if let Some(px) = self.anchor_dimension(f,node,container,h,&item.style) { return Some(px); }
                        match f.fallback.as_ref() { Some(next) if matches!(next, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_)) => v = next, _ => return None }
                    }
                    Size::AnchorContainingCalcFunction(lp) => return calc(&lp.0,h,if h {basis.width} else {basis.height}),
                    _ => return None,
                }
            }
            None
        };
        let max = |v:&MaxSize,h| {
            let mut v = v;
            for _ in 0..64 {
                match v {
                    MaxSize::AnchorSizeFunction(f) => {
                        if let Some(px) = self.anchor_dimension(f,node,container,h,&item.style) { return Some(px); }
                        match f.fallback.as_ref() { Some(next) if matches!(next, MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_)) => v = next, _ => return None }
                    }
                    MaxSize::AnchorContainingCalcFunction(lp) => return calc(&lp.0,h,if h {basis.width} else {basis.height}),
                    _ => return None,
                }
            }
            None
        };
        let margin = |v:&Margin,h| match v { Margin::AnchorSizeFunction(f) => self.anchor_dimension(f,node,container,h,&item.style), Margin::AnchorContainingCalcFunction(lp) => calc(lp,h,inline_basis), _ => None };
        let sizes = [
            taffy::Size { width:size(&pos.width,true),height:size(&pos.height,false) },
            taffy::Size { width:size(&pos.min_width,true),height:size(&pos.min_height,false) },
            taffy::Size { width:max(&pos.max_width,true),height:max(&pos.max_height,false) }
        ];
        // pyro: the used px, for CSS transitions of the values (`BaseDocument::take_anchor_evals`).
        if !self.in_anchor_trial {
            for (i, s) in sizes.iter().enumerate() {
                self.record_anchor_used_opt(node.id, 4 + 2 * i, s.width);
                self.record_anchor_used_opt(node.id, 5 + 2 * i, s.height);
            }
        }
        Some((sizes.map(|size| wm.logical_size(size)),wm.logical_rect(taffy::Rect { left:margin(&margins.margin_left,true),right:margin(&margins.margin_right,true),top:margin(&margins.margin_top,false),bottom:margin(&margins.margin_bottom,false) })))
    }

    fn oof_anchor_insets(&self, node: NodeId, container: NodeId, size: taffy::Size<f32>, offset: taffy::Point<f32>) -> taffy::Rect<Option<f32>> {
        use stylo_taffy::WritingModeExt;
        use style::logical_geometry::{PhysicalSide, WritingMode};
        use style::values::computed::position::Inset;
        use style::values::generics::position::{GenericAnchorSide, AnchorSideKeyword as Side};
        let node = self.node_from_id(node);
        let container = self.node_from_id(container);
        let item = self.get_oof_item_style(taffy_node_id(node.id));
        let style = &item.style;
        let pos = style.get_position();
        let default_anchor = std::cell::OnceCell::new();
        let wm = container.primary_styles().map_or(WritingMode::empty(), |style| style.writing_mode);
        let size = wm.logical_size(size);
        let mut offset = wm.logical_point(offset);
        if wm.swaps_axes() && !wm.is_vertical_lr() { offset.x = self.anchor_physical_size(container).width - offset.x - size.width; }
        let coordinate = |target: &style::values::generics::position::TreeScoped<style::values::DashedIdent>, anchor_side: &style::values::computed::position::AnchorSide, side: PhysicalSide| {
            if !anchor_side.valid_for(side) { return None; }
            let (anchor,point, extent) = if target.value.0.is_empty() {
                self.default_anchor_rect(node,container,style)
            } else { self.anchor_rect(node,container,&target.value,target.scope) }?;
            let horizontal = side.parallel_to(PhysicalSide::Left);
            let adjustment_anchor = if target.value.0.is_empty() {
                Some(anchor)
            } else {
                let default = *default_anchor.get_or_init(|| self.default_anchor_rect(node, container, style).map(|(id, _, _)| id));
                default.filter(|&id| id == anchor || self.nodes[id].nearest_anchor_scrollport(horizontal) == self.nodes[anchor].nearest_anchor_scrollport(horizontal))
            };
            if let Some(anchor) = adjustment_anchor {
                let (old_x,old_y) = node.anchor_scroll_axes();
                node.set_anchor_scroll_axes(if horizontal {(Some(anchor),old_y)} else {(old_x,Some(anchor))});
            }
            let (start, length, available) = if horizontal { (point.x-offset.x,extent.width,size.width) } else { (point.y-offset.y,extent.height,size.height) };
            let reversed = matches!(side, PhysicalSide::Right | PhysicalSide::Bottom);
            let axis_reversed = |wm: WritingMode| {
                let start = if wm.is_vertical() == horizontal { wm.block_start_physical_side() } else { wm.inline_start_physical_side() };
                matches!(start, PhysicalSide::Right | PhysicalSide::Bottom)
            };
            let cb_wm = container.primary_styles()?.writing_mode;
            let fraction = match *anchor_side {
                GenericAnchorSide::Percentage(pct) => if axis_reversed(cb_wm) {1.0-pct.0} else {pct.0},
                GenericAnchorSide::Keyword(keyword) => match keyword {
                    Side::Center => 0.5, Side::Left | Side::Top => 0.0, Side::Right | Side::Bottom => 1.0,
                    Side::Inside => reversed as u8 as f32, Side::Outside => !reversed as u8 as f32,
                    Side::Start => axis_reversed(cb_wm) as u8 as f32, Side::End => !axis_reversed(cb_wm) as u8 as f32,
                    Side::SelfStart => axis_reversed(style.writing_mode) as u8 as f32, Side::SelfEnd => !axis_reversed(style.writing_mode) as u8 as f32,
                },
            };
            let coord = start + length*fraction;
            Some(if reversed {available-coord} else {coord})
        };
        let resolve = |mut value: &Inset, side: PhysicalSide| {
            use style::values::computed::length_percentage::{CalcNode,Unpacked};
            let horizontal = side.parallel_to(PhysicalSide::Left);
            let basis = CSSPixelLength::new(if horizontal {size.width} else {size.height});
            for depth in 0..64 {
                match value {
                    Inset::AnchorFunction(func) => { if let Some(v) = coordinate(&func.target_element,&func.side,side) {return Some(v)} value = func.fallback.as_ref()?; }
                    Inset::AnchorSizeFunction(func) => { if let Some(v) = self.anchor_dimension(func,node,container,horizontal,style) {return Some(v)} value = func.fallback.as_ref()?; }
                    Inset::AnchorContainingCalcFunction(lp) => {
                        let Unpacked::Calc(calc) = lp.unpack() else { return None };
                        return calc.substitute_anchors(|term| match term {
                            CalcNode::Anchor(func) => coordinate(&func.target_element,&(&func.side).into(),side),
                            CalcNode::AnchorSize(func) => self.anchor_dimension(func,node,container,horizontal,style),
                            _ => None,
                        }).map(|v|v.resolve(basis).px());
                    }
                    Inset::LengthPercentage(lp) if depth != 0 => return Some(lp.resolve(basis).px()),
                    _ => return None,
                }
            }
            None
        };
        let insets = taffy::Rect { left:resolve(&pos.left,PhysicalSide::Left), right:resolve(&pos.right,PhysicalSide::Right), top:resolve(&pos.top,PhysicalSide::Top), bottom:resolve(&pos.bottom,PhysicalSide::Bottom) };
        // pyro: the used px, for CSS transitions of the values (`BaseDocument::take_anchor_evals`).
        if !self.in_anchor_trial {
            for (slot, px) in [insets.left, insets.right, insets.top, insets.bottom].into_iter().enumerate() {
                self.record_anchor_used_opt(node.id, slot, px);
            }
        }
        wm.logical_rect(insets)
    }

    fn oof_anchor_area(&self, node: NodeId, container: NodeId, size: taffy::Size<f32>, offset: taffy::Point<f32>, trial: bool) -> Option<(taffy::Size<f32>, taffy::Point<f32>, taffy::Point<taffy::AlignSelf>, taffy::Point<f32>)> {
        use style::values::specified::position::PositionAreaTrack;
        let node = self.node_from_id(node);
        node.set_anchor_scroll_axes((None, None));
        node.set_anchor_visibility_target(None);
        node.set_anchor_invalid(false);
        let container = self.node_from_id(container);
        let item = self.get_oof_item_style(taffy_node_id(node.id));
        let style = &item.style;
        let pos = style.get_position();
        let valid = pos.position_visibility.contains(style::values::computed::PositionVisibility::ANCHOR_VALID);
        let visible = pos.position_visibility.contains(style::values::computed::PositionVisibility::ANCHOR_VISIBLE);
        if pos.position_area.is_none() && !valid && !visible {return None;}
        let default = self.default_anchor_rect(node,container,style);
        if visible {
            node.set_anchor_visibility_target(default.map(|(id,_,_)|id));
            node.tree().anchor_hiding.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if valid && default.is_none() {
            use style::values::computed::{position::Inset,length::{Size,MaxSize,Margin}};
            use style::values::specified::align::AlignFlags;
            let margin = style.get_margin();
            let referenced = !pos.position_area.is_none() || [pos.justify_self.0,pos.align_self.0].iter().any(|v|v.value()==AlignFlags::ANCHOR_CENTER)
                || [&pos.left,&pos.right,&pos.top,&pos.bottom].iter().any(|v|match v {Inset::AnchorFunction(f)=>f.target_element.value.0.is_empty(),Inset::AnchorSizeFunction(f)=>f.target_element.value.0.is_empty(),_=>false})
                || [&pos.width,&pos.height,&pos.min_width,&pos.min_height].iter().any(|v|matches!(v,Size::AnchorSizeFunction(f) if f.target_element.value.0.is_empty()))
                || [&pos.max_width,&pos.max_height].iter().any(|v|matches!(v,MaxSize::AnchorSizeFunction(f) if f.target_element.value.0.is_empty()))
                || [&margin.margin_left,&margin.margin_top,&margin.margin_bottom,&margin.margin_right].iter().any(|v|matches!(v,Margin::AnchorSizeFunction(f) if f.target_element.value.0.is_empty()));
            if referenced { node.tree().anchor_hiding.store(true, std::sync::atomic::Ordering::Relaxed); }
            node.set_anchor_invalid(referenced);
        }
        if pos.position_area.is_none() || default.is_none() {
            if !trial { self.anchor_area_snapshots.borrow_mut().remove(&node.id); }
            return None;
        }
        let (anchor,mut point, extent) = default?;
        use stylo_taffy::WritingModeExt;
        let wm = container.primary_styles()?.writing_mode;
        let area = pos.position_area.to_physical(wm, style.writing_mode);
        let tracks = (area.first.track()?, area.second.track()?);
        let axes = (tracks.0 != PositionAreaTrack::SpanAll, tracks.1 != PositionAreaTrack::SpanAll);
        node.set_anchor_scroll_axes((axes.0.then_some(anchor), axes.1.then_some(anchor)));
        let live = || self.position_try_scroll_offset(taffy_node_id(node.id), taffy_node_id(container.id));
        let is_viewport = self.oof_is_viewport(taffy_node_id(container.id)) && node.taffy_position() != taffy::Position::Fixed;
        let cb_scroll = self.timeline_scroll.as_ref().map_or_else(
            || {
                let point = if is_viewport { container.tree().viewport_scroll() } else { *container.scroll_offset() };
                taffy::Point { x: point.x as f32, y: point.y as f32 }
            },
            |(map, vp)| {
                let (x, y) = if is_viewport { *vp } else { map.get(&container.id).copied().unwrap_or_default() };
                taffy::Point { x: x as f32, y: y as f32 }
            },
        );
        let reverse = wm.swaps_axes() && !wm.is_vertical_lr();
        let size = wm.logical_size(size);
        let mut offset = wm.logical_point(offset);
        let mirror = if reverse { self.anchor_physical_size(container).width } else { 0.0 };
        if reverse { offset.x = mirror - offset.x - size.width; }
        let (cb_low_x, cb_low_y) = (offset.x - cb_scroll.x, offset.y - cb_scroll.y);
        let shift = if trial { live() } else {
            let key = (anchor, container.id, area, self.anchor_flush_choices.get(&node.id).copied().flatten());
            let live_shift = live();
            let fits_at_live = || {
                let prev = node.final_layout();
                let vx = prev.location.x - if axes.0 { live_shift.x } else { 0.0 };
                let vy = prev.location.y - if axes.1 { live_shift.y } else { 0.0 };
                let (lx, rx, _) = anchor::area_axis(tracks.0, point.x - live_shift.x, point.x - live_shift.x + extent.width, cb_low_x, cb_low_x + size.width);
                let (ty, by, _) = anchor::area_axis(tracks.1, point.y - live_shift.y, point.y - live_shift.y + extent.height, cb_low_y, cb_low_y + size.height);
                let eps = 0.5;
                vx >= lx.max(cb_low_x) - eps
                    && vy >= ty.max(cb_low_y) - eps
                    && vx + prev.size.width <= rx.min(cb_low_x + size.width) + eps
                    && vy + prev.size.height <= by.min(cb_low_y + size.height) + eps
            };
            let mut snapshots = self.anchor_area_snapshots.borrow_mut();
            let entry = snapshots.entry(node.id).or_insert_with(|| (key, live_shift));
            if entry.0 != key || (entry.1 != live_shift && !fits_at_live()) {
                *entry = (key, live_shift);
            }
            entry.1
        };
        point.x -= shift.x;
        point.y -= shift.y;
        let (left,right,horizontal) = anchor::area_axis(area.first.track()?, point.x, point.x + extent.width, cb_low_x, cb_low_x + size.width);
        let (top,bottom,vertical) = anchor::area_axis(area.second.track()?, point.y, point.y + extent.height, cb_low_y, cb_low_y + size.height);
        let horizontal = if reverse { match horizontal { taffy::AlignSelf::START => taffy::AlignSelf::END, taffy::AlignSelf::END => taffy::AlignSelf::START, other => other } } else { horizontal };
        let (dx, dy) = if trial {
            (0.0, 0.0)
        } else {
            (if axes.0 { shift.x } else { cb_scroll.x }, if axes.1 { shift.y } else { cb_scroll.y })
        };
        let (sx, sy) = (dx - cb_scroll.x, dy - cb_scroll.y);
        // The alignments above are physical (start = left/top). Taffy resolves them against the container's inline
        // axis, which runs the other way along `x` when the container's Taffy direction is `rtl` (`direction: rtl`,
        // or `sideways-lr` with `ltr`): flip that axis, or a box with the default alignment in a one-track area lands
        // on the cell's far edge (css-anchor-position-1 § position-area; WPT `position-area-align-justify-wm-dir`).
        let alignment = wm.logical_point(taffy::Point { x:horizontal, y:vertical });
        let alignment = if stylo_taffy::WritingModeExt::direction(wm) == taffy::Direction::Rtl {
            taffy::Point { x: match alignment.x { taffy::AlignSelf::START => taffy::AlignSelf::END, taffy::AlignSelf::END => taffy::AlignSelf::START, other => other }, y: alignment.y }
        } else { alignment };
        Some((
            wm.logical_size(taffy::Size { width: right - left, height: bottom - top }),
            wm.logical_point(taffy::Point { x: if reverse { mirror - right - dx } else { left + dx }, y: top + dy }),
            alignment,
            wm.logical_point(taffy::Point { x: if reverse { -sx } else { sx }, y: sy }),
        ))
    }

    fn oof_is_viewport(&self, container: NodeId) -> bool {
        let id = dom_node_id(container);
        let root = self.doc.root_node().id;
        id == root || self.nodes[id].parent == Some(root)
    }

    fn oof_viewport_scrollable(&self, container: NodeId) -> taffy::Point<bool> {
        if !self.oof_is_viewport(container) {
            return taffy::Point { x: false, y: false };
        }
        let root_el = self.doc.root_element();
        let overflow = root_el.layout_style().overflow();
        let viewport = self.stylist.device().au_viewport_size();
        let vw = viewport.width.to_f32_px();
        let vh = viewport.height.to_f32_px();
        let size = root_el.unrounded_layout().size;
        let body_size = root_el
            .children
            .iter()
            .filter_map(|&id| self.nodes.get(id))
            .map(|n| n.unrounded_layout().size)
            .fold(taffy::Size::ZERO, |a, b| taffy::Size {
                width: a.width.max(b.width),
                height: a.height.max(b.height),
            });
        let w = size.width.max(body_size.width);
        let h = size.height.max(body_size.height);
        taffy::Point {
            x: overflow.x != taffy::Overflow::Hidden && overflow.x != taffy::Overflow::Clip && w > vw + 0.5,
            y: overflow.y != taffy::Overflow::Hidden && overflow.y != taffy::Overflow::Clip && h > vh + 0.5,
        }
    }

    fn oof_container_scroll(&self, container: NodeId) -> taffy::Point<f32> {
        let node = self.node_from_id(container);
        let overflow = node.layout_style().overflow();
        let offset = self.timeline_scroll.as_ref().map_or_else(
            || {
                let point = node.scroll_offset();
                (point.x as f32, point.y as f32)
            },
            |(map, _)| map.get(&node.id).map_or((0.0, 0.0), |&(x, y)| (x as f32, y as f32)),
        );
        let phys = taffy::Point {
            x: if overflow.x.is_scroll_container() { offset.0 } else { 0.0 },
            y: if overflow.y.is_scroll_container() { offset.1 } else { 0.0 },
        };
        node.primary_styles().map_or(phys, |style| {
            use stylo_taffy::WritingModeExt;
            let wm = style.writing_mode;
            let mut logical = wm.logical_point(phys);
            if wm.swaps_axes() && !wm.is_vertical_lr() {
                logical.y = -logical.y;
            }
            logical
        })
    }

    fn oof_anchor_scroll_offset(&self, node: NodeId, container: NodeId) -> taffy::Point<f32> {
        let candidate = self.node_from_id(node);
        if candidate.anchor_scroll_axes() == (None, None) {
            return taffy::Point::ZERO;
        }
        let container_node = self.node_from_id(container);
        let shift = candidate.anchor_scroll_offset_in(Some(container_node.id), |id| {
            if let Some((map, viewport)) = self.timeline_scroll.as_ref() {
                let (x, y) = id.map_or(*viewport, |id| map.get(&id).copied().unwrap_or_default());
                crate::Point { x, y }
            } else {
                id.map_or_else(|| container_node.tree().viewport_scroll(), |id| *self.nodes[id].scroll_offset())
            }
        });
        let phys = taffy::Point { x: shift.x as f32, y: shift.y as f32 };
        container_node.primary_styles().map_or(phys, |style| {
            use stylo_taffy::WritingModeExt;
            let wm = style.writing_mode;
            let mut logical = wm.logical_point(phys);
            if wm.swaps_axes() && !wm.is_vertical_lr() {
                logical.y = -logical.y;
            }
            logical
        })
    }

    fn clear_anchor_geometry_dependencies(&mut self, node_id: NodeId) {
        self.doc.clear_anchor_transform_sources(dom_node_id(node_id));
    }

    fn clear_hoisted_children(&mut self, node_id: NodeId) {
        let containing_block = dom_node_id(node_id);
        self.doc.clear_anchor_try_sources(containing_block);
        let hoisted = std::mem::take(&mut *self.node_from_id(node_id).hoisted_children.borrow_mut());
        for &hoisted_id in hoisted.iter() {
            // A box which has since been claimed by another containing block
            // must keep pointing at that one.
            if let Some(node) = self.nodes.get(hoisted_id) {
                if node.oof_containing_block() == Some(containing_block) {
                    node.set_oof_containing_block(None);
                    self.doc.oof_hoisted.remove(&hoisted_id);
                }
            }
        }
        let mut list = hoisted;
        list.clear();
        *self.node_from_id(node_id).hoisted_children.borrow_mut() = list;
    }

    /// pyro: an element in the top layer (a modal dialog, a showing popover) has the initial
    /// containing block as its static-position rectangle.
    fn containing_block_passes_over(&self, container: NodeId, candidate: NodeId) -> bool {
        if self.resolving_top_layer_icb {
            return false;
        }
        // pyro: a top-layer element's containing block is always the initial containing block
        // (viewport), never a positioned ancestor (WPT `popover-open-overflow-display.tentative.html`).
        let container = dom_node_id(container);
        if self.doc.try_root_element().is_some_and(|root| root.id == container) {
            return false;
        }
        let candidate_id = dom_node_id(candidate);
        if self.doc.is_in_top_layer(candidate_id) {
            return true;
        }
        // pyro: a positioned box between a column spanner and its multi-column container is no
        // containing block of the spanner's out-of-flow descendants (`layout::multicol`).
        let mut at = self.nodes[candidate_id].parent;
        while let Some(node) = at {
            if node == container {
                return false;
            }
            if self.doc.is_in_top_layer(node) {
                return true;
            }
            if self.nodes[node].primary_styles().is_some_and(|s| s.get_column().column_span == style::values::computed::ColumnSpan::All) {
                // The multi-column container it spans, and whether `container` is between them.
                let mut up = self.nodes[node].layout_parent.get();
                let mut between = false;
                while let Some(m) = up {
                    if m == container {
                        between = true;
                    } else if self.doc.is_column_spanner_of(m, node) && multicol::is_multicol_node(&self.nodes[m]) {
                        return between;
                    }
                    up = self.nodes[m].layout_parent.get();
                }
                return false;
            }
            at = self.nodes[node].parent;
        }
        false
    }

    fn static_position_is_containing_block(&self, node_id: NodeId) -> bool {
        !self.resolving_top_layer_icb && self.doc.is_in_top_layer(dom_node_id(node_id))
    }

    fn add_hoisted_children(&mut self, node_id: NodeId, hoisted: &[NodeId]) {
        let containing_block = dom_node_id(node_id);
        let node = self.node_from_id(node_id);
        node.hoisted_children
            .borrow_mut()
            .extend(hoisted.iter().copied().map(dom_node_id));
        for &hoisted_id in hoisted {
            let hoisted_node = self.node_from_id(hoisted_id);
            if hoisted_node.flags.contains(NodeFlags::POSITION_TRY_OPTIONS) || hoisted_node.anchor_scroll_axes() != (None, None) {
                let mut sources = vec![Some(containing_block)];
                hoisted_node.anchor_scroll_offset_in(Some(containing_block), |source| {
                    if source.is_none_or(|id| {
                        let overflow = taffy::CoreStyle::overflow(&self.nodes[id].layout_style());
                        overflow.x.is_scroll_container() || overflow.y.is_scroll_container()
                    }) { sources.push(source); }
                    crate::Point::ZERO
                });
                for source in sources {
                    self.doc.anchor_try_scrollports.entry(source).or_default().insert(containing_block);
                    self.doc.anchor_try_sources.entry(containing_block).or_default().insert(source);
                }
            }
            self.node_from_id(hoisted_id)
                .set_oof_containing_block(Some(containing_block));
            self.doc.oof_hoisted.insert(dom_node_id(hoisted_id));
        }
    }

    fn get_detailed_layout_info(&self, node_id: NodeId) -> &DetailedLayoutInfo<Atom> {
        self.node_from_id(node_id)
            .element_data()
            .map(|element| element.detailed_layout_info())
            .unwrap_or(&DetailedLayoutInfo::None)
    }
}

impl LayoutPassState<'_> {
    pub(crate) fn clear_oof_hoisted(&mut self, id: crate::NodeId) {
        self.nodes[id].set_oof_containing_block(None);
        self.doc.oof_hoisted.remove(&id);
    }

    /// pyro: Quirks Mode §3.6 and §3.7: in quirks mode the root `html` element, and a `body` that is its
    /// child, each in flow with an `auto` height, fill their containing block: the html element the
    /// viewport less its margins, the body the html element's content box less its own margins. The
    /// border-box height, which is their least height and what their children's `stretch` and percentage
    /// heights resolve against (Blink `IsQuirkyAndFillsViewport`; WPT css-sizing `stretch/stretch-quirk-*`).
    /// `parent_size`: the containing block (the html element passes its own on to the body through the
    /// percentage height quirk).
    pub(crate) fn quirky_fill_height(&self, node_id: crate::NodeId, parent_size: Size<Option<f32>>) -> Option<f32> {
        use style::values::specified::box_::{DisplayInside, DisplayOutside};
        use taffy::{CoreStyle as _, ResolveOrZero as _};
        if !self.tree().quirks_mode {
            return None;
        }
        let node = &self.nodes[node_id];
        let el = node.data.downcast_element()?;
        let root = self.root_element();
        let is_root = node_id == root.id;
        let is_body = !is_root && el.name.local == local_name!("body") && node.parent == Some(root.id);
        if !(is_root || is_body) || (is_root && el.name.local != local_name!("html")) {
            return None;
        }
        let block_size_is_auto = |styles: &style::properties::ComputedValues| {
            if styles.writing_mode.is_vertical() {
                styles.get_position().width.is_auto()
            } else {
                styles.get_position().height.is_auto()
            }
        };
        let fills = |node: &Node| {
            let Some(styles) = node.primary_styles() else { return false };
            let box_style = styles.get_box();
            box_style.display.outside() == DisplayOutside::Block
                && matches!(
                    box_style.display.inside(),
                    DisplayInside::Flow | DisplayInside::FlowRoot | DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes | DisplayInside::Layout
                )
                && !box_style.position.is_absolutely_positioned()
                && box_style.float == style::computed_values::float::T::None
                && block_size_is_auto(&styles)
        };
        let root_flow_container = root.primary_styles().is_some_and(|styles| {
            let box_style = styles.get_box();
            box_style.display.outside() == DisplayOutside::Block
                && matches!(box_style.display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
        });
        if !fills(node) || (is_body && !root_flow_container) {
            return None;
        }
        let width = parent_size.width;
        let height = parent_size.height?;
        let style = self.child_layout_style(node);
        let mut margin = style.margin().resolve_or_zero(width, resolve_calc_value);
        // pyro: the body's top margin as it collapsed with its first child's (Chrome: a `<p>`'s
        // 16px margin through the body's 8px leaves 576px of a 600px viewport, not 584: WPT
        // css-overflow `line-clamp/block-ellipsis-quirk-001` under classic scrollbars).
        if is_body {
            let pb = style.padding().resolve_or_zero(width, resolve_calc_value).top
                + style.border().resolve_or_zero(width, resolve_calc_value).top;
            drop(style);
            if pb == 0.0 {
                let first = node.layout_children.borrow().as_ref().and_then(|children| {
                    children.iter().copied().find(|&c| {
                        let child = &self.nodes[c];
                        !child.is_out_of_flow()
                            && child.primary_styles().is_some_and(|s| {
                                s.get_box().display.outside() == DisplayOutside::Block
                                    && s.get_box().float == style::computed_values::float::T::None
                            })
                    })
                });
                if let Some(first) = first {
                    let child_top = self.child_layout_style(&self.nodes[first]).margin().resolve_or_zero(width, resolve_calc_value).top;
                    let (a, b) = (margin.top, child_top);
                    margin.top = a.max(b).max(0.0) + a.min(b).min(0.0);
                }
            }
        }
        Some((height - margin.top - margin.bottom).max(0.0))
    }

    #[cfg(feature = "floats")]
    fn clear_layout_cache_of(&mut self, node_id: NodeId) {
        use taffy::CacheTree as _;
        self.cache_clear(node_id);
    }

    /// pyro: a measuring run (`RunMode::ComputeSize`) left the lines of the inline root `node_id`
    /// elsewhere than its last final layout did (`TextLayout::final_lines`): its lines, their
    /// alignment or the places of its inline boxes are not those of that layout any more, and a
    /// cached final layout would leave them so. The root is marked `FINAL_LAYOUT_STALE`: its next
    /// final layout runs again (`cache_get`), and clears the mark (`cache_store`). So are the
    /// boxes around it that are being laid out (`IN_LAYOUT`, up to one that is not): this pass may
    /// ask one of them for a final layout it has cached, which would not lay the root out again (a
    /// table measures a cell for its columns after an earlier step laid the cell's `inline-flex`
    /// out). Boxes not being laid out are left alone: a box laid out alone (an absolutely
    /// positioned box of the root) would make them run again in the next pass. A column flex item
    /// measured at the available width and then stretched to its container's, in a table cell or a
    /// flex item that is measured before it is laid out, had its text aligned to the available
    /// width. A root still marked at the end of the pass is laid out again with the boxes it is in
    /// (`mark_stale_lines_up`, `BaseDocument::resolve_layout`).
    #[inline(never)]
    pub(crate) fn mark_final_layout_stale(&mut self, node_id: crate::NodeId) {
        let node = &mut self.nodes[node_id];
        if node.flags.contains(NodeFlags::FINAL_LAYOUT_STALE) {
            return;
        }
        node.flags.insert(NodeFlags::FINAL_LAYOUT_STALE);
        self.stale_lines.push(node_id);
        let mut id = self.nodes[node_id].layout_parent.get();
        while let Some(current) = id {
            let node = &mut self.nodes[current];
            if !node.flags.contains(NodeFlags::IN_LAYOUT) || node.flags.contains(NodeFlags::FINAL_LAYOUT_STALE) {
                break;
            }
            node.flags.insert(NodeFlags::FINAL_LAYOUT_STALE);
            id = node.layout_parent.get();
        }
    }

    /// pyro: marks the boxes that the inline roots this pass left `FINAL_LAYOUT_STALE` (see
    /// `mark_final_layout_stale`) are laid out in, up to one marked already, so that a layout
    /// from the root reaches those roots again; whether there were any.
    pub(crate) fn mark_stale_lines_up(&mut self) -> bool {
        let mut any = false;
        for root in std::mem::take(&mut self.stale_lines) {
            if !self.nodes[root].flags.contains(NodeFlags::FINAL_LAYOUT_STALE) {
                continue;
            }
            any = true;
            let mut id = self.nodes[root].layout_parent.get();
            while let Some(current) = id {
                let node = &mut self.nodes[current];
                if node.flags.contains(NodeFlags::FINAL_LAYOUT_STALE) {
                    break;
                }
                node.flags.insert(NodeFlags::FINAL_LAYOUT_STALE);
                id = node.layout_parent.get();
            }
        }
        any
    }
}

impl taffy::CacheTree for LayoutPassState<'_> {
    #[inline]
    fn cache_get(
        &mut self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
    ) -> Option<taffy::LayoutOutput> {
        let node = self.node_from_id_mut(node_id);
        // pyro: see `mark_final_layout_stale`.
        if inputs.run_mode == RunMode::PerformLayout && node.flags.contains(NodeFlags::FINAL_LAYOUT_STALE) {
            return None;
        }
        node.try_layout_data_mut()?.cache.get(inputs)
    }

    #[inline]
    fn cache_store(
        &mut self,
        node_id: NodeId,
        inputs: &taffy::LayoutInput,
        layout_output: taffy::LayoutOutput,
    ) {
        let node = self.node_from_id_mut(node_id);
        if inputs.run_mode == RunMode::PerformLayout {
            node.flags.remove(NodeFlags::FINAL_LAYOUT_STALE);
        }
        node.cache_mut().store(inputs, layout_output);
    }

    #[inline]
    fn cache_clear(&mut self, node_id: NodeId) {
        self.node_from_id_mut(node_id).clear_layout_cache();
    }
}

impl taffy::LayoutBlockContainer for LayoutPassState<'_> {
    type BlockContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type BlockItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }

    fn float_shape_bands(
        &self,
        child_node_id: NodeId,
        margin_box: taffy::Size<f32>,
        margin: taffy::Rect<f32>,
        containing_block_width: f32,
    ) -> Option<Vec<shape_outside::Band>> {
        let node = self.node_from_id(child_node_id);
        let style = node.primary_styles()?;
        let image = node.element_data().and_then(|e| e.shape_images().first()).and_then(Option::as_ref).map(|d| &d.image);
        shape_outside::float_bands_for(&style, margin_box, margin, self.layout_wm, containing_block_width, image)
    }

    fn block_child_width_fits_content(&self, child_node_id: NodeId) -> bool {
        // Form controls keep their intrinsic width as block-level boxes (Chromium).
        let Some(el) = self.node_from_id(child_node_id).data.downcast_element() else {
            return false;
        };
        match el.name.local {
            local_name!("select") => !construct::is_base_select(self.node_from_id(child_node_id)),
            local_name!("textarea") | local_name!("button") => true,
            local_name!("input") => !matches!(el.attr(local_name!("type")), Some("hidden")),
            _ => false,
        }
    }

    fn block_child_establishes_formatting_context(&self, child_node_id: NodeId) -> bool {
        // pyro: a multi-column container is a block formatting context root (Multi-column
        // Layout 1 §2), which its parent keeps clear of floats.
        // pyro: so is a block container whose writing mode is not its parent's (css-writing-modes-3
        // §3.2: it establishes an independent formatting context): an orthogonal flow beside
        // floats is placed clear of them.
        multicol::is_multicol_node(self.node_from_id(child_node_id))
            || self.establishes_writing_mode_root(child_node_id)
            // pyro: so is a column spanner (Multi-column Layout 1 §6), as wide as its
            // container, not its column (its lines are not broken at the column's width).
            || self.is_current_column_spanner(dom_node_id(child_node_id))
            // pyro: and a fieldset (HTML rendering §15.3.13), which its parent places beside
            // floats, not over them.
            || self.node_from_id(child_node_id).is_fieldset()
            // pyro: HTML-in-Canvas: direct children of `<canvas content=drawable>` establish an
            // independent formatting context so child margins do not collapse out of them.
            || self
                .node_from_id(child_node_id)
                .layout_parent
                .get()
                .and_then(|parent| self.nodes.get(parent))
                .and_then(|parent| parent.element_data())
                .is_some_and(|parent| parent.is_drawable_canvas())
            // pyro: CSS Layout API: children of a registered `layout()` box establish
            // independent formatting contexts (also when falling back to block layout).
            || self
                .node_from_id(child_node_id)
                .parent
                .is_some_and(|p| self.is_custom_layout_registered(p))
    }

    fn block_child_min_top(&self, child_node_id: NodeId) -> Option<f32> {
        self.child_min_top(child_node_id)
    }

    fn block_child_overflow_trim(&self, child_node_id: NodeId) -> f32 {
        if self.multicol_strip_depth == 0 || self.parallel_monolithic_trims.is_empty() {
            return 0.0;
        }
        self.parallel_monolithic_trims.get(&dom_node_id(child_node_id)).copied().unwrap_or(0.0)
    }

    fn block_container_fragmentainer(&self, node_id: NodeId) -> Option<(f32, f32)> {
        let (active_id, content_top, height) = self.active_multicol_fragmentainer?;
        (dom_node_id(node_id) == active_id).then_some((content_top, height))
    }

    fn block_child_is_fragmentable(&self, child_node_id: NodeId) -> bool {
        let node = &self.nodes[dom_node_id(child_node_id)];
        node.primary_styles().is_some_and(|style| {
            (multicol::fragmentable(node, &style) || multicol::fragmentable_flex_or_grid(node, &style))
                && !multicol::avoids_column_break_inside(&style)
        })
    }

    fn set_parallel_exclusions(&mut self, child_node_id: NodeId, exclusions: Vec<(f32, f32, f32, f32, bool)>) {
        if !exclusions.is_empty() {
            use taffy::CacheTree as _;
            self.cache_clear(child_node_id);
        }
        self.active_parallel_owner = Some(child_node_id);
        self.active_parallel_exclusions = exclusions;
    }

    fn set_parallel_fragmentainer(&mut self, child_node_id: NodeId, fragmentainer: Option<(f32, f32)>) {
        self.active_parallel_owner = Some(child_node_id);
        self.active_parallel_fragmentainer = fragmentainer;
    }

    fn take_parallel_exclusions(&mut self, node_id: NodeId) -> Vec<(f32, f32, f32, f32, bool)> {
        if self.active_parallel_owner == Some(node_id) {
            self.active_parallel_fragmentainer = None;
            self.active_parallel_owner = None;
            std::mem::take(&mut self.active_parallel_exclusions)
        } else {
            Vec::new()
        }
    }

    fn clear_parallel_exclusions(&mut self) {
        self.active_parallel_owner = None;
        self.active_parallel_exclusions.clear();
        self.active_parallel_fragmentainer = None;
    }

    fn set_parallel_bfc_inline_rects(&mut self, child_node_id: NodeId, rects: Vec<(f32, f32, f32, f32)>) {
        let id = dom_node_id(child_node_id);
        if rects.is_empty() {
            self.parallel_bfc_inline_rects.remove(&id);
        } else {
            self.parallel_bfc_inline_rects.insert(id, rects);
        }
    }

    fn block_child_clears_floats(&self, child_node_id: NodeId) -> bool {
        // pyro: a column spanner comes after the floats before it: they are in the row of columns
        // it ends (Chromium; WPT css-multicol `spanner-in-child-after-parallel-flow-*`).
        self.is_current_column_spanner(dom_node_id(child_node_id))
    }

    fn block_child_run_in_clear(&self, child_node_id: NodeId) -> taffy::Clear {
        let Some(&run_in) = self.doc.run_in_targets.get(&dom_node_id(child_node_id)) else {
            return taffy::Clear::None;
        };
        let Some(node) = self.doc.nodes.get(run_in) else {
            return taffy::Clear::None;
        };
        if !node.flags.contains(crate::node::NodeFlags::RUNS_IN) {
            return taffy::Clear::None;
        }
        node.primary_styles()
            .map_or(taffy::Clear::None, |s| stylo_taffy::convert::clear(s.get_box().clear))
    }

    fn block_child_container_query_width(&self, child_node_id: NodeId) -> Option<Option<f32>> {
        use style::values::specified::ContainerType;
        let id = dom_node_id(child_node_id);
        let node = &self.nodes[id];
        let style = node.primary_styles()?;
        if !style.get_box().slow_clone_container_type().intersects(ContainerType::SIZE | ContainerType::INLINE_SIZE)
            || !style.writing_mode.is_horizontal()
        {
            return None;
        }
        drop(style);
        // (A container no query reads is placed as any box: it has no size recorded, ever.)
        let content = self.nodes.container_query_sizes.lock().unwrap().get(&id)?.size.width;
        let Some(content) = content else { return Some(None) };
        use taffy::{CoreStyle as _, ResolveOrZero as _};
        let layout_style = node.layout_style();
        let inset = layout_style.padding().resolve_or_zero(None, resolve_calc_value).horizontal_axis_sum()
            + layout_style.border().resolve_or_zero(None, resolve_calc_value).horizontal_axis_sum()
            // (the recorded size is less the gutters: `Node::container_query_gutters`)
            + node.container_query_gutters().width;
        Some(Some(content.to_f32_px() + inset))
    }

    fn block_child_float_floor(&self, child_node_id: NodeId) -> Option<f32> {
        self.container_float_floors.get(&dom_node_id(child_node_id)).copied()
    }

    fn set_block_child_float_floor(&mut self, child_node_id: NodeId, y: f32) {
        self.container_float_floors.insert(dom_node_id(child_node_id), y);
    }

    fn block_child_is_orthogonal(&self, child_node_id: NodeId) -> bool {
        #[cfg(feature = "writing-mode")]
        {
            self.layout_wm_of(dom_node_id(child_node_id)).is_vertical() != self.layout_wm.is_vertical()
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = child_node_id;
            false
        }
    }

    fn block_container_passes_percentage_height(&self, node_id: NodeId) -> bool {
        let node = self.node_from_id(node_id);
        node.is_split_inline() || node.is_inline_with_only_block_children() || self.quirks_skips_for_percent_height(node)
    }

    fn block_container_passes_stretch_height(&self, node_id: NodeId) -> bool {
        // pyro: Quirks Mode §3.5 applies to percentage heights, not `stretch`
        // (WPT css-flexbox `percentage-size-quirks-005`).
        let node = self.node_from_id(node_id);
        node.is_split_inline() || node.is_inline_with_only_block_children() || node.is_anonymous()
    }

    fn block_container_stretch_margins_adjoin(&self, node_id: NodeId) -> Option<taffy::Line<bool>> {
        let node = self.node_from_id(node_id);
        if !(node.is_split_inline() || node.is_inline_with_only_block_children() || node.is_anonymous()) {
            return None;
        }
        let mut cur = node.layout_parent.get()?;
        loop {
            let parent = self.get_node(cur)?;
            if parent.is_split_inline() || parent.is_inline_with_only_block_children() || parent.is_anonymous() {
                cur = parent.layout_parent.get()?;
                continue;
            }
            let style = parent.primary_styles()?;
            let display = style.clone_display();
            let establishes_bfc = display.inside() != style::values::specified::box_::DisplayInside::Flow
                || style.clone_position() != style::computed_values::position::T::Static
                || style.clone_float().is_floating()
                || style.clone_overflow_x().is_scrollable()
                || style.clone_overflow_y().is_scrollable()
                || style.get_column().is_multicol()
                || !style.get_box().used_containment().is_empty();
            let padding = style.get_padding();
            let border = style.get_border();
            let pad_top = padding.padding_top.0.to_length().map_or(1.0, |l| l.px());
            let pad_bottom = padding.padding_bottom.0.to_length().map_or(1.0, |l| l.px());
            let border_top = if border.border_top_style.none_or_hidden() { 0.0 } else { border.border_top_width.0.to_f32_px() };
            let border_bottom = if border.border_bottom_style.none_or_hidden() { 0.0 } else { border.border_bottom_width.0.to_f32_px() };
            return Some(taffy::Line {
                start: !establishes_bfc && pad_top == 0.0 && border_top == 0.0,
                end: !establishes_bfc && pad_bottom == 0.0 && border_bottom == 0.0,
            });
        }
    }

    fn block_container_restricts_percent_scrollers(&self, node_id: NodeId) -> bool {
        // pyro: a table cell's in a table of non-`auto` height (`LayoutPassState::restricted_cell`;
        // WPT css-tables `percentage-sizing-of-table-cell-007` against `-children-005`).
        self.restricted_cell == Some(dom_node_id(node_id))
    }

    fn block_container_fill_height(&self, node_id: NodeId, parent_size: Size<Option<f32>>) -> Option<f32> {
        self.quirky_fill_height(dom_node_id(node_id), parent_size)
    }

    fn block_child_is_rendered_legend(&self, child_node_id: NodeId) -> bool {
        // pyro: the first layout child of a fieldset that is a `legend` (`place_rendered_legend`)
        let id = dom_node_id(child_node_id);
        let node = &self.nodes[id];
        if !node.data.downcast_element().is_some_and(|el| el.name.local == local_name!("legend")) {
            return false;
        }
        node.layout_parent.get().is_some_and(|parent| {
            let parent = &self.nodes[parent];
            parent.is_fieldset()
                && parent.layout_children.borrow().as_ref().and_then(|children| children.first().copied()) == Some(id)
        })
    }

    fn block_container_is_fragmented(&self, node_id: NodeId) -> bool {
        // pyro: in a multi-column strip, through block containers only: a scroll container, or a
        // flex, grid or table box between the box and the multi-column container (or the box
        // itself a scroll container), is monolithic and fragments nothing in it (`layout::multicol`).
        if self.multicol_strip_depth == 0 {
            return false;
        }
        let mut at = Some(dom_node_id(node_id));
        while let Some(id) = at {
            let node = &self.nodes[id];
            let Some(style) = node.primary_styles() else {
                at = node.layout_parent.get().or(node.parent);
                continue;
            };
            if id != dom_node_id(node_id) && super::layout::multicol::is_multicol_style(&style) {
                return true;
            }
            let box_ = style.get_box();
            if box_.overflow_x.is_scrollable() || box_.overflow_y.is_scrollable() {
                return false;
            }
            // pyro: a box that is, or sits in, an unbreakable chain (`break-inside: avoid`) breaks
            // nowhere while it fits a column, so it aligns its content as in any block (css-align-3
            // § 5.1 applies per fragment; WPT css-align `blocks/align-content-block-002..011`).
            // One taller than the column would still be cut: the cut is at the column end, the
            // alignment stays that of the whole box.
            if super::layout::multicol::avoids_column_break_inside(&style) {
                return false;
            }
            use style::values::specified::box_::DisplayInside;
            if !matches!(style.clone_display().inside(), DisplayInside::Flow | DisplayInside::FlowRoot) {
                return false;
            }
            drop(style);
            at = node.layout_parent.get().or(node.parent);
        }
        false
    }

    fn block_container_percentage_height(&self, node_id: NodeId) -> Option<f32> {
        self.multicol_percent_height
            .filter(|(container, _)| *container == dom_node_id(node_id))
            .or(self.cell_percent_height.filter(|(cell, _)| *cell == dom_node_id(node_id)))
            .map(|(_, height)| height)
    }

    fn block_container_direction(&self, node_id: NodeId) -> Option<taffy::Direction> {
        use taffy::CoreStyle as _;
        let mut node = self.node_from_id(node_id);
        if !(node.is_split_inline() || node.is_inline_with_only_block_children()) {
            return None;
        }
        // The nearest box that is a block container.
        while node.is_split_inline() || node.is_inline_with_only_block_children() {
            node = &self.nodes[node.parent?];
        }
        node.primary_styles()?;
        Some(self.child_layout_style(node).direction())
    }

    fn block_child_flow_overlap(&self, child_node_id: NodeId) -> (bool, bool) {
        // pyro: a child that paints whole (a layer root, a float, a flex container) keeps its
        // content's order to itself.
        let child = self.node_from_id(child_node_id);
        let flags = child.flags;
        // pyro: a flex or grid container whose items paint with the inline content
        // (`Node::items_paint_in_ancestor_phases`): its items that reach past its box overflow it.
        if child.items_paint_in_ancestor_phases() {
            let height = child.unrounded_layout().size.height;
            let children = child.layout_children.borrow();
            let overflows = children.as_deref().unwrap_or(&[]).iter().any(|&id| {
                let item = &self.nodes[id];
                let layout = item.unrounded_layout();
                !item.is_out_of_flow() && (layout.location.y < -0.01 || layout.location.y + layout.size.height > height + 0.01)
            });
            return (false, overflows);
        }
        if !flags.intersects(NodeFlags::FLOW_BOXES_OVERLAP | NodeFlags::FLOW_CONTENT_OVERFLOWS)
            || !child.paints_in_ancestor_phases()
        {
            return (false, false);
        }
        (flags.contains(NodeFlags::FLOW_BOXES_OVERLAP), flags.contains(NodeFlags::FLOW_CONTENT_OVERFLOWS))
    }

    fn set_block_flow_overlap(&mut self, node_id: NodeId, overlap: bool, overflows: bool) {
        let flags = &mut self.node_from_id_mut(node_id).flags;
        flags.set(NodeFlags::FLOW_BOXES_OVERLAP, overlap);
        flags.set(NodeFlags::FLOW_CONTENT_OVERFLOWS, overflows);
    }

    #[inline(always)]
    fn compute_block_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: taffy::LayoutInput,
        mut block_ctx: Option<&mut BlockContext<'_>>,
    ) -> taffy::LayoutOutput {
        // A block in a formatting context with floats depends on them, which
        // the cache doesn't key on: it is laid out afresh, and one that placed
        // floats is not replayed from the cache later (its floats would not
        // be placed again).
        #[cfg(feature = "floats")]
        if block_ctx.as_ref().is_some_and(|ctx| ctx.has_floats()) {
            self.clear_layout_cache_of(node_id);
            return self.compute_child_layout_internal(node_id, inputs, block_ctx);
        }
        // A block laid out with its parent's block-end margin trimming reaching into it (taffy's
        // `BlockContext::trims_block_end`) is laid out afresh and not cached either: the cache
        // does not key on it.
        if block_ctx.as_ref().is_some_and(|ctx| ctx.trims_block_end()) {
            self.clear_layout_cache_of(node_id);
            let output = self.compute_child_layout_internal(node_id, inputs, block_ctx);
            self.clear_layout_cache_of(node_id);
            return output;
        }
        let output = compute_cached_layout(self, node_id, inputs, |tree, node_id, inputs| {
            tree.compute_child_layout_internal(node_id, inputs, block_ctx.as_deref_mut())
        });
        #[cfg(feature = "floats")]
        if block_ctx.as_ref().is_some_and(|ctx| ctx.has_floats()) {
            self.clear_layout_cache_of(node_id);
        }
        output
    }
}

impl taffy::LayoutFlexboxContainer for LayoutPassState<'_> {
    type FlexboxContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type FlexboxItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn record_flex_lines(&mut self, owner: NodeId, lines: impl FnOnce() -> taffy::FlexLinesInfo) {
        // pyro: only a container that paints gap decorations keeps its lines (css-gaps-1); the rest
        // pay for nothing. The lines of an earlier layout go when it stops painting them.
        let node = self.node_from_id_mut(owner);
        let wanted = node.paints_gap_rules();
        if let Some(el) = node.element_data_mut() {
            if wanted {
                el.rare_mut().flex_lines = Some(Box::new(lines()));
            } else if let Some(rare) = el.rare.as_deref_mut() {
                rare.flex_lines = None;
            }
        }
    }

    fn record_flex_item_positions(&mut self, owner: NodeId, items: impl Iterator<Item = (NodeId, usize, usize)>) {
        let node = self.node_from_id_mut(owner);
        let requested = node.primary_styles().is_some_and(|s| s.get_position().reading_flow == style::values::computed::ReadingFlow::FlexVisual);
        if let Some(el) = node.element_data_mut() {
            if requested {
                el.rare_mut().detailed_layout_info = DetailedLayoutInfo::FlexReadingOrder(Box::new(items.collect()));
            } else if let Some(rare) = el.rare.as_deref_mut()
                && matches!(rare.detailed_layout_info, DetailedLayoutInfo::FlexReadingOrder(_))
            {
                rare.detailed_layout_info = DetailedLayoutInfo::None;
            }
        }
    }

    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }
}

impl taffy::LayoutGridContainer for LayoutPassState<'_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        self.child_layout_style(self.node_from_id(child_node_id))
    }

    fn has_orthogonal_grid_item(&self, node_id: NodeId) -> bool {
        #[cfg(feature = "writing-mode")]
        {
            let parent_vertical = self.layout_wm.is_vertical();
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|&child_id| {
                    let child = &self.nodes[child_id];
                    !child.is_out_of_flow() && self.layout_wm_of(child_id).is_vertical() != parent_vertical
                })
        }
        #[cfg(not(feature = "writing-mode"))]
        {
            let _ = node_id;
            false
        }
    }

    fn set_detailed_grid_info(
        &mut self,
        node_id: NodeId,
        detailed_grid_info: taffy::DetailedGridInfo<Atom>,
    ) {
        let node = self.node_from_id_mut(node_id);
        if let Some(element) = node.element_data_mut() {
            element.rare_mut().detailed_layout_info = DetailedLayoutInfo::Grid(Box::new(detailed_grid_info));
        }
    }

    /// pyro: the context of a subgrid (`LayoutData::subgrid`), while its layout parent is a grid (one
    /// left from when it was another grid's item is not read).
    fn subgrid_context(&self, node_id: NodeId) -> Option<taffy::SubgridContext<Atom>> {
        let node = self.node_from_id(node_id);
        let parent = node.layout_parent.get()?;
        let parent_is_grid = self.nodes[parent]
            .primary_styles()
            .is_some_and(|style| {
                matches!(
                    style.clone_display().inside(),
                    style::values::specified::box_::DisplayInside::Grid
                        | style::values::specified::box_::DisplayInside::GridLanes
                )
            });
        if !parent_is_grid {
            return None;
        }
        node.layout_data().subgrid.as_deref().cloned()
    }

    /// pyro: a subgrid's layout depends on its context as on its inputs: a new one drops its cached layouts.
    fn set_subgrid_context(&mut self, node_id: NodeId, context: Option<taffy::SubgridContext<Atom>>) {
        let node = self.node_from_id_mut(node_id);
        if node.layout_data().subgrid.as_deref() == context.as_ref() {
            return;
        }
        node.layout_data_mut().subgrid = context.map(Box::new);
        node.clear_layout_cache();
    }
}

/// pyro: read-only empty-child view of [`LayoutPassState`] so `compute_grid_layout` can size a
/// `contain: size` grid container as if it had no contents (css-contain-2 § 3.1).
struct EmptyGridContainer<'a, 'b>(&'a LayoutPassState<'b>);

impl TraversePartialTree for EmptyGridContainer<'_, '_> {
    type ChildIter<'a>
        = std::iter::Empty<NodeId>
    where
        Self: 'a;

    fn child_ids(&self, _node_id: NodeId) -> Self::ChildIter<'_> {
        std::iter::empty()
    }

    fn child_count(&self, _node_id: NodeId) -> usize {
        0
    }

    fn get_child_id(&self, _node_id: NodeId, _index: usize) -> NodeId {
        unreachable!()
    }
}

impl LayoutPartialTree for EmptyGridContainer<'_, '_> {
    type CoreContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        self.0.get_core_container_style(node_id)
    }

    fn set_unrounded_layout(&mut self, _node_id: NodeId, _layout: &Layout) {}

    fn resolve_calc_value(&self, val: *const (), basis: f32) -> f32 {
        self.0.resolve_calc_value(val, basis)
    }

    fn compute_child_layout(&mut self, _node_id: NodeId, _inputs: taffy::LayoutInput) -> taffy::LayoutOutput {
        unreachable!()
    }
}

impl taffy::LayoutGridContainer for EmptyGridContainer<'_, '_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = TaffyStyloStyle<ComputedStyleRef<'a>>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.0.get_grid_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        self.0.get_grid_child_style(child_node_id)
    }

    fn set_detailed_grid_info(&mut self, _node_id: NodeId, _detailed_grid_info: taffy::DetailedGridInfo<Atom>) {}

    fn subgrid_context(&self, node_id: NodeId) -> Option<taffy::SubgridContext<Atom>> {
        self.0.subgrid_context(node_id)
    }
}

impl RoundTree for LayoutPassState<'_> {
    fn get_unrounded_layout(&self, node_id: NodeId) -> Layout {
        *self.node_from_id(node_id).unrounded_layout()
    }

    fn set_final_layout(&mut self, node_id: NodeId, layout: &Layout) {
        let node = self.node_from_id_mut(node_id);
        let size_changed = node.final_layout().size != layout.size;
        *node.final_layout_mut() = *layout;
        // pyro: a transform resolves against the rounded size
        // (`Node::set_transform`), and rounding moves with the box's absolute
        // position: a box that only moved (or sits inside one) can change its
        // rounded size with no unrounded layout of its own changing. Mark it, so
        // `resolve_transforms` resolves its transform again instead of reusing
        // the one for the old size. The style decides, not `transform()`: one
        // that was the identity at the old size is stored as `None`.
        if size_changed && node.has_transform_style() {
            node.mark_layout_changed(Some(node.id));
        }
    }

    fn is_out_of_flow(&self, node_id: NodeId) -> bool {
        self.node_from_id(node_id)
            .out_of_flow
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    fn hoisted_child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id).hoisted_children.borrow().len()
    }

    fn get_hoisted_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(self.node_from_id(node_id).hoisted_children.borrow()[index])
    }

    // Incremental rounding: an undamaged subtree reached with the same
    // unrounded layout at the same offset rounds as it did last time. A subtree
    // is undamaged only if no unrounded layout in it changed
    // (`Node::update_unrounded_layout`). Anonymous boxes are always rounded
    // (damage marking walks the DOM parent chain, so their descendant flags are
    // not maintained), and so are nodes without style data, which have no damage.
    //
    // pyro: the offset is the fractional part of the parent's absolute
    // position (`writing_mode::rounded_layout` rounds relative to the pixel grid),
    // so a subtree moved by whole pixels, the rows below a table cell that grew,
    // is skipped as well.
    fn rounded_unchanged(&self, node_id: NodeId, unrounded: &Layout, parent_frac_x: f32, parent_frac_y: f32) -> bool {
        let node = self.node_from_id(node_id);
        !node.is_anonymous()
            && !node.has_damaged_descendants()
            && node.damage().is_some_and(|d| d.is_empty())
            && node.layout_data().rounded_from == Some((*unrounded, parent_frac_x, parent_frac_y))
    }

    fn record_rounded(&mut self, node_id: NodeId, unrounded: &Layout, parent_frac_x: f32, parent_frac_y: f32) {
        self.node_from_id_mut(node_id).layout_data_mut().rounded_from =
            Some((*unrounded, parent_frac_x, parent_frac_y));
    }
}

pub(crate) struct TaffyDebugTree<'doc>(pub(crate) &'doc BaseDocument);

impl TaffyDebugTree<'_> {
    fn node_from_id(&self, node_id: NodeId) -> &Node {
        &self.0.nodes[dom_node_id(node_id)]
    }
}

impl TraversePartialTree for TaffyDebugTree<'_> {
    type ChildIter<'a>
        = RefCellChildIter<'a>
    where
        Self: 'a;

    fn child_ids(&self, node_id: NodeId) -> Self::ChildIter<'_> {
        let layout_children = self.node_from_id(node_id).layout_children.borrow();
        RefCellChildIter::new(Ref::map(layout_children, |children| {
            children.as_ref().map(|c| c.as_slice()).unwrap_or(&[])
        }))
    }

    fn child_count(&self, node_id: NodeId) -> usize {
        self.node_from_id(node_id)
            .layout_children
            .borrow()
            .as_ref()
            .map(|c| c.len())
            .unwrap_or(0)
    }

    fn get_child_id(&self, node_id: NodeId, index: usize) -> NodeId {
        taffy_node_id(
            self.node_from_id(node_id)
                .layout_children
                .borrow()
                .as_ref()
                .unwrap()[index],
        )
    }
}

impl TraverseTree for TaffyDebugTree<'_> {}

impl PrintTree for TaffyDebugTree<'_> {
    fn get_debug_label(&self, node_id: NodeId) -> &'static str {
        let node = &self.node_from_id(node_id);

        match node.data {
            NodeData::Document(_) => "DOCUMENT",
            // NodeData::Doctype { .. } => return "DOCTYPE",
            NodeData::Text { .. } => node.node_debug_str().leak(),
            NodeData::Comment { .. } => "COMMENT",
            NodeData::AnonymousBlock(_) => "ANONYMOUS BLOCK",
            NodeData::Element(_) => {
                let style = node.layout_style();
                let display = match node.taffy_display() {
                    Display::Flex => match taffy::FlexboxContainerStyle::flex_direction(&style) {
                        FlexDirection::Row | FlexDirection::RowReverse => "FLEX ROW",
                        FlexDirection::Column | FlexDirection::ColumnReverse => "FLEX COL",
                    },
                    Display::Grid => "GRID",
                    Display::Block => "BLOCK",
                    Display::FlowRoot => "FLOW ROOT",
                    Display::None => "NONE",
                };
                format!("{} ({})", node.node_debug_str(), display).leak()
            } // NodeData::ProcessingInstruction { .. } => return "PROCESSING INSTRUCTION",
        }
    }

    fn get_final_layout(&self, node_id: NodeId) -> Layout {
        *self.node_from_id(node_id).final_layout()
    }
}

// pub struct ChildIter<'a>(std::slice::Iter<'a, usize>);
// impl<'a> Iterator for ChildIter<'a> {
//     type Item = NodeId;
//     fn next(&mut self) -> Option<Self::Item> {
//         self.0.next().copied().map(NodeId::from)
//     }
// }

pub struct RefCellChildIter<'a> {
    items: Ref<'a, [crate::NodeId]>,
    idx: usize,
}
impl<'a> RefCellChildIter<'a> {
    fn new(items: Ref<'a, [crate::NodeId]>) -> RefCellChildIter<'a> {
        RefCellChildIter { items, idx: 0 }
    }
}

impl Iterator for RefCellChildIter<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<Self::Item> {
        self.items.get(self.idx).map(|id| {
            self.idx += 1;
            taffy_node_id(*id)
        })
    }
}

/// pyro: the last remembered size `node` is sized as in its physical width (`width`) or height
/// axis (CSS Sizing 4 § 5.1): only while it skips its contents, when that axis's
/// `contain-intrinsic-size` has `auto` (`content-visibility: auto` adds it: CSS Contain 2 § 4.1,
/// csswg-drafts#8407) and a size is remembered in the logical axis it is now (WPT css-sizing
/// `contain-intrinsic-size/auto-006`: the remembered size is logical).
pub(crate) fn remembered_intrinsic_size(node: &crate::Node, styles: &style::properties::ComputedValues, width: bool) -> Option<f32> {
    if !crate::resolve::skips_contents(node, styles) {
        return None;
    }
    let (auto_width, auto_height) = crate::resolve::contain_intrinsic_auto(styles);
    if !(if width { auto_width } else { auto_height }) {
        return None;
    }
    let inline = width != styles.writing_mode.is_vertical();
    node.layout_data().remembered_size[if inline { 0 } else { 1 }]
}

/// pyro: the `natural=W,H` token of the element's
/// `urn:x-pyro:state` attribute.
pub(crate) fn pyro_natural_size(element: &crate::node::ElementData) -> Option<(f32, f32)> {
    let attr = element.attrs.state("state")?;
    let token = attr.split_ascii_whitespace().find_map(|t| t.strip_prefix("natural="))?;
    let (w, h) = token.split_once(',')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

impl BaseDocument {
    /// pyro: Quirks Mode §3.5, "The percentage height calculation quirk": in quirks mode a block
    /// container of `auto` height (the caller asks only then) that is no table cell and not out
    /// of flow hands its own percentage basis for heights on to its children, as Chromium's
    /// `UseParentPercentageResolutionBlockSizeForChildren` does (WPT css-sizing
    /// `intrinsic-percent-replaced-*` in quirks mode).
    pub(crate) fn quirks_skips_for_percent_height(&self, node: &Node) -> bool {
        use style::values::specified::box_::DisplayInside;
        if !self.tree().quirks_mode {
            return false;
        }
        let Some(style) = node.primary_styles() else { return false };
        let box_style = style.get_box();
        // A table cell's, flex item's, or grid item's children keep their own basis
        // (WPT css-tables `percentages-grandchildren-quirks-mode-001`,
        // css-flexbox `percentage-size-quirks-004`).
        let parent_stops_quirk = node
            .layout_parent
            .get()
            .and_then(|parent| self.nodes[parent].primary_styles())
            .is_some_and(|parent| {
                matches!(
                    parent.get_box().display.inside(),
                    DisplayInside::TableCell | DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes
                )
            });
        matches!(box_style.display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
            && style.get_position().height.is_auto()
            && !box_style.position.is_absolutely_positioned()
            && !parent_stops_quirk
    }
}

/// pyro: `contain` with the size containment a size container has (`container-type: size` is
/// size containment, `inline-size` inline-size containment; css-contain-3 §2): its content does
/// not size it (WPT css-conditional `container-queries/flex-basis-with-container-type`).
/// pyro: the content size of a container with size containment and no `contain-intrinsic-size`:
/// what it lays out without any content. A grid's explicit tracks of a fixed size and the gaps
/// between its explicit tracks; a multi-column container's `column-count` columns of
/// `column-width` and the gaps between them (its min-content width: see below). Zero for every
/// other box.
fn empty_container_size(styles: &style::properties::ComputedValues, min_content: bool) -> taffy::Size<f32> {
    use style::values::specified::box_::DisplayInside;
    use taffy::{CompactLength, GridTemplateComponent};
    match styles.clone_display().inside() {
        DisplayInside::Grid => {
            let style: taffy::Style<Atom> = stylo_taffy::to_taffy_style(styles);
            let track = |min: CompactLength, max: CompactLength| -> f32 {
                if max.tag() == CompactLength::LENGTH_TAG {
                    max.value()
                } else if min.tag() == CompactLength::LENGTH_TAG {
                    min.value()
                } else {
                    0.0
                }
            };
            let axis = |tracks: &[GridTemplateComponent<Atom>], gap: taffy::LengthPercentage| -> f32 {
                let (mut count, mut sum) = (0usize, 0.0f32);
                for component in tracks {
                    match component {
                        GridTemplateComponent::Single(t) => {
                            count += 1;
                            sum += track(t.min.into_raw(), t.max.into_raw());
                        }
                        GridTemplateComponent::Repeat(repeat) => {
                            if let taffy::RepetitionCount::Count(n) = repeat.count {
                                count += n as usize * repeat.tracks.len();
                                sum += n as f32
                                    * repeat.tracks.iter().map(|t| track(t.min.into_raw(), t.max.into_raw())).sum::<f32>();
                            }
                        }
                    }
                }
                let gap = if gap.into_raw().tag() == CompactLength::LENGTH_TAG { gap.into_raw().value() } else { 0.0 };
                sum + gap * count.saturating_sub(1) as f32
            };
            taffy::Size {
                width: axis(&style.grid_template_columns, style.gap.width),
                height: axis(&style.grid_template_rows, style.gap.height),
            }
        }
        _ if multicol::is_multicol_style(styles) => {
            use style::values::generics::column::ColumnCount;
            use style::values::generics::length::LengthPercentageOrAuto;
            use style::values::computed::length::NonNegativeLengthPercentageOrNormal as Gap;
            let column = styles.get_column();
            let count = match column.column_count {
                ColumnCount::Integer(n) => n.0.max(1) as f32,
                ColumnCount::Auto => 1.0,
            };
            let width = match &column.column_width {
                LengthPercentageOrAuto::LengthPercentage(width) => width.0.px(),
                LengthPercentageOrAuto::Auto => 0.0,
            };
            let gap = match &styles.get_position().column_gap {
                Gap::Normal => styles.slow_clone_font_size().used_size().px(),
                Gap::LengthPercentage(gap) => gap.0.to_length().map_or(0.0, |length| length.px()),
            };
            // (Its min-content width, as Blink's `ColumnLayoutAlgorithm::ComputeMinMaxSizes`: with
            // a `column-width`, no wider than its content's, none; else the gaps between its
            // columns.)
            let width = match (min_content, &column.column_width) {
                (true, LengthPercentageOrAuto::LengthPercentage(_)) => 0.0,
                (true, LengthPercentageOrAuto::Auto) => (count - 1.0) * gap,
                (false, _) => count * width + (count - 1.0) * gap,
            };
            taffy::Size { width, height: 0.0 }
        }
        _ => taffy::Size::ZERO,
    }
}

/// pyro: [`effective_size_containment`] of `node`, with size containment while its contents are
/// skipped by `content-visibility: auto` (`NodeFlags::CV_SKIPPED`).
pub(crate) fn node_size_containment(node: &crate::Node, styles: &style::properties::ComputedValues) -> style::values::computed::Contain {
    use style::values::computed::Contain;
    let contain = effective_size_containment(styles);
    if node.flags.contains(crate::node::NodeFlags::CV_SKIPPED) {
        contain | Contain::INLINE_SIZE | Contain::BLOCK_SIZE
    } else {
        contain
    }
}

pub(crate) fn effective_size_containment(styles: &style::properties::ComputedValues) -> style::values::computed::Contain {
    use style::values::computed::Contain;
    use style::values::specified::box_::ContainerType;
    let box_style = styles.get_box();
    let mut contain = box_style.used_containment();
    if box_style.container_type.intersects(ContainerType::SIZE) {
        contain |= Contain::INLINE_SIZE | Contain::BLOCK_SIZE;
    } else if box_style.container_type.intersects(ContainerType::INLINE_SIZE) {
        contain |= Contain::INLINE_SIZE;
    }
    contain
}

impl LayoutPassState<'_> {
    /// pyro: the viewport of the `<svg>` nearest a `<foreignObject>` (CSS px): its `viewBox` size,
    /// else its `width` and `height` when they are numbers, else (the root) its laid-out content box.
    pub(crate) fn foreign_object_viewport(&self, fo: crate::NodeId) -> Option<(f32, f32)> {
        let mut at = self.nodes[fo].parent;
        while let Some(id) = at {
            let node = &self.nodes[id];
            let data = node.element_data()?;
            if data.name.local == local_name!("svg") {
                if let Some(view_box) = data.attr(local_name!("viewBox")) {
                    let n: Vec<f32> = view_box
                        .split(|c: char| c == ',' || c.is_ascii_whitespace())
                        .filter_map(|v| v.parse().ok())
                        .collect();
                    if let [_, _, w, h] = n[..] {
                        if w > 0.0 && h > 0.0 {
                            return Some((w, h));
                        }
                    }
                }
                let number = |name| data.attr(name).and_then(|v: &str| v.trim().trim_end_matches("px").parse::<f32>().ok());
                if let (Some(w), Some(h)) = (number(local_name!("width")), number(local_name!("height"))) {
                    return Some((w, h));
                }
                let parent_is_svg = node.parent.and_then(|p| self.nodes[p].element_data()).is_some_and(|d| d.name.ns == markup5ever::ns!(svg));
                if !parent_is_svg {
                    let layout = node.unrounded_layout();
                    let w = layout.size.width - layout.padding.left - layout.padding.right - layout.border.left - layout.border.right;
                    let h = layout.size.height - layout.padding.top - layout.padding.bottom - layout.border.top - layout.border.bottom;
                    return (w > 0.0 && h > 0.0).then_some((w, h));
                }
            }
            at = node.parent;
        }
        None
    }
}

impl crate::BaseDocument {
    /// pyro: an editable flex or grid container without in-flow children "has a line if empty"
    /// (as Blink): its border box is at least one line (its `line-height`) tall in its block axis,
    /// which is the height of its own algorithm (WPT css-flexbox
    /// `flex-container-line-if-empty-vertical-writing-mode`).
    pub(super) fn editable_empty_line_height(&self, dom_id: crate::NodeId, parent_width: Option<f32>) -> Option<f32> {
        use style::values::computed::font::LineHeight;
        let node = &self.nodes[dom_id];
        let editable = node
            .element_data()?
            .attr(local_name!("contenteditable"))
            .is_some_and(|value| !value.eq_ignore_ascii_case("false"));
        if !editable {
            return None;
        }
        let in_flow = |id: &crate::NodeId| {
            let child = &self.nodes[*id];
            if child.is_text_node() {
                return !child.is_whitespace_node();
            }
            child.primary_styles().is_some_and(|style| {
                style.clone_display() != style::values::specified::box_::Display::None
                    && !style.get_box().position.is_absolutely_positioned()
            })
        };
        if node.children.iter().any(in_flow) {
            return None;
        }
        let style = node.primary_styles()?;
        let font_size = style.slow_clone_font_size().used_size().px();
        let line = match style.clone_line_height() {
            LineHeight::Normal => font_size * 1.2,
            LineHeight::Number(num) => font_size * num.0,
            LineHeight::Length(value) => value.0.px(),
        };
        drop(style);
        let layout_style = node.layout_style();
        // Only an `auto` height grows to the line (its `height` is the box's otherwise), and no
        // higher than its `max-height`.
        if !taffy::CoreStyle::size(&layout_style).height.is_auto() {
            return None;
        }
        let edges = layout_style.padding().resolve_or_zero(parent_width, resolve_calc_value).vertical_axis_sum()
            + layout_style.border().resolve_or_zero(parent_width, resolve_calc_value).vertical_axis_sum();
        let max = {
            use taffy::MaybeResolve as _;
            taffy::CoreStyle::max_size(&layout_style).height.maybe_resolve(None, resolve_calc_value).map(|max| {
                match taffy::CoreStyle::box_sizing(&layout_style) {
                    taffy::BoxSizing::ContentBox => max + edges,
                    taffy::BoxSizing::BorderBox => max.max(edges),
                }
            })
        };
        Some(max.map_or(line + edges, |max| (line + edges).min(max)))
    }
}

/// pyro: one line of an editing host's font (`HasLineIfEmpty`), using Parley's strut metrics
/// so it matches `<div><br></div>`.
pub(crate) fn editing_host_strut_height(
    doc: &mut BaseDocument,
    dom_id: blitz_traits::node_id::NodeId,
    scale: f32,
) -> Option<f32> {
    let styles = doc.nodes[dom_id].primary_styles()?;
    let parley_style = crate::stylo_to_parley::style(dom_id, &styles);
    let mut font_ctx = doc.font_ctx.lock().unwrap();
    let mut builder = doc.layout_ctx.tree_builder(&mut font_ctx, scale, true, &parley_style);
    builder.push_text("x");
    let mut layout = builder.build().0;
    layout.break_all_lines(None);
    layout.lines().next().map(|line| line.metrics().line_height / scale)
}

/// pyro: whether `node_id` is an editing host (an element whose `contenteditable` makes it
/// editable, in an element that is not).
pub(crate) fn is_editing_host(nodes: &crate::NodeTree, node_id: blitz_traits::node_id::NodeId) -> bool {
    let editable = |id: blitz_traits::node_id::NodeId| -> Option<bool> {
        let value = nodes[id].data.downcast_element()?.attr(local_name!("contenteditable"))?;
        match value.to_ascii_lowercase().as_str() {
            "" | "true" | "plaintext-only" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    };
    if editable(node_id) != Some(true) {
        return false;
    }
    let mut parent = nodes[node_id].parent;
    while let Some(id) = parent {
        if let Some(value) = editable(id) {
            return !value;
        }
        parent = nodes[id].parent;
    }
    true
}

/// pyro: whether `node_id` is an editing host with no content: no children but comments and white
/// space.
fn empty_editing_host(nodes: &crate::NodeTree, node_id: blitz_traits::node_id::NodeId) -> bool {
    if !is_editing_host(nodes, node_id) {
        return false;
    }
    nodes[node_id].children.iter().all(|&child| match &nodes[child].data {
        crate::NodeData::Comment { .. } => true,
        crate::NodeData::Text(text) => text.content.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')),
        _ => nodes[child].primary_styles().is_some_and(|s| {
            s.clone_display() == style::values::specified::box_::Display::None
                || crate::node::style_is_out_of_flow(&s)
                || s.get_box().float.is_floating()
        }),
    })
}

/// pyro: HTML "rules for parsing non-negative integers" for an attribute that must be greater than
/// zero (`<textarea rows cols>`): leading ASCII whitespace and a `+` are skipped, the leading digits
/// are the value, and anything after them is ignored; none, a `-` sign or 0 is no value.
fn positive_html_integer(value: &str) -> Option<u32> {
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let value = value.strip_prefix('+').unwrap_or(value);
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let n = value[..digits].parse::<u64>().ok()?;
    (n > 0).then(|| n.min(u64::from(u32::MAX)) as u32)
}

/// pyro: the display label of an `<option>` element (its non-empty `label` attribute, else its
/// collapsed descendant text).
fn option_label_text(nodes: &crate::NodeTree, opt_id: blitz_traits::node_id::NodeId) -> String {
    if let Some(label) = nodes[opt_id]
        .element_data()
        .and_then(|el| el.attr(local_name!("label")))
        .filter(|v| !v.is_empty())
    {
        return label.to_string();
    }
    let mut text = String::new();
    let mut stack: Vec<blitz_traits::node_id::NodeId> = nodes[opt_id].children.iter().rev().copied().collect();
    while let Some(cid) = stack.pop() {
        let cn = &nodes[cid];
        if let Some(t) = cn.text_data() {
            text.push_str(&t.content);
        } else if let Some(el) = cn.element_data() {
            if el.name.ns == markup5ever::ns!(html)
                && matches!(el.name.local, local_name!("script") | local_name!("style"))
            {
                continue;
            }
            stack.extend(cn.children.iter().rev().copied());
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// pyro: the text displayed inside a native drop-down `<select>` (its selected `<option>`'s label,
/// or its first-child `<button>`'s text with `<selectedcontent>` substituted by that label).
fn native_select_selected_label(nodes: &crate::NodeTree, select_id: blitz_traits::node_id::NodeId) -> Option<String> {
    let mut first_enabled_opt: Option<blitz_traits::node_id::NodeId> = None;
    let mut selected_opt: Option<blitz_traits::node_id::NodeId> = None;
    let mut stack: Vec<(blitz_traits::node_id::NodeId, bool)> =
        nodes[select_id].children.iter().rev().map(|&c| (c, false)).collect();
    while let Some((id, in_disabled_optgroup)) = stack.pop() {
        let node = &nodes[id];
        if let Some(el) = node.element_data() {
            if el.name.ns == markup5ever::ns!(html) {
                if matches!(
                    el.name.local,
                    local_name!("select")
                        | local_name!("script")
                        | local_name!("style")
                        | local_name!("template")
                        | local_name!("datalist")
                ) {
                    continue;
                }
                if el.name.local == local_name!("option") {
                    let disabled = in_disabled_optgroup
                        || el.attr(local_name!("disabled")).is_some()
                        || el.element_state.contains(style_dom::ElementState::DISABLED);
                    if !disabled && first_enabled_opt.is_none() {
                        first_enabled_opt = Some(id);
                    }
                    if el.element_state.contains(style_dom::ElementState::CHECKED)
                        || el.attr(local_name!("selected")).is_some()
                    {
                        selected_opt = Some(id);
                    }
                    continue;
                }
                let child_disabled_optgroup = in_disabled_optgroup
                    || (el.name.local == local_name!("optgroup")
                        && el.attr(local_name!("disabled")).is_some());
                stack.extend(node.children.iter().rev().map(|&c| (c, child_disabled_optgroup)));
                continue;
            }
            stack.extend(node.children.iter().rev().map(|&c| (c, in_disabled_optgroup)));
        }
    }
    let no_selection = nodes[select_id]
        .element_data()
        .is_some_and(|el| el.attrs.state("no-selection").is_some());
    let chosen = if no_selection { None } else { selected_opt.or(first_enabled_opt) };
    if let Some(button_id) = construct::base_select_invoker_button_node(&nodes[select_id]) {
        let opt_label = chosen.map(|o| option_label_text(nodes, o)).unwrap_or_default();
        let mut raw = String::new();
        let mut bstack = vec![button_id];
        while let Some(id) = bstack.pop() {
            let node = &nodes[id];
            if let Some(el) = node.element_data() {
                if el.name.ns == markup5ever::ns!(html) {
                    if matches!(el.name.local, local_name!("script") | local_name!("style")) {
                        continue;
                    }
                    if &*el.name.local == "selectedcontent" {
                        if !node.children.is_empty() {
                            bstack.extend(node.children.iter().rev().copied());
                        } else {
                            raw.push_str(&opt_label);
                        }
                        continue;
                    }
                }
                bstack.extend(node.children.iter().rev().copied());
            } else if let Some(t) = node.text_data() {
                raw.push_str(&t.content);
            }
        }
        let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        return (!collapsed.is_empty()).then_some(collapsed);
    }
    let opt = chosen?;
    let label = option_label_text(nodes, opt);
    (!label.is_empty()).then_some(label)
}
