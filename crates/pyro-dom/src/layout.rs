//! Layout queries (CSSOM View: `getBoundingClientRect`, `offset*`,
//! `client*`, `scroll*`, `elementFromPoint`, scrolling) over the geometry an
//! external engine laid the document out as ([`GeometrySource`]: Blitz, in
//! pyro-render). pyro-dom lays nothing out itself; without a source (builds
//! without `render`) every element reports an empty box.
//!
//! What pyro-dom adds on top of the engine's boxes: the window and element
//! scroll offsets (owned here, applied to client rects and hit testing),
//! `position: sticky` offsets, CSS scroll anchoring, hit testing in paint
//! order with overflow clipping, and Chromium's pixel snapping of the
//! integer metrics. Visibility (`isVisible`, `checkVisibility`) comes from
//! the cascade in [`crate::style`].
//!
//! Not ported (honest omissions):
//! - `scroll` / `scrollend` event scheduling and throttling (Element.zig:
//!   2277-2357, Window.zig:796-845): scroll writers return whether anything
//!   moved and the caller dispatches. Likewise the `wheel` DOM event and
//!   MediaQueryList `change` events.
//! - Multiple frames: one [`Layout`] per document; elements whose node
//!   document is another one (template contents, DOMParser documents) have no
//!   owner frame and report "not rendered", as upstream does without a frame.
//! - CSSOM value normalization of inline values (`0` -> `0px`, leading
//!   zeros); values are returned as written.

use markup5ever::{local_name, ns};
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use crate::dom::Dom;
use crate::geometry::{node_of, LayoutBox, LayoutResult, PaintChain, PaintEntry, TextResult, BOTTOM, LEFT, RIGHT, TOP};
pub use crate::geometry::{
    ExternalBox, ExternalGeometry, ExternalQuads, ExternalSticky, ExternalWord, GeometrySource, HitProbe, HitVisit,
    LayoutBody, LayoutBodyKey, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions,
};
/// Overflow clips an out-of-flow box escapes while walking up to its
/// containing block (`Layout::clip_escape`).
#[derive(Copy, Clone, PartialEq, Eq)]
enum ClipEscape {
    None,
    /// `position: fixed`: no ancestor clips up to the nearest one that is
    /// a fixed containing block (a transform, filter, `contain: paint`, ...;
    /// `ComputedStyle::contains_fixed`), if any.
    Viewport,
    /// `position: absolute`: no ancestor clips up to the nearest containing
    /// block (positioned, or a fixed containing block;
    /// `ComputedStyle::contains_absolute`).
    Positioned,
}
/// Geometry memoization is confined to one synchronous hit test. Input
/// handlers can mutate the DOM before the next pointer event.
#[derive(Default)]
struct HitTestGeometry {
    text_hits: FxHashMap<NodeId, Rc<[Rect]>>,
    rects: FxHashMap<NodeId, Rect>,
    scroll_offsets: FxHashMap<NodeId, (f64, f64)>,
    has_element_scroll: bool,
    has_sticky: bool,
    has_anchor_sources: bool,
    /// Elements whose entire ancestor chain has no `clip-path` or shape-clipping border-radius.
    no_clip_path: rustc_hash::FxHashSet<NodeId>,
    /// The engine may split boxes into fragments (columns): a box is hit only in one of its
    /// fragments ([`GeometrySource::element_fragments`]), not anywhere in their union.
    has_fragments: bool,
    /// Boxes' fragments as the engine reports them (`None`: whole), by element.
    fragments: FxHashMap<NodeId, Option<Rc<[Rect]>>>,
    /// When true, `pointer-events: none` elements are still hit (for visual occlusion checks).
    ignore_pointer_events: bool,
    /// `window_scroll` at which `rects` were cached.
    rects_window_scroll: (i32, i32),
}

/// pyro: one box of a list hit test (`Layout::hits_from_point`): its paint order key, its
/// element, and what it lists (the element; an SVG graphic hit in an `svg` viewport's box, its
/// SVG ancestors, then the viewport).
struct ListHit {
    key: Rc<[PaintEntry]>,
    el: NodeId,
    chain: Vec<NodeId>,
    is_pseudo: bool,
    /// The plane's 3D rendering context and depth at the point ([`HitPlane::depth`]).
    depth: Option<(u64, f64)>,
}

/// Whether the plane at depth `a` is nearer the viewer than the one at `b` (`Some`), when both
/// are planes of one 3D rendering context and at different depths there: such planes are
/// sorted by depth, not by paint order. `None`: paint order decides.
fn depth_over(a: Option<(u64, f64)>, b: Option<(u64, f64)>) -> Option<bool> {
    let ((ra, za), (rb, zb)) = (a?, b?);
    (ra == rb && (za - zb).abs() > 1e-9 * (1.0 + za.abs() + zb.abs())).then_some(za > zb)
}

/// Whether paint order keys `a` and `b` are in one layer (one stacking context and paint
/// phase), where a box paints over its tree-order ancestors.
fn same_paint_layer(a: &[PaintEntry], b: &[PaintEntry]) -> bool {
    a.len() == b.len()
        && a[..a.len() - 1] == b[..b.len() - 1]
        && a.last().map(|value| (value.0, value.1)) == b.last().map(|value| (value.0, value.1))
}

use crate::media::Viewport;
use crate::node::{DocumentKind, NodeId, NodeKind, NIL};
use crate::style::{CheckVisibilityOptions, ComputedStyle, Display, Position, ScrollAxes, StyleEngine, UserSelect};
use crate::viewport_meta::{MetaViewport, MobileMetrics, MobileViewport};
use style::values::specified::box_::PositionProperty;

mod scrollbar;
pub use scrollbar::{ScrollbarHit, ScrollbarPart};

/// A DOMRect's values.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn left(&self) -> f64 {
        self.x.min(self.x + self.width)
    }
    pub fn top(&self) -> f64 {
        self.y.min(self.y + self.height)
    }
    pub fn right(&self) -> f64 {
        self.x.max(self.x + self.width)
    }
    pub fn bottom(&self) -> f64 {
        self.y.max(self.y + self.height)
    }
}

impl Rect {
    /// The rect in layout units, as Chromium reports untransformed layout
    /// geometry: position and size each truncated toward zero to 1/64 px
    /// (measured: 100.7 -> 100.6875, -10.7 -> -10.6875, 33.33 -> 33.328125).
    /// Edges computed from it are then exact (a quad's right edge minus its
    /// left edge is the width again). Layout itself keeps full precision.
    pub fn layout_units(self) -> Rect {
        Rect {
            x: layout_unit(self.x),
            y: layout_unit(self.y),
            width: layout_unit(self.width),
            height: layout_unit(self.height),
        }
    }
}

/// A length in layout units (1/64 px), truncated toward zero like Chromium's
/// LayoutUnit conversion.
pub fn layout_unit(v: f64) -> f64 {
    if v.is_finite() {
        (v * 64.0).trunc() / 64.0
    } else {
        v
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Axis {
    Width,
    Height,
}

/// The integer CSSOM View element metrics (`Layout::metric`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Metric {
    ScrollWidth,
    ScrollHeight,
    ClientWidth,
    ClientHeight,
    OffsetTop,
    OffsetLeft,
    OffsetWidth,
    OffsetHeight,
}

/// A box as GeometryUtils reads it ([`Layout::geometry_boxes`]).
#[derive(Clone, Debug, PartialEq)]
pub struct GeometryBoxes {
    /// The border box as four points (x, y), clockwise from the top-left corner, in client
    /// coordinates, after the element's transforms: one quad per line of an inline box or
    /// column of a fragmented one.
    pub quads: Vec<[f64; 8]>,
    /// Border, padding and margin widths ([`TOP`], [`RIGHT`], [`BOTTOM`], [`LEFT`]) in the
    /// element's own (untransformed) space.
    pub border: [f64; 4],
    pub padding: [f64; 4],
    pub margin: [f64; 4],
    /// The untransformed border box size.
    pub size: (f64, f64),
    /// An inline box: its start edges belong to its first quad and its end edges to its last.
    pub inline: bool,
}

/// Chromium's `LayoutUnit::Round` (half up) of a length in layout units.
fn round_layout_unit(v: f64) -> f64 {
    (layout_unit(v) + 0.5).floor()
}

/// pyro: a box a scroller snapped to: an element, or the column of a multi-column scroll
/// container at an index (`::column` snap areas).
type SnapBox = (NodeId, Option<usize>);

/// pyro: the second field of a [`SnapBox`] for an element's `::before` and `::after` boxes (no
/// column has an index this high): a scroller that moves between the two snapped to a different
/// target, which its snap events report (WPT css-scroll-snap `snap-events-with-pseudo-target`).
const SNAP_BEFORE: usize = usize::MAX - 1;
const SNAP_AFTER: usize = usize::MAX;
const SNAP_MARKER_BASE: usize = 1 << 30;

/// pyro: a snap event's snap target for the box `target` of `scroller`: retargeted against it
/// (CSS Scroll Snap 2 § 5.1), so an area in a shadow tree reports its host.
fn snap_event_target(dom: &Dom, scroller: NodeId, mut target: NodeId) -> NodeId {
    let Ok(home) = dom.root_node(scroller, false) else { return target };
    while let Ok(root) = dom.root_node(target, false) {
        if root == home || !dom.is_shadow_root(root).unwrap_or(false) {
            break;
        }
        match dom.fragment_host(root) {
            Ok(Some(host)) => target = host,
            _ => break,
        }
    }
    target
}

fn snap_axes(axis: &str, mode: style::logical_geometry::WritingMode) -> (bool, bool) {
    match axis {
        "x" => (true, false),
        "y" => (false, true),
        "inline" => (mode.is_horizontal(), mode.is_vertical()),
        "block" => (mode.is_vertical(), mode.is_horizontal()),
        "both" | "pair" => (true, true),
        _ => (false, false),
    }
}

fn snap_alignment(align: &str, mode: style::logical_geometry::WritingMode) -> [&'static str; 2] {
    use style::logical_geometry::PhysicalSide;
    let mut words = align.split_whitespace();
    let block = words.next().unwrap_or("none");
    let inline = words.next().unwrap_or(block);
    let physical = |keyword, side| match (keyword, side) {
        ("start", PhysicalSide::Right | PhysicalSide::Bottom) => "end",
        ("end", PhysicalSide::Right | PhysicalSide::Bottom) => "start",
        ("start", _) => "start",
        ("end", _) => "end",
        ("center", _) => "center",
        _ => "none",
    };
    let inline = physical(inline, mode.inline_start_physical_side());
    let block = physical(block, mode.block_start_physical_side());
    if mode.is_vertical() { [block, inline] } else { [inline, block] }
}

/// An axis' value, and whether it's explicit or the default
/// (Element.zig:1591-1600).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct AxisState {
    pub value: f64,
    pub explicit: bool,
}

/// What an element's scroll offsets are ([`Layout::scroll_role`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrollRole {
    /// The viewport's.
    Viewport,
    /// None: the element has no scrolling box (its offsets read zero and writes end).
    Nothing,
    /// Its own, as any element's.
    Element,
}

/// What a scroll along one axis lands on (Element.zig:1781-1784).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrollTarget {
    Viewport,
    Container(NodeId),
}

/// `ScrollWrite` (Element.zig:2213-2231): absolute (`to`) or relative (`by`)
/// per-axis offsets; `None` leaves that axis alone.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrollWrite {
    To { left: Option<i32>, top: Option<i32> },
    By { left: Option<i32>, top: Option<i32> },
}

impl ScrollWrite {
    fn target(self, axis: Axis, current: i32) -> Option<i64> {
        let (ScrollWrite::To { left, top } | ScrollWrite::By { left, top }) = self;
        let value = match axis {
            Axis::Width => left,
            Axis::Height => top,
        }? as i64;
        Some(match self {
            ScrollWrite::To { .. } => value,
            ScrollWrite::By { .. } => current as i64 + value,
        })
    }

    /// pyro: a relative write's per-axis delta (an axis it leaves alone moves by 0), the scroll's
    /// direction for snapping (CSS Scroll Snap 1 § 6.2: intended direction and end position).
    fn direction(self) -> Option<[i64; 2]> {
        match self {
            ScrollWrite::To { .. } => None,
            ScrollWrite::By { left, top } => Some([left.unwrap_or(0) as i64, top.unwrap_or(0) as i64]),
        }
    }
}

/// What `resize` events report a change of ([`Layout::viewport_metrics`]):
/// the layout viewport, the window (`innerWidth`, `innerHeight`) and the
/// visual viewport (width, height, scale). Without mobile emulation all
/// three are the emulated viewport, at scale 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportMetrics {
    pub layout: (u32, u32),
    pub window: (u32, u32),
    pub visual: (f64, f64, f64),
}

impl ViewportMetrics {
    /// The window's `resize`: the layout viewport or the window changed size.
    pub fn window_resized(&self, before: &ViewportMetrics) -> bool {
        self.layout != before.layout || self.window != before.window
    }

    /// The visual viewport's `resize`: its size or scale changed.
    pub fn visual_resized(&self, before: &ViewportMetrics) -> bool {
        self.visual != before.visual
    }
}

#[derive(Clone)]
struct ScrollAnchorState {
    sync: u64,
    layout: Rc<LayoutResult>,
    captured: Option<(NodeId, String)>,
    viewport: (f64, f64),
}

/// Layout state of one document: its style engine (which owns the
/// viewport), its geometry source, the window scroll offset and
/// per-element scroll offsets.
pub struct Layout {
    style: StyleEngine,
    /// The viewport as emulated ([`Layout::set_viewport`]); `style` has the
    /// layout viewport made of it, the same one unless it is `mobile`.
    device: Viewport,
    nested_frame: bool,
    /// Under mobile emulation: the document's viewport `<meta>` on the
    /// device.
    mobile: Option<MobileViewport>,
    /// The document's viewport `<meta>` ([`Layout::set_viewport_meta`]).
    meta: Option<MetaViewport>,
    /// Under mobile emulation: the document's width (CSS px, whole) as of
    /// the last sync of the geometry source, which decides the minimum
    /// page scale (`None` before one).
    contents_width: std::cell::Cell<Option<f32>>,
    /// pyro: signed: a root whose inline or block axis runs right to left (`direction: rtl`,
    /// `vertical-rl`) scrolls from 0 at its start to negative offsets (CSSOM View 1 § 4).
    window_scroll: (i32, i32),
    scroll_generation: u64,
    /// Bumped only when `element_scroll` changes (not on window scroll), so scroll-invariant
    /// [`HitIndex`]es survive window scrolling without rebuilding.
    element_scroll_gen: u64,
    /// The `scroll_generation` last told to the geometry source for scroll timelines, and when
    /// (page clock, ms) ([`Self::push_scroll`]).
    scroll_pushed: std::cell::Cell<Option<u64>>,
    scroll_pushed_at: std::cell::Cell<f64>,
    timeline_epoch: std::cell::Cell<u64>,
    /// The snapped elements last told to the geometry source ([`Self::snapped_keys`]).
    snapped_pushed: std::cell::RefCell<Vec<(u64, (bool, bool))>>,
    /// Counts the changes of `snapped`; `snapped_pushed_at` is the count `snapped_pushed` was built at.
    snapped_generation: u64,
    /// Snapping is held off for scroll writes ([`Self::set_snap_suspended`]): a scrollbar drag.
    snap_suspended: bool,
    snapped_pushed_at: std::cell::Cell<Option<u64>>,
    /// The scroll targets last told to the geometry source ([`Self::scroll_target_keys`]), and the
    /// count of changes to `scroll_targets` they were built at (`scroll_targets_generation`).
    targets_pushed: std::cell::RefCell<Vec<(u64, u64)>>,
    targets_pushed_at: std::cell::Cell<Option<u64>>,
    scroll_targets_generation: u64,
    /// The stuck sticky boxes last told to the geometry source ([`Self::stuck_keys`]), and the
    /// observation stamp they were looked for at ([`Self::push_stuck`]).
    stuck_pushed: std::cell::RefCell<Vec<(u64, u8)>>,
    stuck_pushed_at: std::cell::Cell<Option<((u64, u64, u32, u32), u64)>>,
    /// Each scrolled element's `scrollLeft` and `scrollTop`: negative on an axis whose scroll
    /// origin is at its end (right-to-left, `row-reverse`, `column-reverse`, ...), as CSSOM View
    /// and Blitz's scroll offsets have them.
    element_scroll: FxHashMap<NodeId, (i32, i32)>,
    /// Saved element scroll offsets while an axis temporarily stops being a scroll container
    /// (e.g. `overflow: visible`), restored when it becomes scrollable again (matches Blink's
    /// `SavedScrollOffset`).
    saved_element_scroll: FxHashMap<NodeId, (i32, i32)>,
    /// The direction of each scroll container's last scroll on each axis (the viewport under
    /// `None`): -1 when the offset decreased (towards the top or left), 1 when it increased, 0
    /// before the first move on that axis. `scroll-state(scrolled)` queries it (CSS Conditional 5
    /// § 7.3.2); an axis keeps its direction while the other scrolls.
    scroll_directions: FxHashMap<Option<NodeId>, (i8, i8)>,
    /// CSS Overflow 5 § 2.1: each scroll container's current scroll target, the element a script
    /// scroll into view last revealed in it, until it scrolls otherwise (the viewport's under
    /// `None`). Scroll marker selection reads it (`scroll_targets`).
    scroll_targets: FxHashMap<Option<NodeId>, NodeId>,
    /// CSS Scroll Anchoring: the layout each vertically scrolled element
    /// (`None`: the viewport) was last settled in, to select its anchor in when the layout next
    /// changes.
    /// pyro: with the anchor selected in it and the suppression-trigger values of the anchor and
    /// its ancestors then (`anchor_fingerprint`).
    scroll_anchors: FxHashMap<Option<NodeId>, ScrollAnchorState>,
    /// pyro: the part of an anchoring adjustment each scroller (`None`: the viewport) has not
    /// applied yet, as scroll offsets are whole CSS px here (Chromium keeps them fractional: WPT
    /// `device-pixel-adjustment` adds 0.5px twice and reads 1px more). Dropped by a script's write.
    scroll_anchor_carry: FxHashMap<Option<NodeId>, f64>,
    /// pyro: the box each scroller (`None`: the viewport) last snapped to on each axis (x, y), to
    /// snap to again after layout changes (CSS Scroll Snap 1 § 6.2.3).
    snapped: FxHashMap<Option<NodeId>, [Option<SnapBox>; 2]>,
    /// pyro: the boxes aligned with each snapped box on each axis when the scroller last snapped
    /// ([`Self::snap_positions`] leaves them in `last_peers`), for [`Self::resnap`] to prefer one.
    snap_peers: FxHashMap<Option<NodeId>, [Vec<SnapBox>; 2]>,
    last_peers: RefCell<[Vec<SnapBox>; 2]>,
    /// pyro: `(focused, url_target)` when each scroller last chose its snap target.
    snap_focus: FxHashMap<Option<NodeId>, (Option<NodeId>, Option<NodeId>)>,
    /// pyro: whether any snapped box from the last [`Self::snap_positions`] call is visible in the snapport.
    last_snap_visible: std::cell::Cell<bool>,
    /// pyro: true once this layout has observed scroll-snap usage so disabling and re-enabling
    /// `scroll-snap-type` still schedules re-snapping before the next layout sync.
    ever_used_scroll_snap: std::cell::Cell<bool>,
    /// pyro: the scrollers (`None`: the viewport) a smooth scroll is moving
    /// ([`Self::set_smooth_scrolling`]): they neither re-snap nor snap while it runs, which would
    /// pull each step back to the snap position it leaves.
    smooth_targets: rustc_hash::FxHashSet<Option<NodeId>>,
    /// pyro: the elements each scroller's snap events last reported it snapped to on each axis
    /// (x, y), to fire `scrollsnapchanging` / `scrollsnapchange` when they change
    /// ([`Self::take_snap_changes`]).
    reported_snaps: FxHashMap<Option<NodeId>, [Option<SnapBox>; 2]>,
    /// pyro: the elements each scroller's `scrollsnapchanging` event last reported it pending to
    /// snap to on each axis (x, y).
    reported_changing_snaps: FxHashMap<Option<NodeId>, [Option<SnapBox>; 2]>,
    /// pyro: pending snap targets for scrollers currently in an active un-snapped touch pan.
    active_pan_snaps: FxHashMap<Option<NodeId>, [Option<SnapBox>; 2]>,
    /// pyro: the DOM version the unsnapped mandatory snap containers were last snapped at
    /// ([`Self::snap_unsnapped`]).
    unsnapped_checked: Option<u64>,
    /// pyro: the scrollers moved by [`Self::snap_unsnapped`] (dynamically enabled snap) so
    /// `clamp_scrolls` can animate them smoothly when `scroll-behavior: smooth`.
    unsnapped_moves: Vec<ScrollTarget>,
    /// pyro: wheel scrolls that moved before snapping back to their starting offset, so
    /// `fire_wheel_scrolls` can animate the snap-back smoothly (`(target, from, to)`).
    wheel_snap_backs: Vec<(ScrollTarget, (i32, i32), (i32, i32))>,
    /// pyro: the mandatory snap containers whose initial scroll position snapped
    /// ([`Self::snap_initial_positions`]), and the DOM version they were last looked for at.
    initially_snapped: rustc_hash::FxHashSet<NodeId>,
    /// pyro: the scroll offsets of scroll containers that are `::before` (1) or `::after` (2)
    /// boxes of an element, which they keep across relayouts (WPT css-overflow
    /// `before-after-pseudo-element-scrolling`).
    pseudo_scroll: FxHashMap<(NodeId, u8), (i32, i32)>,
    /// pyro: whether the viewport took its initial snap position.
    viewport_initially_snapped: bool,
    /// pyro: the scroll containers (`None`: the viewport) that took their initial scroll position
    /// from a `scroll-initial-target` ([`Self::scroll_to_initial_targets`]): once each.
    initially_targeted: rustc_hash::FxHashSet<Option<NodeId>>,
    /// pyro: the scrollers a `scroll-initial-target` scrolled and no `scroll` event was queued for
    /// yet ([`Self::take_initial_target_moves`]).
    initial_target_moves: Vec<ScrollTarget>,
    /// pyro: the winning `scroll-initial-target` element and its `scroll-snap-align` per scroll
    /// container as the last pass saw it (`None` when the container currently has no boxed target).
    initial_target_state: FxHashMap<Option<NodeId>, Option<(NodeId, String)>>,
    /// pyro: the scroll offset script last gave an element on each axis in its CSS px (x, y), with
    /// the whole layout px it was kept as: read back while the offset is still that one, as a
    /// zoomed element's fractional offset ([`Self::css_scroll`]).
    css_scroll: FxHashMap<NodeId, [Option<(f64, i32, f64)>; 2]>,
    initial_snap_checked: std::cell::Cell<Option<u64>>,
    /// The engine laying the document out.
    external: Option<Rc<dyn GeometrySource>>,
    /// Where the characters of an SVG `<text>` are, for hit testing it ([`crate::svg_geometry::TextCells`]).
    text_cells: Option<Rc<dyn crate::svg_geometry::TextCells>>,
    /// The observation stamp and viewport the engine was last synced at.
    external_synced: std::cell::Cell<Option<SyncedAt>>,
    /// Syncs so far (the whole document's geometry is read again after one).
    syncs: std::cell::Cell<u64>,
    /// Last `element_from_point` result keyed by `(syncs, scroll_generation, x.to_bits(), y.to_bits())`.
    last_hit: std::cell::Cell<Option<(u64, u64, u64, u64, Option<NodeId>)>>,
    /// The whole document's boxes, with the sync they were read at.
    result: RefCell<Option<(u64, Rc<LayoutResult>)>>,
    /// The whole document's words, with the sync they were read at.
    text: RefCell<Option<(u64, Rc<TextResult>)>>,
    /// The `position: sticky` elements' inputs, with the sync they were
    /// read at.
    sticky: RefCell<Option<(u64, Rc<FxHashMap<NodeId, ExternalSticky>>)>>,
    /// Sticky entries looked up one element at a time since the last sync
    /// ([`Layout::sticky_shift`]), `None` for elements that are not sticky.
    sticky_lazy: RefCell<Option<(u64, FxHashMap<NodeId, Option<ExternalSticky>>)>>,
    anchor_sticky_deltas: RefCell<((u64,u64), FxHashMap<NodeId,(f64,f64)>)>,
    /// The hit-test index of the current layout and scroll position, and
    /// what decides when one is built (see [`HitIndex`]).
    hit_index: RefCell<HitIndexState>,
}

/// The hit-testable boxes of one layout at one scroll position, in paint
/// input order, under a spatial index: answers "the topmost box at this
/// point" from the few boxes around the point, for as long as neither the
/// layout (DOM, styles, focus/hover, viewport, a loaded resource: one more
/// sync of the engine) nor a scroll offset changes.
///
/// `els`/`rects` list every box with an area in tree order, with the client
/// rect hit testing gives it; `grid` maps a point to the boxes whose rect
/// reaches the point's cell. Paint order (stacking contexts, z-index, top
/// layer), overflow clips and the style predicates of the boxes found are
/// those of `result`, resolved once per box when a test first meets it
/// (`LayoutResult::hit`, `geometry`): the selection is the scan's, over
/// fewer boxes.
struct HitIndex {
    result: Rc<LayoutResult>,
    geometry: RefCell<HitTestGeometry>,
    els: Vec<NodeId>,
    rects: Vec<Rect>,
    grid: HitGrid,
    /// `window_scroll` when `rects` and `grid` were built.
    built_window_scroll: (i32, i32),
    /// True when no box is `position: fixed`, sticky, or anchor-positioned, so window scroll
    /// translates every box uniformly and this index can be reused across window scrolls.
    scroll_invariant: bool,
}

/// Ascending merge of two sorted `u32` slices without heap allocation.
struct MergedU32<'a> {
    a: &'a [u32],
    b: &'a [u32],
    ia: usize,
    ib: usize,
}

impl<'a> Iterator for MergedU32<'a> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        match (self.a.get(self.ia), self.b.get(self.ib)) {
            (Some(&va), Some(&vb)) => {
                if va <= vb {
                    self.ia += 1;
                    Some(va)
                } else {
                    self.ib += 1;
                    Some(vb)
                }
            }
            (Some(&va), None) => {
                self.ia += 1;
                Some(va)
            }
            (None, Some(&vb)) => {
                self.ib += 1;
                Some(vb)
            }
            (None, None) => None,
        }
    }
}

impl HitIndex {
    /// `hit_select`'s test of a point against a half-open box.
    fn holds(r: &Rect, x: f64, y: f64) -> bool {
        x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
    }
}

/// A uniform grid over the bounds of a list of rects: each cell lists, in
/// ascending order, the rects reaching it (compressed rows: `starts[c]..
/// starts[c + 1]` of `items`). A rect holding a point is listed in the
/// point's cell: the cell of a coordinate never decreases as the coordinate
/// grows, and a rect is listed from its near edge's cell to its far edge's.
#[derive(Default)]
struct HitGrid {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    /// Cells per CSS pixel.
    sx: f64,
    sy: f64,
    nx: usize,
    ny: usize,
    starts: Vec<u32>,
    items: Vec<u32>,
    /// Rects with an edge at infinity, plus viewport/document-spanning rects (`html`/`body`)
    /// kept out of per-cell lists so they don't bloat or coarsen the grid, in ascending order.
    large: Vec<u32>,
    /// Rects with an edge at infinity (subset of `large`), returned for points outside bounds.
    unbounded: Vec<u32>,
}

impl HitGrid {
    /// At most this many list entries per rect on average: a coarser grid
    /// is taken when large boxes would need more.
    const FILL: usize = 12;

    fn new(rects: &[Rect]) -> HitGrid {
        let mut g = HitGrid {
            x0: f64::INFINITY,
            y0: f64::INFINITY,
            x1: f64::NEG_INFINITY,
            y1: f64::NEG_INFINITY,
            ..Default::default()
        };
        let finite = |r: &Rect| r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite();
        let mut bounded = 0usize;
        for (i, r) in rects.iter().enumerate() {
            if !finite(r) {
                g.unbounded.push(i as u32);
                continue;
            }
            bounded += 1;
            g.x0 = g.x0.min(r.x);
            g.y0 = g.y0.min(r.y);
            g.x1 = g.x1.max(r.x + r.width);
            g.y1 = g.y1.max(r.y + r.height);
        }
        if bounded == 0 {
            // No cell: `cell` answers `unbounded` for every point.
            (g.x0, g.y0, g.x1, g.y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            g.large = g.unbounded.clone();
            return g;
        }
        // About one cell per rect, in the bounds' proportions.
        let (w, h) = ((g.x1 - g.x0).max(1.0), (g.y1 - g.y0).max(1.0));
        let cells = bounded.min(1 << 16) as f64;
        let mut nx = ((cells * w / h).sqrt().round() as usize).clamp(1, 1 << 10);
        let mut ny = ((cells / nx as f64).round() as usize).clamp(1, 1 << 12);
        let mut large_flags = vec![false; rects.len()];
        loop {
            g.nx = nx;
            g.ny = ny;
            g.sx = if g.x1 > g.x0 { nx as f64 / (g.x1 - g.x0) } else { 0.0 };
            g.sy = if g.y1 > g.y0 { ny as f64 / (g.y1 - g.y0) } else { 0.0 };
            let total_cells = nx * ny;
            let large_thresh = if total_cells > 16 { total_cells / 4 } else { usize::MAX };
            let limit = Self::FILL * bounded + total_cells;
            let mut counts = vec![0u32; total_cells + 1];
            let mut total = 0usize;
            g.large.clear();
            large_flags.fill(false);
            for (i, r) in rects.iter().enumerate() {
                if !finite(r) {
                    g.large.push(i as u32);
                    large_flags[i] = true;
                    continue;
                }
                let (cx0, cx1, cy0, cy1) = g.span(r);
                let span_cells = (cx1 - cx0 + 1) * (cy1 - cy0 + 1);
                if span_cells > large_thresh {
                    g.large.push(i as u32);
                    large_flags[i] = true;
                    continue;
                }
                total += span_cells;
                if total > limit && total_cells > 1 {
                    break;
                }
                for cy in cy0..=cy1 {
                    for c in &mut counts[cy * nx + cx0..=cy * nx + cx1] {
                        *c += 1;
                    }
                }
            }
            if total > limit && total_cells > 1 {
                nx = nx.div_ceil(2);
                ny = ny.div_ceil(2);
                continue;
            }
            // Counts to starts, then fill in rect order (ascending lists).
            let mut sum = 0u32;
            for c in counts.iter_mut() {
                let n = *c;
                *c = sum;
                sum += n;
            }
            let mut next = counts.clone();
            let mut items = vec![0u32; sum as usize];
            for (i, r) in rects.iter().enumerate() {
                if large_flags[i] {
                    continue;
                }
                let (cx0, cx1, cy0, cy1) = g.span(r);
                for cy in cy0..=cy1 {
                    for cx in cx0..=cx1 {
                        let at = &mut next[cy * nx + cx];
                        items[*at as usize] = i as u32;
                        *at += 1;
                    }
                }
            }
            g.starts = counts;
            g.items = items;
            return g;
        }
    }

    fn col(&self, x: f64) -> usize {
        (((x - self.x0) * self.sx).floor().max(0.0) as usize).min(self.nx - 1)
    }

    fn row(&self, y: f64) -> usize {
        (((y - self.y0) * self.sy).floor().max(0.0) as usize).min(self.ny - 1)
    }

    /// The cells a (finite) rect reaches: columns, then rows, inclusive.
    fn span(&self, r: &Rect) -> (usize, usize, usize, usize) {
        (self.col(r.x), self.col(r.x + r.width), self.row(r.y), self.row(r.y + r.height))
    }

    /// The rects that may hold the point, ascending (cell items merged with large/unbounded).
    fn candidates(&self, x: f64, y: f64) -> MergedU32<'_> {
        if x.is_nan() || y.is_nan() {
            return MergedU32 { a: &[], b: &[], ia: 0, ib: 0 };
        }
        if !(x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1) {
            return MergedU32 { a: &self.unbounded, b: &[], ia: 0, ib: 0 };
        }
        let c = self.row(y) * self.nx + self.col(x);
        let cell = &self.items[self.starts[c] as usize..self.starts[c + 1] as usize];
        MergedU32 { a: cell, b: &self.large, ia: 0, ib: 0 }
    }
}

/// [`Layout`]'s hit-test index and the account that decides when to build
/// one (see `Layout::hit_index_for`).
#[derive(Default)]
struct HitIndexState {
    /// The sync count and scroll generation the rest is of.
    epoch: Option<(u64, u64)>,
    /// The `(syncs, element_scroll_gen)` at which `index` was built (reusable across window
    /// scrolls when `index.scroll_invariant` is true).
    sync_and_el_scroll: Option<(u64, u64)>,
    index: Option<Rc<HitIndex>>,
    /// Tests of this epoch answered without an index, and what they took.
    tests: u32,
    rented: std::time::Duration,
    /// What a descent takes and what an index takes to build (nothing
    /// before the first of each).
    descent_cost: CostEstimate,
    build_cost: CostEstimate,
    /// What the descents since the last build took, over every layout.
    rented_since_build: std::time::Duration,
    /// Layouts indexed at their first test since a descent was last timed.
    bought_unseen: u32,
    builds: u64,
}

/// What one of the two hit-test paths costs, from the clock: the lesser of
/// its last two measurements. A measurement is the work plus whatever the
/// thread waited inside it (descheduled on a busy machine, a cold first
/// run), so one alone can be orders of magnitude too high, and the choice
/// made from it stops the path being measured again; two in a row that
/// high are a cost that rose.
#[derive(Default)]
struct CostEstimate([Option<std::time::Duration>; 2]);

impl CostEstimate {
    fn record(&mut self, took: std::time::Duration) {
        self.0 = [self.0[1], Some(took)];
    }

    fn get(&self) -> Option<std::time::Duration> {
        self.0.iter().flatten().min().copied()
    }
}

/// The observation stamp and viewport a geometry source was synced at.
type SyncedAt = ((u64, u64, u32, u32), (u32, u32));

/// Makes the geometry source of a new document.
pub type GeometrySourceFactory = Rc<dyn Fn() -> Rc<dyn GeometrySource>>;

thread_local! {
    static GEOMETRY_SOURCE: RefCell<Option<GeometrySourceFactory>> = const { RefCell::new(None) };
    /// Microseconds this thread spent bringing a geometry source up to its document (style and
    /// layout): Long Animation Frames' `forcedStyleAndLayoutDuration` is the share a script made.
    static SYNC_MICROS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SYNC_STYLE_MICROS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SYNC_LAYOUT_MICROS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

static STYLE_LAYOUT_TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enables per-phase style and layout microsecond tracking for LoAF.
pub fn set_style_layout_timing(on: bool) {
    STYLE_LAYOUT_TIMING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether LoAF style and layout tracking is enabled.
pub fn style_layout_timing() -> bool {
    STYLE_LAYOUT_TIMING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Microseconds all geometry-source syncs of this thread took so far; the difference around a
/// script is the style and layout work it forced.
pub fn sync_micros() -> u64 {
    SYNC_MICROS.with(|t| t.get())
}

/// Cumulative `(style_micros, layout_micros)` recorded on this thread.
pub fn sync_style_and_layout_micros() -> (u64, u64) {
    (SYNC_STYLE_MICROS.with(|t| t.get()), SYNC_LAYOUT_MICROS.with(|t| t.get()))
}

pub(crate) fn record_sync_style_micros(us: u64) {
    SYNC_STYLE_MICROS.with(|t| t.set(t.get().saturating_add(us)));
    SYNC_MICROS.with(|t| t.set(t.get().saturating_add(us)));
}

/// Installs the factory of geometry sources for this thread's new documents.
pub fn set_geometry_source_factory(factory: Option<GeometrySourceFactory>) {
    GEOMETRY_SOURCE.with(|f| *f.borrow_mut() = factory);
}

impl Layout {
    pub fn new(doc: NodeId) -> Self {
        Self::with_style(StyleEngine::new(doc))
    }

    pub fn with_viewport(doc: NodeId, viewport: Viewport) -> Self {
        Self::with_style(StyleEngine::with_viewport(doc, viewport))
    }

    /// A layout of the style's document, with this thread's geometry source
    /// (see [`set_geometry_source_factory`]).
    pub fn with_style(style: StyleEngine) -> Self {
        let external = GEOMETRY_SOURCE.with(|f| f.borrow().as_ref().map(|make| make()));
        style.set_style_engine(external.clone());
        Layout {
            device: style.viewport().clone(),
            nested_frame: false,
            style,
            mobile: None,
            meta: None,
            contents_width: std::cell::Cell::new(None),
            window_scroll: (0, 0),
            scroll_generation: 0,
            element_scroll_gen: 0,
            scroll_pushed: std::cell::Cell::new(None),
            snapped_pushed: Default::default(),
            scroll_pushed_at: std::cell::Cell::new(f64::NEG_INFINITY),
            timeline_epoch: std::cell::Cell::new(0),
            element_scroll: FxHashMap::default(),
            saved_element_scroll: FxHashMap::default(),
            scroll_directions: FxHashMap::default(),
            scroll_targets: FxHashMap::default(),
            scroll_anchors: FxHashMap::default(),
            scroll_anchor_carry: FxHashMap::default(),
            snapped: FxHashMap::default(),
            snap_peers: FxHashMap::default(),
            last_peers: RefCell::default(),
            snap_focus: FxHashMap::default(),
            last_snap_visible: std::cell::Cell::new(true),
            ever_used_scroll_snap: std::cell::Cell::new(false),
            snapped_generation: 0,
            snap_suspended: false,
            snapped_pushed_at: std::cell::Cell::new(None),
            targets_pushed: Default::default(),
            targets_pushed_at: std::cell::Cell::new(None),
            scroll_targets_generation: 0,
            stuck_pushed: Default::default(),
            stuck_pushed_at: std::cell::Cell::new(None),
            smooth_targets: Default::default(),
            reported_snaps: FxHashMap::default(),
            reported_changing_snaps: FxHashMap::default(),
            active_pan_snaps: FxHashMap::default(),
            unsnapped_checked: None,
            unsnapped_moves: Vec::new(),
            wheel_snap_backs: Vec::new(),
            initially_snapped: Default::default(),
            pseudo_scroll: FxHashMap::default(),
            viewport_initially_snapped: false,
            initially_targeted: Default::default(),
            initial_target_moves: Vec::new(),
            initial_target_state: FxHashMap::default(),
            css_scroll: FxHashMap::default(),
            initial_snap_checked: Default::default(),
            external,
            text_cells: None,
            external_synced: std::cell::Cell::new(None),
            syncs: std::cell::Cell::new(0),
            last_hit: std::cell::Cell::new(None),
            result: RefCell::new(None),
            text: RefCell::new(None),
            sticky: RefCell::new(None),
            sticky_lazy: RefCell::new(None),
            anchor_sticky_deltas: Default::default(),
            hit_index: RefCell::default(),
        }
    }

    /// Takes the geometry from `source` (see [`GeometrySource`]); `None`:
    /// nothing is laid out.
    /// pyro: a rendering frame starts (`content-visibility: auto` relevance is determined anew).
    pub fn content_visibility_frame(&self) {
        if let Some(source) = self.external.as_ref().filter(|s| s.active()) {
            source.content_visibility_frame();
        }
    }

    /// pyro: the owner of the text layout (`svg_text`), which knows where an SVG text's glyphs are.
    pub fn set_text_cells(&mut self, source: Option<Rc<dyn crate::svg_geometry::TextCells>>) {
        self.text_cells = source;
    }

    pub fn set_nested_frame(&mut self, nested: bool) {
        self.nested_frame = nested;
    }

    /// SVG 2: an outermost `<svg>` root of an SVG subdocument (`<object>`/`<embed>`/`<iframe>`)
    /// sizes to the container's CSS viewport unless styled otherwise.
    pub fn nested_svg_root_viewport(&self, dom: &Dom, el: NodeId) -> Option<(f64, f64)> {
        if !self.nested_frame {
            return None;
        }
        let doc = self.document();
        (dom.is_xml_document(doc)
            && dom.document_element(doc).ok().flatten() == Some(el)
            && dom.element(el).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg) && &*e.name.local == "svg")
            && dom
                .get_attribute(el, "style")
                .ok()
                .flatten()
                .is_none_or(|s| !s.contains("width") && !s.contains("height")))
        .then(|| (f64::from(self.inner_width()), f64::from(self.inner_height())))
    }

    /// Intrinsic `(width, height, ratio)` of an XML/SVG document's root `<svg>` element.
    pub fn svg_document_intrinsic_dims(dom: &Dom, doc: NodeId) -> Option<crate::IntrinsicDims> {
        if !dom.is_xml_document(doc) {
            return None;
        }
        let root = dom.document_element(doc).ok().flatten()?;
        let elem = dom.element(root).ok()?;
        if elem.name.ns != markup5ever::ns!(svg) || &*elem.name.local != "svg" {
            return None;
        }
        let parse_len = |name: &str| -> Option<f64> {
            let raw = dom.get_attribute(root, name).ok().flatten()?;
            let trimmed = raw.trim();
            if trimmed.ends_with('%') {
                return None;
            }
            let val = trimmed.strip_suffix("px").unwrap_or(trimmed).trim().parse::<f64>().ok()?;
            (val.is_finite() && val >= 0.0).then_some(val)
        };
        let width = parse_len("width");
        let height = parse_len("height");
        let vb_ratio = dom.get_attribute(root, "viewBox").ok().flatten().and_then(|vb| {
            let nums: Vec<f64> = vb
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse().ok())
                .collect();
            (nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0).then(|| nums[2] / nums[3])
        });
        let ratio = width
            .zip(height)
            .and_then(|(w, h)| (w > 0.0 && h > 0.0).then_some(w / h))
            .or(vb_ratio);
        Some(crate::IntrinsicDims { width, height, ratio })
    }

    /// Concrete placement `(x, y, width, height)` in CSS px (relative to `owner`'s content-box
    /// origin) of an SVG subdocument embedded via `<object>` or `<embed>`, under CSS `object-fit`,
    /// `object-position`, and `object-view-box`.
    pub fn svg_subdoc_placement(
        &self,
        dom: &Dom,
        owner: NodeId,
        svg_dims: crate::IntrinsicDims,
    ) -> Option<(f64, f64, f64, f64)> {
        use style::properties::generated::longhands::object_fit::computed_value::T as ObjectFit;
        use style::values::computed::CSSPixelLength;
        use style::values::generics::basic_shape::{GenericBasicShape, GenericClipPath};

        let elem = dom.element(owner).ok()?;
        if !matches!(&*elem.name.local, "object" | "embed") {
            return None;
        }
        let (cw, ch) = self.content_size(dom, owner)?;
        if cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let style = self.style.stylo_style(dom, owner)?;
        let (nw, nh, view_ratio) = (svg_dims.width, svg_dims.height, svg_dims.ratio);
        let object_fit = match style.get_position().object_fit {
            ObjectFit::None | ObjectFit::ScaleDown
                if nw.is_none() && nh.is_none() && view_ratio.is_some() =>
            {
                ObjectFit::Contain
            }
            fit => fit,
        };
        let zoom = f64::from(style.effective_zoom.value().max(f32::MIN_POSITIVE));
        let view = match (nw, nh) {
            (Some(w), Some(h)) => match &style.get_position().object_view_box {
                GenericClipPath::Shape(shape, _) => match &**shape {
                    GenericBasicShape::Rect(inset) => {
                        let zw = CSSPixelLength::new((w * zoom) as f32);
                        let zh = CSSPixelLength::new((h * zoom) as f32);
                        let top = f64::from(inset.rect.0.resolve(zh).px()) / zoom;
                        let right = f64::from(inset.rect.1.resolve(zw).px()) / zoom;
                        let bottom = f64::from(inset.rect.2.resolve(zh).px()) / zoom;
                        let left = f64::from(inset.rect.3.resolve(zw).px()) / zoom;
                        let (vw, vh) = (w - left - right, h - top - bottom);
                        (vw > 0.0 && vh > 0.0 && [left, top, vw, vh].iter().all(|v| v.is_finite()))
                            .then_some((left, top, vw, vh))
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let object_size = match (nw, nh, view, view_ratio) {
            (Some(_), Some(_), Some((_, _, vw, vh)), _) => Some((vw, vh)),
            (Some(w), Some(h), None, _) => Some((w, h)),
            (Some(w), None, _, Some(r)) => Some((w, w / r)),
            (None, Some(h), _, Some(r)) => Some((h * r, h)),
            (None, None, _, Some(r)) => Some((r, 1.0)),
            _ => None,
        };
        let contain = |os: Option<(f64, f64)>| -> (f64, f64) {
            let Some((ow, oh)) = os.filter(|&(w, h)| w > 0.0 && h > 0.0) else {
                return (cw, ch);
            };
            let ratio = (cw / ow).min(ch / oh);
            (ow * ratio, oh * ratio)
        };
        let cover = |os: Option<(f64, f64)>| -> (f64, f64) {
            let Some((ow, oh)) = os.filter(|&(w, h)| w > 0.0 && h > 0.0) else {
                return (cw, ch);
            };
            let ratio = (cw / ow).max(ch / oh);
            (ow * ratio, oh * ratio)
        };
        let (pw, ph) = match object_fit {
            ObjectFit::None => object_size.unwrap_or((cw, ch)),
            ObjectFit::Fill => (cw, ch),
            ObjectFit::Cover => cover(object_size),
            ObjectFit::Contain => contain(object_size),
            ObjectFit::ScaleDown => {
                let c = contain(object_size);
                match object_size {
                    Some((ow, oh)) if ow < c.0 => (ow, oh),
                    _ => c,
                }
            }
            ObjectFit::CoverScaleDown => {
                let c = cover(object_size);
                match object_size {
                    Some((ow, oh)) if ow < c.0 => (ow, oh),
                    _ => c,
                }
            }
        };
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let pos = style.get_object_position();
        let x_offset = f64::from(pos.horizontal.resolve(CSSPixelLength::new(((cw - pw) * zoom) as f32)).px()) / zoom;
        let y_offset = f64::from(pos.vertical.resolve(CSSPixelLength::new(((ch - ph) * zoom) as f32)).px()) / zoom;
        Some(match (nw, nh, view) {
            (Some(w), Some(h), Some((left, top, vw, vh))) => {
                let x_scale = pw / vw;
                let y_scale = ph / vh;
                (x_offset - left * x_scale, y_offset - top * y_scale, w * x_scale, h * y_scale)
            }
            _ => (x_offset, y_offset, pw, ph),
        })
    }

    pub fn set_geometry_source(&mut self, source: Option<Rc<dyn GeometrySource>>) {
        self.style.set_style_engine(source.clone());
        self.external = source;
        self.external_synced.set(None);
        self.result.borrow_mut().take();
        self.text.borrow_mut().take();
        self.sticky.borrow_mut().take();
        *self.hit_index.borrow_mut() = HitIndexState::default();
    }

    /// The geometry source, brought up to the document (synced when
    /// anything it lays out changed since the last query).
    /// pyro: tells the engine where the pointer is ([`GeometrySource::set_pointer`]).
    pub fn set_pointer(&self, point: Option<(f64, f64)>) {
        if let Some(source) = self.external.as_ref() {
            source.set_pointer(point);
        }
    }

    /// Returns the active geometry source without triggering a sync.
    pub fn geometry_source(&self) -> Option<&Rc<dyn GeometrySource>> {
        self.external.as_ref().filter(|s| s.active())
    }

    /// Records that the external geometry source was already synced directly to `dom`'s
    /// current state (e.g., by an incremental dirty-rect capture).
    pub fn mark_external_synced(&self, dom: &Dom) {
        let key = self.sync_key(dom);
        self.external_synced.set(Some(key));
        self.style.engine_synced(dom);
        self.result.borrow_mut().take();
        self.text.borrow_mut().take();
        self.sticky.borrow_mut().take();
        *self.hit_index.borrow_mut() = HitIndexState::default();
    }

    /// Clears the cached external-sync stamp so the next `synced_geometry_source` call
    /// unconditionally re-syncs the external geometry source.
    pub fn invalidate_external_sync(&self) {
        self.external_synced.set(None);
    }

    pub fn synced_geometry_source(&self, dom: &Dom) -> Option<&Rc<dyn GeometrySource>> {
        let source = self.external.as_ref().filter(|s| s.active())?;
        let key = self.sync_key(dom);
        // pyro: changes made only to nodes outside the document (detached clones styled one
        // property at a time between computed-style reads) need no sync.
        if let Some(old) = self.external_synced.get() {
            let ((v0, g0, f0, h0), vp0) = old;
            let ((v1, g1, f1, h1), vp1) = key;
            if v0 != v1
                && (g0, f0, h0, vp0) == (g1, f1, h1, vp1)
                && !source.layout_stale()
                && !self.style.animations_changed_for_layout()
                && dom.only_detached_changes_since(v0)
            {
                self.external_synced.set(Some(key));
            }
        }
        if self.external_synced.get() != Some(key) || source.layout_stale() || self.style.animations_changed_for_layout() {
            let started = std::time::Instant::now();
            let (s0, l0) = source.style_and_layout_nanos();
            self.style.before_recalc(dom);
            source.sync(dom, self);
            let (s1, l1) = source.style_and_layout_nanos();
            self.external_synced.set(Some(key));
            self.syncs.set(self.syncs.get() + 1);
            self.style.engine_synced(dom);
            self.style.animations_laid_out();
            let elapsed_us = started.elapsed().as_micros() as u64;
            let ds = (s1.saturating_sub(s0) / 1000).min(elapsed_us);
            let style_us = ds;
            let layout_us = if l1 > l0 || ds == 0 { elapsed_us - style_us } else { 0 };
            SYNC_STYLE_MICROS.with(|t| t.set(t.get().saturating_add(style_us)));
            SYNC_LAYOUT_MICROS.with(|t| t.set(t.get().saturating_add(layout_us)));
            SYNC_MICROS.with(|t| t.set(t.get().saturating_add(elapsed_us)));
            if self.mobile.is_some() {
                // Blink's contents size is whole px (`LayoutView::DocumentRect`).
                self.contents_width.set(source.document_size().map(|(w, _)| w.round() as f32));
            }
        }
        Some(source)
    }

    /// pyro: whether the document's sheets declare a web font (`@font-face`).
    pub fn declares_web_fonts(&self, dom: &Dom) -> bool {
        let may_declare = |t: &str| t.contains("@font-face") || t.contains("@import");
        // Loaded sheets (`<link>`, `@import`ed texts), then `<style>` elements by their text.
        if self.style.sheet_owners().into_iter().any(|owner| self.style.sheet_text(dom, owner).is_some_and(may_declare)) {
            return true;
        }
        let in_style = |id: NodeId| {
            dom.element(id).is_ok_and(|e| e.is_html() && &*e.name.local == "style")
                && may_declare(&dom.child_text_content(id))
        };
        if !dom.tracked_styles_overflow {
            if dom.tracked_styles.is_empty() {
                return false;
            }
            if dom.shadow_root_count() == 0 {
                let Ok(doc_idx) = dom.check(self.style.document()) else { return false };
                return dom.tracked_styles.iter().any(|&idx| {
                    dom.slot_live(idx)
                        && dom.n(idx).in_document_tree()
                        && dom.n(idx).owner_doc == doc_idx
                        && in_style(dom.id_of(idx))
                });
            }
        }
        // pyro: a shadow tree's `<style>` inserted in this task has no registered sheet yet and
        // is not among the document's descendants; its `@font-face` is declared all the same
        // (`document.fonts.ready` waits for the face its styles ask for, WPT css-shadow font-face-*).
        if dom.shadow_root_count() > 0 {
            // One pass, entering each shadow root where its host is met (no list of every node).
            fn declared(dom: &Dom, root: NodeId, in_style: &dyn Fn(NodeId) -> bool) -> bool {
                let Ok(nodes) = dom.descendants(root) else { return false };
                for id in nodes {
                    if in_style(id) {
                        return true;
                    }
                    if let Ok(Some(shadow)) = dom.shadow_root(id) {
                        if declared(dom, shadow, in_style) {
                            return true;
                        }
                    }
                }
                false
            }
            return declared(dom, self.style.document(), &in_style);
        }
        let Ok(mut nodes) = dom.descendants(self.style.document()) else { return false };
        nodes.any(in_style)
    }

    /// pyro: starts the geometry engine's web font fetches when the document's sheets declare
    /// web fonts: it lays the document out once, which asks for the faces its styles use (as a
    /// browser starts loading a face when a style first uses it), so that measurements after
    /// they arrive see them. Nothing without web fonts or a geometry source.
    pub fn start_font_loads(&self, dom: &Dom) {
        if self.external.as_ref().is_some_and(|s| s.active()) && self.declares_web_fonts(dom) {
            self.synced_geometry_source(dom);
        }
    }

    /// pyro: the geometry engine's state of this document's font request for `url`
    /// ([`GeometrySource::font_load`]).
    pub fn font_load(&self, url: &str, crossorigin: Option<&str>, integrity: Option<&str>) -> Option<crate::geometry::FontLoad> {
        self.external.as_ref().and_then(|s| s.font_load(url, crossorigin, integrity))
    }

    /// pyro: the bytes of this document's font at `url` once the geometry engine loaded them
    /// ([`GeometrySource::font_bytes`]).
    pub fn font_bytes(&self, url: &str, crossorigin: Option<&str>, integrity: Option<&str>) -> Option<std::sync::Arc<Vec<u8>>> {
        self.external.as_ref().and_then(|s| s.font_bytes(url, crossorigin, integrity))
    }

    /// pyro: whether web fonts the geometry engine uses are still loading (it starts them
    /// first, see [`Self::start_font_loads`]).
    pub fn fonts_pending(&self, dom: &Dom) -> bool {
        self.start_font_loads(dom);
        self.external.as_ref().is_some_and(|s| s.fonts_pending())
    }

    /// pyro: how many times the geometry engine laid the document out. Layout also changes when a
    /// sub-resource it loads itself arrives (an SVG image's size comes from its own bytes), which
    /// moves boxes without moving `observation_stamp`, and any query may be the one that lays out:
    /// an observer of geometry compares this count with the one it saw.
    pub fn sync_count(&self) -> u64 {
        self.syncs.get()
    }

    /// pyro: whether the geometry engine's layout is out of date with what reached it (a
    /// sub-resource it loads itself arrived, such as an SVG image whose size comes from its own
    /// bytes) although neither the document nor its style changed: the next geometry query lays
    /// out again and may move boxes, which `observation_stamp` does not say.
    pub fn geometry_stale(&self) -> bool {
        self.external.as_ref().is_some_and(|s| s.active() && s.screen_layout_stale())
    }

    /// pyro: whether the CSS images the last completed layout asked for are still loading
    /// (`GeometrySource::images_pending`), never running layout.
    pub fn images_pending_as_laid_out(&self) -> bool {
        self.external.as_ref().is_some_and(|s| s.images_pending())
    }

    /// [`Self::fonts_pending`] as of the last completed layout, never running layout: the loads
    /// that layout started (a face is loaded when layout first needs it). For readiness checks
    /// made at every microtask checkpoint (the load event).
    pub fn fonts_pending_as_laid_out(&self, dom: &Dom) -> bool {
        if self.style.engine_current(dom) {
            return self.fonts_pending(dom);
        }
        self.external.as_ref().is_some_and(|s| s.fonts_pending())
    }

    /// A rect query lays the document out anyway: sync the engine before
    /// the visibility check, so that check reads the styles of that one
    /// sync (it stamps the style engine) instead of running a style-only
    /// pass first and the full sync right after. Without an active
    /// geometry source this does nothing.
    pub fn sync_before_rect_query(&self, dom: &Dom) {
        self.synced_geometry_source(dom);
    }

    fn sync_key(&self, dom: &Dom) -> ((u64, u64, u32, u32), (u32, u32)) {
        let v = self.viewport();
        (self.style.observation_stamp(dom), (v.width, v.height))
    }

    /// The document's URL, for the geometry source.
    pub fn set_base_url(&self, url: &str) {
        if let Some(source) = &self.external {
            source.set_base_url(url);
        }
    }

    /// The document's network, for the geometry source's sub-resources
    /// (see [`SubresourceLoader`]).
    pub fn set_subresource_loader(&self, loader: std::sync::Arc<dyn SubresourceLoader>) {
        if let Some(source) = &self.external {
            source.set_subresource_loader(loader);
        }
    }

    /// The whole document's boxes, read again when the DOM, styles,
    /// focus/hover or viewport changed (scroll anchoring, and hit testing
    /// when the engine offers no descent: see [`Layout::element_from_point`]).
    pub fn layout_result(&self, dom: &Dom) -> Rc<LayoutResult> {
        let Some(source) = self.synced_geometry_source(dom) else { return Rc::default() };
        let key = self.syncs.get();
        if let Some((k, r)) = self.result.borrow().as_ref() {
            if *k == key {
                return r.clone();
            }
        }
        let started = flow_stats::enabled().then(std::time::Instant::now);
        let result = Rc::new(LayoutResult::from_source(dom, &**source).unwrap_or_default());
        if let Some(t) = started {
            flow_stats::record(None, self.sync_key(dom), t.elapsed());
        }
        *self.result.borrow_mut() = Some((key, result.clone()));
        result
    }

    /// The whole document's words, read again when the DOM, styles,
    /// focus/hover or viewport changed (text ranges, carets, selection).
    pub fn text_result(&self, dom: &Dom) -> Rc<TextResult> {
        let Some(source) = self.synced_geometry_source(dom) else { return Rc::default() };
        let key = self.syncs.get();
        if let Some((k, r)) = self.text.borrow().as_ref() {
            if *k == key {
                return r.clone();
            }
        }
        let started = flow_stats::enabled().then(std::time::Instant::now);
        let result = Rc::new(TextResult::from_source(dom, &**source, None).unwrap_or_default());
        if let Some(t) = started {
            flow_stats::record(None, self.sync_key(dom), t.elapsed());
        }
        *self.text.borrow_mut() = Some((key, result.clone()));
        result
    }

    /// The words of the text nodes below `within` (with others), for one
    /// query: the document's when they are read already since the last
    /// change ([`Self::text_result`]), else only those of the inline
    /// formatting contexts in and around `within`
    /// ([`GeometrySource::subtree_words`]).
    fn text_result_within(&self, dom: &Dom, within: NodeId) -> Rc<TextResult> {
        let Some(source) = self.synced_geometry_source(dom) else { return Rc::default() };
        let key = self.syncs.get();
        if let Some((k, r)) = self.text.borrow().as_ref() {
            if *k == key {
                return r.clone();
            }
        }
        match TextResult::from_source(dom, &**source, Some(crate::snapshot::render_key(within))) {
            Some(tr) => Rc::new(tr),
            None => self.text_result(dom),
        }
    }

    /// The `position: sticky` elements' inputs, read again when the DOM,
    /// styles, focus/hover or viewport changed; empty while the engine lays
    /// out no sticky element (one flag check: no read).
    ///
    /// pyro: whether any element is sticky is known from styles alone (the
    /// engine's style traversal keeps the set, `GeometrySource::has_sticky`):
    /// a document without one is restyled, not laid out, for the question.
    /// Every render snapshot asks it (each screenshot and screencast frame),
    /// and a layout of the whole document for it after each DOM change cost
    /// a capture about half a millisecond.
    fn sticky_map(&self, dom: &Dom) -> Rc<FxHashMap<NodeId, ExternalSticky>> {
        let styled_without_sticky = self.external.as_ref().filter(|s| s.active()).is_some_and(|source| {
            // (`None`: no styles to tell by now; the sync below decides.)
            self.style.engine_styled_for_layout(dom).is_some() && !source.has_sticky()
        });
        if styled_without_sticky {
            return Rc::default();
        }
        let Some(source) = self.synced_geometry_source(dom).filter(|s| s.has_sticky()) else { return Rc::default() };
        let key = self.syncs.get();
        if let Some((k, m)) = self.sticky.borrow().as_ref() {
            if *k == key {
                return m.clone();
            }
        }
        let map: FxHashMap<NodeId, ExternalSticky> =
            source.sticky_elements().into_iter().filter_map(|(k, s)| Some((node_of(dom, k)?, s))).collect();
        let map = Rc::new(map);
        *self.sticky.borrow_mut() = Some((key, map.clone()));
        map
    }

    /// One element's box, synced only when something the engine lays out
    /// changed: no whole-document work per query.
    fn layout_box(&self, dom: &Dom, el: NodeId) -> Option<LayoutBox> {
        let source = self.synced_geometry_source(dom)?;
        let key = crate::snapshot::render_key(el);
        let b = source.element_box(key);
        // pyro: no box, or an empty one: perhaps in contents `content-visibility: auto` skips, which
        // a query renders (CSS Contain 2 § 4.1, as Chromium): read again once rendered. Then
        // perhaps in contents `hidden` skips, which a query lays out (still unpainted).
        let nonempty = |b: &Option<crate::geometry::ExternalBox>| b.as_ref().is_some_and(|b| b.width > 0.0 || b.height > 0.0);
        let b = match b {
            b if nonempty(&b) => b,
            b => {
                let b = if source.force_content_visibility(key) { source.element_box(key).or(b) } else { b };
                if !nonempty(&b) && source.force_hidden_contents(key) { source.element_box(key).or(b) } else { b }
            }
        };
        b.map(|b| LayoutBox::from_external(&b, 0))
    }

    /// Asks the layout engine for `el`'s box as a geometry query does, laying out the contents a
    /// `content-visibility` ancestor skips that hold it (a query renders them, unpainted): what
    /// the text of such contents needs before its rect is read.
    pub fn laid_out_box_for_query(&self, dom: &Dom, el: NodeId) -> bool {
        self.layout_box(dom, el).is_some()
    }

    /// Resolve 1% of the nearest size query container ancestor's content box for a
    /// container-relative length unit (`cqw`, `cqh`, `cqi`, `cqb`, `cqmin`, `cqmax`),
    /// falling back to the small viewport size when no matching container exists
    /// (CSS Conditional 5 § 5).
    pub fn container_unit_px(&self, dom: &Dom, el: Option<NodeId>, unit: &str) -> f64 {
        use style::values::specified::ContainerType;
        let vp = self.viewport();
        let (vw, vh) = (vp.width as f64 / 100.0, vp.height as f64 / 100.0);
        let el_horiz = el
            .and_then(|id| self.style.stylo_style(dom, id))
            .is_none_or(|s| s.writing_mode.is_horizontal());

        let find_axis = |axis: &str| -> f64 {
            let mut cur = el.and_then(|id| dom.parent_element(id).ok().flatten());
            while let Some(anc) = cur {
                if let Some(style) = self.style.stylo_style(dom, anc) {
                    let kind = style.get_box().slow_clone_container_type();
                    let both = kind.intersects(ContainerType::SIZE);
                    let inline = kind.intersects(ContainerType::INLINE_SIZE);
                    if both || inline {
                        let horiz = style.writing_mode.is_horizontal();
                        let matches = match axis {
                            "cqw" => both || (inline && horiz),
                            "cqh" => both || (inline && !horiz),
                            "cqi" => both || inline,
                            "cqb" => both,
                            _ => false,
                        };
                        if matches {
                            if let Some(b) = self.layout_box(dom, anc) {
                                let zoom = f64::from(style.effective_zoom.value());
                                let zoom = if zoom > 0.0 { zoom } else { 1.0 };
                                let cw = (b.client_width - b.padding[LEFT] - b.padding[RIGHT]).max(0.0) / zoom;
                                let ch = (b.client_height - b.padding[TOP] - b.padding[BOTTOM]).max(0.0) / zoom;
                                let dim = match axis {
                                    "cqw" => cw,
                                    "cqh" => ch,
                                    "cqi" => if horiz { cw } else { ch },
                                    "cqb" => if horiz { ch } else { cw },
                                    _ => 0.0,
                                };
                                return dim / 100.0;
                            }
                        }
                    }
                }
                cur = dom.parent_element(anc).ok().flatten();
            }
            match axis {
                "cqw" => vw,
                "cqh" => vh,
                "cqi" => if el_horiz { vw } else { vh },
                "cqb" => if el_horiz { vh } else { vw },
                _ => 0.0,
            }
        };

        match unit {
            "cqw" | "cqh" | "cqi" | "cqb" => find_axis(unit),
            "cqmin" => find_axis("cqi").min(find_axis("cqb")),
            "cqmax" => find_axis("cqi").max(find_axis("cqb")),
            _ => 0.0,
        }
    }

    /// Changes when DOM/style/viewport/focus/hover or a scroll offset changes.
    pub fn observation_stamp(&self, dom: &Dom) -> ((u64, u64, u32, u32), u64) {
        (self.style.observation_stamp(dom), self.scroll_generation)
    }

    pub fn style(&self) -> &StyleEngine {
        &self.style
    }

    pub fn style_mut(&mut self) -> &mut StyleEngine {
        &mut self.style
    }

    pub fn document(&self) -> NodeId {
        self.style.document()
    }

    /// The layout viewport: what layout, media queries, viewport units and
    /// the root's `clientWidth`/`clientHeight` see. The emulated viewport,
    /// unless it is `mobile` ([`Layout::set_viewport_meta`]).
    pub fn viewport(&self) -> &Viewport {
        self.style.viewport()
    }

    /// The used color scheme of an embedding `<iframe>` element (`color-scheme`), if explicit
    /// (`light` or `dark` alone; `normal` falls back to `<meta name=color-scheme>` if one
    /// specifies a single scheme, else returns `None` so the child keeps its inherited preferred
    /// scheme).
    pub fn frame_color_scheme(&self, dom: &Dom, el: NodeId) -> Option<crate::media::ColorScheme> {
        use style::values::specified::color::ColorSchemeFlags;
        let s = self.style.stylo_style(dom, el)?;
        let bits = s.get_inherited_ui().color_scheme.bits;
        let (dark, light) = (bits.contains(ColorSchemeFlags::DARK), bits.contains(ColorSchemeFlags::LIGHT));
        if dark != light {
            Some(if dark { crate::media::ColorScheme::Dark } else { crate::media::ColorScheme::Light })
        } else if !dark && !light {
            let meta = dom.page_color_scheme(self.document());
            let (mdark, mlight) = (meta.contains(ColorSchemeFlags::DARK), meta.contains(ColorSchemeFlags::LIGHT));
            (mdark != mlight).then_some(if mdark {
                crate::media::ColorScheme::Dark
            } else {
                crate::media::ColorScheme::Light
            })
        } else {
            None
        }
    }

    /// The viewport as emulated (`screen`, `outerWidth`/`outerHeight`).
    pub fn device_viewport(&self) -> &Viewport {
        &self.device
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.device = viewport;
        self.apply_viewport();
    }

    /// The viewport `<meta>` the document processed last: under mobile
    /// emulation it decides the layout viewport and the page scale.
    pub fn set_viewport_meta(&mut self, meta: Option<MetaViewport>) {
        if self.meta != meta {
            self.meta = meta;
            self.apply_viewport();
        }
    }

    fn apply_viewport(&mut self) {
        if !self.device.viewport_meta.unwrap_or(self.device.mobile) {
            self.mobile = None;
            self.style.set_viewport(self.device.clone());
            return;
        }
        let mobile = MobileViewport::new(self.meta.as_ref(), self.device.width, self.device.height);
        let mut layout = self.device.clone();
        layout.screen_width.get_or_insert(self.device.width);
        layout.screen_height.get_or_insert(self.device.height);
        (layout.width, layout.height) = mobile.layout_size();
        if self.mobile.is_none() || (layout.width, layout.height) != (self.viewport().width, self.viewport().height) {
            // Laid out again at another width: until then, as wide as the layout viewport.
            self.contents_width.set(None);
        }
        self.mobile = Some(mobile);
        self.style.set_viewport(layout);
    }

    /// The viewport metrics `resize` events report on.
    pub fn viewport_metrics(&self) -> ViewportMetrics {
        let v = self.viewport();
        ViewportMetrics { layout: (v.width, v.height), window: self.window_size(), visual: self.visual_viewport() }
    }

    /// Whether the geometry source laid the document out at least once
    /// (Blink's `DidFirstLayout`).
    pub fn has_laid_out(&self) -> bool {
        self.syncs.get() > 0
    }

    /// Under mobile emulation, the frame, visual viewport and page scale of
    /// the document as last laid out (`None` without mobile emulation).
    pub fn mobile_metrics(&self) -> Option<MobileMetrics> {
        let mobile = self.mobile.as_ref()?;
        let layout_width = self.viewport().width as f32;
        Some(mobile.metrics(self.contents_width.get().map_or(layout_width, |w| w.max(layout_width))))
    }

    /// `window.innerWidth`/`innerHeight` and the viewport scrolling, hit
    /// testing and the implicit intersection root use: the layout viewport,
    /// or under mobile emulation the frame (the device at the minimum page
    /// scale, wider than the layout viewport when the document is).
    pub fn window_size(&self) -> (u32, u32) {
        match self.mobile_metrics() {
            Some(m) => m.frame,
            None => (self.viewport().width, self.viewport().height),
        }
    }

    /// `window.visualViewport`: width and height (CSS px) and scale. The
    /// layout viewport at scale 1, or under mobile emulation the device at
    /// the page scale.
    pub fn visual_viewport(&self) -> (f64, f64, f64) {
        match self.mobile_metrics() {
            Some(m) => (m.visual.0, m.visual.1, m.scale),
            None => {
                // Chrome: the layout viewport less its classic scrollbars (`documentElement.clientWidth`
                // and `clientHeight`; `innerWidth` includes them), as of the last sync.
                let (horizontal, vertical) = self.viewport_gutter_totals();
                ((self.viewport().width as f64 - horizontal).max(0.0), (self.viewport().height as f64 - vertical).max(0.0), 1.0)
            }
        }
    }

    /// The space the viewport's classic scrollbars take as of the last sync: left plus right and
    /// top plus bottom gutters (CSS px); zero without them.
    pub fn viewport_gutter_totals(&self) -> (f64, f64) {
        match self.external.as_ref().filter(|s| s.active()).and_then(|s| s.viewport_gutters()) {
            Some([left, top, right, bottom]) => (left + right, top + bottom),
            None => (0.0, 0.0),
        }
    }

    /// `window.innerWidth` (Window.zig:766-768).
    pub fn inner_width(&self) -> u32 {
        self.window_size().0
    }

    /// `window.innerHeight` (Window.zig:772-774).
    pub fn inner_height(&self) -> u32 {
        self.window_size().1
    }

    /// `window.devicePixelRatio` (Window.zig:776-778).
    pub fn device_pixel_ratio(&self) -> f64 {
        self.viewport().device_scale_factor
    }

    fn owned(&self, dom: &Dom, el: NodeId) -> Option<u32> {
        let idx = dom.check(el).ok()?;
        let n = dom.n(idx);
        (n.is_element() && n.owner_doc == self.document().idx).then_some(idx)
    }

    fn html_local<'a>(&self, dom: &'a Dom, idx: u32) -> Option<&'a str> {
        dom.n(idx).element().filter(|e| e.name.ns == ns!(html)).map(|e| &*e.name.local)
    }

    // ----- visibility --------------------------------------------------------

    /// `Element.isVisible` (Element.zig:1570-1573): not in a display:none
    /// subtree.
    pub fn is_visible(&self, dom: &Dom, el: NodeId) -> bool {
        !self.style.is_hidden(dom, el, CheckVisibilityOptions::default())
    }

    /// `Element.checkVisibility(opts)` (Element.zig:1582-1589).
    pub fn check_visibility(&self, dom: &Dom, el: NodeId, opts: CheckVisibilityOptions) -> bool {
        !self.style.is_hidden(dom, el, opts)
    }

    /// Whether `el` has computed `display: contents`.
    pub fn is_display_contents(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).display_contents
    }

    /// `Element.checkVisibility()` as script asks it (CSSOM View, CSS Contain 2 § 4.1):
    /// [`Self::check_visibility`] and: an element with no box (`display: contents`) is not
    /// visible; nor is one in the skipped contents of a `content-visibility: hidden` ancestor (the
    /// element itself is: its contents are what is skipped); and with `content_visibility_auto`
    /// (the `contentVisibilityAuto` option) nor one in contents a `content-visibility: auto`
    /// ancestor skips.
    pub fn check_visibility_script(
        &self,
        dom: &Dom,
        el: NodeId,
        opts: CheckVisibilityOptions,
        content_visibility_auto: bool,
    ) -> bool {
        // An element outside the flat tree (an unslotted light-DOM child of a shadow host, or a
        // descendant of one) or inside a closed `<details>` element's hidden content generates no
        // visible box and is never visible.
        {
            let mut cur = Some(el);
            while let Some(node) = cur {
                if is_unslotted_light_child(dom, node)
                    || dom
                        .parent_element(node)
                        .ok()
                        .flatten()
                        .is_some_and(|p| crate::style::is_closed_details_hidden_child(dom, p, node))
                {
                    return false;
                }
                cur = flat_parent_element(dom, node);
            }
        }
        // Fast path when there are no author stylesheets: if `el` and all of its
        // flat-tree ancestors are plain visible HTML elements (no `style`,
        // `hidden`, `popover`, `<slot>`, hidden-by-default tag, or closed
        // `<details>`), `el` is guaranteed visible without booting Blitz/Stylo.
        if self.style.has_no_author_sheets(dom)
            && !content_visibility_auto
            && self.owned(dom, el).is_some()
            && dom.is_connected(el).unwrap_or(false)
        {
            let mut cur = Some(el);
            let mut is_self = true;
            let mut fast_visible = true;
            while let Some(node) = cur {
                let Ok(e) = dom.element(node) else {
                    fast_visible = false;
                    break;
                };
                if !e.is_html()
                    || e.attr("style").is_some()
                    || e.attr("hidden").is_some()
                    || e.attr("popover").is_some()
                {
                    fast_visible = false;
                    break;
                }
                let local = &*e.name.local;
                if matches!(
                    local,
                    "head" | "style" | "script" | "noscript" | "template" | "title" | "meta" | "link" | "base"
                        | "param" | "source" | "track" | "area" | "slot" | "dialog"
                        | "option" | "optgroup"
                ) || (local == "datalist" && !dom.is_popover_showing(node))
                    || (local == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")))
                    || (!is_self && local == "details" && e.attr("open").is_none())
                {
                    fast_visible = false;
                    break;
                }
                is_self = false;
                cur = flat_parent_element(dom, node);
            }
            if fast_visible {
                return true;
            }
        }
        if !self.check_visibility(dom, el, opts) || self.computed(dom, el).display_contents {
            return false;
        }
        if self.in_hidden_contents(dom, el) {
            return false;
        }
        if content_visibility_auto {
            let skipped: rustc_hash::FxHashSet<NodeId> =
                self.content_visibility_auto_states(dom).into_iter().filter(|&(_, skipped)| skipped).map(|(id, _)| id).collect();
            let mut cur = flat_parent_element(dom, el);
            while !skipped.is_empty() {
                let Some(node) = cur else { break };
                if skipped.contains(&node) {
                    return false;
                }
                cur = flat_parent_element(dom, node);
            }
        }
        true
    }

    /// pyro: whether `el` is in contents a `content-visibility: hidden` ancestor skips (display
    /// locked: the engine displays them, but no one sees them). Speculation rules' document
    /// rules take no link of such contents.
    pub fn in_display_locked_contents(&self, dom: &Dom, el: NodeId) -> bool {
        self.in_hidden_contents(dom, el)
    }

    // ----- boxes -------------------------------------------------------------

    /// Element.zig:1639-1649: the document's `<html>`, or a `<body>` under it.
    pub fn is_root_container(&self, dom: &Dom, el: NodeId) -> bool {
        dom.check(el).is_ok_and(|i| self.is_root_idx(dom, i))
    }

    fn is_root_idx(&self, dom: &Dom, idx: u32) -> bool {
        let parent = dom.n(idx).parent;
        if parent == NIL {
            return false;
        }
        match self.html_local(dom, idx) {
            Some("html") => matches!(dom.n(parent).kind, NodeKind::Document(_)),
            // pyro: not a body with layout or paint containment (nor under a root with it), whose
            // overflow does not go to the viewport (CSS Contain 2 § 3.2, § 3.4): it scrolls as an
            // element does (WPT css-contain `contain-body-overflow-002`).
            Some("body") => {
                self.html_local(dom, parent) == Some("html")
                    && self.is_root_idx(dom, parent)
                    && !self.contains_layout_or_paint(dom, idx)
                    && !self.contains_layout_or_paint(dom, parent)
            }
            _ => false,
        }
    }

    /// Whether the element at `idx` has layout or paint containment (`contain: layout`, `paint`,
    /// `content` or `strict`).
    fn contains_layout_or_paint(&self, dom: &Dom, idx: u32) -> bool {
        let contain = self.style.computed_value(dom, dom.id_of(idx), "contain").unwrap_or_default();
        contain.split_whitespace().any(|w| matches!(w, "layout" | "paint" | "content" | "strict"))
    }

        /// `Document.isQuirksMode` (Document.zig:160-171): an HTML document
    /// without a doctype child.
    fn is_quirks(&self, dom: &Dom) -> bool {
        let Ok(d) = dom.check(self.document()) else { return false };
        match &dom.n(d).kind {
            NodeKind::Document(dd) if dd.kind == DocumentKind::Html => {
                !dom.child_idx_iter(d).any(|c| matches!(dom.n(c).kind, NodeKind::Doctype(_)))
            }
            _ => false,
        }
    }

    /// `clientWidth` / `clientHeight` (Element.zig:1655-1668).
    pub fn client_width(&self, dom: &Dom, el: NodeId) -> f64 {
        self.client_axis(dom, el, Axis::Width)
    }

    pub fn client_height(&self, dom: &Dom, el: NodeId) -> f64 {
        self.client_axis(dom, el, Axis::Height)
    }

    /// `el`'s padding widths in layout px, as laid out ([`crate::geometry::TOP`], `RIGHT`, `BOTTOM`,
    /// `LEFT`): percentages are already resolved against the containing block and `zoom` applied.
    /// ResizeObserver takes its content box from the padding box with them; zeros without a box.
    pub fn padding_widths(&self, dom: &Dom, el: NodeId) -> [f64; 4] {
        self.layout_box(dom, el).map_or([0.0; 4], |b| b.padding)
    }

    /// `el`'s border widths in layout px (`[TOP, RIGHT, BOTTOM, LEFT]`).
    pub fn border_widths(&self, dom: &Dom, el: NodeId) -> [f64; 4] {
        self.layout_box(dom, el).map_or([0.0; 4], |b| b.border)
    }

    /// `el`'s untransformed content-box origin in layout px, for pixel-snapped
    /// `ResizeObserverEntry.devicePixelContentBoxSize`.
    pub fn content_box_origin(&self, dom: &Dom, el: NodeId) -> (f64, f64) {
        let Some(b) = self.layout_box(dom, el) else { return (0.0, 0.0) };
        let (ox, oy) = match b.layout_origin {
            Some([x, y]) => (x, y),
            None => (b.rect.x, b.rect.y),
        };
        (ox + b.border[LEFT] + b.padding[LEFT], oy + b.border[TOP] + b.padding[TOP])
    }

    fn client_axis(&self, dom: &Dom, el: NodeId, axis: Axis) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        if let Some(v) = self.viewport_axis(dom, el, axis) {
            return v;
        }
        // CSSOM View "clientWidth": the associated box of a table is its wrapper box, which has no
        // border: the client area is the whole border box (`clientLeft`/`clientTop` stay the table's
        // border), as Chrome answers (WPT table-with-border-client-width-height).
        if self.style.stylo_style(dom, el).is_some_and(|style| {
            style.slow_clone_display().inside() == style::values::specified::box_::DisplayInside::Table
        }) && !dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "button")
            && self.layout_box(dom, el).is_some()
        {
            let (width, height) = self.untransformed_size(dom, el);
            return if axis == Axis::Width { width } else { height };
        }
        let b = match self.layout_box(dom, el) {
            Some(b) => b,
            None => return 0.0,
        };
        let mut size = match axis {
            Axis::Width => b.client_width,
            Axis::Height => b.client_height,
        };
        // CSSOM View / csswg-drafts#13502: a text `<input>` clips its text at the content box in
        // the inline axis, so `clientWidth` (horizontal) / `clientHeight` (vertical) excludes
        // inline padding (whereas `<textarea>` keeps its padding box).
        if let Some(vertical) = self.text_input_vertical(dom, el) {
            let zoom = if self.is_root_container(dom, el) { 1.0 } else { self.effective_zoom(dom, el) };
            let inline_axis = (axis == Axis::Height) == vertical;
            if inline_axis {
                let pad = if vertical {
                    (b.padding[TOP] + b.padding[BOTTOM]) / zoom
                } else {
                    (b.padding[LEFT] + b.padding[RIGHT]) / zoom
                };
                size = (size - round_layout_unit(pad)).max(0.0);
            }
        }
        size
    }

    fn is_text_entry_input(&self, dom: &Dom, el: NodeId) -> bool {
        let Ok(idx) = dom.check(el) else { return false };
        if self.html_local(dom, idx) != Some("input") {
            return false;
        }
        let ty = dom.get_attribute(el, "type").ok().flatten().unwrap_or_default();
        !matches!(
            ty.to_ascii_lowercase().as_str(),
            "hidden"
                | "checkbox"
                | "radio"
                | "range"
                | "button"
                | "submit"
                | "reset"
                | "image"
                | "color"
                | "file"
                | "date"
                | "datetime-local"
                | "month"
                | "week"
                | "time"
                | "number"
        )
    }

    pub fn is_text_input(&self, dom: &Dom, el: NodeId) -> bool {
        self.text_input_vertical(dom, el).is_some()
    }

    fn text_input_vertical(&self, dom: &Dom, el: NodeId) -> Option<bool> {
        let idx = dom.check(el).ok()?;
        if self.html_local(dom, idx) != Some("input") {
            return None;
        }
        let ty = dom.get_attribute(el, "type").ok().flatten().unwrap_or_default();
        let non_text = matches!(
            ty.to_ascii_lowercase().as_str(),
            "hidden" | "checkbox" | "radio" | "range" | "button" | "submit" | "reset" | "image" | "color" | "file"
        );
        if non_text {
            return None;
        }
        let vertical = self
            .style
            .stylo_style(dom, el)
            .is_some_and(|s| s.writing_mode.is_vertical());
        Some(vertical)
    }

    /// The content box size of `el` (an iframe's: its child document's
    /// viewport); `None` when it has no box.
    pub fn content_size(&self, dom: &Dom, el: NodeId) -> Option<(f64, f64)> {
        let b = self.layout_box(dom, el)?;
        let edges = |a: usize, b2: usize| b.border[a] + b.border[b2] + b.padding[a] + b.padding[b2];
        // The visual bounding rect includes CSS transforms. A child browsing
        // context keeps its layout viewport regardless of its owner's scale
        // or rotation; use the untransformed border-box dimensions.
        let (width, height) = self.box_quads(dom, el).map_or((b.rect.width, b.rect.height), |q| (q.width, q.height));
        Some(((width - edges(LEFT, RIGHT)).max(0.0), (height - edges(TOP, BOTTOM)).max(0.0)))
    }

    /// The content box's offset inside `el`'s border box (left and top
    /// border plus padding): where an iframe's child viewport starts.
    pub fn content_offset(&self, dom: &Dom, el: NodeId) -> Option<(f64, f64)> {
        let b = self.layout_box(dom, el)?;
        Some((b.border[LEFT] + b.padding[LEFT], b.border[TOP] + b.padding[TOP]))
    }

    /// Element.zig:1677-1692: the root scroller (html in standards mode, body
    /// in quirks mode) reports the viewport for clientWidth/Height.
    fn viewport_axis(&self, dom: &Dom, el: NodeId, axis: Axis) -> Option<f64> {
        let idx = dom.check(el).ok()?;
        if !self.is_root_idx(dom, idx) {
            return None;
        }
        if (self.html_local(dom, idx) == Some("body")) != self.is_quirks(dom) {
            return None;
        }
        // CSSOM View clientWidth/scrollWidth...: a quirks-mode `<body>` that is potentially
        // scrollable is an ordinary scroll container, with its own client and scrolling areas.
        if self.html_local(dom, idx) == Some("body") && self.body_potentially_scrollable(dom, el) {
            return None;
        }
        let viewport = self.viewport();
        let (width, height) = self.without_scrollbars(dom, (viewport.width, viewport.height));
        Some(match axis {
            Axis::Width => width,
            Axis::Height => height,
        })
    }

    fn without_scrollbars(&self, dom: &Dom, (width, height): (u32, u32)) -> (f64, f64) {
        let (bar_width, bar_height) = self.synced_geometry_source(dom).map_or((0.0, 0.0), |s| s.viewport_scrollbar_sizes());
        ((width as f64 - bar_width).max(0.0), (height as f64 - bar_height).max(0.0))
    }

    /// CSSOM View "potentially scrollable" for the `<body>` that is `el` (quirks mode's scrolling
    /// element when it is not): it has a box, and both it and its parent element have an
    /// `overflow-x` or `overflow-y` that is neither `visible` nor `clip` (so that its overflow is not the
    /// viewport's).
    pub fn body_potentially_scrollable(&self, dom: &Dom, el: NodeId) -> bool {
        let Ok(idx) = dom.check(el) else { return false };
        let parent = dom.n(idx).parent;
        if parent == NIL || self.html_local(dom, idx) != Some("body") {
            return false;
        }
        let scrolls = |idx: u32| self.style.computed(dom, dom.id_of(idx)).is_some_and(|c| c.scroll_container);
        let clips = |idx: u32| {
            self.style
                .computed(dom, dom.id_of(idx))
                .is_some_and(|c| c.overflow_x_clips || c.overflow_y_clips)
        };
        scrolls(idx) && clips(parent) && self.layout_box(dom, el).is_some()
    }

    /// What `el`'s scroll offsets and `scroll*()` methods are (CSSOM View "Element.scrollTop",
    /// "scroll()"): the viewport's for the root element in standards mode and for the `<body>` in
    /// quirks mode unless it is potentially scrollable; nothing for the root element in quirks mode
    /// (it reads zero and a scroll of it ends) and for a `<body>` whose overflow went to the
    /// viewport (standards mode, the root's overflow `visible`: no scrolling box). `quirks` is the
    /// document's quirks mode.
    pub fn scroll_role(&self, dom: &Dom, el: NodeId, quirks: bool) -> ScrollRole {
        let Ok(idx) = dom.check(el) else { return ScrollRole::Element };
        if !self.is_root_idx(dom, idx) {
            return ScrollRole::Element;
        }
        if self.html_local(dom, idx) == Some("html") {
            return if quirks { ScrollRole::Nothing } else { ScrollRole::Viewport };
        }
        if quirks {
            return if self.body_potentially_scrollable(dom, el) { ScrollRole::Element } else { ScrollRole::Viewport };
        }
        let root = dom.id_of(dom.n(idx).parent);
        let propagated = !self.style.overflow_clip_axes(dom, root).x && !self.style.overflow_clip_axes(dom, root).y;
        if propagated { ScrollRole::Nothing } else { ScrollRole::Element }
    }

    /// Element.zig:1671-1675.
    fn root_scroll_size(&self, dom: &Dom, el: NodeId, axis: Axis) -> Option<f64> {
        self.viewport_axis(dom, el, axis)?;
        let (w, h) = self.document_scroll_size(dom);
        Some(if axis == Axis::Width { w } else { h })
    }

    /// `scrollHeight` (Element.zig:1811-1824).
    pub fn scroll_height(&self, dom: &Dom, el: NodeId) -> f64 {
        self.scroll_axis_size(dom, el, Axis::Height)
    }

    /// `scrollWidth` (Element.zig:1826-1840).
    pub fn scroll_width(&self, dom: &Dom, el: NodeId) -> f64 {
        self.scroll_axis_size(dom, el, Axis::Width)
    }

    fn scroll_axis_size(&self, dom: &Dom, el: NodeId, axis: Axis) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        if let Some(size) = self.root_scroll_size(dom, el, axis) {
            return size;
        }
        // pyro: the scrolling area of an element that skips its contents (`content-visibility:
        // hidden`) is that of its contents, laid out for the query (as Chrome's forced layout of a
        // locked subtree; WPT css-contain `content-visibility-090`).
        if self.style.computed(dom, el).is_some_and(|c| c.skips_contents) {
            if let Some(source) = self.synced_geometry_source(dom) {
                source.force_own_hidden_contents(crate::snapshot::render_key(el));
            }
        }
        let text_input_vertical = self.text_input_vertical(dom, el);
        let opposite_bidi_plaintext =
            text_input_vertical.is_some() && self.is_opposite_bidi_plaintext(dom, el);
        let text = if opposite_bidi_plaintext { None } else { self.text_control_scroll_size(dom, el, axis) };
        self.layout_box(dom, el).map_or(0.0, |b| {
            if let Some(vertical) = text_input_vertical {
                let is_inline = (axis == Axis::Width) != vertical;
                if is_inline {
                    let (scroll, client, pad) = match axis {
                        Axis::Width => (b.scroll_width, b.client_width, b.padding[LEFT] + b.padding[RIGHT]),
                        Axis::Height => (b.scroll_height, b.client_height, b.padding[TOP] + b.padding[BOTTOM]),
                    };
                    let content_client = (client - pad).max(0.0);
                    if opposite_bidi_plaintext {
                        return content_client;
                    }
                    let content_scroll = (scroll - pad).max(0.0);
                    return content_scroll.max(content_client).max(text.unwrap_or(0.0));
                }
            }
            let floor = if self.style.stylo_style(dom, el).is_some_and(|style| {
                style.slow_clone_display().inside() == style::values::specified::box_::DisplayInside::Table
            }) {
                self.client_axis(dom, el, axis)
            } else {
                match axis {
                    Axis::Width => b.client_width,
                    Axis::Height => b.client_height,
                }
            };
            match axis {
                Axis::Width => b.scroll_width.max(floor).max(text.unwrap_or(0.0)),
                Axis::Height => b.scroll_height.max(floor).max(text.unwrap_or(0.0)),
            }
        })
    }

    fn is_opposite_bidi_plaintext(&self, dom: &Dom, el: NodeId) -> bool {
        let Ok(value) = dom.value(el) else { return false };
        if value.is_empty() {
            return false;
        }
        let Some(style) = self.style.stylo_style(dom, el) else { return false };
        if style.get_text().unicode_bidi != style::computed_values::unicode_bidi::T::Plaintext {
            return false;
        }
        crate::direction::text_direction(&value)
            .is_some_and(|dir| (dir == crate::direction::Direction::Ltr) != style.writing_mode.is_bidi_ltr())
    }

    /// The scrollable inline size of a single-line text `<input>`: its value's
    /// inline extent (excluding inline padding, per CSSWG #13502). The value sits
    /// in an inner editor that scrolls along its inline axis whatever the input's
    /// `overflow` is, and the input's `scrollLeft`/`scrollTop` is that editor's
    /// (as in Chrome). `None` for other elements, the block axis, or an empty value.
    fn text_control_scroll_size(&self, dom: &Dom, el: NodeId, axis: Axis) -> Option<f64> {
        let vertical = self.text_input_vertical(dom, el)?;
        if (axis == Axis::Width) == vertical {
            return None;
        }
        let value = dom.value(el).ok().filter(|v| !v.is_empty())?;
        let stylo_style = self.style.stylo_style(dom, el);
        let size = self.style.computed_font_size(dom, Some(el));
        // A fractional weight (`350.5`) reads as the default, as its
        // serialization did not parse as an integer.
        let weight = stylo_style
            .map(|s| s.get_font().font_weight.value())
            .filter(|w| w.fract() == 0.0)
            .map_or(400, |w| w as u16);
        Some(crate::text_metrics::text_width(&value, size, weight))
    }

    /// The client rects of the UTF-16 range `[start, end)` of a text control's value (an
    /// `OpaqueRange`'s geometry): one per line the range covers (the value's lines split at
    /// `\n`; soft wraps are not modelled), laid out from the control's content box with the
    /// engine's text metrics; a collapsed range gives its one caret rect (zero width). Empty
    /// when the control is not rendered (`display: none`, disconnected).
    pub fn value_range_rects(&self, dom: &Dom, el: NodeId, start: u32, end: u32) -> Vec<Rect> {
        if !dom.is_connected(el).unwrap_or(false) {
            return Vec::new();
        }
        let Some(rect) = self.client_rect(dom, el) else { return Vec::new() };
        let Ok(value) = dom.value(el) else { return Vec::new() };
        let Some(e) = dom.element(el).ok().filter(|e| e.is_html()) else { return Vec::new() };
        let textarea = &*e.name.local == "textarea";
        let (ox, oy) = self.content_offset(dom, el).unwrap_or((0.0, 0.0));
        let size = self.style.computed_font_size(dom, Some(el));
        let weight = self
            .style
            .stylo_style(dom, el)
            .map(|s| s.get_font().font_weight.value())
            .filter(|w| w.fract() == 0.0)
            .map_or(400, |w| w as u16);
        // A textarea's rows are its line-height (`normal` is about 1.2 em); an input's one row
        // is its content box.
        let line_height = if textarea {
            self.computed_style_value(dom, el, "line-height").strip_suffix("px").and_then(|v| v.parse::<f64>().ok()).filter(|h| *h > 0.0).unwrap_or(size * 1.2)
        } else {
            self.content_size(dom, el).map(|(_, h)| h).filter(|h| *h > 0.0).unwrap_or(size * 1.2)
        };
        let ahem = self
            .computed_style_value(dom, el, "font-family")
            .split(',')
            .next()
            .is_some_and(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').eq_ignore_ascii_case("ahem"));
        let measure = |s: &str| {
            if ahem {
                s.chars().map(|c| if matches!(c, '\n' | '\r') { 0.0 } else { size }).sum()
            } else {
                crate::text_metrics::text_width(s, size, weight)
            }
        };
        // The width of the first `units` UTF-16 code units of `line`.
        let width_to = |line: &str, units: u32| {
            let mut seen = 0u32;
            let mut at = line.len();
            for (i, c) in line.char_indices() {
                if seen >= units {
                    at = i;
                    break;
                }
                seen += c.len_utf16() as u32;
            }
            measure(&line[..at])
        };
        let wraps = textarea
            && !matches!(self.computed_style_value(dom, el, "white-space").as_str(), "pre" | "nowrap");
        let avail_w = if wraps { self.content_size(dom, el).map(|(w, _)| w).filter(|w| *w > 0.0) } else { None };
        let mut rects = Vec::new();
        let mut base = 0u32;
        let mut row = 0usize;
        for line in value.split('\n') {
            let mut rest = line;
            loop {
                let seg = if let Some(max_w) = avail_w.filter(|&w| measure(rest) > w) {
                    let mut last_space = None;
                    let mut last_fit = None;
                    for (i, c) in rest.char_indices() {
                        let end_i = i + c.len_utf8();
                        if measure(&rest[..end_i]) > max_w {
                            break;
                        }
                        last_fit = Some(end_i);
                        if c == ' ' {
                            last_space = Some(end_i);
                        }
                    }
                    let split = last_space.or(last_fit).unwrap_or_else(|| {
                        rest.chars().next().map_or(0, |c| c.len_utf8())
                    });
                    &rest[..split]
                } else {
                    rest
                };
                let len: u32 = seg.chars().map(|c| c.len_utf16() as u32).sum();
                let (lo, hi) = (start.max(base), end.min(base + len));
                let covers = if start == end { base <= start && start <= base + len } else { lo < hi };
                if covers {
                    let (x0, x1) = (width_to(seg, lo - base), width_to(seg, hi.max(lo) - base));
                    rects.push(Rect { x: rect.x + ox + x0, y: rect.y + oy + row as f64 * line_height, width: x1 - x0, height: line_height });
                    if !textarea || (start == end && (start < base + len || seg.len() == rest.len())) {
                        return rects;
                    }
                }
                base += len;
                row += 1;
                rest = &rest[seg.len()..];
                if rest.is_empty() {
                    break;
                }
            }
            base += 1;
        }
        rects
    }

    /// Scrolls `el` (`<input>` or `<textarea>`) so the caret at UTF-16 offset `caret` is visible.
    /// Returns `true` if the scroll offset changed.
    pub fn scroll_control_caret_into_view(&mut self, dom: &Dom, el: NodeId, caret: u32) -> bool {
        let Some(el_rect) = self.client_rect(dom, el) else { return false };
        let (ox, oy) = self.content_offset(dom, el).unwrap_or((0.0, 0.0));
        let Some((cw, ch)) = self.content_size(dom, el) else { return false };
        let rects = self.value_range_rects(dom, el, caret, caret);
        let Some(caret_rect) = rects.first() else { return false };
        let mut cx = caret_rect.x - (el_rect.x + ox);
        let cy = caret_rect.y - (el_rect.y + oy);
        let is_textarea = dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "textarea");
        if is_textarea && self.scroll_extent(dom, el, Axis::Width).is_some_and(|e| e > 0.0) {
            if let Ok(value) = dom.value(el) {
                let mut pos = 0u32;
                for line in value.split('\n') {
                    let line_u16: u32 = line.chars().map(|c| c.len_utf16() as u32).sum();
                    if caret <= pos + line_u16 {
                        let target = caret - pos;
                        let mut seen = 0u32;
                        let mut at = line.len();
                        for (i, c) in line.char_indices() {
                            if seen >= target {
                                at = i;
                                break;
                            }
                            seen += c.len_utf16() as u32;
                        }
                        let size = self.style.computed_font_size(dom, Some(el));
                        let weight = self
                            .style
                            .stylo_style(dom, el)
                            .map(|s| s.get_font().font_weight.value())
                            .filter(|w| w.fract() == 0.0)
                            .map_or(400, |w| w as u16);
                        cx = crate::text_metrics::text_width(&line[..at], size, weight);
                        break;
                    }
                    pos += line_u16 + 1;
                }
            }
        }
        let (sl, st) = self.scroll_position(Some(el));
        let mut left = None;
        let mut top = None;
        if !is_textarea && self.text_input_vertical(dom, el) == Some(true) {
            let inline_len = ch;
            if self.scroll_reversed(dom, el, Axis::Height) {
                let cur = -st as f64;
                if cx < cur {
                    top = Some(-(cx.floor() as i32));
                } else if cx > cur + inline_len {
                    top = Some(-((cx - inline_len).ceil() as i32));
                }
            } else if cx < st as f64 {
                top = Some(cx.floor() as i32);
            } else if cx > st as f64 + inline_len {
                top = Some((cx - inline_len).ceil() as i32);
            }
        } else {
            if !is_textarea && self.scroll_reversed(dom, el, Axis::Width) {
                let cur = -sl as f64;
                if cx < cur {
                    left = Some(-(cx.floor() as i32));
                } else if cx > cur + cw {
                    left = Some(-((cx - cw).ceil() as i32));
                }
            } else if cx < sl as f64 {
                left = Some(cx.floor() as i32);
            } else if cx > sl as f64 + cw {
                left = Some((cx - cw).ceil() as i32);
            }
            if cy < st as f64 {
                top = Some(cy.floor() as i32);
            } else if cy + caret_rect.height > st as f64 + ch {
                top = Some((cy + caret_rect.height - ch).ceil() as i32);
            }
        }
        if left.is_none() && top.is_none() {
            return false;
        }
        self.element_scroll_to(dom, el, left, top)
    }

    /// `scrollExtent` (Element.zig:1845-1858): how far `el` scrolls on
    /// `axis`; `None` for the root containers (the window scrolls).
    /// Whether `el` is a scroll container on `axis` (clips overflow without `overflow: clip`, or is a
    /// text control / `<textarea>`).
    pub fn axis_scrolls(&self, dom: &Dom, el: NodeId, axis: Axis) -> bool {
        let clips = self.style.overflow_clip_axes(dom, el);
        let text_control = self.text_control_scroll_size(dom, el, axis).is_some();
        let textarea = dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "textarea");
        if !(if axis == Axis::Width { clips.x } else { clips.y }) && !text_control && !textarea {
            return false;
        }
        let clip_only = self.style.stylo_style(dom, el).is_some_and(|s| {
            use style::values::computed::Overflow;
            let b = s.get_box();
            (if axis == Axis::Width { b.overflow_x } else { b.overflow_y }) == Overflow::Clip
        });
        !(clip_only && !text_control && !textarea)
    }

    fn scroll_extent(&self, dom: &Dom, el: NodeId, axis: Axis) -> Option<f64> {
        if self.is_root_container(dom, el) && !self.body_potentially_scrollable(dom, el) {
            return None;
        }
        // Only scroll containers scroll; others stay at 0 (as in Chrome).
        if !self.axis_scrolls(dom, el, axis) {
            return Some(0.0);
        }
        // Chromium's maximum offset is its pixel-snapped scroll size less its
        // pixel-snapped client size (`PaintLayerScrollableArea::MaximumScrollOffset`),
        // the sizes script reads: content ending a layout unit short of a
        // pixel still scrolls to that pixel.
        let (scroll, client) = match axis {
            Axis::Width => (Metric::ScrollWidth, Metric::ClientWidth),
            Axis::Height => (Metric::ScrollHeight, Metric::ClientHeight),
        };
        Some((self.metric(dom, el, scroll) - self.metric(dom, el, client)).max(0.0))
    }

    /// Delta (`transitioned - base`, in CSS px) when `el` has a running CSS transition on
    /// `left`/`top`/`width`/`height` (the layout engine samples no transitions, so offset metrics
    /// adjust by the live transition delta).
    fn transition_metric_delta(&self, dom: &Dom, el: NodeId, prop: &str, slot: usize) -> f64 {
        let Some(crate::animation::TransitionValue::Style(sample)) = self.style.transition_value(el, prop) else {
            return 0.0;
        };
        let Some(base) = self.style.rendered_try_style(el).or_else(|| self.style.stylo_style(dom, el)) else {
            return 0.0;
        };
        let px_of = |s: &style::properties::ComputedValues| -> Option<f32> {
            use style::values::computed::{length::Size, position::Inset};
            let pos = s.get_position();
            match slot {
                0 => match &pos.left { Inset::LengthPercentage(lp) => lp.to_length().map(|l| l.px()), _ => None },
                2 => match &pos.top { Inset::LengthPercentage(lp) => lp.to_length().map(|l| l.px()), _ => None },
                4 => match &pos.width { Size::LengthPercentage(lp) => lp.0.to_length().map(|l| l.px()), _ => None },
                5 => match &pos.height { Size::LengthPercentage(lp) => lp.0.to_length().map(|l| l.px()), _ => None },
                _ => None,
            }
        };
        let Some(trans_px) = px_of(&sample) else { return 0.0 };
        let base_px = px_of(&base).or_else(|| self.style.anchor_used(el).and_then(|used| used[slot]));
        let Some(base_px) = base_px else { return 0.0 };
        f64::from(trans_px - base_px) * f64::from(base.effective_zoom.value())
    }

    /// `offsetWidth` / `offsetHeight` (Element.zig:1915-1927).
    /// Layout sizes, as Chromium's: a CSS transform on the element or an
    /// ancestor scales its client rect, not its `offsetWidth`.
    pub fn offset_width(&self, dom: &Dom, el: NodeId) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        (self.untransformed_size(dom, el).0 + self.transition_metric_delta(dom, el, "width", 4)).max(0.0)
    }

    pub fn offset_height(&self, dom: &Dom, el: NodeId) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        (self.untransformed_size(dom, el).1 + self.transition_metric_delta(dom, el, "height", 5)).max(0.0)
    }

    /// The border box's size before transforms (the engine's quads keep it);
    /// the laid-out rect's for boxes without quads (SVG content).
    fn untransformed_size(&self, dom: &Dom, el: NodeId) -> (f64, f64) {
        let Some(b) = self.layout_box(dom, el) else { return (0.0, 0.0) };
        match self.box_quads(dom, el) {
            Some(q) if q.transformed => (q.width, q.height),
            _ => (b.rect.width, b.rect.height),
        }
    }

    /// `offsetTop`/`offsetLeft`: border-box offset from the offset parent's
    /// padding edge (document coordinates for the body/none).
    fn box_offset(&self, dom: &Dom, el: NodeId) -> (f64, f64) {
        let Some(b) = self.layout_box(dom, el) else { return (0.0, 0.0) };
        let parent = self.offset_parent(dom, el).filter(|&p| !self.is_root_container(dom, p));
        // A sticky box is where scrolling holds it (and its descendants with it).
        let sticky = self.sticky_map(dom);
        let (kx, ky) = self.sticky_shift_in(dom, &sticky, el);
        // Transforms move neither box (CSSOM View: offsets are in layout coordinates).
        // When a box is split into fragments (columns/lines), CSSOM View reports the first
        // fragment's border-box origin rather than the bounding union's min corner.
        let origin = |id: NodeId, b: &LayoutBox| {
            if let Some([x, y]) = b.layout_origin {
                return (x, y);
            }
            if let Some(q) = self.box_quads(dom, id) {
                if let Some(first) = q.fragments.first() {
                    return (first[0], first[1]);
                }
            }
            (b.rect.x, b.rect.y)
        };
        let (bx, by) = origin(el, &b);
        match parent.and_then(|p| Some((p, self.layout_box(dom, p)?))) {
            Some((parent, p)) => {
                let (px, py) = self.sticky_shift_in(dom, &sticky, parent);
                let (ox, oy) = origin(parent, &p);
                (bx + kx - ox - px - p.border[LEFT], by + ky - oy - py - p.border[TOP])
            }
            None => (bx + kx, by + ky),
        }
    }

    /// `offsetTop` (Element.zig:1929-1934).
    pub fn offset_top(&self, dom: &Dom, el: NodeId) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        self.box_offset(dom, el).1 + self.transition_metric_delta(dom, el, "top", 2)
    }

    /// `offsetLeft` (Element.zig:1936-1941).
    pub fn offset_left(&self, dom: &Dom, el: NodeId) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        self.box_offset(dom, el).0 + self.transition_metric_delta(dom, el, "left", 0)
    }

    /// An element metric as script reads it, pixel-snapped to whole pixels
    /// like Chromium (Gap 36: `scrollWidth > clientWidth` must not come from
    /// a fractional width). Offsets, offset dimensions, client and scroll
    /// sizes each round on their own.
    pub fn metric(&self, dom: &Dom, el: NodeId, metric: Metric) -> f64 {
        self.metric_zoomed(dom, el, metric, 1.0)
    }

    /// [`Self::metric`] as script reads it: in the element's own CSS px, the layout sizes divided
    /// by its effective `zoom` (CSSOM View: `clientWidth`, `scrollHeight`, `offsetTop` ... "remove
    /// the zoom"; Chromium's `AdjustForAbsoluteZoom`), before they are snapped. The viewport's
    /// metrics (the root element's, the body's in quirks mode) have none.
    pub fn metric_css(&self, dom: &Dom, el: NodeId, metric: Metric) -> f64 {
        let zoom = if self.is_root_container(dom, el) { 1.0 } else { self.effective_zoom(dom, el) };
        self.metric_zoomed(dom, el, metric, zoom)
    }

    /// The effective CSS `zoom` of `el` (1 without a style or a box): `Element.currentCSSZoom`.
    pub fn effective_zoom(&self, dom: &Dom, el: NodeId) -> f64 {
        if !self.is_visible(dom, el) {
            return 1.0;
        }
        self.style
            .stylo_style(dom, el)
            .map(|style| f64::from(style.effective_zoom.value()))
            .filter(|zoom| zoom.is_finite() && *zoom > 0.0)
            .unwrap_or(1.0)
    }

    fn metric_zoomed(&self, dom: &Dom, el: NodeId, metric: Metric, zoom: f64) -> f64 {
        let raw = match metric {
            Metric::ScrollWidth => self.scroll_width(dom, el),
            Metric::ScrollHeight => self.scroll_height(dom, el),
            Metric::ClientWidth => self.client_width(dom, el),
            Metric::ClientHeight => self.client_height(dom, el),
            Metric::OffsetTop => self.offset_top(dom, el),
            Metric::OffsetLeft => self.offset_left(dom, el),
            Metric::OffsetWidth => self.offset_width(dom, el),
            Metric::OffsetHeight => self.offset_height(dom, el),
        };
        if raw == 0.0 {
            return raw;
        }
        let raw = raw / zoom;
        match metric {
            Metric::OffsetTop | Metric::OffsetLeft | Metric::OffsetWidth | Metric::OffsetHeight => round_layout_unit(raw),
            // pyro: `clientWidth`/`clientHeight` are the padding box size rounded (half up) on its
            // own, wherever the box is: Chrome 157 gives 36 for a 35.6px box at every fractional
            // offset (and 35 for 35.4px), not the snapped size between the rounded edges
            // `SnapSizeToPixel` gives (35 where the offset rounds the other way; WPT css-sizing
            // `contain-intrinsic-size-033`, a fieldset 35.59px tall at y 255.59).
            Metric::ClientWidth | Metric::ClientHeight => round_layout_unit(raw),
            // pyro: so are `scrollWidth`/`scrollHeight` (Chrome 158, measured for 40.6, 40.4, 60.5 and 30.3px of
            // overflowing content at several fractional offsets, and for boxes with none, where they equal
            // `clientWidth`/`clientHeight`: 20.6px wide at x 10.6 gives 21, not the 20 of the snapped size).
            Metric::ScrollWidth | Metric::ScrollHeight => round_layout_unit(raw),
        }
    }

    /// The content box size of a rendered element (HTML `img.width`: "the rendered width"),
    /// `None` when it is not being rendered.
    pub fn rendered_content_size(&self, dom: &Dom, el: NodeId) -> Option<(f64, f64)> {
        if !self.is_visible(dom, el) {
            return None;
        }
        self.content_size(dom, el)
    }

    /// `clientTop` / `clientLeft`: the top and left border widths.
    pub fn client_top(&self, dom: &Dom, el: NodeId) -> f64 {
        self.client_border(dom, el, TOP)
    }

    pub fn client_left(&self, dom: &Dom, el: NodeId) -> f64 {
        self.client_border(dom, el, LEFT)
    }

    fn client_border(&self, dom: &Dom, el: NodeId, side: usize) -> f64 {
        if !self.is_visible(dom, el) {
            return 0.0;
        }
        if self.style.stylo_style(dom, el).is_some_and(|style| {
            style.slow_clone_display().inside() == style::values::specified::box_::DisplayInside::Table
        }) {
            return 0.0;
        }
        // (In the element's own CSS px: less its effective `zoom`.)
        let zoom = if self.is_root_container(dom, el) { 1.0 } else { self.effective_zoom(dom, el) };
        self.layout_box(dom, el).map_or(0.0, |b| {
            let mut edge = b.border[side];
            if let Some(vertical) = self.text_input_vertical(dom, el) {
                if (side == LEFT && !vertical) || (side == TOP && vertical) {
                    edge += b.padding[side];
                }
            }
            round_layout_unit(edge / zoom)
        })
    }

    /// `offsetParent`, including positioned ancestors styled through stylesheets.
    pub fn offset_parent(&self, dom: &Dom, el: NodeId) -> Option<NodeId> {
        if !dom.is_connected(el).ok()? || !self.is_visible(dom, el) {
            return None;
        }
        let idx = dom.check(el).ok()?;
        // CSSOM View offsetParent: null for the root element and any `<body>`; an `<html>` element
        // that is not the root (one inserted under it) is computed as any other
        // (csswg-drafts#12834).
        if matches!(self.html_local(dom, idx), Some("body"))
            || (self.html_local(dom, idx) == Some("html")
                && dom.n(idx).parent != NIL
                && matches!(dom.n(dom.n(idx).parent).kind, NodeKind::Document(_)))
        {
            return None;
        }
        let self_position = self.position_of(dom, el);
        // Top-layer boxes and viewport-fixed boxes have the initial containing block and no offset parent.
        if dom.in_top_layer(el) || (self_position == Position::Fixed && !self.has_fixed_containing_block(dom, idx)) {
            return None;
        }
        let self_static = !self_position.is_positioned();
        // Walk flat-tree ancestors so slotted elements see shadow-tree fixed ancestors (returning
        // null when a viewport-fixed ancestor has no fixed containing block), while only returning
        // candidates that are shadow-including ancestors of `el` (CSSOM View §offsetParent).
        let mut cur = crate::style::flat_tree_parent_element(dom, idx);
        while let Some(node) = cur {
            let id = dom.id_of(node);
            if dom.shadow_including_contains(id, el) {
                let tag = self.html_local(dom, node);
                if tag == Some("body") {
                    return Some(id);
                }
                if self.position_of(dom, id).is_positioned() {
                    return Some(id);
                }
                // An ancestor that is the containing block of absolute descendants (a transform, filter,
                // containment, `perspective`, `transform-style: preserve-3d` ...) is a candidate for any
                // element, as Chromium's `CanContainAbsolutePositionObjects` (WPT offsetParent_element_test).
                let is_foreign_object = dom.element(id).ok().is_some_and(|e| {
                    e.name.ns == markup5ever::ns!(svg) && e.name.local == local_name!("foreignObject")
                });
                let holds_absolute = is_foreign_object
                    || self.computed(dom, id).contains_absolute
                    || self.style.stylo_style(dom, id).is_some_and(|style| {
                        style.get_box().transform_style == style::computed_values::transform_style::T::Preserve3d
                    });
                if holds_absolute {
                    return Some(id);
                }
                if self_static && matches!(tag, Some("td" | "th" | "table")) {
                    return Some(id);
                }
            } else if self.position_of(dom, id) == Position::Fixed && !self.has_fixed_containing_block(dom, node) {
                return None;
            }
            cur = crate::style::flat_tree_parent_element(dom, node);
        }
        None
    }

    fn has_fixed_containing_block(&self, dom: &Dom, idx: u32) -> bool {
        let mut ancestor = crate::style::flat_tree_parent_element(dom, idx);
        while let Some(i) = ancestor {
            let a = dom.id_of(i);
            if self.is_root_container(dom, a) || dom.top_layer().contains(&a) {
                return false;
            }
            if self.computed(dom, a).contains_fixed
                || dom.element(a).ok().is_some_and(|e| {
                    e.name.ns == markup5ever::ns!(svg) && e.name.local == local_name!("foreignObject")
                })
            {
                return true;
            }
            ancestor = crate::style::flat_tree_parent_element(dom, i);
        }
        false
    }

    /// `el`'s computed `position` (`Static` without a style).
    fn position_of(&self, dom: &Dom, el: NodeId) -> Position {
        self.computed(dom, el).position
    }

    /// `el`'s memoized computed style (the default without one: static,
    /// not `display: contents`, ...).
    pub(crate) fn computed(&self, dom: &Dom, el: NodeId) -> ComputedStyle {
        self.style.computed(dom, el).unwrap_or_default()
    }

    // ----- rects -------------------------------------------------------------

    pub fn image_position(&self, dom: &Dom, el: NodeId) -> (i32, i32) {
        self.sync_before_rect_query(dom);
        let Some(bounds) = self.layout_box(dom, el) else { return (0, 0) };
        if !self.is_visible(dom, el) {
            return (0, 0);
        }
        let [left, top] = bounds.layout_origin.unwrap_or([bounds.rect.x, bounds.rect.y]);
        let (scroll_x, scroll_y) = self.ancestor_scroll_offset(dom, el);
        let (sticky_x, sticky_y) = self.sticky_shift_lazy(dom, el);
        let (fixed_x, fixed_y) = if bounds.fixed { self.window_scroll } else { (0, 0) };
        ((left - scroll_x + sticky_x + f64::from(fixed_x)) as i32, (top - scroll_y + sticky_y + f64::from(fixed_y)) as i32)
    }

    /// `getBoundingClientRect` values (Element.zig:1724-1742): all zero when
    /// the element isn't rendered.
    pub fn bounding_client_rect(&self, dom: &Dom, el: NodeId) -> Rect {
        self.sync_before_rect_query(dom);
        // (Its box first: it renders skipped `content-visibility: auto` contents it is in.)
        let b = self.layout_box(dom, el);
        if !self.is_visible(dom, el) || crate::svg_geometry::has_non_rendered_svg_ancestor(dom, el) {
            return Rect::default();
        }
        self.bounding_client_rect_for_visible_box(dom, el, b)
    }

    /// pyro: [`Self::bounding_client_rect`] of what is laid out now: an element with no box (in
    /// contents `content-visibility: auto` skips, a `display: none` subtree) is not rendered to
    /// answer, and has an empty rect. For the engine's own scans (paint timing), which must not
    /// change what a page shows by looking at it: a geometry query that renders skipped contents
    /// changes their remembered size and what a scroll to them reaches (WPT css-contain
    /// `content-visibility-075`).
    pub fn laid_out_client_rect(&self, dom: &Dom, el: NodeId) -> Rect {
        self.sync_before_rect_query(dom);
        let has_box = self.synced_geometry_source(dom).is_some_and(|source| {
            source.element_box(crate::snapshot::render_key(el)).is_some_and(|b| b.width > 0.0 || b.height > 0.0)
        });
        // (SVG content has no CSS box of its own and its geometry is its bbox: asked as usual.)
        let svg = dom.element(el).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg));
        if has_box || svg {
            self.bounding_client_rect(dom, el)
        } else {
            Rect::default()
        }
    }

    /// pyro: `el`'s border box as laid out with no CSS transform on it or on a box it sits in
    /// (document coordinates, its untransformed size), and whether the transforms in effect only
    /// translate. `None` when no transform applies, or `el` has no CSS box. Layout Instability
    /// compares boxes in this space, so a transform change is no shift while a box that moved
    /// inside a transformed one is.
    pub fn untransformed_border_rect(&self, dom: &Dom, el: NodeId) -> Option<(Rect, bool)> {
        let [x, y] = self.layout_box(dom, el)?.layout_origin?;
        let quads = self.box_quads(dom, el)?;
        Some((Rect { x, y, width: quads.width, height: quads.height }, !quads.transformed))
    }

    /// pyro: whether `el`'s own style names an image: a `background-image`, `mask-image`,
    /// `border-image-source` or `content` that is not `none`/`normal`. A field test on the
    /// computed values, no serialization: the paint scans ask it of every element of a document
    /// whose sheets mention `url(`, which used to cost two serialized properties per element. An
    /// element without a computed style answers `true` (the caller reads the strings then).
    pub fn style_names_image(&self, dom: &Dom, el: NodeId) -> bool {
        use style::values::computed::{counters::Content, Image};
        let Some(style) = self.style.stylo_style(dom, el) else { return true };
        style.get_background().background_image.0.iter().any(|image| !matches!(image, Image::None))
            || style.get_svg().mask_image.0.iter().any(|image| !matches!(image, Image::None))
            || !matches!(style.get_border().border_image_source, Image::None)
            || !matches!(style.get_counters().content, Content::Normal | Content::None)
            || (style.get_box().display.is_list_item() && !matches!(style.get_list().list_style_image, Image::None))
    }

    /// pyro: the border box of `el`'s `::before` (`which` 1) or `::after` (2) in client
    /// coordinates, as the layout engine laid it out. `None` when it has no box or the box has no
    /// area (an inline pseudo-element whose box the engine does not give: its content is laid out
    /// inside its element's).
    pub fn pseudo_client_rect(&self, dom: &Dom, el: NodeId, which: u8) -> Option<Rect> {
        self.sync_before_rect_query(dom);
        let b = self.synced_geometry_source(dom)?.element_box(crate::snapshot::pseudo_render_key(el, which))?;
        if !(b.width > 0.0 && b.height > 0.0) {
            return None;
        }
        let (dx, dy) = if b.fixed { (0.0, 0.0) } else { self.ancestor_scroll_offset(dom, el) };
        let (sx, sy) = if b.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        Some(Rect { x: b.x - sx - dx, y: b.y - sy - dy, width: b.width, height: b.height })
    }

    /// A text node's line-box rect (the union of its words) in client
    /// coordinates; `None` when it is not laid out. Range geometry over text
    /// uses it (Chromium reports text boxes, even inside a `display:
    /// contents` parent that has no box).
    pub fn text_rect(&self, dom: &Dom, text: NodeId) -> Option<Rect> {
        let result = self.text_result(dom);
        let &(r, fixed) = result.texts.get(&text)?;
        Some(self.text_client_rect(dom, text, r, fixed))
    }

    pub fn text_range_rect(&self, dom: &Dom, text: NodeId, start: u32, end: u32) -> Option<Rect> {
        let result = self.text_result(dom);
        let mut bounds = None::<Rect>;
        for run in result.runs_for(text).filter(|run| run.start <= end && start <= run.end) {
            for pair in run.edges().windows(2) {
                let [(first, left), (last, right)] = [pair[0], pair[1]];
                let (lo, hi) = (first.min(last), first.max(last));
                let (left, right) = if start == end && lo <= start && start <= hi {
                    let caret = if start == first || (lo < start && start < hi && first == lo) { left } else { right };
                    (caret, caret)
                } else if lo < end && start < hi {
                    (left.min(right), left.max(right))
                } else {
                    continue;
                };
                let rect = if run.vertical_edges {
                    Rect { y: left, height: right - left, ..run.rect }
                } else {
                    Rect { x: left, width: right - left, ..run.rect }
                };
                if start == end {
                    return Some(self.text_client_rect(dom, text, rect, run.fixed));
                }
                bounds = Some(match bounds {
                    None => rect,
                    Some(prev) => {
                        let x = prev.left().min(rect.left());
                        let y = prev.top().min(rect.top());
                        Rect { x, y, width: prev.right().max(rect.right()) - x, height: prev.bottom().max(rect.bottom()) - y }
                    }
                });
            }
        }
        bounds.map(|rect| self.text_client_rect(dom, text, rect, result.texts[&text].1))
    }

    /// The client rects of the part `[start, end)` (UTF-16) of text node `text`, one per line it
    /// covers there (Range.getClientRects: "for each Text node selected or partially selected by
    /// the range ... scaled DOMRect objects", as Chromium's per-line text quads). The words of a
    /// line are united; a collapsed range gives its caret rect alone (see [`Self::text_range_rect`]).
    /// Empty when the text has no boxes.
    pub fn text_range_rects(&self, dom: &Dom, text: NodeId, start: u32, end: u32) -> Vec<Rect> {
        if start == end {
            return self.text_range_rect(dom, text, start, end).into_iter().collect();
        }
        let result = self.text_result(dom);
        // (The rect of the covered part of each line, in order; a line's words share their box's
        // block-axis extent.)
        let mut lines: Vec<(Rect, bool)> = Vec::new();
        for run in result.runs_for(text).filter(|run| run.start <= end && start <= run.end) {
            let mut covered: Option<Rect> = None;
            for pair in run.edges().windows(2) {
                let [(first, left), (last, right)] = [pair[0], pair[1]];
                let (lo, hi) = (first.min(last), first.max(last));
                if !(lo < end && start < hi) {
                    continue;
                }
                let (left, right) = (left.min(right), left.max(right));
                let rect = if run.vertical_edges {
                    Rect { y: left, height: right - left, ..run.rect }
                } else {
                    Rect { x: left, width: right - left, ..run.rect }
                };
                covered = Some(match covered {
                    None => rect,
                    Some(prev) => {
                        let x = prev.left().min(rect.left());
                        let y = prev.top().min(rect.top());
                        Rect { x, y, width: prev.right().max(rect.right()) - x, height: prev.bottom().max(rect.bottom()) - y }
                    }
                });
            }
            let Some(rect) = covered else { continue };
            let same_line = lines.last().is_some_and(|&(prev, vertical)| {
                vertical == run.vertical_edges
                    && if vertical {
                        prev.x == rect.x
                            && prev.width == rect.width
                            && rect.top() <= prev.bottom() + 0.05
                            && prev.top() <= rect.bottom() + 0.05
                    } else {
                        prev.y == rect.y
                            && prev.height == rect.height
                            && rect.left() <= prev.right() + 0.05
                            && prev.left() <= rect.right() + 0.05
                    }
            });
            if let (true, Some((prev, _))) = (same_line, lines.last_mut()) {
                let x = prev.left().min(rect.left());
                let y = prev.top().min(rect.top());
                *prev = Rect { x, y, width: prev.right().max(rect.right()) - x, height: prev.bottom().max(rect.bottom()) - y };
            } else {
                lines.push((rect, run.vertical_edges));
            }
        }
        let fixed = result.texts.get(&text).is_some_and(|&(_, fixed)| fixed);
        lines.into_iter().map(|(rect, _)| self.text_client_rect(dom, text, rect, fixed)).collect()
    }

    fn text_client_rect(&self, dom: &Dom, text: NodeId, r: Rect, fixed: bool) -> Rect {
        let (dx, dy) = self.ancestor_scroll_offset(dom, text);
        let (kx, ky) = self.sticky_shift_lazy(dom, text);
        let (sx, sy) = if fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        Rect { x: r.x - sx - dx + kx, y: r.y - sy - dy + ky, width: r.width, height: r.height }
    }

    /// The caret position (text node, UTF-16 offset) under a viewport
    /// point within `within` (the element under the point, as Chromium
    /// resolves positions in the hit element): the character boundary
    /// nearest to the point in the visible word nearest to it on its line
    /// (else on the nearest line), and whether the point is on that word.
    /// Words clipped away by an overflow ancestor are not candidates;
    /// `selectable` filters the text nodes considered.
    pub fn caret_from_point(
        &self,
        dom: &Dom,
        within: NodeId,
        x: f64,
        y: f64,
        selectable: &dyn Fn(NodeId) -> bool,
    ) -> Option<(NodeId, u32, bool)> {
        let result = self.text_result_within(dom, within);
        let sticky = self.sticky_map(dom);
        let (wx, wy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let mut best: Option<((f64, f64), u32, NodeId, f64)> = None;
        let shadow_including_contains = |ancestor: NodeId, mut node: NodeId| -> bool {
            loop {
                if node == ancestor {
                    return true;
                }
                if let Ok(Some(p)) = dom.parent(node) {
                    node = p;
                } else if let Ok(Some(host)) = dom.fragment_host(node) {
                    node = host;
                } else {
                    return false;
                }
            }
        };
        for (i, run) in result.text_runs.iter().enumerate() {
            if !dom.is_connected(run.node).unwrap_or(false)
                || !shadow_including_contains(within, run.node)
                || !selectable(run.node)
            {
                continue;
            }
            if dom.parent_element(run.node).ok().flatten().is_some_and(|p| !self.is_visible(dom, p)) {
                continue;
            }
            let (dx, dy) = self.ancestor_scroll_offset(dom, run.node);
            let (kx, ky) = self.sticky_shift_in(dom, &sticky, run.node);
            let (sx, sy) = if run.fixed { (0.0, 0.0) } else { (wx, wy) };
            let (left, top) = (run.rect.x - sx - dx + kx, run.rect.y - sy - dy + ky);
            if self.text_clipped(dom, run.node, left, top, run.rect.width, run.rect.height) {
                continue;
            }
            let gap = |p: f64, lo: f64, len: f64| {
                if p < lo {
                    lo - p
                } else if p > lo + len {
                    p - lo - len
                } else {
                    0.0
                }
            };
            let inline_gap = gap(x, left, run.rect.width);
            let block_gap = gap(y, top, run.rect.height);
            let key = if run.vertical_edges { (inline_gap, block_gap) } else { (block_gap, inline_gap) };
            if best.is_none_or(|b| key < b.0) {
                best = Some((key, i as u32, run.node, if run.vertical_edges { y - top } else { x - left }));
            }
        }
        // The flag: the point is on the word itself.
        best.map(|(key, i, node, distance)| (node, result.text_runs[i as usize].offset_at(distance), key == (0.0, 0.0)))
    }

    /// Whether a text box (viewport coordinates) lies entirely outside the
    /// visible area of an overflow-clipping ancestor of `node`.
    fn text_clipped(&self, dom: &Dom, node: NodeId, x: f64, y: f64, w: f64, h: f64) -> bool {
        self.clipped_by_ancestor(dom, node, |a, clips| {
            let r = self.bounding_client_rect_for_visible(dom, a);
            (clips.x && (x + w <= r.x || x >= r.x + r.width)) || (clips.y && (y + h <= r.y || y >= r.y + r.height))
        })
    }

    /// Whether an overflow-clipping ancestor of `node` clips it, as `out`
    /// decides for each one that applies (its clipped axes given). An
    /// out-of-flow box escapes the clips between it and its containing
    /// block (CSS 2.1 10.1, CSS Transforms 1 3): for `position: fixed`, every
    /// ancestor below the nearest one that a transform, filter, containment
    /// (...) makes its containing block, if any, else the viewport; for
    /// `position: absolute`, every ancestor below the nearest positioned one
    /// or such a one. Blitz lays them out in the same containing blocks. In-
    /// flow content escapes with its out-of-flow ancestors.
    fn clipped_by_ancestor(&self, dom: &Dom, node: NodeId, mut out: impl FnMut(NodeId, ScrollAxes) -> bool) -> bool {
        self.for_each_clip(dom, node, &mut out)
    }

    /// Overflow clip rect of `el` in client coordinates, respecting `overflow-clip-margin` on axes
    /// with `overflow: clip` (or paint containment without layout containment).
    pub fn overflow_clip_rect(&self, dom: &Dom, el: NodeId) -> Rect {
        let b = self.bounding_client_rect(dom, el);
        let Some(lb) = self.layout_box(dom, el) else { return b };
        let table = matches!(self.computed_style_value(dom, el, "display").trim(), "table" | "inline-table");
        let base = if table {
            b
        } else {
            Rect {
                x: b.x + self.client_left(dom, el),
                y: b.y + self.client_top(dom, el),
                width: self.client_width(dom, el),
                height: self.client_height(dom, el),
            }
        };
        self.apply_overflow_clip_margin(dom, el, b, base, &lb)
    }

    fn apply_overflow_clip_margin(&self, dom: &Dom, el: NodeId, border_box: Rect, padding_box: Rect, lb: &LayoutBox) -> Rect {
        use style::values::computed::Overflow;
        use style::values::generics::box_::OverflowClipMarginBox;
        use style::values::specified::box_::Contain;
        let Some(s) = self.style.stylo_style(dom, el) else { return padding_box };
        let contain = s.get_box().used_containment();
        let paint_only = contain.contains(Contain::PAINT) && !contain.contains(Contain::LAYOUT);
        let as_clip = |o: Overflow| if paint_only && o == Overflow::Visible { Overflow::Clip } else { o };
        let (ox, oy) = (as_clip(s.get_box().overflow_x), as_clip(s.get_box().overflow_y));
        let is_svg = dom.element(el).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg));
        let clips_x = ox == Overflow::Clip || (is_svg && ox == Overflow::Hidden);
        let clips_y = oy == Overflow::Clip || (is_svg && oy == Overflow::Hidden);
        if !clips_x && !clips_y {
            return padding_box;
        }
        let cm = &s.get_margin().overflow_clip_margin;
        let (il, it, ir, ib) = match cm.visual_box {
            OverflowClipMarginBox::BorderBox => (0.0, 0.0, 0.0, 0.0),
            OverflowClipMarginBox::PaddingBox => (lb.border[LEFT], lb.border[TOP], lb.border[RIGHT], lb.border[BOTTOM]),
            OverflowClipMarginBox::ContentBox => (
                lb.border[LEFT] + lb.padding[LEFT],
                lb.border[TOP] + lb.padding[TOP],
                lb.border[RIGHT] + lb.padding[RIGHT],
                lb.border[BOTTOM] + lb.padding[BOTTOM],
            ),
        };
        let offset = cm.offset.px() as f64;
        let (x, width) = if clips_x {
            let m = if ox == Overflow::Clip { offset } else { 0.0 };
            let x0 = border_box.x + il - m;
            let x1 = border_box.x + border_box.width - ir + m;
            (x0, (x1 - x0).max(0.0))
        } else {
            (padding_box.x, padding_box.width)
        };
        let (y, height) = if clips_y {
            let m = if oy == Overflow::Clip { offset } else { 0.0 };
            let y0 = border_box.y + it - m;
            let y1 = border_box.y + border_box.height - ib + m;
            (y0, (y1 - y0).max(0.0))
        } else {
            (padding_box.y, padding_box.height)
        };
        Rect { x, y, width, height }
    }

    /// [`Self::clipped_by_ancestor`]'s clips of `node` as hit testing reads
    /// them: computed once per element of `result`.
    fn hit_test_clips(&self, dom: &Dom, result: &LayoutResult, node: NodeId) -> Rc<[(NodeId, ScrollAxes)]> {
        if let Some(clips) = result.hit.borrow().clips.get(&node) {
            return clips.clone();
        }
        let mut clips = Vec::new();
        let mut escape = self.clip_escape(dom, node);
        let mut cur = dom.parent_element(node).ok().flatten();
        while let Some(a) = cur {
            if self.is_root_container(dom, a) {
                break;
            }
            let c = self.computed(dom, a);
            if c.display_contents {
                cur = dom.parent_element(a).ok().flatten();
                continue;
            }
            let applies = match escape {
                ClipEscape::None => true,
                ClipEscape::Viewport => c.contains_fixed,
                ClipEscape::Positioned => c.contains_absolute,
            };
            if applies {
                let axis_clips = ScrollAxes { x: c.overflow_x_clips, y: c.overflow_y_clips };
                if axis_clips.x || axis_clips.y {
                    clips.push((a, axis_clips));
                }
                if let Some(cached) = result.hit.borrow().clips.get(&a) {
                    clips.extend(cached.iter().copied());
                    break;
                }
                escape = self.clip_escape(dom, a);
            }
            cur = dom.parent_element(a).ok().flatten();
        }
        let clips: Rc<[(NodeId, ScrollAxes)]> = clips.into();
        result.hit.borrow_mut().clips.insert(node, clips.clone());
        clips
    }

    /// Calls `out` with each overflow clip that applies to `node`, nearest
    /// first, until it returns true (then: true).
    fn for_each_clip(&self, dom: &Dom, node: NodeId, out: &mut dyn FnMut(NodeId, ScrollAxes) -> bool) -> bool {
        let mut escape = self.clip_escape(dom, node);
        let mut cur = dom.parent_element(node).ok().flatten();
        while let Some(a) = cur {
            if self.is_root_container(dom, a) {
                break;
            }
            let c = self.computed(dom, a);
            if c.display_contents {
                cur = dom.parent_element(a).ok().flatten();
                continue;
            }
            // The containing block of the out-of-flow box escaping: its clip
            // applies, and above it the escape is its own.
            let applies = match escape {
                ClipEscape::None => true,
                ClipEscape::Viewport => c.contains_fixed,
                ClipEscape::Positioned => c.contains_absolute,
            };
            if applies {
                let clips = ScrollAxes { x: c.overflow_x_clips, y: c.overflow_y_clips };
                if (clips.x || clips.y) && out(a, clips) {
                    return true;
                }
                escape = self.clip_escape(dom, a);
            }
            cur = dom.parent_element(a).ok().flatten();
        }
        false
    }

    /// Which overflow clips above `el` do not apply to it, from its
    /// `position` (the containing blocks are found by `for_each_clip`).
    fn clip_escape(&self, dom: &Dom, el: NodeId) -> ClipEscape {
        if dom.node_type(el).ok() != Some(crate::node::NodeType::Element) {
            return ClipEscape::None;
        }
        match self.position_of(dom, el) {
            Position::Fixed => ClipEscape::Viewport,
            Position::Absolute => ClipEscape::Positioned,
            _ => ClipEscape::None,
        }
    }

    /// `el`'s `position` as laid out (`Static` when it has no box).

    /// Whether `node` (or a text node's parent) cannot be selected: the
    /// nearest element up the tree with a `user-select` other than `auto`
    /// says `none` (`text`, `all` or `contain` inside a `none` ancestor
    /// select again).
    pub fn user_select_none(&self, dom: &Dom, node: NodeId) -> bool {
        let mut cur = if dom.node_type(node).ok() == Some(crate::node::NodeType::Text) {
            dom.parent_element(node).ok().flatten()
        } else {
            Some(node)
        };
        while let Some(e) = cur {
            match self.computed(dom, e).user_select {
                UserSelect::None => return true,
                UserSelect::Text | UserSelect::All | UserSelect::Contain => return false,
                UserSelect::Auto => {}
            }
            cur = dom.parent_element(e).ok().flatten();
        }
        false
    }

    /// The bounding rect, or `None` when the element isn't rendered.
    pub fn client_rect(&self, dom: &Dom, el: NodeId) -> Option<Rect> {
        self.sync_before_rect_query(dom);
        if !self.is_visible(dom, el) || crate::svg_geometry::has_non_rendered_svg_ancestor(dom, el) {
            return None;
        }
        Some(self.bounding_client_rect_for_visible(dom, el))
    }

    /// Like [`Self::client_rect`] when the caller has already verified `self.is_visible(dom, el)`.
    pub fn client_rect_already_visible(&self, dom: &Dom, el: NodeId) -> Option<Rect> {
        self.sync_before_rect_query(dom);
        if crate::svg_geometry::has_non_rendered_svg_ancestor(dom, el) {
            return None;
        }
        Some(self.bounding_client_rect_for_visible(dom, el))
    }

    /// `el`'s CSS boxes as quads in client coordinates (CDP
    /// `DOM.getBoxModel`/`getContentQuads`): the engine's quads moved by the
    /// same scroll and sticky offsets as its client rect. `None` when it is
    /// not rendered, has no CSS box (SVG content) or the engine reports none.
    pub fn box_quads(&self, dom: &Dom, el: NodeId) -> Option<ExternalQuads> {
        self.sync_before_rect_query(dom);
        if !self.is_visible(dom, el) || self.svg_client_rect(dom, el).is_some() {
            return None;
        }
        let source = self.synced_geometry_source(dom)?;
        let mut q = source.element_quads(crate::snapshot::render_key(el))?;
        let (dx, dy) = self.ancestor_scroll_offset(dom, el);
        let (kx, ky) = self.sticky_shift_lazy(dom, el);
        let (sx, sy) = if q.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        let (ox, oy) = (kx - sx - dx, ky - sy - dy);
        for quad in std::iter::once(&mut q.border).chain(q.fragments.iter_mut()) {
            for i in 0..4 {
                quad[2 * i] += ox;
                quad[2 * i + 1] += oy;
            }
        }
        Some(q)
    }

    pub fn observer_root_rect(&self, dom: &Dom, root: NodeId) -> Rect {
        let axes = self.style.overflow_clip_axes(dom, root);
        let table = self.style.stylo_style(dom, root).is_some_and(|style| {
            style.slow_clone_display().inside() == style::values::specified::box_::DisplayInside::Table
        });
        if (axes.x || axes.y) && !table {
            if let (Some(bounds), Some(quad)) = (self.layout_box(dom, root), self.box_quads(dom, root)) {
                if quad.width > 0.0 && quad.height > 0.0 {
                    let left = bounds.border[LEFT] / quad.width;
                    let top = bounds.border[TOP] / quad.height;
                    let right = left + bounds.client_width / quad.width;
                    let bottom = top + bounds.client_height / quad.height;
                    let span = |axis: usize| {
                        let origin = quad.border[axis];
                        let dx = quad.border[2 + axis] - origin;
                        let dy = quad.border[6 + axis] - origin;
                        (origin + (dx * left).min(dx * right) + (dy * top).min(dy * bottom),
                         (dx * (right - left)).abs() + (dy * (bottom - top)).abs())
                    };
                    let (x, width) = span(0);
                    let (y, height) = span(1);
                    return Rect { x, y, width, height };
                }
            }
        }
        self.bounding_client_rect(dom, root)
    }

    /// `getClientRects`: none when not rendered; an inline box over several
    /// lines has one border box per line (the engine's fragments), any other
    /// element one rect.
    pub fn client_rects(&self, dom: &Dom, el: NodeId) -> Vec<Rect> {
        let Some(rect) = self.client_rect(dom, el) else { return Vec::new() };
        if self.computed_style_value(dom, el, "display") == "contents" {
            return Vec::new();
        }
        match self.box_quads(dom, el) {
            Some(q) if q.fragments.len() > 1 => q
                .fragments
                .iter()
                .map(|f| {
                    let (xs, ys) = ([f[0], f[2], f[4], f[6]], [f[1], f[3], f[5], f[7]]);
                    let (x0, y0) = (xs.into_iter().fold(f64::MAX, f64::min), ys.into_iter().fold(f64::MAX, f64::min));
                    let (x1, y1) = (xs.into_iter().fold(f64::MIN, f64::max), ys.into_iter().fold(f64::MIN, f64::max));
                    Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
                })
                .collect(),
            _ => vec![rect],
        }
    }

    /// The boxes of `el` for the GeometryUtils interface (CSSOM View `getBoxQuads`): its border
    /// box as quads in client coordinates (one per line of an inline box, one per column
    /// piece), with the edge widths that give the margin, padding and content boxes. `None`
    /// when `el` generates no box. An element without a CSS box (SVG content) has the quad of
    /// its bounding rect and no edges.
    pub fn geometry_boxes(&self, dom: &Dom, el: NodeId) -> Option<GeometryBoxes> {
        if let Some(q) = self.box_quads(dom, el) {
            let display = self.computed_style_value(dom, el, "display");
            let inline = display == "inline";
            let mut margin = q.margin;
            if inline {
                // An inline box takes no vertical margin in layout; its margin box is still
                // built from the computed values (WPT cssom-geometryutils-getBoxQuads-options).
                let computed = |name: &str| self.computed_style_value(dom, el, name).trim_end_matches("px").parse::<f64>().unwrap_or(0.0);
                margin[TOP] = computed("margin-top");
                margin[BOTTOM] = computed("margin-bottom");
            }
            let quads = if q.fragments.is_empty() { vec![q.border] } else { q.fragments };
            return Some(GeometryBoxes { quads, border: q.border_widths, padding: q.padding, margin, size: (q.width, q.height), inline });
        }
        // (`box_quads` synced the layout.) SVG content has the box of its bounding rect, in the
        // layout units getBoundingClientRect reports (so a quad's bounds equal it exactly).
        let svg = self.svg_client_rect(dom, el).filter(|_| self.is_visible(dom, el));
        // So has an element the engine gives no quads (the contents of a `content-visibility:
        // hidden` box, which getBoundingClientRect still reports): the box it reports, with
        // the edges of the box it has.
        let (r, b) = match svg {
            Some(r) => (r, None),
            None => {
                if matches!(self.computed_style_value(dom, el, "display").as_str(), "none" | "contents" | "") {
                    return None;
                }
                let b = self.layout_box(dom, el)?;
                (self.client_rect(dom, el)?, Some(b))
            }
        };
        let r = r.layout_units();
        let (x1, y1, x2, y2) = (r.x, r.y, r.x + r.width, r.y + r.height);
        Some(GeometryBoxes {
            quads: vec![[x1, y1, x2, y1, x2, y2, x1, y2]],
            border: b.as_ref().map_or([0.0; 4], |b| b.border),
            padding: b.as_ref().map_or([0.0; 4], |b| b.padding),
            margin: [0.0; 4],
            size: (r.width, r.height),
            inline: false,
        })
    }

    /// [`Layout::geometry_boxes`] of `el`'s `::before` (`pseudo` 1) or `::after` (2) box: `None`
    /// when it generates none (no `content`, `display: none`).
    pub fn pseudo_geometry_boxes(&self, dom: &Dom, el: NodeId, pseudo: u8) -> Option<GeometryBoxes> {
        self.pseudo_geometry_boxes_with_arg(dom, el, pseudo, None)
    }

    pub fn pseudo_geometry_boxes_with_arg(&self, dom: &Dom, el: NodeId, pseudo: u8, arg: Option<&str>) -> Option<GeometryBoxes> {
        self.sync_before_rect_query(dom);
        if !self.is_visible(dom, el) || !matches!(pseudo, 1 | 2 | 4..=17) {
            return None;
        }
        let source = self.synced_geometry_source(dom)?;
        let mut q = if matches!(pseudo, 13..=17) {
            use style::selector_parser::PseudoElement;
            use style::{ArcSlice, Atom};
            let name = || arg.map(|a| ArcSlice::from_iter(std::iter::once(Atom::from(a))));
            let vt = match pseudo {
                13 => PseudoElement::ViewTransition,
                14 => PseudoElement::ViewTransitionGroup(name()?),
                15 => PseudoElement::ViewTransitionPair(name()?),
                16 => PseudoElement::ViewTransitionOld(name()?),
                _ => PseudoElement::ViewTransitionNew(name()?),
            };
            source.transition_pseudo_quads(crate::snapshot::render_key(el), &vt)?
        } else {
            source.element_quads(crate::snapshot::pseudo_render_key(el, pseudo))?
        };
        // The pseudo-element's box moves as `el`'s content does: by the scroll offsets of `el`
        // and its ancestors, and the sticky shift of `el` (except view-transition root/scroll-marker).
        let (mut dx, mut dy) = if matches!(pseudo, 11..=17) {
            (0.0, 0.0)
        } else {
            let (mut dx, mut dy) = self.ancestor_scroll_offset(dom, el);
            if let Some(&(x, y)) = self.element_scroll.get(&el) {
                let (kx, ky) = self.scroller_scale(dom, el, (x, y));
                dx += x as f64 * kx;
                dy += y as f64 * ky;
            }
            (dx, dy)
        };
        if matches!(pseudo, 11 | 12) {
            // `::scroll-marker` lives inside `::scroll-marker-group` on the scroll container, so its
            // quads from `element_quads` are already in document coords.
            let _ = (&mut dx, &mut dy);
        }
        let (kx, ky) = if matches!(pseudo, 11..=17) { (0.0, 0.0) } else { self.sticky_shift_lazy(dom, el) };
        let (sx, sy) = if q.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        let (ox, oy) = (kx - sx - dx, ky - sy - dy);
        for quad in std::iter::once(&mut q.border).chain(q.fragments.iter_mut()) {
            for i in 0..4 {
                quad[2 * i] += ox;
                quad[2 * i + 1] += oy;
            }
        }
        let inline = if matches!(pseudo, 13..=17) {
            false
        } else {
            let which = match pseudo {
                1 => style::selector_parser::PseudoElement::Before,
                2 => style::selector_parser::PseudoElement::After,
                4 => style::selector_parser::PseudoElement::ScrollButtonBlockStart,
                5 => style::selector_parser::PseudoElement::ScrollButtonInlineStart,
                6 => style::selector_parser::PseudoElement::ScrollButtonInlineEnd,
                7 => style::selector_parser::PseudoElement::ScrollButtonBlockEnd,
                8..=10 => style::selector_parser::PseudoElement::Marker,
                11 => style::selector_parser::PseudoElement::ScrollMarker,
                _ => style::selector_parser::PseudoElement::ScrollMarkerGroup,
            };
            self.computed_pseudo_style_value(dom, el, &which, "display") == "inline"
        };
        let quads = if q.fragments.is_empty() { vec![q.border] } else { q.fragments };
        Some(GeometryBoxes { quads, border: q.border_widths, padding: q.padding, margin: q.margin, size: (q.width, q.height), inline })
    }

    /// `Element.scrollParent()` (CSSOM View): the nearest scroll container of `el`'s containing
    /// block chain that `el` is a shadow-including descendant of (a scroll container in a shadow
    /// tree `el` is only slotted into is not one it can see), else the viewport, which
    /// `scrolling_element` stands for. `None` for an element without a box, the root and the
    /// scrolling element, and for a fixed box the viewport contains (it never scrolls with it).
    pub fn scroll_parent(&self, dom: &Dom, el: NodeId, scrolling_element: Option<NodeId>) -> Option<NodeId> {
        self.sync_before_rect_query(dom);
        let no_box = |node: NodeId| matches!(self.computed_style_value(dom, node, "display").as_str(), "none" | "contents" | "");
        if !self.is_visible(dom, el) || no_box(el) {
            return None;
        }
        let root = dom.node_document(el).ok().and_then(|doc| dom.document_element(doc).ok().flatten());
        if Some(el) == root || Some(el) == scrolling_element {
            return None;
        }
        let mut current = el;
        // (Bounded by the depth of the flat tree: each step goes to an ancestor.)
        loop {
            let position = self.computed_style_value(dom, current, "position");
            let position = position.trim();
            // The containing block: the nearest ancestor with a box, or for a fixed or absolute
            // box the nearest one that contains such boxes.
            let mut block = flat_parent_element(dom, current);
            while let Some(candidate) = block {
                let claims = |f: fn(&ComputedStyle) -> bool| self.style.computed(dom, candidate).is_some_and(|c| f(&c));
                let contains = match position {
                    "fixed" => claims(|c| c.contains_fixed),
                    "absolute" => claims(|c| c.contains_absolute),
                    _ => true,
                };
                if contains && !no_box(candidate) {
                    break;
                }
                block = flat_parent_element(dom, candidate);
            }
            let Some(block) = block else {
                // The viewport is the containing block (the initial one, for an absolute box).
                return if position == "fixed" { None } else { scrolling_element };
            };
            if Some(block) == root {
                return scrolling_element;
            }
            if Some(block) == scrolling_element {
                return Some(block);
            }
            if self.is_scroll_container(dom, block) && dom.shadow_including_contains(block, el) {
                return Some(block);
            }
            current = block;
        }
    }

    /// Sum of the scroll offsets of `el`'s ancestor elements (x, y).
    ///
    /// Deviation from upstream (which only subtracts the window scroll,
    /// Element.zig:1734-1741): scrolling an overflow container moves its
    /// descendants' client rects, so `scrollTop` writes are observable through
    /// geometry (IntersectionObserver, getBoundingClientRect) and hit testing
    /// stays consistent with the rects.
    pub fn ancestor_scroll_offset(&self, dom: &Dom, el: NodeId) -> (f64, f64) {
        if self.element_scroll.values().all(|&(x, y)| x == 0 && y == 0) {
            return (0.0, 0.0);
        }
        let Ok(_) = dom.check(el) else { return (0.0, 0.0) };
        let (mut dx, mut dy) = (0.0, 0.0);
        // pyro: an absolutely (fixed) positioned box is scrolled only by the scroll containers from
        // its containing block up: one between them does not move it (CSSOM View
        // `getBoundingClientRect`; WPT cssom-view `getBoundingClientRect-scroll`, where a fixed
        // box in a will-change: transform stage is moved by that stage alone). Walk the flat tree
        // so elements inside shadow roots or slots also see their ancestor scroll containers.
        let mut escaping = Some(self.position_of(dom, el)).filter(|p| matches!(p, Position::Absolute | Position::Fixed));
        let mut cur = Some(el);
        while let Some(parent_id) = cur.and_then(|id| flat_parent_element(dom, id)) {
            let held = match escaping {
                None => true,
                Some(out_of_flow) => {
                    let c = self.computed(dom, parent_id);
                    if out_of_flow == Position::Fixed { c.contains_fixed } else { c.contains_absolute }
                }
            };
            if held {
                if self.is_scroll_container(dom, parent_id) {
                    if let Some(&(x, y)) = self.element_scroll.get(&parent_id) {
                        let (kx, ky) = self.scroller_scale(dom, parent_id, (x, y));
                        dx += x as f64 * kx;
                        dy += y as f64 * ky;
                    }
                }
                if escaping.is_some() {
                    // (The containing block, itself out of flow: its own is looked for next.)
                    escaping = Some(self.position_of(dom, parent_id)).filter(|p| matches!(p, Position::Absolute | Position::Fixed));
                }
            }
            cur = Some(parent_id);
        }
        (dx, dy)
    }

    /// How much one CSS px of `scroller`'s scroll offset moves its content
    /// in client px, per axis: 1 unless a transform on the scroller or an
    /// ancestor scales it (a scroller inside a `scale(0.5)` stage moves its
    /// content half as far as its `scrollTop`, as in Chromium).
    fn scroller_scale(&self, dom: &Dom, scroller: NodeId, offset: (i32, i32)) -> (f64, f64) {
        if offset == (0, 0) {
            return (1.0, 1.0);
        }
        let Some(source) = self.synced_geometry_source(dom) else { return (1.0, 1.0) };
        let Some(q) = source.element_quads(crate::snapshot::render_key(scroller)) else { return (1.0, 1.0) };
        if !q.transformed {
            return (1.0, 1.0);
        }
        let b = q.border;
        let span = |i: usize| {
            let v = [b[i], b[i + 2], b[i + 4], b[i + 6]];
            v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min)
        };
        let ratio = |client: f64, local: f64| if client > 0.0 && local > 0.0 { client / local } else { 1.0 };
        (ratio(span(0), q.width), ratio(span(1), q.height))
    }

    fn bounding_client_rect_for_visible(&self, dom: &Dom, el: NodeId) -> Rect {
        let b = self.layout_box(dom, el);
        self.bounding_client_rect_for_visible_box(dom, el, b)
    }

    fn bounding_client_rect_for_visible_box(&self, dom: &Dom, el: NodeId, b: Option<LayoutBox>) -> Rect {
        let (dx, dy) = self.ancestor_scroll_offset(dom, el);
        // SVG content (anything in an `<svg>` but a nested `<svg>`'s own box
        // aside) has no CSS box: its geometry is its bbox.
        if let Some(r) = self.svg_client_rect(dom, el) {
            return r;
        }
        let Some(b) = b else { return Rect::default() };
        let (kx, ky) = self.sticky_shift_lazy(dom, el);
        let (sx, sy) = if b.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        let (tx, ty, tw, th, dx_tr, dy_tr) = if self.style.has_animation_source() {
            let (dx_tr, dy_tr) = self.transition_transform_delta(dom, el);
            (
                self.transition_metric_delta(dom, el, "left", 0),
                self.transition_metric_delta(dom, el, "top", 2),
                self.transition_metric_delta(dom, el, "width", 4),
                self.transition_metric_delta(dom, el, "height", 5),
                dx_tr,
                dy_tr,
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        };
        let mut width = (b.rect.width + tw).max(0.0);
        let mut height = (b.rect.height + th).max(0.0);
        if let Some((vw, vh)) = self.nested_svg_root_viewport(dom, el).filter(|_| width > 0.0 || height > 0.0) {
            width = vw;
            height = vh;
        }
        Rect {
            x: b.rect.x - sx - dx + kx + tx + dx_tr,
            y: b.rect.y - sy - dy + ky + ty + dy_tr,
            width,
            height,
        }
    }

    /// Translation delta (`transitioned - base`, in CSS px) when `el` has a running CSS transition
    /// on `transform` (the layout engine samples no transitions into the cascade).
    fn transition_transform_delta(&self, dom: &Dom, el: NodeId) -> (f64, f64) {
        let Some(crate::animation::TransitionValue::Style(sample)) = self.style.transition_value(el, "transform") else {
            return (0.0, 0.0);
        };
        let Some(base) = self.style.stylo_style(dom, el) else { return (0.0, 0.0) };
        let (w, h) = self.untransformed_size(dom, el);
        let reference = euclid::default::Rect::new(
            euclid::default::Point2D::new(style::values::computed::CSSPixelLength::new(0.0), style::values::computed::CSSPixelLength::new(0.0)),
            euclid::default::Size2D::new(style::values::computed::CSSPixelLength::new(w as f32), style::values::computed::CSSPixelLength::new(h as f32)),
        );
        let Ok((base_m, _)) = base.get_box().transform.to_transform_3d_matrix_f64(Some(&reference)) else {
            return (0.0, 0.0);
        };
        let Ok((sample_m, _)) = sample.get_box().transform.to_transform_3d_matrix_f64(Some(&reference)) else {
            return (0.0, 0.0);
        };
        let zoom = f64::from(base.effective_zoom.value());
        ((sample_m.m41 - base_m.m41) * zoom, (sample_m.m42 - base_m.m42) * zoom)
    }

    fn hit_test_client_rect(&self, dom: &Dom, result: &LayoutResult, el: NodeId, cache: &mut HitTestGeometry) -> Rect {
        if let Some(rect) = cache.rects.get(&el) {
            return *rect;
        }
        // SVG shapes retain their bbox mapping, rather than using the empty
        // CSS box returned for inline SVG content by the external engine.
        let rect = if let Some(rect) = self.svg_client_rect_with(dom, el, false, |svg| {
            let bounds = *result.get(svg)?;
            Some((bounds, self.hit_test_client_rect(dom, result, svg, cache)))
        }) {
            rect
        } else if let Some(b) = result.get(el) {
            let (dx, dy) = if cache.has_element_scroll {
                self.hit_test_scroll_offset(dom, el, &mut cache.scroll_offsets)
            } else {
                (0.0, 0.0)
            };
            let (kx, ky) = if cache.has_sticky { self.sticky_shift(dom, result, el) } else { (0.0, 0.0) };
            let (ax, ay) = if cache.has_anchor_sources { self.anchor_shift(dom, el) } else { (0.0, 0.0) };
            let (sx, sy) =
                if b.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
            let (mut width, mut height) = (b.rect.width, b.rect.height);
            if let Some((vw, vh)) = self.nested_svg_root_viewport(dom, el).filter(|_| width > 0.0 || height > 0.0) {
                width = vw;
                height = vh;
            }
            Rect { x: b.rect.x - sx - dx + kx + ax, y: b.rect.y - sy - dy + ky + ay, width, height }
        } else {
            Rect::default()
        };
        cache.rects.insert(el, rect);
        rect
    }

    fn hit_test_scroll_offset(&self, dom: &Dom, el: NodeId, cache: &mut FxHashMap<NodeId, (f64, f64)>) -> (f64, f64) {
        let Ok(mut current) = dom.check(el) else { return (0.0, 0.0) };
        let mut path = Vec::new();
        let mut offset = loop {
            let node = dom.id_of(current);
            if let Some(&offset) = cache.get(&node) {
                break offset;
            }
            path.push(node);
            let parent = dom.n(current).parent;
            if parent == NIL {
                break (0.0, 0.0);
            }
            current = parent;
        };
        for node in path.into_iter().rev() {
            let parent = dom.n(dom.check(node).expect("node in the current hit-test tree")).parent;
            if parent != NIL {
                if let Some(&(x, y)) = self.element_scroll.get(&dom.id_of(parent)) {
                    let (kx, ky) = self.scroller_scale(dom, dom.id_of(parent), (x, y));
                    offset.0 += x as f64 * kx;
                    offset.1 += y as f64 * ky;
                }
            }
            cache.insert(node, offset);
        }
        offset
    }

    /// The client rect of an SVG element without a CSS box (a shape, text
    /// or container inside an `<svg>`): its bbox mapped into the content
    /// box of the nearest `<svg>` ancestor laid out as a box (Gap 34:
    /// Chromium reports the painted geometry; visibility checks rely on
    /// it). None for other elements or without geometry.
    fn svg_client_rect(&self, dom: &Dom, el: NodeId) -> Option<Rect> {
        self.svg_client_rect_with(dom, el, false, |svg| {
            Some((self.layout_box(dom, svg)?, self.bounding_client_rect_for_visible(dom, svg)))
        })
    }

    /// The rects `el` paints outside its own box that cover what is under them, in client
    /// coordinates: where IntersectionObserver v2 finds an occluder no hit test can see. Its outset
    /// `box-shadow`s (the border box moved by the offset, grown by spread and blur), a
    /// `filter: drop-shadow()` (the border box moved, grown by blur), and its `text-shadow`s when it
    /// holds text of its own (its border box moved: the glyph cells are not measured). A fully
    /// transparent shadow paints nothing. Empty, and one typed style read, for an element without them.
    pub fn shadow_rects(&self, dom: &Dom, el: NodeId) -> Vec<Rect> {
        use style::values::generics::effects::GenericFilter;
        let Some(style) = self.style.stylo_style(dom, el) else { return Vec::new() };
        let effects = style.get_effects();
        let text = style.get_inherited_text();
        if effects.box_shadow.0.is_empty() && effects.filter.0.is_empty() && text.text_shadow.0.is_empty() {
            return Vec::new();
        }
        let border = self.bounding_client_rect(dom, el);
        let moved = |dx: f32, dy: f32, grow: f32| Rect {
            x: border.x + f64::from(dx) - f64::from(grow),
            y: border.y + f64::from(dy) - f64::from(grow),
            width: border.width + 2.0 * f64::from(grow),
            height: border.height + 2.0 * f64::from(grow),
        };
        let mut rects = Vec::new();
        for shadow in effects.box_shadow.0.iter().filter(|shadow| !shadow.inset) {
            if shadow.base.color.resolve_to_absolute(&text.color).alpha > 0.0 {
                let grow = shadow.spread.px() + shadow.base.blur.px();
                rects.push(moved(shadow.base.horizontal.px(), shadow.base.vertical.px(), grow));
            }
        }
        for filter in effects.filter.0.iter() {
            match filter {
                GenericFilter::DropShadow(shadow) => {
                    if shadow.color.resolve_to_absolute(&text.color).alpha > 0.0 {
                        rects.push(moved(shadow.horizontal.px(), shadow.vertical.px(), shadow.blur.px()));
                    }
                }
                GenericFilter::Blur(blur) => {
                    let radius = f64::from(blur.0.px());
                    if radius > 0.0 {
                        // A Gaussian blur's kernel extends ~3x the radius; using 3*radius ensures
                        // IntersectionObserver v2 sees occlusion across the blur's visible halo.
                        let grow = (radius * 3.0) as f32;
                        rects.push(moved(0.0, 0.0, grow));
                    }
                }
                GenericFilter::Url(style::values::computed::url::ComputedUrl::Valid(url, _)) => {
                    if let Some(r) = self.svg_filter_region_rect(dom, url.as_str(), border) {
                        rects.push(r);
                    }
                }
                _ => {}
            }
        }
        let own_text = || {
            dom.children(el).into_iter().flatten().any(|child| {
                dom.node_type(child).ok() == Some(crate::NodeType::Text)
                    && dom.text_content(child).ok().flatten().is_some_and(|data| !data.trim().is_empty())
            })
        };
        if !text.text_shadow.0.is_empty() && own_text() {
            for shadow in text.text_shadow.0.iter() {
                if shadow.color.resolve_to_absolute(&text.color).alpha > 0.0 {
                    rects.push(moved(shadow.horizontal.px(), shadow.vertical.px(), shadow.blur.px()));
                }
            }
        }
        rects
    }

    /// The paint region of an SVG `<filter>` referenced by `url` for an element with border box
    /// `border`, used by IntersectionObserver v2 to detect occlusion from reference filters.
    fn svg_filter_region_rect(&self, dom: &Dom, url: &str, border: Rect) -> Option<Rect> {
        let (_, id) = url.split_once('#')?;
        let filter_el = dom.get_element_by_id(self.document(), id).ok().flatten()?;
        let elem = dom.element(filter_el).ok()?;
        if elem.name.ns != markup5ever::ns!(svg) || &*elem.name.local != "filter" {
            return None;
        }
        let units = dom.get_attribute(filter_el, "filterUnits").ok().flatten();
        let user_space = units.as_deref() == Some("userSpaceOnUse");
        let parse_coord = |attr: &str, default_pct: f64, ref_len: f64| -> f64 {
            let val = dom.get_attribute(filter_el, attr).ok().flatten();
            match val.as_deref().map(str::trim) {
                Some(s) if !s.is_empty() => {
                    if let Some(pct) = s.strip_suffix('%').and_then(|p| p.trim().parse::<f64>().ok()) {
                        let frac = pct / 100.0;
                        if user_space { frac * ref_len } else { frac }
                    } else if let Ok(n) = s.strip_suffix("px").unwrap_or(s).trim().parse::<f64>() {
                        n
                    } else {
                        default_pct
                    }
                }
                _ => if user_space { default_pct * ref_len } else { default_pct },
            }
        };
        if user_space {
            let x = parse_coord("x", -0.1, border.width);
            let y = parse_coord("y", -0.1, border.height);
            let w = parse_coord("width", 1.2, border.width);
            let h = parse_coord("height", 1.2, border.height);
            Some(Rect { x, y, width: w.max(0.0), height: h.max(0.0) })
        } else {
            let fx = parse_coord("x", -0.1, 1.0);
            let fy = parse_coord("y", -0.1, 1.0);
            let fw = parse_coord("width", 1.2, 1.0);
            let fh = parse_coord("height", 1.2, 1.0);
            Some(Rect {
                x: border.x + fx * border.width,
                y: border.y + fy * border.height,
                width: (fw * border.width).max(0.0),
                height: (fh * border.height).max(0.0),
            })
        }
    }

    /// Whether `el` has a `clip-path` other than `none` (the property, or an SVG `clip-path`
    /// attribute): a cheap test, no serialization, for a walk up many ancestors.
    pub fn has_clip_path(&self, dom: &Dom, el: NodeId) -> bool {
        self.style.transition_value(el, "clip-path").is_some()
            || self.style
                .stylo_style(dom, el)
                .is_some_and(|c| !matches!(c.slow_clone_clip_path(), style::values::computed::basic_shape::ClipPath::None))
            || dom.get_attribute(el, "clip-path").ok().flatten().is_some()
    }

    /// The bounding box, in client coordinates, of the `clipPath` that an SVG element's `clip-path`
    /// names (IntersectionObserver clips by it); None for other elements and without one.
    pub fn svg_clip_path_rect(&self, dom: &Dom, el: NodeId) -> Option<Rect> {
        self.sync_before_rect_query(dom);
        self.svg_client_rect_with(dom, el, true, |svg| {
            Some((self.layout_box(dom, svg)?, self.bounding_client_rect_for_visible(dom, svg)))
        })
    }

    /// `clip`: the box of the element's `clip-path` rather than its own.
    fn svg_client_rect_with(
        &self,
        dom: &Dom,
        el: NodeId,
        clip: bool,
        mut geometry: impl FnMut(NodeId) -> Option<(LayoutBox, Rect)>,
    ) -> Option<Rect> {
        if dom.element(el).ok()?.name.ns != markup5ever::ns!(svg) {
            return None;
        }
        // The nearest `<svg>` laid out as a box.
        let mut svg = dom.parent_element(el).ok().flatten()?;
        // An outermost `<svg>` is a CSS box; a nested one has none and is its viewport in the parent's
        // user space.
        if dom.element(el).ok()?.name.local == local_name!("svg") {
            let parent = dom.element(svg).ok()?;
            // (An `svg` in a `foreignObject` is a CSS box again.)
            if parent.name.ns != markup5ever::ns!(svg) || parent.name.local == local_name!("foreignObject") {
                return None;
            }
        }
        let (b, origin) = loop {
            let e = dom.element(svg).ok()?;
            if e.name.ns != markup5ever::ns!(svg) {
                return None;
            }
            if e.name.local == local_name!("svg") {
                if let Some((bounds, origin)) = geometry(svg).filter(|(b, _)| b.rect.width > 0.0 || b.rect.height > 0.0)
                {
                    break (bounds, origin);
                }
            }
            svg = dom.parent_element(svg).ok().flatten()?;
        };
        let edges = |i: usize| b.border[i] + b.padding[i];
        let (left, top) = (edges(LEFT), edges(TOP));
        let viewport = self.nested_svg_root_viewport(dom, svg).unwrap_or((
            (b.client_width - b.padding[LEFT] - b.padding[RIGHT]).max(0.0),
            (b.client_height - b.padding[TOP] - b.padding[BOTTOM]).max(0.0),
        ));
        // A `<text>` or `<tspan>` is the union of its characters' glyph cells from the text layout
        // (the shaped advances: what `getBBox()` reports), not the estimate of the bounds of its string
        // (CSSOM View; WPT cssom-view `cssom-getBoundingClientRect-003`).
        let text_box = (!clip && dom.element(el).ok().is_some_and(|e| matches!(&*e.name.local, "text" | "tspan")))
            .then(|| self.text_cells.as_deref().and_then(|cells| cells.bbox(dom, self, el)))
            .flatten();
        let inner = match text_box {
            Some(rect) => crate::svg_geometry::client_rect_of(dom, &self.style, rect, el, svg, viewport),
            None if clip => crate::svg_geometry::clip_client_bounds(dom, &self.style, el, svg, viewport)?,
            None => crate::svg_geometry::client_bounds(dom, &self.style, el, svg, viewport)?,
        };
        Some(Rect {
            x: origin.x + left + inner.x,
            y: origin.y + top + inner.y,
            width: inner.width,
            height: inner.height,
        })
    }

    /// The scroll-dependent offset of `node`'s sticky ancestors (and itself):
    /// each sticky box moves with its descendants. The boxes are `result`'s.
    fn sticky_shift(&self, dom: &Dom, result: &LayoutResult, node: NodeId) -> (f64, f64) {
        if result.sticky.is_empty() {
            return (0.0, 0.0);
        }
        self.sticky_shift_with(dom, node, &|n| result.sticky.get(&n).copied(), &|n| result.get(n).copied())
    }

    /// [`Layout::sticky_shift`] with the sticky elements `sticky`
    /// ([`Layout::sticky_map`]) and the engine's boxes as they are.
    /// [`Self::sticky_shift_in`] for one rect query: when the whole sticky
    /// map is not built for this sync, only the sticky entries of `node`'s
    /// ancestors (and their containing blocks) are looked up, and kept until
    /// the next sync. A text probe written and read in a loop on a page with
    /// many sticky table heads no longer gets every sticky box after each
    /// write.
    fn sticky_shift_lazy(&self, dom: &Dom, node: NodeId) -> (f64, f64) {
        let (x,y) = self.anchor_shift(dom,node);
        let (sx,sy) = self.sticky_only_shift_lazy(dom,node);
        (x+sx,y+sy)
    }

    fn anchor_shift(&self, dom: &Dom, node: NodeId) -> (f64, f64) {
        if self.element_scroll.is_empty() && self.window_scroll == (0,0) { return (0.0,0.0); }
        self.external.as_ref().map_or((0.0,0.0),|source| source.anchor_scroll_shift(crate::snapshot::render_key(node), &|key| {
            let value = match key { Some(key) => node_of(dom,key).and_then(|el| self.element_scroll.get(&el).copied()).unwrap_or_default(), None => self.window_scroll };
            (f64::from(value.0),f64::from(value.1))
        }, &|key| {
            let Some(el) = node_of(dom,key) else { return (0.,0.) };
            let epoch = (self.syncs.get(), self.scroll_generation);
            let mut cache = self.anchor_sticky_deltas.borrow_mut();
            if cache.0 != epoch { cache.1.clear(); cache.0 = epoch; }
            self.sticky_delta(dom, el, &|n| source.sticky_element(crate::snapshot::render_key(n)),
                &|n| source.element_box(crate::snapshot::render_key(n)).map(|b| LayoutBox::from_external(&b,0)), &mut cache.1)
        }))
    }

    fn sticky_only_shift_lazy(&self, dom: &Dom, node: NodeId) -> (f64, f64) {
        let styled_without_sticky = self.external.as_ref().filter(|s| s.active()).is_some_and(|source| {
            self.style.engine_styled_for_layout(dom).is_some() && !source.has_sticky()
        });
        if styled_without_sticky {
            return (0.0, 0.0);
        }
        let Some(source) = self.synced_geometry_source(dom).filter(|s| s.has_sticky()) else { return (0.0, 0.0) };
        let key = self.syncs.get();
        if let Some((k, m)) = self.sticky.borrow().as_ref() {
            if *k == key {
                let m = m.clone();
                return self.sticky_only_shift_in(dom, &m, node);
            }
        }
        {
            let mut lazy = self.sticky_lazy.borrow_mut();
            if lazy.as_ref().is_none_or(|(k, _)| *k != key) {
                *lazy = Some((key, FxHashMap::default()));
            }
        }
        let sticky_of = |n: NodeId| -> Option<ExternalSticky> {
            if let Ok(lazy) = self.sticky_lazy.try_borrow() {
                if let Some(hit) = lazy.as_ref().and_then(|(_, cache)| cache.get(&n)) {
                    return *hit;
                }
            }
            let found = source.sticky_element(crate::snapshot::render_key(n));
            if let Ok(mut lazy) = self.sticky_lazy.try_borrow_mut() {
                if let Some((_, cache)) = lazy.as_mut() {
                    cache.insert(n, found);
                }
            }
            found
        };
        self.sticky_shift_with(dom, node, &sticky_of, &|n| self.layout_box(dom, n))
    }

    fn sticky_shift_in(&self, dom: &Dom, sticky: &FxHashMap<NodeId, ExternalSticky>, node: NodeId) -> (f64, f64) {
        let (x,y) = self.anchor_shift(dom,node);
        let (sx,sy) = self.sticky_only_shift_in(dom,sticky,node);
        (x+sx,y+sy)
    }

    fn sticky_only_shift_in(&self, dom: &Dom, sticky: &FxHashMap<NodeId, ExternalSticky>, node: NodeId) -> (f64, f64) {
        self.sticky_only_shift_until(dom, sticky, node, None)
    }

    fn sticky_only_shift_until(
        &self,
        dom: &Dom,
        sticky: &FxHashMap<NodeId, ExternalSticky>,
        node: NodeId,
        stop_at: Option<NodeId>,
    ) -> (f64, f64) {
        if sticky.is_empty() {
            return (0.0, 0.0);
        }
        self.sticky_shift_until(dom, node, stop_at, &|n| sticky.get(&n).copied(), &|n| self.layout_box(dom, n))
    }

    fn sticky_shift_with(
        &self,
        dom: &Dom,
        node: NodeId,
        sticky_of: &dyn Fn(NodeId) -> Option<ExternalSticky>,
        box_of: &dyn Fn(NodeId) -> Option<LayoutBox>,
    ) -> (f64, f64) {
        self.sticky_shift_until(dom, node, None, sticky_of, box_of)
    }

    fn sticky_shift_until(
        &self,
        dom: &Dom,
        node: NodeId,
        stop_at: Option<NodeId>,
        sticky_of: &dyn Fn(NodeId) -> Option<ExternalSticky>,
        box_of: &dyn Fn(NodeId) -> Option<LayoutBox>,
    ) -> (f64, f64) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut memo = FxHashMap::default();
        let mut cur = Some(node);
        while let Some(n) = cur {
            if stop_at == Some(n) {
                break;
            }
            if sticky_of(n).is_some() {
                let (dx, dy) = self.sticky_delta(dom, n, sticky_of, box_of, &mut memo);
                x += dx;
                y += dy;
            }
            cur = dom.parent_element(n).ok().flatten();
        }
        (x, y)
    }

    /// The offset `el`'s own stickiness adds to its sticky ancestors' (the box moves by
    /// all of them): computed with its box moved by theirs, and its containing block by
    /// the ones that hold that block, as Blink's sticky constraints do (a sticky cell in
    /// a sticky row is where the row holds it before it holds itself; WPT
    /// `position-sticky-table-parts`). `memo` keeps the ones computed.
    fn sticky_delta(
        &self,
        dom: &Dom,
        el: NodeId,
        sticky_of: &dyn Fn(NodeId) -> Option<ExternalSticky>,
        box_of: &dyn Fn(NodeId) -> Option<LayoutBox>,
        memo: &mut FxHashMap<NodeId, (f64, f64)>,
    ) -> (f64, f64) {
        if let Some(&delta) = memo.get(&el) {
            return delta;
        }
        let Some(sticky) = sticky_of(el) else { return (0.0, 0.0) };
        let cb = sticky.cb.and_then(|key| node_of(dom, key));
        let (mut box_shift, mut cb_shift) = ((0.0, 0.0), (0.0, 0.0));
        let mut holds_cb = cb.is_none();
        let mut cur = dom.parent_element(el).ok().flatten();
        while let Some(n) = cur {
            holds_cb |= Some(n) == cb;
            if sticky_of(n).is_some() {
                let (dx, dy) = self.sticky_delta(dom, n, sticky_of, box_of, memo);
                box_shift.0 += dx;
                box_shift.1 += dy;
                if holds_cb {
                    cb_shift.0 += dx;
                    cb_shift.1 += dy;
                }
            }
            cur = dom.parent_element(n).ok().flatten();
        }
        let delta = self.sticky_offset(dom, el, &sticky, box_of, box_shift, cb_shift, memo);
        memo.insert(el, delta);
        delta
    }

    /// CSS Positioned Layout 3 sticky positioning for one box laid out in
    /// place: the offset that keeps its border box within its nearest scroll
    /// container's scrollport (the viewport when none) inset by its
    /// `top`/`bottom`/`left`/`right`, without leaving its containing block
    /// (the table for table parts). `top` wins over `bottom`, `left` over
    /// `right`. Inside `position: fixed` the window scroll moves nothing, so
    /// with no scroll container in between the scrollport is the viewport at
    /// the origin.
    fn sticky_offset(
        &self,
        dom: &Dom,
        el: NodeId,
        sticky: &ExternalSticky,
        box_of: &dyn Fn(NodeId) -> Option<LayoutBox>,
        box_shift: (f64, f64),
        cb_shift: (f64, f64),
        memo: &FxHashMap<NodeId, (f64, f64)>,
    ) -> (f64, f64) {
        let Some(b) = box_of(el) else { return (0.0, 0.0) };
        // Scrollport in document coordinates of the scrolled content.
        //
        // The scroll container is the nearest one on the box's containing
        // block chain: an ancestor that is not the containing block of an
        // out-of-flow box on the way up does not hold it (a `position:
        // absolute` box's needs a positioned one, a `position: fixed` box's
        // one that contains fixed boxes), and `overflow: clip` makes none.
        // pyro: each axis has its own scrollport, the nearest scroll container on the chain that
        // scrolls in THAT axis (`overflow: clip` in an axis makes none for it, so `overflow-x: scroll;
        // overflow-y: clip` inside `overflow-y: scroll` is the scroller of `left` and the outer one
        // that of `top`; css-position-3 § 3.4, WPT css-position `sticky/position-sticky-single-axis-*`).
        let (mut port_x, mut port_y) = (None, None);
        let mut a = dom.parent_element(el).ok().flatten();
        // The out-of-flow position of the box whose containing block is looked for.
        let mut escaping = None;
        while let Some(p) = a {
            if self.is_root_container(dom, p) {
                break;
            }
            let Some(c) = self.style.computed(dom, p) else {
                a = dom.parent_element(p).ok().flatten();
                continue;
            };
            let holds = match escaping {
                None => true,
                Some(Position::Fixed) => c.contains_fixed,
                Some(_) => c.contains_absolute,
            };
            if !holds {
                a = dom.parent_element(p).ok().flatten();
                continue;
            }
            escaping = matches!(c.position, Position::Absolute | Position::Fixed).then_some(c.position);
            if c.scroll_container {
                let Some(pb) = box_of(p) else { break };
                let scrolls = |axis: &str| {
                    self.style.computed_value(dom, p, axis).is_some_and(|o| !matches!(o.as_str(), "visible" | "clip"))
                };
                // Shift the scroll container's scrollport by any sticky deltas on `p` itself or its
                // ancestors (already populated in `memo` by `sticky_delta`). Without this, a sticky
                // box inside a scroll container that lives inside an outer sticky ancestor (e.g. a
                // sticky table header inside a `position: sticky; bottom: 0` drawer) compares its
                // shifted position against the scroll container's unshifted layout position.
                let mut port_shift = (0.0, 0.0);
                let mut q = Some(p);
                while let Some(anc) = q {
                    if let Some(&(dx, dy)) = memo.get(&anc) {
                        port_shift.0 += dx;
                        port_shift.1 += dy;
                    }
                    q = dom.parent_element(anc).ok().flatten();
                }
                let port = Rect {
                    x: pb.rect.x + port_shift.0 + pb.border[LEFT] + pb.padding[LEFT] + self.scroll_left(p) as f64,
                    y: pb.rect.y + port_shift.1 + pb.border[TOP] + pb.padding[TOP] + self.scroll_top(p) as f64,
                    width: (pb.client_width - pb.padding[LEFT] - pb.padding[RIGHT]).max(0.0),
                    height: (pb.client_height - pb.padding[TOP] - pb.padding[BOTTOM]).max(0.0),
                };
                if port_x.is_none() && scrolls("overflow-x") {
                    port_x = Some(port);
                }
                if port_y.is_none() && scrolls("overflow-y") {
                    port_y = Some(port);
                }
                if port_x.is_some() && port_y.is_some() {
                    break;
                }
            }
            a = dom.parent_element(p).ok().flatten();
        }
        let fixed = b.fixed || escaping == Some(Position::Fixed);
        let (wx, wy) = if fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        let viewport = Rect { x: wx, y: wy, width: self.inner_width() as f64, height: self.inner_height() as f64 };
        let (port_x, port_y) = (port_x.unwrap_or(viewport), port_y.unwrap_or(viewport));
        let limit =
            sticky.limit.map(|(x, y, width, height)| Rect { x: x + cb_shift.0, y: y + cb_shift.1, width, height });
        let inset = |side: usize, basis: f64| sticky.insets[side].map(|(px, fraction)| px + fraction * basis);
        // pyro: sticky positioning constrains the box where layout put it, which the transforms on it
        // and above it do not move: they apply to the stuck box afterwards (css-position-3 § 3.4,
        // css-transforms-1: a transform is no layout input; WPT css-position
        // `sticky/position-sticky-transforms`, `-transforms-translate`). `b.rect` is the bounds of
        // the transformed box; `layout_origin` and the untransformed size are what layout placed.
        // (The engine's quads directly: `untransformed_size` goes through `box_quads`, which asks
        // for the sticky shift of this very box.)
        let quads = || self.external.as_ref().and_then(|source| source.element_quads(crate::snapshot::render_key(el)));
        let (origin, size) = match b.layout_origin {
            Some([x, y]) => ((x, y), quads().filter(|q| q.transformed).map_or((b.rect.width, b.rect.height), |q| (q.width, q.height))),
            None => ((b.rect.x, b.rect.y), (b.rect.width, b.rect.height)),
        };
        let r = Rect { x: origin.0 + box_shift.0, y: origin.1 + box_shift.1, width: size.0, height: size.1 };
        // One axis: start inset pulls forward, end inset pulls back, both bounded by the containing
        // block (`lo`..`hi` along the axis). When the box is taller than the port between the two insets
        // the inset applied last wins and keeps its edge where it asks: the start one, or `end_wins` for
        // the end one (`right` in a right-to-left containing block, whose inline start is its right edge);
        // the other edge overflows (WPT css-position `sticky/position-sticky-*-overconstrained`).
        let axis = |start: Option<f64>,
                    end: Option<f64>,
                    pos: f64,
                    size: f64,
                    port0: f64,
                    port_size: f64,
                    lo: f64,
                    hi: f64,
                    end_wins: bool| {
            let push_forward = |offset: f64| match start {
                Some(s) => {
                    let need = port0 + s - (pos + offset);
                    if need > 0.0 { (offset + need).min(hi - (pos + size)).max(offset) } else { offset }
                }
                None => offset,
            };
            let pull_back = |offset: f64| match end {
                Some(e) => {
                    let need = port0 + port_size - e - (pos + offset + size);
                    if need < 0.0 { (offset + need).max(lo - pos).min(offset) } else { offset }
                }
                None => offset,
            };
            if end_wins { pull_back(push_forward(0.0)) } else { push_forward(pull_back(0.0)) }
        };
        let (lo_x, hi_x, lo_y, hi_y) = match limit {
            Some(l) => (l.x, l.x + l.width, l.y, l.y + l.height),
            None => (f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY),
        };
        // `left` and `right` are physical: in a right-to-left containing block (the nearest ancestor with a
        // box) the inline start is the right edge, which wins.
        let rtl = {
            let mut parent = dom.parent_element(el).ok().flatten();
            while let Some(p) = parent.filter(|&p| self.computed(dom, p).display_contents) {
                parent = dom.parent_element(p).ok().flatten();
            }
            parent.is_some_and(|p| {
                self.style.computed_value(dom, p, "direction").as_deref() == Some("rtl")
                    && self.style.computed_value(dom, p, "writing-mode").is_none_or(|w| w.starts_with("horizontal"))
            })
        };
        let dy = axis(
            inset(TOP, port_y.height), inset(BOTTOM, port_y.height), r.y, r.height, port_y.y, port_y.height, lo_y, hi_y, false,
        );
        let dx = axis(
            inset(LEFT, port_x.width), inset(RIGHT, port_x.width), r.x, r.width, port_x.x, port_x.width, lo_x, hi_x, rtl,
        );
        (dx, dy)
    }

    // ----- document ----------------------------------------------------------

    /// The document's laid-out size (width, height).
    pub fn document_extent(&self, dom: &Dom) -> (f64, f64) {
        self.synced_geometry_source(dom).and_then(|s| s.document_size()).unwrap_or((0.0, 0.0))
    }

    /// pyro: the size of `doc`'s content (its root element's border box and the overflow it scrolls
    /// to; [`GeometrySource::document_content_size`]), not widened to the viewport: the natural size
    /// a responsively embedded document gives its iframe (css-sizing-4 `frame-sizing`). Without the
    /// engine's, the root element's border box.
    pub fn document_content_size(&self, dom: &Dom, doc: NodeId) -> Option<(f64, f64)> {
        let root = dom.document_element(doc).ok().flatten()?;
        let border_box = (self.offset_width(dom, root), self.offset_height(dom, root));
        match self.synced_geometry_source(dom).and_then(|s| s.document_content_size()) {
            Some((width, height)) => Some((width.max(border_box.0), height.max(border_box.1))),
            None => Some(border_box),
        }
    }

    /// pyro: the physical axes (width, height) on which the iframe `el` takes its natural size from
    /// a responsively embedded document (css-sizing-4 `frame-sizing`: `content-width`,
    /// `content-height`, or the logical values in its writing mode), each `true` only while its
    /// preferred size on that axis is `auto` (otherwise the content cannot change it).
    pub fn frame_sizing_axes(&self, dom: &Dom, el: NodeId) -> (bool, bool) {
        use style::values::computed::FrameSizing;
        let Some(style) = self.style.stylo_style(dom, el) else { return (false, false) };
        let vertical = style.writing_mode.is_vertical();
        let (width, height) = match style.get_position().frame_sizing {
            FrameSizing::Auto => (false, false),
            FrameSizing::ContentWidth => (true, false),
            FrameSizing::ContentHeight => (false, true),
            FrameSizing::ContentBlockSize => (vertical, !vertical),
            FrameSizing::ContentInlineSize => (!vertical, vertical),
        };
        let position = style.get_position();
        let auto = |size: &style::values::computed::Size| matches!(size, style::values::generics::length::GenericSize::Auto);
        (width && auto(&position.width), height && auto(&position.height))
    }

    /// `Document.scrollSize` (Document.zig:548-556): the document, at least
    /// viewport-sized.
    pub fn document_scroll_size(&self, dom: &Dom) -> (f64, f64) {
        let (w, h) = self.document_extent(dom);
        let (vw, vh) = self.without_scrollbars(dom, self.window_size());
        (w.max(vw), h.max(vh))
    }

    // ----- hit testing -------------------------------------------------------

    /// CSS stacking-context order, with source order breaking ties inside a
    /// layer. Computed once per box of `result` (see [`PaintChain`]).
    fn paint_key(&self, dom: &Dom, result: &LayoutResult, el: NodeId) -> Rc<[PaintEntry]> {
        if let Some(key) = result.hit.borrow().keys.get(&el) {
            return key.clone();
        }
        let chain = self.paint_chain(dom, result, el);
        // Context backgrounds precede negative contexts, normal flow, positioned
        // zero-level content, then positive contexts. Nested contexts stay atomic.
        let mut key: Vec<PaintEntry> = chain.contexts.to_vec();
        if let Some(layer) = chain.positioned_layer {
            key.push(layer);
        }
        if let Some(layer) = chain.float_layer {
            key.push(layer);
        }
        let own = chain.own_layer;
        // pyro: an in-flow box in the inline-content phase (`PaintChain::flow_phase`) paints over
        // the block backgrounds of its layer, after the boxes of the earlier phase.
        key.push((if own { 0 } else { 2 }, if own { 0 } else { chain.flow_phase }, if own { 0 } else { result.get(el).map_or(0, |b| b.order) }));
        let key: Rc<[PaintEntry]> = key.into();
        result.hit.borrow_mut().keys.insert(el, key.clone());
        key
    }

    /// Paint-order key for a `::before` / `::after` pseudo-element of `el`, stepping `el`'s
    /// [`Self::paint_chain`] with the pseudo-element's own positioning and stacking-context style.
    fn pseudo_paint_key(
        &self,
        dom: &Dom,
        result: &LayoutResult,
        el: NodeId,
        order: u32,
        pstyle: &style::properties::ComputedValues,
    ) -> Rc<[PaintEntry]> {
        let mut state = self.paint_chain(dom, result, el);
        let pos = pstyle.get_box().position;
        let positioned = pos != PositionProperty::Static;
        let z = if positioned {
            match pstyle.get_position().z_index {
                style::values::computed::ZIndex::Integer(n) => Some(n),
                style::values::computed::ZIndex::Auto => None,
            }
        } else {
            None
        };
        let transformed = !pstyle.get_box().transform.0.is_empty();
        let translucent = pstyle.get_effects().opacity < 1.0;
        let isolated = pstyle.get_box().isolation == style::computed_values::isolation::T::Isolate;
        let context = matches!(pos, PositionProperty::Fixed | PositionProperty::Sticky)
            || z.is_some()
            || transformed
            || translucent
            || isolated;
        let floating = !context && !positioned && pstyle.get_box().float.is_floating();
        if context {
            let z = z.unwrap_or(0);
            let layer = match z {
                z if z < 0 => 1,
                z if z > 0 => 4,
                _ => 3,
            };
            let mut contexts = state.contexts.to_vec();
            contexts.push((layer, z, order));
            state.contexts = contexts.into();
            state.positioned_layer = None;
            state.float_layer = None;
            state.own_layer = true;
            state.flow_phase = 0;
        } else if positioned {
            state.positioned_layer = Some((3, 0, order));
            state.float_layer = None;
            state.own_layer = true;
            state.flow_phase = 0;
        } else if floating {
            state.float_layer = Some((2, 1, order));
            state.own_layer = true;
            state.flow_phase = 0;
        } else {
            state.own_layer = false;
        }
        let mut key: Vec<PaintEntry> = state.contexts.to_vec();
        if let Some(layer) = state.positioned_layer {
            key.push(layer);
        }
        if let Some(layer) = state.float_layer {
            key.push(layer);
        }
        let own = state.own_layer;
        key.push((if own { 0 } else { 2 }, if own { 0 } else { state.flow_phase }, if own { 0 } else { order }));
        key.into()
    }

    /// If `el` has a direct non-whitespace text child whose line boxes hold `(x, y)`, returns the
    /// inline-content-phase paint key for that text (CSS 2.1 Appendix E: inline text paints over
    /// non-positioned block descendants' backgrounds).
    fn inline_text_paint_key(
        &self,
        dom: &Dom,
        result: &LayoutResult,
        el: NodeId,
        geometry: &mut HitTestGeometry,
        x: f64,
        y: f64,
        ignore_x: bool,
    ) -> Option<Rc<[PaintEntry]>> {
        let cached = result.hit.borrow().inline_text.get(&el).cloned();
        let entry = match cached {
            Some(v) => v,
            None => {
                let has_first_line_bg = self
                    .style
                    .stylo_pseudo_style(dom, el, &style::selector_parser::PseudoElement::FirstLine, false)
                    .is_some_and(|fl| {
                        let bg = fl.get_background();
                        bg.background_color.resolve_to_absolute(&fl.slow_clone_color()).alpha > 0.0
                            || bg.background_image.0.iter().any(|img| !matches!(img, style::values::computed::Image::None))
                    });
                let mut texts = Vec::new();
                let mut inlines = Vec::new();
                let mut child = dom.first_child(el).ok().flatten();
                while let Some(id) = child {
                    child = dom.next_sibling(id).ok().flatten();
                    if dom.node_type(id) == Ok(crate::NodeType::Text) {
                        if dom.char_data(id).is_ok_and(|d| !d.trim().is_empty()) {
                            texts.push(id);
                        }
                    } else if has_first_line_bg && dom.node_type(id) == Ok(crate::NodeType::Element) {
                        let inline_in_flow = self.style.stylo_style(dom, id).is_some_and(|s| {
                            let b = s.get_box();
                            !b.display.is_none()
                                && b.display.outside() == style::values::specified::box_::DisplayOutside::Inline
                                && !b.position.is_absolutely_positioned()
                                && !b.float.is_floating()
                        });
                        if inline_in_flow && result.get(id).is_some() {
                            inlines.push(id);
                        }
                    }
                }
                let computed = if !has_first_line_bg && texts.is_empty() {
                    None
                } else {
                    Some((has_first_line_bg, texts.into(), inlines.into()))
                };
                result.hit.borrow_mut().inline_text.insert(el, computed.clone());
                computed
            }
        };
        let (has_first_line_bg, texts, inlines) = entry?;
        let contains_pt = |r: &Rect| (ignore_x || (x >= r.x && x < r.x + r.width)) && y >= r.y && y < r.y + r.height;
        let mut hit_text = false;
        let mut first_line_rects: Vec<Rect> = Vec::new();
        let mut min_y = f64::INFINITY;
        for &id in texts.iter() {
            if let Some(tr) = self.text_rect(dom, id) {
                if contains_pt(&tr) {
                    hit_text = true;
                    break;
                }
                min_y = min_y.min(tr.y);
                if has_first_line_bg {
                    first_line_rects.push(tr);
                }
            }
        }
        if !hit_text && has_first_line_bg {
            for &id in inlines.iter() {
                let cr = self.hit_test_client_rect(dom, result, id, geometry);
                min_y = min_y.min(cr.y);
                first_line_rects.push(cr);
            }
            hit_text = first_line_rects.iter().any(|r| r.y <= min_y + 1.0 && contains_pt(r));
        }
        if !hit_text {
            return None;
        }
        let chain = self.paint_chain(dom, result, el);
        let mut key: Vec<PaintEntry> = chain.contexts.to_vec();
        if let Some(layer) = chain.positioned_layer {
            key.push(layer);
        }
        if let Some(layer) = chain.float_layer {
            key.push(layer);
        }
        key.push((2, 2, result.get(el).map_or(0, |b| b.order)));
        Some(key.into())
    }

    /// The paint-order state after `el`'s ancestor chain (up
    /// `parentElement`, itself included): each box of the chain enters a
    /// stacking context, joins a z-auto positioned layer or paints in flow.
    /// Derived from the parent's state, so each element's is computed once
    /// per layout result.
    fn paint_chain(&self, dom: &Dom, result: &LayoutResult, el: NodeId) -> PaintChain {
        // The ancestors without a state yet, nearest first.
        let mut pending = Vec::new();
        let mut cur = Some(el);
        let mut state = loop {
            let Some(node) = cur else { break PaintChain::default() };
            if let Some(chain) = result.hit.borrow().chains.get(&node) {
                break chain.clone();
            }
            pending.push(node);
            // A shadow tree's top-level elements paint within their host; a slotted node within its slot.
            cur = dom.check(node).ok().and_then(|i| paint_parent_element(dom, i)).map(|i| dom.id_of(i));
        };
        let reached_root = cur.is_none();
        for (i, &node) in pending.iter().enumerate().rev() {
            // The chain's first element (no parent element) always starts a context.
            let is_root = reached_root && i == pending.len() - 1;
            if let Some(bounds) = result.get(node) {
                // pyro: the items of a container whose items paint with the inline content.
                let in_items_phase = dom
                    .check(node)
                    .ok()
                    .and_then(|i| paint_parent_element(dom, i))
                    .map(|i| dom.id_of(i))
                    .and_then(|parent| result.get(parent))
                    .is_some_and(|parent| parent.items_in_phases);
                state = self.paint_step(dom, node, bounds.order, is_root, state);
                if in_items_phase && !state.own_layer {
                    state.flow_phase = 2;
                }
            }
            result.hit.borrow_mut().chains.insert(node, state.clone());
        }
        state
    }

    /// [`Self::paint_chain`]'s step for one box.
    fn paint_step(&self, dom: &Dom, node: NodeId, order: u32, is_root: bool, mut state: PaintChain) -> PaintChain {
        // A top-layer element (modal dialog, showing popover) paints above
        // the whole document in its own root context, by its rank in the
        // top layer, whatever its ancestors' stacking contexts. One empty
        // check when the top layer is empty.
        if let Some(rank) = dom.top_layer_rank(node).or_else(|| dom.open_select_picker_rank(node)) {
            state.contexts = Rc::from([(5, rank as i32, 0)].as_slice());
            state.positioned_layer = None;
            state.float_layer = None;
            state.own_layer = true;
            return state;
        }
        let c = self.computed(dom, node);
        let positioned = c.position.is_positioned();
        let floating = !positioned && self.style.stylo_style(dom, node).is_some_and(|s| s.get_box().float.is_floating());
        let flex_or_grid_item = dom
            .parent_element(node)
            .ok()
            .flatten()
            .is_some_and(|parent| matches!(self.computed(dom, parent).display, Display::Flex | Display::Grid));
        let z = if positioned || flex_or_grid_item { c.z_index } else { None };
        let context = is_root
            || matches!(c.position, Position::Fixed | Position::Sticky)
            || z.is_some()
            || c.transformed
            || c.translucent
            || c.isolated;
        if context {
            if !is_root {
                let z = z.unwrap_or(0);
                let layer = match z {
                    z if z < 0 => 1,
                    z if z > 0 => 4,
                    _ => 3,
                };
                let mut contexts = state.contexts.to_vec();
                contexts.push((layer, z, order));
                state.contexts = contexts.into();
            }
            state.positioned_layer = None;
            state.float_layer = None;
            state.own_layer = true;
            state.flow_phase = 0;
        } else if positioned {
            // z-auto positioned boxes group their normal content, but their
            // positioned descendants belong to the enclosing real context.
            state.positioned_layer = Some((3, 0, order));
            state.float_layer = None;
            state.own_layer = true;
            state.flow_phase = 0;
        } else if floating {
            // Non-positioned floats paint in CSS 2.1 §E.2 Step 5 (over non-positioned block
            // backgrounds, under inline content) as pseudo-stacking-contexts.
            state.float_layer = Some((2, 1, order));
            state.own_layer = true;
            state.flow_phase = 0;
        } else {
            state.own_layer = false;
        }
        state
    }

    /// A clip-path clips the element and its descendants, including positioned descendants that
    /// escape an ancestor's overflow clip. An `inset()` of the border box is tested here; any
    /// other clip path (`circle()`, `polygon()`, `path()`, an SVG `<clipPath>`, a rounded inset, a
    /// geometry box), and the `border-shape` or the rounded and shaped (`corner-shape`) corners of
    /// the element itself, and what the `border-shape` of an ancestor that clips its overflow
    /// leaves, are asked of the engine ([`GeometrySource::hit_shape`]), which builds them as they
    /// are painted. Only boxes with such a style ask it. `client_rect` gives a box's client rect
    /// and how far that moved it from the engine's box (`hit_shape` takes the engine's points).
    fn outside_inset_clip_path(
        &self,
        dom: &Dom,
        el: NodeId,
        x: f64,
        y: f64,
        ignore_x: bool,
        no_clip_path: &mut rustc_hash::FxHashSet<NodeId>,
        mut client_rect: impl FnMut(NodeId) -> (Rect, (f64, f64)),
    ) -> bool {
        if no_clip_path.contains(&el) {
            return false;
        }
        use style::values::computed::basic_shape::{BasicShape, ClipPath};
        use style::values::computed::CSSPixelLength;
        use style::values::generics::basic_shape::{GenericBorderShape, ShapeBox, ShapeGeometryBox};

        let rounded = |radius: &style::values::computed::BorderCornerRadius| {
            let hundred = CSSPixelLength::new(100.0);
            radius.0.width.0.resolve(hundred).px() > 0.0 && radius.0.height.0.resolve(hundred).px() > 0.0
        };
        let mut visited = Vec::new();
        let mut current = Some(el);
        while let Some(node) = current {
            if no_clip_path.contains(&node) {
                break;
            }
            visited.push(node);
            if let Some(style) = self.style.stylo_style(dom, node) {
                let mut clip_shape = false;
                match style.slow_clone_clip_path() {
                    ClipPath::None => {}
                    ClipPath::Shape(shape, reference) => {
                        // The default reference box for inset() is the border box.
                        let inset = match &*shape {
                            BasicShape::Rect(inset)
                                if matches!(
                                    reference,
                                    ShapeGeometryBox::ElementDependent | ShapeGeometryBox::ShapeBox(ShapeBox::BorderBox)
                                ) =>
                            {
                                Some(inset)
                            }
                            _ => None,
                        };
                        match inset {
                            Some(inset) => {
                                let rect = client_rect(node).0;
                                let horizontal = CSSPixelLength::new(rect.width as f32);
                                let vertical = CSSPixelLength::new(rect.height as f32);
                                let left = rect.x + inset.rect.3.resolve(horizontal).px() as f64;
                                let right = rect.x + rect.width - inset.rect.1.resolve(horizontal).px() as f64;
                                let top = rect.y + inset.rect.0.resolve(vertical).px() as f64;
                                let bottom = rect.y + rect.height - inset.rect.2.resolve(vertical).px() as f64;
                                if right <= left
                                    || bottom <= top
                                    || y < top
                                    || y > bottom
                                    || (!ignore_x && (x < left || x > right))
                                {
                                    return true;
                                }
                                let round = &inset.round;
                                clip_shape = [&round.top_left, &round.top_right, &round.bottom_right, &round.bottom_left]
                                    .into_iter()
                                    .any(rounded);
                            }
                            None => clip_shape = true,
                        }
                    }
                    ClipPath::Url(_) | ClipPath::Box(_) => clip_shape = true,
                }
                let border = style.get_border();
                let border_shape = !matches!(border.border_shape, GenericBorderShape::None);
                let rounded_corners = [
                    &border.border_top_left_radius,
                    &border.border_top_right_radius,
                    &border.border_bottom_right_radius,
                    &border.border_bottom_left_radius,
                ]
                .into_iter()
                .any(rounded);
                let own_shape = node == el && (border_shape || rounded_corners);
                // An ancestor that clips its overflow at rounded corners (or a `border-shape`) holds
                // its descendants to that shape (css-backgrounds-3 § 5.3): those it clips, not an
                // absolutely positioned one whose containing block lies outside it (`for_each_clip`).
                let overflow_shape = node != el
                    && (border_shape || (rounded_corners && {
                        let mut clips_el = false;
                        self.for_each_clip(dom, el, &mut |clip, _| {
                            clips_el = clip == node;
                            clips_el
                        });
                        clips_el
                    }));
                if (clip_shape || own_shape || overflow_shape) && !ignore_x {
                    if let Some(source) = self.external.as_ref() {
                        use crate::geometry::HitShapeKind;
                        let (_, (dx, dy)) = client_rect(node);
                        let (px, py) = (x - dx, y - dy);
                        let key = crate::snapshot::render_key(node);
                        if (clip_shape && !source.hit_shape(key, HitShapeKind::ClipPath, px, py))
                            || (own_shape && !source.hit_shape(key, HitShapeKind::Own, px, py))
                            || (overflow_shape && !source.hit_shape(key, HitShapeKind::Overflow, px, py))
                        {
                            return true;
                        }
                    }
                }
            }
            current = dom.parent_element(node).ok().flatten();
        }
        no_clip_path.extend(visited);
        false
    }

    /// The element under viewport point (`x`, `y`): the topmost in paint
    /// order of the hit-testable boxes holding the point, as the engine
    /// reports its candidates ([`GeometrySource::hit_candidates`]: a
    /// descent of its tree reaching the boxes that may hold the point and
    /// their ancestors) or, without that, among every box of the document.
    fn element_from_point_impl(&self, dom: &Dom, x: f64, y: f64, ignore_x: bool) -> Option<NodeId> {
        if ignore_x {
            // A whole row of the page: nothing a point index narrows.
            return self.hit_test_descent(dom, x, y, true, false, None);
        }
        let synced = self.synced_geometry_source(dom);
        let cacheable = synced.is_some() && dom.open_select_pickers_empty();
        let hit_gen = |src: Option<&Rc<dyn GeometrySource>>| {
            let g = src.map_or(0, |s| s.hit_generation());
            if g != 0 { g } else { self.syncs.get() }
        };
        let sync_gen = hit_gen(synced);
        if cacheable && self.hit_index.borrow().index.is_some() {
            if let Some((sg, scg, lx, ly, cached)) = self.last_hit.get() {
                if sg == sync_gen && scg == self.scroll_generation && lx == x.to_bits() && ly == y.to_bits() {
                    return cached;
                }
            }
        }
        let result = self.element_from_point_uncached(dom, synced, x, y);
        if cacheable {
            self.last_hit.set(Some((hit_gen(synced), self.scroll_generation, x.to_bits(), y.to_bits(), result)));
        }
        result
    }

    fn element_from_point_uncached(
        &self,
        dom: &Dom,
        synced: Option<&Rc<dyn GeometrySource>>,
        x: f64,
        y: f64,
    ) -> Option<NodeId> {
        // pyro: classic scrollbars: a point in the viewport's scrollbar gutters (outside its
        // scrollport) hits the root element (Chrome).
        if let Some([left, top, right, bottom]) = synced.and_then(|s| s.viewport_gutters()) {
            let (vw, vh) = (self.viewport().width as f64, self.viewport().height as f64);
            let in_viewport = x >= 0.0 && y >= 0.0 && x < vw && y < vh;
            if in_viewport && (x < left || y < top || x >= vw - right || y >= vh - bottom) {
                return dom.document_element(self.document()).ok().flatten();
            }
        }
        // pyro: a `::scroll-button()` or `::scroll-marker` painted on top answers its originating element.
        if let Some(owner) = self.scroll_button_owner_at(dom, x, y) {
            return Some(owner);
        }
        if let Some(owner) = self.scroll_marker_owner_at(dom, x, y) {
            return Some(owner);
        }
        // pyro: so does a running view transition's pseudo-element, which paints over the page.
        if let Some(owner) = self.transition_pseudo_owner_at(dom, x, y) {
            return Some(owner);
        }
        let hit = if let Some(index) = self.hit_index_for(dom, false) {
            self.hit_test_indexed(dom, &index, x, y, false, None)
        } else {
            let started = std::time::Instant::now();
            let hit = self.hit_test_descent(dom, x, y, false, false, None);
            let took = started.elapsed();
            let mut state = self.hit_index.borrow_mut();
            state.rented += took;
            state.rented_since_build += took;
            state.descent_cost.record(took);
            state.bought_unseen = 0;
            hit
        };
        // pyro: a point directly on an open `<select>`'s `::picker(select)` box (not on an
        // element inside it or in a top-layer dialog/popover) hits the `<select>`.
        if let Some(owner) = self.open_picker_background_hit(dom, x, y, hit) {
            return Some(owner);
        }
        if let Some(owner) = self.list_marker_owner_at(dom, x, y) {
            let hit_is_ancestor = hit.is_none_or(|h| {
                let mut cur = dom.parent_element(owner).ok().flatten();
                while let Some(anc) = cur {
                    if anc == h {
                        return true;
                    }
                    cur = dom.parent_element(anc).ok().flatten();
                }
                false
            });
            if hit_is_ancestor {
                return Some(owner);
            }
        }
        if let Some(owner) = self.interest_button_owner_at(dom, x, y) {
            let hit_is_ancestor = hit.is_none_or(|h| {
                if h == owner {
                    return true;
                }
                let mut cur = dom.parent_element(owner).ok().flatten();
                while let Some(anc) = cur {
                    if anc == h {
                        return true;
                    }
                    cur = dom.parent_element(anc).ok().flatten();
                }
                false
            });
            if hit_is_ancestor {
                return Some(owner);
            }
        }
        hit
    }

    /// pyro: every hit-testable element whose box holds viewport point (`x`, `y`), topmost in
    /// paint order first (Chrome's list-based hit test behind `elementsFromPoint`): the
    /// candidates [`Layout::element_from_point_impl`] selects from, by the same path (the
    /// viewport's scrollbar gutters hit the root; an index when there is one, else a descent).
    /// An SVG graphic is listed with its SVG ancestors up to its outer `svg`. The first is
    /// `element_from_point_impl`'s hit.
    fn hits_from_point(&self, dom: &Dom, x: f64, y: f64) -> Vec<NodeId> {
        if let Some([left, top, right, bottom]) = self.synced_geometry_source(dom).and_then(|s| s.viewport_gutters()) {
            let (vw, vh) = (self.viewport().width as f64, self.viewport().height as f64);
            let in_viewport = x >= 0.0 && y >= 0.0 && x < vw && y < vh;
            if in_viewport && (x < left || y < top || x >= vw - right || y >= vh - bottom) {
                return dom.document_element(self.document()).ok().flatten().into_iter().collect();
            }
        }
        let mut hits = Vec::new();
        // (The descent is not timed here: its price feeds the index's, for single hits.)
        match self.hit_index_for(dom, false) {
            Some(index) => self.hit_test_indexed(dom, &index, x, y, false, Some(&mut hits)),
            None => self.hit_test_descent(dom, x, y, false, false, Some(&mut hits)),
        };
        let mut out = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for hit in hits {
            for el in hit.chain {
                // Pseudo-elements resolve to their originating element and can
                // reappear across z-index boundaries (e.g. ::before above an
                // intervening sibling), while distinct DOM hit boxes shouldn't
                // duplicate the same SVG/CSS element.
                if (hit.is_pseudo || seen.insert(el)) && out.last() != Some(&el) {
                    out.push(el);
                }
            }
        }
        // pyro: a `::scroll-button()` or `::scroll-marker` painted on top: its originating element comes first.
        if let Some(owner) = self.scroll_button_owner_at(dom, x, y) {
            out.retain(|&el| el != owner);
            out.insert(0, owner);
        }
        if let Some(owner) = self.scroll_marker_owner_at(dom, x, y) {
            out.retain(|&el| el != owner);
            out.insert(0, owner);
        }
        if let Some(owner) = self.transition_pseudo_owner_at(dom, x, y) {
            out.retain(|&el| el != owner);
            out.insert(0, owner);
        }
        out
    }

    /// pyro: the originating element of the view-transition pseudo-element a running transition
    /// paints over viewport point (`x`, `y`) ([`GeometrySource::transition_pseudo_owner_at`]): a
    /// pseudo-element's box is no element's, so the element boxes this hit test reads cannot see it
    /// (WPT css-view-transitions `hit-test-pseudo-element-element-from-point`, `scoped/hit-test-vt-overlay`).
    /// `None` at once when no transition is running.
    fn transition_pseudo_owner_at(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?;
        let (sx, sy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let key = source.transition_pseudo_owner_at(x + sx, y + sy)?;
        crate::geometry::node_of(dom, key).filter(|&owner| !self.style.is_inert(dom, owner))
    }

    /// pyro: collects CSS Painting API (`paint()`) invocation requests from the synced layout.
    pub fn paint_worklet_requests(
        &self,
        dom: &Dom,
        input_properties: &rustc_hash::FxHashMap<String, Vec<String>>,
    ) -> Vec<crate::geometry::PaintWorkletRequest> {
        let Some(source) = self.synced_geometry_source(dom) else {
            return Vec::new();
        };
        source.paint_worklet_requests(dom, input_properties)
    }

    /// pyro: synced layout page id for collecting CSS Layout API snapshots.
    pub fn synced_page_id(&self, dom: &Dom) -> Option<u64> {
        self.synced_geometry_source(dom).and_then(|s| s.page_id())
    }

    /// pyro: render keys of elements in `dom` using CSS Layout API (`display: layout(...)`).
    pub fn layout_worklet_keys(&self, dom: &Dom) -> Vec<u64> {
        self.synced_geometry_source(dom)
            .map(|s| s.layout_worklet_keys())
            .unwrap_or_default()
    }

    /// pyro: the originating element of the `::scroll-button()` the engine paints on top at
    /// viewport point (`x`, `y`) ([`GeometrySource::scroll_button_owner_at`]): the button's box
    /// is no element's, so the element boxes this hit test reads cannot put it over the
    /// element's content or another element (WPT css-overflow `scroll-button-elementFromPoint`).
    fn scroll_button_owner_at(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?;
        let (sx, sy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let key = source.scroll_button_owner_at(x + sx, y + sy)?;
        // (The engine's hit test does not know inertness: an inert scroller's button is not hit.)
        crate::geometry::node_of(dom, key).filter(|&owner| !self.style.is_inert(dom, owner))
    }

    fn list_marker_owner_at(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?;
        let (sx, sy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let key = source.list_marker_owner_at(x + sx, y + sy)?;
        crate::geometry::node_of(dom, key).filter(|&owner| !self.style.is_inert(dom, owner))
    }

    fn interest_button_owner_at(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?;
        let (sx, sy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let key = source.interest_button_owner_at(x + sx, y + sy)?;
        crate::geometry::node_of(dom, key).filter(|&owner| !self.style.is_inert(dom, owner))
    }

    /// pyro: the originating element of the `::scroll-marker` the engine paints on top at
    /// viewport point (`x`, `y`) ([`GeometrySource::scroll_marker_at`]): the marker's box
    /// is no element's, so the element boxes this hit test reads cannot see it
    /// (WPT css-overflow `scroll-marker-elementFromPoint`, `scroll-marker-click-remove-crash`).
    fn scroll_marker_owner_at(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?;
        let (sx, sy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let (key, _) = source.scroll_marker_at(x + sx, y + sy)?;
        // Inertness of the marker's group was already checked by `marker_hit`; a marker whose
        // originating element is inert is still hit-testable when its group is not.
        crate::geometry::node_of(dom, key)
    }

    /// [`Layout::hits_from_point`] from the index, built now if this layout has none yet (tests).
    #[doc(hidden)]
    pub fn elements_from_point_indexed(&self, dom: &Dom, x: f64, y: f64) -> Vec<NodeId> {
        let mut hits = Vec::new();
        if let Some(index) = self.hit_index_for(dom, true) {
            self.hit_test_indexed(dom, &index, x, y, false, Some(&mut hits));
        }
        hits.into_iter().flat_map(|hit| hit.chain).collect()
    }

    /// [`Layout::hits_from_point`] by a descent of the engine's tree (tests).
    #[doc(hidden)]
    pub fn elements_from_point_descent(&self, dom: &Dom, x: f64, y: f64) -> Vec<NodeId> {
        let mut hits = Vec::new();
        self.hit_test_descent(dom, x, y, false, false, Some(&mut hits));
        hits.into_iter().flat_map(|hit| hit.chain).collect()
    }

    /// The index of the current layout and scroll position, when there is
    /// one or it is time to build one (`force`: now).
    ///
    /// An index answers any point but reads every box of the document
    /// once, and lives until the next change of the layout or of a scroll
    /// offset; a descent of the engine's tree answers one point and reads
    /// the boxes on its way, with a fixed cost of its own (its candidates'
    /// boxes, paint order and clips are worked out per test). Which is
    /// cheaper depends on the size of the document and on how many tests
    /// come before the next change, which is not known. So, by what each
    /// last took on this document:
    ///
    /// - an index that builds in no more time than one descent takes is
    ///   built at the first test of every layout (a small document: a
    ///   click handler writing to the DOM between clicks costs a build per
    ///   click, less than the descents it replaces);
    /// - otherwise the descents answer until those of this layout have
    ///   cost as much as an index, and then it is built: never more than
    ///   twice the best choice, whatever the page does. A large page that
    ///   changes between pointer events keeps descending; one clicked or
    ///   moved over as it stands is indexed after a few tests.
    ///
    /// The first index of a document is built at the second test of a
    /// layout (its price is not known before). The answer is the same by
    /// either path: only the cost depends on the clock.
    ///
    /// Each choice stops the other path being timed, so a price that was
    /// wrong or has changed would stand for the life of the document. Both
    /// are therefore taken again at a bounded cost: a descent answers the
    /// first test of every [`Self::HIT_DESCENT_EVERY`]th layout in a row
    /// that would be indexed at once, and an index is built when the
    /// descents since the last one have cost [`Self::HIT_BUILD_AFTER`]
    /// times its price (see also [`CostEstimate`]).
    const HIT_DESCENT_EVERY: u32 = 32;
    const HIT_BUILD_AFTER: u32 = 16;

    fn hit_index_for(&self, dom: &Dom, force: bool) -> Option<Rc<HitIndex>> {
        self.synced_geometry_source(dom)?;
        let syncs = self.syncs.get();
        let epoch = (syncs, self.scroll_generation);
        let sync_el = (syncs, self.element_scroll_gen);
        {
            let mut state = self.hit_index.borrow_mut();
            // Scroll-invariant indexes survive window scrolling without rebuilding.
            if state.sync_and_el_scroll == Some(sync_el) {
                let reusable = state
                    .index
                    .as_ref()
                    .filter(|index| index.scroll_invariant || state.epoch == Some(epoch))
                    .cloned();
                if let Some(index) = reusable {
                    state.epoch = Some(epoch);
                    return Some(index);
                }
            }
            if state.epoch != Some(epoch) {
                state.epoch = Some(epoch);
                state.sync_and_el_scroll = None;
                state.index = None;
                state.tests = 0;
                state.rented = std::time::Duration::ZERO;
            }
            if let Some(index) = &state.index {
                return Some(index.clone());
            }
            state.tests += 1;
            let buy = match state.build_cost.get() {
                None => state.tests >= 2,
                Some(build) if state.tests == 1 && state.descent_cost.get().is_some_and(|descent| build <= descent) => {
                    state.bought_unseen += 1;
                    state.bought_unseen < Self::HIT_DESCENT_EVERY
                }
                Some(build) => state.rented >= build || state.rented_since_build >= build * Self::HIT_BUILD_AFTER,
            };
            if !force && !buy {
                return None;
            }
        }
        let started = std::time::Instant::now();
        let index = Rc::new(self.build_hit_index(dom));
        let mut state = self.hit_index.borrow_mut();
        state.build_cost.record(started.elapsed());
        state.rented_since_build = std::time::Duration::ZERO;
        state.builds += 1;
        state.sync_and_el_scroll = Some(sync_el);
        state.index = Some(index.clone());
        Some(index)
    }

    /// Reads every box of the document into a [`HitIndex`].
    fn build_hit_index(&self, dom: &Dom) -> HitIndex {
        let result = self.layout_result(dom);
        // As `hit_test_scan` sets up, for the life of the index.
        let mut geometry = HitTestGeometry {
            has_element_scroll: self.element_scroll.values().any(|&(x, y)| x != 0 || y != 0),
            has_sticky: self.external.as_ref().is_some_and(|source| source.has_sticky()),
            has_anchor_sources: self.external.as_ref().is_some_and(|source| source.has_anchor_sources()),
            has_fragments: self.external.as_ref().is_some_and(|source| source.has_fragmented_boxes()),
            rects_window_scroll: self.window_scroll,
            ..Default::default()
        };
        let may_pseudo = self.style.may_have_generated_before_after(dom);
        let has_open_picker = !dom.open_select_pickers_empty();
        let sorted_fallback: Vec<NodeId>;
        let ordered_els: &[NodeId] = if result.order_sorted && result.order.len() == result.boxes.len() {
            &result.order
        } else {
            let mut order: Vec<(u32, NodeId)> = result.boxes.iter().map(|(&el, b)| (b.order, el)).collect();
            order.sort_unstable_by_key(|&(order, _)| order);
            sorted_fallback = order.into_iter().map(|(_, el)| el).collect();
            &sorted_fallback
        };
        let mut els = Vec::with_capacity(ordered_els.len());
        let mut rects = Vec::with_capacity(ordered_els.len());
        let source = self.external.as_ref();
        let (wsx, wsy) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
        let simple_rects = !geometry.has_element_scroll
            && !geometry.has_sticky
            && !geometry.has_anchor_sources
            && !self.nested_frame;
        let mut has_fixed = false;
        for &el in ordered_els {
            let b = &result.boxes[&el];
            has_fixed |= b.fixed;
            let b_rect = b.rect;
            if !(b_rect.width <= 0.0 && b_rect.height <= 0.0) {
                let r = if simple_rects
                    && !b.fixed
                    && dom.n(el.idx).element().is_some_and(|e| e.name.ns != markup5ever::ns!(svg))
                {
                    Rect { x: b_rect.x - wsx, y: b_rect.y - wsy, width: b_rect.width, height: b_rect.height }
                } else {
                    self.hit_test_client_rect(dom, &result, el, &mut geometry)
                };
                // A rect no point is inside of (see `HitIndex::holds`).
                if !(r.x.is_nan()
                    || r.y.is_nan()
                    || r.width.is_nan()
                    || r.height.is_nan()
                    || r.width < 0.0
                    || r.height < 0.0)
                {
                    let mut pushed_fragments = false;
                    if geometry.has_fragments {
                        let fragments = geometry
                            .fragments
                            .entry(el)
                            .or_insert_with(|| {
                                let source = self.external.as_ref()?;
                                let pieces = source.element_fragments(crate::snapshot::render_key(el))?;
                                let (dx, dy) = (r.x - b_rect.x, r.y - b_rect.y);
                                Some(
                                    pieces
                                        .iter()
                                        .map(|&[x, y, w, h]| Rect { x: x + dx, y: y + dy, width: w, height: h })
                                        .collect(),
                                )
                            })
                            .clone();
                        if let Some(frags) = fragments {
                            for frag in &*frags {
                                if !frag.x.is_nan() && !frag.y.is_nan() && frag.width >= 0.0 && frag.height >= 0.0 {
                                    els.push(el);
                                    rects.push(*frag);
                                }
                            }
                            pushed_fragments = true;
                        }
                    }
                    if !pushed_fragments {
                        els.push(el);
                        rects.push(r);
                        if r.width == 0.0 || r.height == 0.0 {
                            for &text in &*self.overflowing_text_hits(el, b_rect, r, &mut geometry) {
                                els.push(el);
                                rects.push(text);
                            }
                        }
                    }
                }
            }
            if may_pseudo || has_open_picker {
                for which in [1u8, 2u8, 3u8] {
                    if which < 3 && !may_pseudo {
                        continue;
                    }
                    if which == 3 && (!has_open_picker || !dom.is_select_picker_open(el)) {
                        continue;
                    }
                    if source.is_some_and(|s| {
                        s.element_box(crate::snapshot::pseudo_render_key(el, which))
                            .is_some_and(|pb| pb.width > 0.0 && pb.height > 0.0)
                    }) {
                        if let Some(prect) = self.pseudo_client_rect(dom, el, which) {
                            els.push(el);
                            rects.push(prect);
                        }
                    }
                }
            }
        }
        let scroll_invariant = !geometry.has_sticky && !has_fixed && !geometry.has_anchor_sources;
        let grid = HitGrid::new(&rects);
        HitIndex {
            result,
            geometry: RefCell::new(geometry),
            els,
            rects,
            grid,
            built_window_scroll: self.window_scroll,
            scroll_invariant,
        }
    }

    /// [`Layout::element_from_point_impl`] from `index`: the boxes of the
    /// point's cell holding the point, in tree order, are the candidates
    /// of the same selection as the scan's and the descent's.
    fn hit_test_indexed(
        &self,
        dom: &Dom,
        index: &HitIndex,
        x: f64,
        y: f64,
        ignore_pointer_events: bool,
        all: Option<&mut Vec<ListHit>>,
    ) -> Option<NodeId> {
        let qx = x + (self.window_scroll.0 - index.built_window_scroll.0) as f64;
        let qy = y + (self.window_scroll.1 - index.built_window_scroll.1) as f64;
        let candidates = index
            .grid
            .candidates(qx, qy)
            .filter(|&i| HitIndex::holds(&index.rects[i as usize], qx, qy))
            .map(|i| index.els[i as usize]);
        let mut geom = index.geometry.borrow_mut();
        if geom.rects_window_scroll != self.window_scroll {
            geom.rects.clear();
            geom.rects_window_scroll = self.window_scroll;
        }
        geom.ignore_pointer_events = ignore_pointer_events;
        self.hit_select(dom, &index.result, candidates, x, y, false, &mut geom, all)
    }

    /// `document.elementFromPoint(x, y)` answered from the index, built
    /// now if this layout has none yet (tests).
    #[doc(hidden)]
    pub fn element_from_point_indexed(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let index = self.hit_index_for(dom, true)?;
        self.hit_test_indexed(dom, &index, x, y, false, None)
    }

    /// `document.elementFromPoint(x, y)` answered by a descent of the
    /// engine's tree, whether or not there is an index (tests).
    #[doc(hidden)]
    pub fn element_from_point_descent(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        self.hit_test_descent(dom, x, y, false, false, None)
    }

    /// How many hit-test indexes were built so far, and whether the current
    /// layout has one (tests).
    #[doc(hidden)]
    pub fn hit_index_stats(&self, dom: &Dom) -> (u64, bool) {
        self.synced_geometry_source(dom);
        let state = self.hit_index.borrow();
        let current = state.index.as_ref().is_some_and(|idx| {
            state.epoch == Some((self.syncs.get(), self.scroll_generation))
                || (idx.scroll_invariant && state.sync_and_el_scroll == Some((self.syncs.get(), self.element_scroll_gen)))
        });
        (state.builds, current)
    }

    /// The hit test by the engine's candidates (see
    /// [`Layout::element_from_point_impl`]).
    fn hit_test_descent(
        &self,
        dom: &Dom,
        x: f64,
        y: f64,
        ignore_x: bool,
        ignore_pointer_events: bool,
        all: Option<&mut Vec<ListHit>>,
    ) -> Option<NodeId> {
        let source = self.synced_geometry_source(dom)?.clone();
        let has_element_scroll = self.element_scroll.values().any(|&(x, y)| x != 0 || y != 0);
        let sticky = self.sticky_map(dom);
        let has_sticky = !sticky.is_empty();
        let has_fragments = source.has_fragmented_boxes();
        let has_anchor_sources = source.has_anchor_sources();
        let geometry = RefCell::new(HitTestGeometry {
            has_element_scroll,
            has_sticky,
            has_anchor_sources,
            has_fragments,
            ignore_pointer_events,
            ..Default::default()
        });
        let probe =
            HitProbe { x, y, ignore_x, window_scroll: (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
        // How far this document moves an element's box from where the
        // engine laid it out: its scrolled ancestors' offsets, less its
        // sticky ancestors' (the same as `hit_test_client_rect` applies).
        let offset = |key: u64| -> (f64, f64) {
            let Some(el) = node_of(dom, key) else { return (0.0, 0.0) };
            let (dx, dy) = match has_element_scroll {
                true => self.hit_test_scroll_offset(dom, el, &mut geometry.borrow_mut().scroll_offsets),
                false => (0.0, 0.0),
            };
            let (kx, ky) = self.sticky_shift_in(dom, &sticky, el);
            let (ax, ay) = if has_anchor_sources { self.anchor_shift(dom, el) } else { (0.0, 0.0) };
            (dx - kx - ax, dy - ky - ay)
        };
        let mut shifted: Vec<u64> = Vec::new();
        if has_element_scroll {
            shifted.extend(self.scrolled_elements().into_iter().map(|(key, _)| key));
        }
        shifted.extend(sticky.keys().map(|&el| crate::snapshot::render_key(el)));
        let Some(visits) = source.hit_candidates(&probe, &offset, &shifted) else {
            return self.hit_test_scan(dom, x, y, ignore_x, ignore_pointer_events, all);
        };
        let (document_width, document_height) = source.document_size().unwrap_or((0.0, 0.0));
        let mut result =
            LayoutResult { document_width, document_height, sticky: (*sticky).clone(), ..LayoutResult::default() };
        // Tree order: an element's ancestors are in before it.
        for v in &visits {
            if let Some(el) = node_of(dom, v.key) {
                result.insert_box(dom, el, LayoutBox::from_external(&v.bounds, v.order));
            }
        }
        // The topmost modal dialog's box, for the fallback below.
        if let Some(m) = dom.topmost_modal_for(self.document()) {
            if !result.boxes.contains_key(&m) {
                if let Some(b) = self.layout_box(dom, m) {
                    result.insert_box(dom, m, b);
                }
            }
        }
        let candidates: Vec<NodeId> = visits.iter().filter(|v| v.hit).filter_map(|v| node_of(dom, v.key)).collect();
        let mut geometry = geometry.into_inner();
        self.hit_select(dom, &result, candidates.into_iter(), x, y, ignore_x, &mut geometry, all)
    }

    /// [`Layout::element_from_point_impl`] over every box of the document
    /// (the whole document's geometry is read).
    fn hit_test_scan(
        &self,
        dom: &Dom,
        x: f64,
        y: f64,
        ignore_x: bool,
        ignore_pointer_events: bool,
        all: Option<&mut Vec<ListHit>>,
    ) -> Option<NodeId> {
        let result = self.layout_result(dom);
        let mut geometry = HitTestGeometry {
            has_element_scroll: self.element_scroll.values().any(|&(x, y)| x != 0 || y != 0),
            has_sticky: self.external.as_ref().is_some_and(|source| source.has_sticky()),
            has_anchor_sources: self.external.as_ref().is_some_and(|source| source.has_anchor_sources()),
            has_fragments: self.external.as_ref().is_some_and(|source| source.has_fragmented_boxes()),
            ignore_pointer_events,
            ..Default::default()
        };
        if result.order_sorted && result.order.len() == result.boxes.len() {
            self.hit_select(dom, &result, result.order.iter().copied(), x, y, ignore_x, &mut geometry, all)
        } else {
            let mut boxes: Vec<NodeId> = result.boxes.keys().copied().collect();
            boxes.sort_by_key(|el| result.boxes[el].order);
            self.hit_select(dom, &result, boxes.into_iter(), x, y, ignore_x, &mut geometry, all)
        }
    }

    fn overflowing_text_hits(&self, el: NodeId, border: Rect, client: Rect, geometry: &mut HitTestGeometry) -> Rc<[Rect]> {
        geometry.text_hits.entry(el).or_insert_with(|| {
            let pieces = self.external.as_ref().map(|source| source.overflowing_text_hits(
                crate::snapshot::render_key(el), [border.x, border.y, border.width, border.height],
            )).unwrap_or_default();
            pieces.into_iter().map(|[x, y, width, height]| Rect {
                x: x + (client.x - border.x), y: y + (client.y - border.y), width, height,
            }).collect()
        }).clone()
    }

    /// `document.elementFromPoint(x, y)` answered from every box of the
    /// document instead of the engine's candidates: the reference the
    /// descent is checked against (tests).
    #[doc(hidden)]
    pub fn element_from_point_scan(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        self.hit_test_scan(dom, x, y, false, false, None)
    }

    /// [`Layout::element_from_vertical_point`] answered from every box of
    /// the document (tests).
    #[doc(hidden)]
    pub fn element_from_vertical_point_scan(&self, dom: &Dom, y: f64) -> Option<NodeId> {
        self.hit_test_scan(dom, 0.0, y, true, false, None)
    }

    /// The topmost hit-testable box among `candidates` (in tree order)
    /// holding the point, in paint order; else the topmost modal dialog
    /// (everything outside it is inert: the point hits its `::backdrop`).
    ///
    /// pyro: with `all`, every hit-testable box holding the point is put there too, topmost
    /// first by the same rule (`elementsFromPoint`); the single hit skips the candidates that
    /// cannot beat its best so far, so does not.
    #[allow(clippy::too_many_arguments)]
    fn hit_select(
        &self,
        dom: &Dom,
        result: &LayoutResult,
        candidates: impl Iterator<Item = NodeId>,
        x: f64,
        y: f64,
        ignore_x: bool,
        geometry: &mut HitTestGeometry,
        mut all: Option<&mut Vec<ListHit>>,
    ) -> Option<NodeId> {
        let inside = |r: &Rect| (ignore_x || (x >= r.x && x < r.x + r.width)) && y >= r.y && y < r.y + r.height;
        let mut best: Option<(Rc<[PaintEntry]>, NodeId)> = None;
        let mut best_depth: Option<(u64, f64)> = None;
        let source = self.external.as_ref().filter(|s| s.active());
        let may_pseudo = self.style.may_have_generated_before_after(dom);
        let has_open_picker = !dom.open_select_pickers_empty();
        let euler_guard = (dom.shadow_root_count() == 0)
            .then(|| dom.euler_cache.try_borrow().ok())
            .flatten();
        let tv = dom.tree_version();
        let doc_idx = self.document().idx;
        let euler = euler_guard
            .as_deref()
            .and_then(|opt| opt.as_ref())
            .filter(|w| w.root == doc_idx && w.tree_version == tv);
        let contains = |a: NodeId, b: NodeId| -> bool {
            if let Some(w) = euler {
                w.is_inclusive_ancestor(a, b)
            } else {
                dom.shadow_including_contains(a, b)
            }
        };
        // pyro: the elements a running view transition paints as pseudo-elements instead of
        // themselves are not painted, so not hit, nor is what they contain (none: no transition).
        let unpainted: Vec<NodeId> = self
            .external
            .as_ref()
            .map(|source| source.transition_hidden_elements())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|key| node_of(dom, key))
            .collect();
        for el in candidates {
            let Some(b) = result.get(el) else { continue };
            if !unpainted.is_empty() && unpainted.iter().any(|&hidden| contains(hidden, el)) {
                continue;
            }
            let visible = match source.and_then(|s| s.element_displayed(crate::snapshot::render_key(el))) {
                Some(v) => v,
                None => self.is_visible(dom, el),
            };
            if b.hidden || !visible {
                continue;
            }
            let svg_viewport = !ignore_x && dom.element(el).is_ok_and(|e| {
                e.name.ns == markup5ever::ns!(svg) && e.name.local == local_name!("svg")
            });
            let (r, hit) = if b.rect.width <= 0.0 && b.rect.height <= 0.0 {
                (Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, false)
            } else {
                let r = self.hit_test_client_rect(dom, result, el, geometry);
                // A box split into fragments (columns, repeated table headers/footers) is hit in one
                // of them; repeated sections can fall outside `b.rect`, so resolve fragments first.
                let fragments = if geometry.has_fragments {
                    geometry
                        .fragments
                        .entry(el)
                        .or_insert_with(|| {
                            let source = self.external.as_ref()?;
                            let pieces = source.element_fragments(crate::snapshot::render_key(el))?;
                            let (dx, dy) = (r.x - b.rect.x, r.y - b.rect.y);
                            Some(
                                pieces
                                    .iter()
                                    .map(|&[x, y, w, h]| Rect { x: x + dx, y: y + dy, width: w, height: h })
                                    .collect(),
                            )
                        })
                        .clone()
                } else {
                    None
                };
                // (Nor is a box a line clamp discarded: `ExternalBox::hidden`.)
                let hit = match fragments.as_ref() {
                    Some(f) => f.iter().any(|frag| inside(frag)),
                    None => {
                        inside(&r)
                            || ((r.width == 0.0 || r.height == 0.0)
                                && self.overflowing_text_hits(el, b.rect, r, geometry).iter().any(inside))
                    }
                };
                (r, hit)
            };
            let pseudo_hit = !hit
                && !ignore_x
                && !svg_viewport
                && (may_pseudo || has_open_picker)
                && [1u8, 2u8, 3u8].into_iter().any(|which| {
                    (which != 3 || (has_open_picker && dom.is_select_picker_open(el)))
                        && (which == 3 || may_pseudo)
                        && self.pseudo_client_rect(dom, el, which).is_some_and(|pr| inside(&pr))
                });
            if !hit && !pseudo_hit {
                continue;
            }
            if hit {
                let self_hit = geometry.ignore_pointer_events || self.style.is_hit_testable(dom, el);
                if self_hit || (svg_viewport && !self.computed(dom, el).inert) {
                    let skip_table = self.style.computed(dom, el).is_some_and(|c| c.box_kind == crate::style::BoxKind::TableColumn)
                        || self.is_table_row_box(dom, el);
                    if !skip_table {
                        let mut plane_depth = None;
                        let mut plane_inside = true;
                        if !ignore_x && b.layout_origin.is_some() && b.rect.width > 0.0 && b.rect.height > 0.0 {
                            if let Some(plane) = self.external.as_ref().and_then(|source| {
                                source.hit_plane(crate::snapshot::render_key(el), x - (r.x - b.rect.x), y - (r.y - b.rect.y))
                            }) {
                                plane_inside = plane.inside;
                                plane_depth = plane.depth;
                            }
                        }
                        let mut no_clip = std::mem::take(&mut geometry.no_clip_path);
                        let outside_clip = self.outside_inset_clip_path(dom, el, x, y, ignore_x, &mut no_clip, |node| {
                            let rect = self.hit_test_client_rect(dom, result, node, geometry);
                            let moved = result.get(node).map_or((0.0, 0.0), |b| (rect.x - b.rect.x, rect.y - b.rect.y));
                            (rect, moved)
                        });
                        geometry.no_clip_path = no_clip;
                        if plane_inside && !outside_clip {
                            let mut key = self.paint_key(dom, result, el);
                            if self_hit && !svg_viewport {
                                if let Some(tkey) = self.inline_text_paint_key(dom, result, el, geometry, x, y, ignore_x) {
                                    if tkey > key {
                                        key = tkey;
                                    }
                                }
                            }
                            let mut wins = true;
                            if let (None, Some((top_key, top_node))) = (&all, &best) {
                                wins = match depth_over(plane_depth, best_depth) {
                                    Some(over) => over,
                                    None => {
                                        let same_layer = same_paint_layer(&key, top_key);
                                        !(same_layer && contains(el, *top_node))
                                            && (*top_key <= key || (same_layer && contains(*top_node, el)))
                                    }
                                };
                            }
                            if wins {
                                let clipped = self.hit_test_clips(dom, result, el).iter().any(|&(a, clips)| {
                                    let Some(ab) = result.get(a) else {
                                        return false;
                                    };
                                    let ar = self.hit_test_client_rect(dom, result, a, geometry);
                                    let clip_rect = self.apply_overflow_clip_margin(dom, a, ar, ar, ab);
                                    let out_x = clips.x && !ignore_x && (x < clip_rect.x || x > clip_rect.x + clip_rect.width);
                                    let out_y = clips.y && (y < clip_rect.y || y > clip_rect.y + clip_rect.height);
                                    out_x || out_y
                                });
                                if !clipped {
                                    let svg_probe = svg_viewport.then(|| {
                                        let left = b.border[LEFT] + b.padding[LEFT];
                                        let top = b.border[TOP] + b.padding[TOP];
                                        let viewport = self.nested_svg_root_viewport(dom, el).unwrap_or((
                                            b.client_width - b.padding[LEFT] - b.padding[RIGHT],
                                            b.client_height - b.padding[TOP] - b.padding[BOTTOM],
                                        ));
                                        let text = self.text_cells.as_deref().map(|source| crate::svg_geometry::TextHit { source, layout: self });
                                        (viewport, x - r.x - left, y - r.y - top, text)
                                    });
                                    let target = svg_probe.as_ref().and_then(|(viewport, px, py, text)| {
                                        crate::svg_geometry::hit_test(dom, &self.style, el, *viewport, *px, *py, text.as_ref())
                                    });
                                    if let Some(list) = all.as_deref_mut() {
                                        let mut chain = Vec::new();
                                        if let Some((viewport, px, py, text)) = svg_probe.as_ref().filter(|_| target.is_some()) {
                                            let graphics = crate::svg_geometry::hit_test_all(dom, &self.style, el, *viewport, *px, *py, text.as_ref());
                                            for (i, n) in graphics.into_iter().enumerate() {
                                                if (i == 0 || self.style.is_hit_testable(dom, n)) && !chain.contains(&n) {
                                                    chain.push(n);
                                                }
                                            }
                                        }
                                        if self_hit || target == Some(el) {
                                            chain.push(el);
                                        }
                                        if !chain.is_empty() {
                                            let at = list
                                                .iter()
                                                .position(|e| {
                                                    if let Some(over) = depth_over(plane_depth, e.depth) {
                                                        return over;
                                                    }
                                                    let same_layer = same_paint_layer(&key, &e.key);
                                                    !(same_layer && dom.shadow_including_contains(el, e.el))
                                                        && (key >= e.key || (same_layer && dom.shadow_including_contains(e.el, el)))
                                                })
                                                .unwrap_or(list.len());
                                            list.insert(at, ListHit { key: key.clone(), el, chain, is_pseudo: false, depth: plane_depth });
                                        }
                                    }
                                    if let Some(target) = target.or_else(|| self_hit.then_some(el)) {
                                        best = Some((key, target));
                                        best_depth = plane_depth;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !ignore_x && !svg_viewport {
                for (which, pseudo) in [
                    (1u8, style::selector_parser::PseudoElement::Before),
                    (2u8, style::selector_parser::PseudoElement::After),
                    (3u8, style::selector_parser::PseudoElement::PickerSelect),
                ] {
                    if pseudo == style::selector_parser::PseudoElement::PickerSelect
                        && !dom.is_select_picker_open(el)
                    {
                        continue;
                    }
                    let Some(prect) = self.pseudo_client_rect(dom, el, which) else { continue };
                    if !inside(&prect) {
                        continue;
                    }
                    let generated_only = pseudo == style::selector_parser::PseudoElement::PickerSelect;
                    let Some(pstyle) = self.style.stylo_pseudo_style(dom, el, &pseudo, generated_only) else { continue };
                    if self.style.is_inert(dom, el)
                        || pstyle.get_inherited_ui().interactivity == style::values::specified::ui::Interactivity::Inert
                        || pstyle.get_inherited_ui().pointer_events == style::computed_values::pointer_events::T::None
                        || pstyle.get_inherited_box().visibility != style::computed_values::visibility::T::Visible
                    {
                        continue;
                    }
                    let pkey = if pseudo == style::selector_parser::PseudoElement::PickerSelect {
                        self.paint_key(dom, result, el)
                    } else {
                        self.pseudo_paint_key(dom, result, el, b.order, &pstyle)
                    };
                    if let Some(list) = all.as_deref_mut() {
                        let at = list
                            .iter()
                            .position(|e| {
                                if let Some(over) = depth_over(None, e.depth) {
                                    return over;
                                }
                                let same_layer = same_paint_layer(&pkey, &e.key);
                                !(same_layer && dom.shadow_including_contains(el, e.el))
                                    && (pkey >= e.key || (same_layer && dom.shadow_including_contains(e.el, el)))
                            })
                            .unwrap_or(list.len());
                        list.insert(at, ListHit { key: pkey.clone(), el, chain: vec![el], is_pseudo: true, depth: None });
                    } else {
                        let wins = match &best {
                            None => true,
                            Some((top_key, top_node)) => match depth_over(None, best_depth) {
                                Some(over) => over,
                                None => {
                                    let same_layer = same_paint_layer(&pkey, top_key);
                                    !(same_layer && dom.shadow_including_contains(el, *top_node))
                                        && (pkey >= *top_key || (same_layer && dom.shadow_including_contains(*top_node, el)))
                                }
                            },
                        };
                        if wins {
                            best = Some((pkey, el));
                            best_depth = None;
                        }
                    }
                }
            }
        }
        // Outside the topmost modal dialog everything is inert: the point
        // hits the dialog's ::backdrop, whose events go to the dialog. A
        // `::backdrop { display: none }` has no box to hit: the point hits
        // nothing (pointer input then targets the root, as Chrome does),
        // nor does an inert modal dialog's.
        let hit = best.map(|(_, node)| node).or_else(|| {
            dom.topmost_modal_for(self.document()).filter(|&m| {
                dom.node_document(m).ok() == Some(self.document())
                    && result.get(m).is_some()
                    && self.is_visible(dom, m)
                    && !dom.is_inert(m)
                    && self
                        .style
                        .stylo_pseudo_style(dom, m, &style::selector_parser::PseudoElement::Backdrop, false)
                        .is_none_or(|backdrop| !backdrop.get_box().display.is_none())
            })
        });
        if let (Some(list), Some(modal)) = (all, hit) {
            if list.is_empty() {
                list.push(ListHit { key: Rc::from(Vec::<PaintEntry>::new()), el: modal, chain: vec![modal], is_pseudo: false, depth: None });
            }
        }
        hit
    }

    /// A table row or row group, which Chromium hits only through its
    /// cells: a later row's box overlaps a cell spanning into it from an
    /// earlier row, whose content must still be hit (the tag is checked
    /// before the computed display).
    fn is_table_row_box(&self, dom: &Dom, el: NodeId) -> bool {
        let tag = dom.element(el).map(|e| e.local_name().clone());
        if !tag.is_ok_and(|t| matches!(&*t, "tr" | "tbody" | "thead" | "tfoot")) {
            return false;
        }
        self.computed(dom, el).table_row_or_group
    }

    /// Visible viewport rectangle, using the same containing-block clips as hit testing.
    pub fn visible_client_rect(&self, dom: &Dom, node: NodeId, rect: Rect) -> Option<Rect> {
        let (mut left, mut top) = (rect.left().max(0.0), rect.top().max(0.0));
        let (mut right, mut bottom) =
            (rect.right().min(self.inner_width() as f64), rect.bottom().min(self.inner_height() as f64));
        self.clipped_by_ancestor(dom, node, |ancestor, clips| {
            if self.computed(dom, ancestor).display_contents || self.layout_box(dom, ancestor).is_none() {
                return false;
            }
            if let Some(bounds) = self.client_rect(dom, ancestor) {
                if clips.x {
                    left = left.max(bounds.left());
                    right = right.min(bounds.right());
                }
                if clips.y {
                    top = top.max(bounds.top());
                    bottom = bottom.min(bounds.bottom());
                }
            }
            right <= left || bottom <= top
        });
        (right > left && bottom > top).then_some(Rect { x: left, y: top, width: right - left, height: bottom - top })
    }

    /// `document.elementFromPoint(x, y)` (Document.zig:953-1032), viewport
    /// coordinates.
    pub fn element_from_point(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        let hit = self.element_from_point_impl(dom, x, y, false)?;
        Some(self.image_map_area(dom, hit, x, y).unwrap_or(hit))
    }

    /// Topmost painted element at viewport point (`x`, `y`), ignoring `pointer-events: none`
    /// (for IntersectionObserver v2 visual occlusion checks).
    pub fn element_from_point_for_occlusion(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        if let Some(index) = self.hit_index_for(dom, false) {
            self.hit_test_indexed(dom, &index, x, y, true, None)
        } else {
            self.hit_test_descent(dom, x, y, false, true, None)
        }
    }

    /// pyro: [`Layout::element_from_point`] without image maps: the element whose box holds the
    /// point (an image, never its map's boxless `area`), for caret positions.
    pub fn box_from_point(&self, dom: &Dom, x: f64, y: f64) -> Option<NodeId> {
        self.element_from_point_impl(dom, x, y, false)
    }

    /// pyro: the `area` of the image map of `img` (the hit) under viewport point (`x`, `y`) (HTML
    /// § 4.8.14, Blink `LayoutImage` hit testing). Not yet through a transform of the image.
    fn image_map_area(&self, dom: &Dom, img: NodeId, x: f64, y: f64) -> Option<NodeId> {
        let map = crate::image_map::image_map(dom, img)?;
        let rect = self.client_rect(dom, img)?;
        let (ox, oy) = self.content_offset(dom, img)?;
        let (w, h) = self.content_size(dom, img)?;
        // Relative to the content box but not clipped to it (Blink `LayoutImage::NodeAtPoint`): an
        // area reaching outside it holds points in the padding and border.
        crate::image_map::area_at(dom, map, x - rect.x - ox, y - rect.y - oy, (w, h))
    }

    /// Hit test on the vertical axis only (Document.zig:960-962), for
    /// WebDriver scroll actions.
    pub fn element_from_vertical_point(&self, dom: &Dom, y: f64) -> Option<NodeId> {
        self.element_from_point_impl(dom, 0.0, y, true)
    }

    fn open_picker_background_hit(&self, dom: &Dom, x: f64, y: f64, hit: Option<NodeId>) -> Option<NodeId> {
        if dom.open_select_pickers_empty() {
            return None;
        }
        if hit.is_some_and(|h| dom.top_layer_rank(h).is_some() || dom.open_select_picker_rank(h).is_some()) {
            return None;
        }
        for select in dom.open_select_pickers().into_iter().rev() {
            let Some(prect) = self.pseudo_client_rect(dom, select, 3) else { continue };
            if x >= prect.x && x < prect.x + prect.width && y >= prect.y && y < prect.y + prect.height {
                return Some(select);
            }
        }
        None
    }

    /// `document.elementsFromPoint(x, y)`: as Chrome lists them, every hit-testable element whose
    /// box holds the point, topmost first ([`Layout::hits_from_point`]; an image map's area
    /// before its image), a repeat of the previous one dropped, ending with the root; nothing
    /// for a point outside the viewport.
    pub fn elements_from_point(&self, dom: &Dom, x: f64, y: f64) -> Vec<NodeId> {
        let (vw, vh) = (self.viewport().width as f64, self.viewport().height as f64);
        if !(x >= 0.0 && y >= 0.0 && x < vw && y < vh) {
            return Vec::new();
        }
        let hits = self.hits_from_point(dom, x, y);
        let mut out = Vec::with_capacity(hits.len() + 2);
        if let Some(area) = hits.first().and_then(|&img| self.image_map_area(dom, img, x, y)) {
            out.push(area);
        }
        for n in hits {
            if out.last() != Some(&n) {
                out.push(n);
            }
        }
        if let Some(root) = dom.document_element(self.document()).ok().flatten() {
            if out.last() != Some(&root) {
                out.push(root);
            }
        }
        out
    }

    // ----- window scroll -----------------------------------------------------

    /// `window.scrollX` / `scrollY` (Window.zig:758-764).
    pub fn scroll_x(&self) -> i32 {
        self.window_scroll.0
    }

    pub fn scroll_y(&self) -> i32 {
        self.window_scroll.1
    }

    /// pyro: the `content-visibility: auto` state the layout engine determined (see
    /// `GeometrySource::content_visibility_state`).
    pub fn content_visibility_state(&self, dom: &Dom) -> Vec<(u64, bool, [Option<f32>; 2])> {
        self.synced_geometry_source(dom).map(|s| s.content_visibility_state()).unwrap_or_default()
    }

    /// pyro: the `content-visibility: auto` elements of `dom` whose relevance the layout engine
    /// determined, on the current layout (synced first), and whether they skip their contents
    /// (CSS Contain 2 § 4.1, `contentvisibilityautostatechange`). Connected elements only.
    pub fn content_visibility_auto_states(&self, dom: &Dom) -> Vec<(NodeId, bool)> {
        let Some(source) = self.synced_geometry_source(dom) else { return Vec::new() };
        source
            .content_visibility_auto_states()
            .into_iter()
            .filter_map(|(key, skipped)| {
                // (A render key: generation in the high half, slot index in the low one.)
                let id = NodeId { idx: key as u32, gen: (key >> 32) as u32 };
                (crate::snapshot::render_key(id) == key && dom.is_connected(id).unwrap_or(false)).then_some((id, skipped))
            })
            .collect()
    }

    /// pyro: the rendering update's ResizeObserver step (CSS Sizing 4 § 5.1): when the layout
    /// engine has elements that may remember a size, they remember it on its layout if that is
    /// the page's now, else at the end of its next one (`GeometrySource::record_remembered_sizes`).
    /// Never syncs: a frame lays nothing out for them (an idle page's frames cost no layout).
    pub fn record_remembered_sizes(&self, dom: &Dom) {
        let Some(source) = self.external.as_ref().filter(|s| s.active()) else { return };
        if !source.has_remembered_size_candidates() {
            return;
        }
        // (As `synced_geometry_source` decides it would sync.)
        let synced = self.external_synced.get() == Some(self.sync_key(dom))
            && !source.layout_stale()
            && !self.style.animations_changed_for_layout();
        source.record_remembered_sizes(synced);
    }

    /// pyro: the contents `content-visibility: auto` skips around `el` are rendered for a query
    /// that needs its layout (`scrollIntoView`): the renderer lays them out (CSS Contain 2 § 4.1).
    fn force_content_visibility(&self, dom: &Dom, el: NodeId) {
        if let Some(source) = self.synced_geometry_source(dom) {
            source.force_content_visibility(crate::snapshot::render_key(el));
        }
    }

    /// pyro: whether the viewport's horizontal scroll origin is at its right edge: the root
    /// element's writing mode is `vertical-rl`/`sideways-rl`, or horizontal with `direction: rtl`
    /// (its scroll offsets then run from 0 to negative values).
    fn viewport_x_reversed(&self, dom: &Dom) -> bool {
        use style::properties::longhands::writing_mode::computed_value::T as WritingMode;
        // The layout engine's answer when its document is in sync (blitz-dom
        // `viewport_scrolls_leftward`, which its scroll timelines use too), never laying out for it
        // (a scroll to the origin lays nothing out); else the same rule from the styles here.
        let in_sync = self
            .external
            .as_ref()
            .filter(|s| s.active() && !s.stale() && self.external_synced.get() == Some(self.sync_key(dom)));
        if let Some(leftward) = in_sync.and_then(|s| s.viewport_scrolls_leftward()) {
            return leftward;
        }
        self.viewport_style_element(dom).and_then(|principal| self.style.stylo_style(dom, principal)).is_some_and(|s| match s.slow_clone_writing_mode() {
            WritingMode::VerticalRl | WritingMode::SidewaysRl => true,
            WritingMode::HorizontalTb => s.slow_clone_direction() == style::computed_values::direction::T::Rtl,
            _ => false,
        })
    }

    fn viewport_style_element(&self, dom: &Dom) -> Option<NodeId> {
        let root = dom.document_element(self.document()).ok().flatten()?;
        // The principal writing mode: an HTML root's `<body>` child's, else its own (CSS Writing
        // Modes 3 § 8; WPT css-writing-modes `wm-propagation-body-scroll-offset-*`).
        let body = dom
            .children(root)
            .ok()
            .and_then(|children| {
                children.into_iter().find(|&child| dom.element(child).is_ok_and(|e| &*e.name.local == "body"))
            });
        Some(body.filter(|_| dom.element(root).is_ok_and(|e| &*e.name.local == "html")).unwrap_or(root))
    }

    /// pyro: the viewport's scroll range on each axis ([`Self::viewport_x_reversed`]).
    fn viewport_y_reversed(&self, dom: &Dom) -> bool {
        let doc = self.style.document();
        let root = dom.document_element(doc).ok().flatten();
        let root_wm = root.and_then(|r| self.style.stylo_style(dom, r)).map(|s| s.writing_mode);
        let wm = match root_wm {
            Some(wm) if wm.is_vertical() => Some(wm),
            _ => dom.body(doc).ok().flatten().and_then(|b| self.style.stylo_style(dom, b)).map(|s| s.writing_mode).or(root_wm),
        };
        wm.is_some_and(|wm| wm.is_vertical() && !wm.is_inline_tb())
    }

    fn viewport_scroll_range(&self, dom: &Dom) -> ((i32, i32), (i32, i32)) {
        let (w, h) = self.document_extent(dom);
        let (vw, vh) = self.without_scrollbars(dom, self.window_size());
        // (Saturated: an extent past i32::MAX px stays a valid range, min <= max.)
        let limit = |size: f64, visible: f64| (round_layout_unit(size) - round_layout_unit(visible)).clamp(0.0, i32::MAX as f64) as i32;
        let (mx, my) = (limit(w, vw), limit(h, vh));
        let x = if self.viewport_x_reversed(dom) { (-mx, 0) } else { (0, mx) };
        let y = if self.viewport_y_reversed(dom) { (-my, 0) } else { (0, my) };
        (x, y)
    }

    /// `window.scrollTo` (Window.zig:780-794): each given axis is clamped to
    /// [0, scrollSize - viewport]. Returns whether the offset moved (the
    /// caller then schedules `scroll`/`scrollend` on the document).
    ///
    /// Only a positive coordinate needs the limit: zero or less lands at the
    /// origin whatever the document's size, so `scrollTo(0, 0)` (a router's
    /// scroll restoration on every navigation) lays nothing out.
    pub fn window_scroll_to(&mut self, dom: &Dom, left: Option<i32>, top: Option<i32>) -> bool {
        self.window_scroll_write(dom, left, top, None)
    }

    /// [`Self::window_scroll_to`] to the targets `left`, `top`; `dir`, a relative scroll's
    /// per-axis delta, makes the snap directional ([`Self::snap_positions`]).
    fn window_scroll_write(&mut self, dom: &Dom, left: Option<i32>, top: Option<i32>, dir: Option<[i64; 2]>) -> bool {
        // A scroll without a target (CSS Overflow 5 § 2.1).
        self.clear_scroll_target(None);
        // pyro: a write past the origin lays out first, which adjusts for what changed since the
        // anchor was selected (the offset it then replaces is the adjusted one) and selects the
        // anchor again below, whether or not the offset moves (WPT `position-change-heuristic`
        // writes the same `scrollTop` after changing the content).
        if top.is_some_and(|t| t != 0) || left.is_some_and(|l| l != 0) || dir.is_some() {
            let _ = self.apply_scroll_anchors(dom, &mut Vec::new());
        }
        // pyro: the viewport's snap positions (CSS Scroll Snap 1 § 6.2).
        let current = self.window_scroll;
        let (left, top) = {
            let (l, t) = self.snap_scroll(dom, None, current, left.map(i64::from), top.map(i64::from), dir);
            (l.map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32), t.map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32))
        };
        // (Only an offset past the origin, in the direction the viewport scrolls, needs the range,
        // which needs a layout: one at or before the origin lands there, so `scrollTo(0, 0)` lays
        // nothing out.)
        let leftward = left.is_some_and(|l| l != 0) && self.viewport_x_reversed(dom);
        let past_x = |l: i32| if leftward { l < 0 } else { l > 0 };
        let top_reversed = top.is_some_and(|t| t != 0) && self.viewport_y_reversed(dom);
        let past_y = |t: i32| if top_reversed { t < 0 } else { t > 0 };
        let (rx, ry) = if left.is_some_and(past_x) || top.is_some_and(past_y) {
            self.viewport_scroll_range(dom)
        } else {
            ((0, 0), (0, 0))
        };
        let new_x = left.map_or(self.window_scroll.0, |l| l.clamp(rx.0, rx.1));
        let new_y = top.map_or(self.window_scroll.1, |t| t.clamp(ry.0, ry.1));
        if (new_x, new_y) == self.window_scroll {
            self.capture_scroll_anchor(dom, None);
            return false;
        }
        let from = self.window_scroll;
        self.window_scroll = (new_x, new_y);
        // (Only a relative scroll has a direction: `scroll-state(scrolled)` keeps that of the last
        // one over absolute writes, CSS Conditional 5 § 7.3.2; WPT scroll-state
        // `scroll-state-scrolled-programmatic-absolute-scrolls`.)
        if dir.is_some() {
            self.note_scroll_direction(None, from, (new_x, new_y));
        }
        self.scroll_anchor_carry.remove(&None);
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        self.capture_scroll_anchor(dom, None);
        true
    }

    /// `window.scrollBy` (Window.zig:853-860): relative, both axes written. The delta goes on to
    /// snapping, which then only lands ahead of the scroll (CSS Scroll Snap 1 § 6.2).
    pub fn window_scroll_by(&mut self, dom: &Dom, left: Option<i32>, top: Option<i32>) -> bool {
        let abs = |cur: i32, d: Option<i32>| (cur as i64 + d.unwrap_or(0) as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let x = abs(self.window_scroll.0, left);
        let y = abs(self.window_scroll.1, top);
        let dir = [left.unwrap_or(0) as i64, top.unwrap_or(0) as i64];
        self.window_scroll_write(dom, Some(x), Some(y), Some(dir))
    }

    // ----- element scroll ----------------------------------------------------

    /// Changes at every scroll (of the window or an element).
    pub fn scroll_generation(&self) -> u64 {
        self.scroll_generation as u64
    }

    /// Tells the geometry source the scroll offsets now, when they changed since it was last told:
    /// scroll-driven animations follow them. Called at the end of each animation frame (and when a
    /// frame's time passed without one, `push_scroll_if_due`), not at each scroll: a scroll moves
    /// scroll timelines at the next frame, as in browsers (their times hold still until then).
    /// `true`: told.
    pub fn push_scroll(&self) -> bool {
        // (A snap target changes without a scroll when layout does: `scroll-state(snapped)`.)
        // (Nothing changed since the last push: the keys are not even built.)
        if self.scroll_pushed.get() == Some(self.scroll_generation as u64)
            && self.snapped_pushed_at.get() == Some(self.snapped_generation)
            && self.targets_pushed_at.get() == Some(self.scroll_targets_generation)
        {
            return false;
        }
        let snapped = self.snapped_keys();
        self.snapped_pushed_at.set(Some(self.snapped_generation));
        // (The scroll targets, which scroll marker selection follows: a scrolled-into-view element's
        // marker is the active one though the scroll position says another.)
        let targets = self.scroll_target_keys();
        self.targets_pushed_at.set(Some(self.scroll_targets_generation));
        if self.scroll_pushed.get() == Some(self.scroll_generation as u64)
            && *self.snapped_pushed.borrow() == snapped
            && *self.targets_pushed.borrow() == targets
        {
            return false;
        }
        self.scroll_pushed.set(Some(self.scroll_generation as u64));
        if let Some(source) = self.external.as_ref() {
            let window = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
            source.set_scroll(self.scrolled_elements(), window);
            source.set_scroll_directions(self.scroll_direction_keys());
            if *self.snapped_pushed.borrow() != snapped {
                source.set_snapped(snapped.clone());
            }
            if *self.targets_pushed.borrow() != targets {
                source.set_scroll_targets(targets.clone());
            }
        }
        *self.snapped_pushed.borrow_mut() = snapped;
        *self.targets_pushed.borrow_mut() = targets;
        true
    }

    /// Tells the geometry source the sticky boxes held at an edge now, when they changed since it
    /// was last told: `scroll-state(stuck)` follows them (CSS Conditional 5 § 7.3.4). Looked for
    /// only in a document with a `scroll-state()` container, and again only after a scroll, a
    /// layout or style change (the observation stamp). `true`: told.
    pub fn push_stuck(&self, dom: &Dom) -> bool {
        let Some(source) = self.external.as_ref().filter(|s| s.active() && s.uses_scroll_state()) else {
            return false;
        };
        let stamp = self.observation_stamp(dom);
        if self.stuck_pushed_at.replace(Some(stamp)) == Some(stamp) {
            return false;
        }
        let stuck = self.stuck_keys(dom);
        if *self.stuck_pushed.borrow() == stuck {
            return false;
        }
        source.set_stuck(stuck.clone());
        *self.stuck_pushed.borrow_mut() = stuck;
        true
    }

    /// The sticky boxes held away from where they are laid out, by render key, with the edges
    /// their insets hold them at (bit 0 top, 1 right, 2 bottom, 3 left): a box pushed down is
    /// stuck to the top, one pushed up to the bottom, and likewise sideways.
    pub fn stuck_keys(&self, dom: &Dom) -> Vec<(u64, u8)> {
        // (Within a hundredth of a pixel of where it is laid out is not held.)
        const EPSILON: f64 = 0.01;
        self.sticky_offsets(dom)
            .into_iter()
            .filter_map(|(key, (dx, dy))| {
                let mut edges = 0u8;
                if dy > EPSILON {
                    edges |= 1;
                } else if dy < -EPSILON {
                    edges |= 4;
                }
                if dx > EPSILON {
                    edges |= 8;
                } else if dx < -EPSILON {
                    edges |= 2;
                }
                (edges != 0).then_some((key, edges))
            })
            .collect()
    }

    /// The elements that are the snap target of a scroll container now, by render key, with the
    /// axes (x, y) they are snapped on (`scroll-state(snapped)`; CSS Conditional 5 § 7.3.3).
    pub fn snapped_keys(&self) -> Vec<(u64, (bool, bool))> {
        let mut axes: FxHashMap<NodeId, (bool, bool)> = FxHashMap::default();
        for boxes in self.snapped.values() {
            for (axis, snap_box) in boxes.iter().enumerate() {
                if let Some((el, _)) = snap_box {
                    let entry = axes.entry(*el).or_default();
                    if axis == 0 {
                        entry.0 = true;
                    } else {
                        entry.1 = true;
                    }
                }
            }
        }
        let mut out: Vec<(u64, (bool, bool))> =
            axes.into_iter().map(|(el, axes)| (crate::snapshot::render_key(el), axes)).collect();
        out.sort_unstable();
        out
    }

    /// Sets (`Some`) or clears the snap targets of `scroller`, counting the change
    /// (`snapped_generation`: [`Self::push_scroll`] rebuilds [`Self::snapped_keys`] only after one).
    fn store_snap(&mut self, scroller: Option<NodeId>, chosen: Option<[Option<SnapBox>; 2]>) {
        let changed = match chosen {
            Some(chosen) => self.snapped.insert(scroller, chosen) != Some(chosen),
            None => {
                self.snap_peers.remove(&scroller);
                self.snap_focus.remove(&scroller);
                self.snapped.remove(&scroller).is_some()
            }
        };
        if changed {
            self.snapped_generation += 1;
        }
    }

    /// Records that `target` (`None`: the viewport) scrolled from `from` to `to`: the direction
    /// of each axis that moved (`scroll-state(scrolled)`).
    pub fn note_scroll_direction(&mut self, target: Option<NodeId>, from: (i32, i32), to: (i32, i32)) {
        if from == to {
            return;
        }
        let entry = self.scroll_directions.entry(target).or_insert((0, 0));
        if to.0 != from.0 {
            entry.0 = if to.0 < from.0 { -1 } else { 1 };
        }
        if to.1 != from.1 {
            entry.1 = if to.1 < from.1 { -1 } else { 1 };
        }
    }

    /// Clears the recorded scroll direction of `target` (`None`: the viewport) for an absolute
    /// scroll (`Home` / `End` keys, CSS Conditional 5 `scroll-state(scrolled: none)`).
    pub fn clear_scroll_direction(&mut self, target: Option<NodeId>) {
        if self.scroll_directions.remove(&target).is_some() {
            self.scroll_generation = self.scroll_generation.wrapping_add(1);
        }
    }

    /// The directions of the last scrolls ([`Self::note_scroll_direction`]) by render key
    /// (`u64::MAX`: the viewport), for the geometry source.
    pub fn scroll_direction_keys(&self) -> Vec<(u64, (i8, i8))> {
        let mut out: Vec<(u64, (i8, i8))> = self
            .scroll_directions
            .iter()
            .map(|(&target, &dirs)| (target.map_or(u64::MAX, crate::snapshot::render_key), dirs))
            .collect();
        out.sort_unstable();
        out
    }

    /// [`Self::push_scroll`] when `now_ms` (the page clock) is a frame (16 ms) or more past the last
    /// push: without frames (nothing requested one) scroll timelines still follow within one.
    pub fn push_scroll_if_due(&self, now_ms: f64) {
        let last = self.scroll_pushed_at.get();
        if now_ms - last >= 16.0 {
            self.push_scroll();
            self.scroll_pushed_at.set(now_ms);
            self.bump_timeline_epoch();
        }
    }

    /// Monotonic frame epoch for scroll/view timeline snapshotting.
    pub fn timeline_epoch(&self) -> u64 {
        self.timeline_epoch.get()
    }

    /// Advances the scroll/view timeline snapshot epoch (called on animation frames and scroll pushes).
    pub fn bump_timeline_epoch(&self) {
        self.timeline_epoch.set(self.timeline_epoch.get().wrapping_add(1));
    }

    /// Records when the scroll offsets were last told ([`Self::push_scroll`]).
    pub fn set_scroll_pushed_at(&self, now_ms: f64) {
        self.scroll_pushed_at.set(now_ms);
    }

    /// Changes whenever the scroll offsets scroll timelines follow change ([`Self::push_scroll`]).
    pub fn timeline_scroll_generation(&self) -> u64 {
        self.scroll_pushed.get().unwrap_or(0)
    }

    /// pyro: records the offsets script asked for on `el` (CSS px of the element; `zoom` its
    /// effective zoom) after a write, on each axis whose kept offset is the asked one rounded (a
    /// clamped one reads as kept). Unzoomed, an offset reads as kept: whole px, as Chromium rounds
    /// it (`scrollTop = 10.5` reads 11).
    pub fn note_css_scroll(&mut self, el: NodeId, x: Option<f64>, y: Option<f64>, zoom: f64) {
        let kept = [self.scroll_left(el), self.scroll_top(el)];
        let entry = self.css_scroll.entry(el).or_insert([None, None]);
        for (axis, asked) in [x, y].into_iter().enumerate() {
            if let Some(v) = asked {
                let rounded = (v * zoom + 0.5).floor();
                entry[axis] = (zoom != 1.0 && rounded == kept[axis] as f64).then_some((v, kept[axis], zoom));
            }
        }
    }

    /// pyro: `el`'s scroll offset on an axis (`top`: vertical) in its CSS px, for an element of
    /// effective zoom `zoom`: what script asked for while the kept offset is still the one it
    /// became at the zoom it is at ([`Self::note_css_scroll`]), else the kept offset over the zoom.
    pub fn css_scroll(&self, el: NodeId, top: bool, zoom: f64) -> f64 {
        let kept = if top { self.scroll_top(el) } else { self.scroll_left(el) };
        match self.css_scroll.get(&el).and_then(|entry| entry[top as usize]) {
            Some((value, at, asked_zoom)) if at == kept && asked_zoom == zoom => value,
            _ => kept as f64 / zoom,
        }
    }

    /// `scrollTop` (Element.zig:1757-1761).
    pub fn scroll_top(&self, el: NodeId) -> i32 {
        self.element_scroll.get(&el).map_or(0, |p| p.1)
    }

    /// `scrollLeft` (Element.zig:1767-1771).
    pub fn scroll_left(&self, el: NodeId) -> i32 {
        self.element_scroll.get(&el).map_or(0, |p| p.0)
    }

    /// `scrollTop = value` (Element.zig:1763-1765).
    pub fn set_scroll_top(&mut self, dom: &Dom, el: NodeId, value: i32) -> bool {
        self.write_scroll(dom, el, ScrollWrite::To { left: None, top: Some(value) })
    }

    /// `scrollLeft = value` (Element.zig:1773-1775).
    pub fn set_scroll_left(&mut self, dom: &Dom, el: NodeId, value: i32) -> bool {
        self.write_scroll(dom, el, ScrollWrite::To { left: Some(value), top: None })
    }

    /// `Element.scrollTo` (Element.zig:2194-2197).
    pub fn element_scroll_to(&mut self, dom: &Dom, el: NodeId, left: Option<i32>, top: Option<i32>) -> bool {
        self.write_scroll(dom, el, ScrollWrite::To { left, top })
    }

    /// `Element.scrollBy` (Element.zig:2200-2203).
    pub fn element_scroll_by(&mut self, dom: &Dom, el: NodeId, left: Option<i32>, top: Option<i32>) -> bool {
        self.write_scroll(dom, el, ScrollWrite::By { left, top })
    }

    /// pyro: the scroll offsets of `target` (`None`: the viewport).
    pub fn scroll_position(&self, target: Option<NodeId>) -> (i32, i32) {
        match target {
            Some(el) => self.element_scroll.get(&el).copied().unwrap_or((0, 0)),
            None => self.window_scroll,
        }
    }

    /// pyro: the scroll offsets of every scrolled element and of the viewport (`None`), for a
    /// smooth scroll to find where the boxes a scroll write moved started from.
    pub fn scroll_positions(&self) -> Vec<(Option<NodeId>, (i32, i32))> {
        let mut out: Vec<_> = self.element_scroll.iter().map(|(&el, &pos)| (Some(el), pos)).collect();
        out.push((None, self.window_scroll));
        out
    }

    /// pyro: whether a smooth scroll is moving `target` (`None`: the viewport): while one is, the
    /// box keeps the snap target it had but neither re-snaps ([`Self::resnap`]) nor snaps
    /// ([`Self::snap_unsnapped`]) after layout changes.
    pub fn set_smooth_scrolling(&mut self, target: Option<NodeId>, running: bool) {
        if running {
            self.smooth_targets.insert(target);
        } else {
            self.smooth_targets.remove(&target);
        }
    }

    /// pyro: `pos` clamped to the scroll range `target` (`None`: the viewport) has now, on each
    /// axis (a smooth scroll's step, after the box's content shrank).
    pub fn clamp_scroll_position(&self, dom: &Dom, target: Option<NodeId>, pos: (i32, i32)) -> (i32, i32) {
        match target {
            Some(el) => (
                self.clamp_scroll(dom, el, Axis::Width, pos.0 as i64),
                self.clamp_scroll(dom, el, Axis::Height, pos.1 as i64),
            ),
            None => {
                let (rx, ry) = self.viewport_scroll_range(dom);
                (pos.0.clamp(rx.0, rx.1), pos.1.clamp(ry.0, ry.1))
            }
        }
    }

    /// pyro: puts `target` (`None`: the viewport) at `pos`, a step of a smooth scroll (CSSOM View
    /// § 4.1 "perform a smooth scroll"): neither snapped nor clamped, as its ends are offsets a
    /// scroll write chose (snapped and clamped there). Whether it moved.
    pub fn set_scroll_position(&mut self, dom: &Dom, target: Option<NodeId>, pos: (i32, i32)) -> bool {
        let from = self.scroll_position(target);
        if from == pos {
            return false;
        }
        match target {
            Some(el) => {
                if self.owned(dom, el).is_none() {
                    return false;
                }
                self.element_scroll.insert(el, pos);
                self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
            }
            None => self.window_scroll = pos,
        }
        self.scroll_anchor_carry.remove(&target);
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        self.capture_scroll_anchor(dom, target);
        true
    }

    /// `scrollByAxis` (Element.zig:2206-2211): whether the container moved.
    pub fn scroll_by_axis(&mut self, dom: &Dom, el: NodeId, axis: Axis, delta: i32) -> bool {
        let w = match axis {
            Axis::Width => ScrollWrite::By { left: Some(delta), top: None },
            Axis::Height => ScrollWrite::By { left: None, top: Some(delta) },
        };
        self.write_scroll(dom, el, w)
    }

    /// `writeScroll` (Element.zig:2235-2259): every element scroll write.
    /// Returns whether anything moved (the caller schedules `scroll` /
    /// `scrollend`, Element.zig:2277-2294).
    pub fn write_scroll(&mut self, dom: &Dom, el: NodeId, write: ScrollWrite) -> bool {
        if self.owned(dom, el).is_none() {
            return false;
        }
        // A scroll without a target (CSS Overflow 5 § 2.1).
        self.clear_scroll_target(Some(el));
        // (As `window_scroll_write`: what changed since the anchor was selected is adjusted for
        // before the offset is compared and the anchor selected again.)
        if !matches!(write, ScrollWrite::To { left: None | Some(0), top: None | Some(0) }) {
            let _ = self.apply_scroll_anchors(dom, &mut Vec::new());
        }
        let current = self.element_scroll.get(&el).copied().unwrap_or((0, 0));
        let mut x = current.0;
        let mut y = current.1;
        // pyro: the scroll lands on a snap position (CSS Scroll Snap 1 § 6.2), as Chromium snaps
        // programmatic scrolls.
        let tx = write.target(Axis::Width, current.0);
        let ty = write.target(Axis::Height, current.1);
        let (tx, ty) = self.snap_scroll(dom, Some(el), current, tx, ty, write.direction());
        if let Some(t) = tx {
            x = self.clamp_scroll(dom, el, Axis::Width, t);
        }
        if let Some(t) = ty {
            y = self.clamp_scroll(dom, el, Axis::Height, t);
        }
        if (x, y) == current {
            self.capture_scroll_anchor(dom, Some(el));
            return false;
        }
        self.element_scroll.insert(el, (x, y));
        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
        self.saved_element_scroll.remove(&el);
        // (As the viewport's: a relative scroll's direction only.)
        if matches!(write, ScrollWrite::By { .. }) {
            self.note_scroll_direction(Some(el), current, (x, y));
        }
        self.scroll_anchor_carry.remove(&Some(el));
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        self.capture_scroll_anchor(dom, Some(el));
        true
    }

    /// pyro: the scroll offsets `scroller` (`None`: the viewport) lands on for the targets `tx`,
    /// `ty` (`None`: that axis is not written) when it has `scroll-snap-type`: on each snapping
    /// axis, the snap position nearest the target among those of the boxes whose nearest scroll
    /// container it is (`scroll-snap-align` in the snapport, the scroll container's padding box
    /// less `scroll-padding`, their boxes grown by `scroll-margin`). `mandatory` always snaps;
    /// `proximity` within a third of the snapport, as Chromium. The targets as given otherwise.
    /// `dir` (a relative scroll's per-axis delta) makes it directional: an axis that does not
    /// move keeps the box it snapped to.
    fn snap_scroll(
        &mut self,
        dom: &Dom,
        scroller: Option<NodeId>,
        current: (i32, i32),
        tx: Option<i64>,
        ty: Option<i64>,
        dir: Option<[i64; 2]>,
    ) -> (Option<i64>, Option<i64>) {
        if self.snap_suspended || (tx.is_none() && ty.is_none()) {
            return (tx, ty);
        }
        let (x, y, mut chosen) = self.snap_positions(dom, scroller, current, tx, ty, None, dir, false);
        let prior = self.snapped.get(&scroller).copied().unwrap_or([None, None]);
        if let Some(d) = dir {
            for axis in 0..2 {
                if d[axis] == 0 {
                    chosen[axis] = prior[axis];
                }
            }
        } else {
            if tx.is_none() {
                chosen[0] = prior[0];
            }
            if ty.is_none() {
                chosen[1] = prior[1];
            }
        }
        self.store_snap(scroller, chosen.iter().any(Option::is_some).then_some(chosen));
        if chosen.iter().any(Option::is_some) {
            let doc = self.style.document();
            self.snap_focus.insert(scroller, (dom.focused(doc).ok().flatten(), dom.url_target_element(doc)));
            let fresh = self.last_peers.take();
            let kept = self.snap_peers.remove(&scroller).unwrap_or_default();
            // (An axis a directional scroll did not move keeps its target, and its peers.)
            let peers = [0, 1].map(|axis| if dir.is_some_and(|d| d[axis] == 0) { kept[axis].clone() } else { fresh[axis].clone() });
            self.snap_peers.insert(scroller, peers);
        }
        (x, y)
    }

    /// [`Self::snap_scroll`]'s positions and the boxes they snap to on each axis; `only` limits
    /// an axis's candidates to one box (re-snapping to it).
    ///
    /// `dir`, a relative scroll's per-axis delta, snaps by its intended direction and end
    /// position, as Chromium (CSS Scroll Snap 1 § 6.2; WPT css-scroll-snap
    /// `snap-intended-direction`, `scroll-snap-stop-001`): an axis with no delta is not snapped;
    /// only positions strictly ahead of `current` count (an area larger than the snapport, the
    /// target clamped into its span), else (`mandatory`) the one nearest `current`; and the nearest
    /// `scroll-snap-stop: always` position passed on the way is taken instead (§ 5.2).
    #[allow(clippy::too_many_arguments)]
    fn snap_positions(
        &self,
        dom: &Dom,
        scroller: Option<NodeId>,
        current: (i32, i32),
        tx: Option<i64>,
        ty: Option<i64>,
        only: Option<[Option<SnapBox>; 2]>,
        dir: Option<[i64; 2]>,
        is_resnap: bool,
    ) -> (Option<i64>, Option<i64>, [Option<SnapBox>; 2]) {
        let none = [None, None];
        let unchanged = (tx, ty, none);
        if tx.is_none() && ty.is_none() {
            return unchanged;
        }
        let doc = self.style.document();
        let Some(styled) = scroller.or_else(|| dom.document_element(doc).ok().flatten()) else { return unchanged };
        let value = |el: NodeId, name: &str| self.style.computed_value(dom, el, name).unwrap_or_default();
        let snap_type = value(styled, "scroll-snap-type");
        if snap_type.is_empty() || snap_type == "none" {
            return unchanged;
        }
        let words: Vec<&str> = snap_type.split_whitespace().collect();
        let mode = {
            let root_mode = self.style.stylo_style(dom, styled).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |style| style.writing_mode);
            if scroller.is_none() && root_mode.is_horizontal() {
                dom.body(doc)
                    .ok()
                    .flatten()
                    .and_then(|body| self.style.stylo_style(dom, body))
                    .map_or(root_mode, |style| style.writing_mode)
            } else {
                root_mode
            }
        };
        let (snap_x, snap_y) = snap_axes(words.first().copied().unwrap_or("none"), mode);
        let mandatory = words.get(1).copied() == Some("mandatory");
        // `pair` (CSS Scroll Snap 2): both axes snap to ONE area aligned on both.
        let pair = words.first().copied() == Some("pair");
        // The scroller's padding box in client coordinates and its size.
        let px = |v: &str, basis: f64| -> f64 {
            let v = v.trim();
            if let Some(p) = v.strip_suffix('%') {
                p.parse::<f64>().map_or(0.0, |p| p * basis / 100.0)
            } else {
                v.trim_end_matches("px").parse::<f64>().unwrap_or(0.0)
            }
        };
        // pyro: the scrollport: past a left or top classic scrollbar gutter, the viewport's less
        // its gutters (Chrome: WPT css-scroll-snap `scroll-snap-type-on-root-element`), mapped back
        // from any transform on the scroller or its ancestors into layout pixels.
        let (origin_x, origin_y, width, height, sx, sy) = match scroller {
            Some(el) => {
                let r = self.bounding_client_rect(dom, el);
                let (uw, uh) = self.untransformed_size(dom, el);
                let scale = |client: f64, local: f64| if client > 0.0 && local > 0.0 { client / local } else { 1.0 };
                let (sx, sy) = (scale(r.width, uw), scale(r.height, uh));
                let gutters = self.layout_box(dom, el).map(|b| b.border);
                let bl = px(&value(el, "border-left-width"), 0.0);
                let bt = px(&value(el, "border-top-width"), 0.0);
                let (bl, bt) = gutters.map_or((bl, bt), |b| (b[LEFT].max(bl), b[TOP].max(bt)));
                (
                    r.x + bl * sx - current.0 as f64 * sx,
                    r.y + bt * sy - current.1 as f64 * sy,
                    self.client_width(dom, el),
                    self.client_height(dom, el),
                    sx,
                    sy,
                )
            }
            None => {
                let [gl, gt, gr, gb] =
                    self.synced_geometry_source(dom).and_then(|s| s.viewport_gutters()).unwrap_or([0.0; 4]);
                (
                    gl - current.0 as f64,
                    gt - current.1 as f64,
                    self.inner_width() as f64 - gl - gr,
                    self.inner_height() as f64 - gt - gb,
                    1.0,
                    1.0,
                )
            }
        };
        // pyro: `getComputedStyle` gives a length unzoomed, the layout (the boxes' rects) is in
        // zoomed px: a `scroll-padding` / `scroll-margin` length scales by the element's zoom
        // (CSS Viewport `zoom`; Chrome scrolls a `zoom: 2` target to twice the margin; WPT
        // css-viewport `zoom/scroll-padding`, `zoom/scroll-margin`). A percentage already is a
        // share of the zoomed scrollport.
        let zoom_of = |el: NodeId| self.style.stylo_style(dom, el).map_or(1.0, |style| f64::from(style.effective_zoom.value()));
        let padding_zoom = zoom_of(styled);
        let pad = |side: &str, basis: f64| {
            let v = value(styled, &format!("scroll-padding-{side}"));
            if v == "auto" {
                0.0
            } else if v.trim().ends_with('%') {
                px(&v, basis)
            } else {
                px(&v, basis) * padding_zoom
            }
        };
        let (pt, pr, pb, pl) = (pad("top", height), pad("right", width), pad("bottom", height), pad("left", width));
        let mut best: [Option<(f64, SnapBox)>; 2] = [None, None];
        // Every box's snap position on each axis, to break ties (below).
        let mut all: Vec<(SnapBox, [Option<f64>; 2])> = Vec::new();
        let mut peer_positions: Vec<(SnapBox, [Option<f64>; 2])> = Vec::new();
        let ranges = if let Some(container) = scroller {
            [Axis::Width, Axis::Height].map(|axis| {
                let extent = self.scroll_extent(dom, container, axis).unwrap_or(i32::MAX as f64).floor();
                if self.scroll_reversed(dom, container, axis) { (-extent, 0.0) } else { (0.0, extent) }
            })
        } else {
            let (x, y) = self.viewport_scroll_range(dom);
            [(x.0 as f64, x.1 as f64), (y.0 as f64, y.1 as f64)]
        };
        let reachable = |axis: usize, position: f64| position.clamp(ranges[axis].0, ranges[axis].1);
        let target = [tx.map(|v| reachable(0, v as f64)), ty.map(|v| reachable(1, v as f64))];
        // A directional scroll (`dir`): the axes it does not move, and whether a position is
        // ahead of the scroll offset now (rounded, as it lands).
        let still = |axis: usize| dir.is_some_and(|d| d[axis] == 0);
        let from = [current.0 as f64, current.1 as f64];
        let ahead = |axis: usize, position: f64| match dir {
            None => true,
            Some(d) => (d[axis] > 0 && position.round() > from[axis]) || (d[axis] < 0 && position.round() < from[axis]),
        };
        // Nothing ahead: the position nearest the scroll offset now.
        let mut fallback: [Option<(f64, SnapBox)>; 2] = [None, None];
        // `scroll-snap-stop: always` positions on each axis.
        let mut stops: [Vec<(f64, SnapBox)>; 2] = [Vec::new(), Vec::new()];
        let mut areas = Vec::new();
        // (The flat tree: an area in a shadow tree is retargeted to its host by a snap event, CSS
        // Scroll Snap 2 § 5.1, and the first in flat tree order wins a tie, § 6.2.3.)
        let nodes = flat_tree_nodes(dom, scroller.unwrap_or(doc));
        // One snap area: its box `r` (client coordinates) grown by its `scroll-margin`s `margins`
        // (top, right, bottom, left) and aligned as `align` says.
        let mut push_area = |id: SnapBox, r: Rect, margins: [f64; 4], align: &str, align_mode: style::logical_geometry::WritingMode, always: bool, own: [bool; 2]| {
            let [margin_top, margin_right, margin_bottom, margin_left] = margins;
            let (top, bottom) = ((r.y - origin_y) / sy - margin_top, (r.y + r.height - origin_y) / sy + margin_bottom);
            let (left, right) = ((r.x - origin_x) / sx - margin_left, (r.x + r.width - origin_x) / sx + margin_right);
            let [align_x, align_y] = snap_alignment(align, align_mode);
            let position = |a: &str, start: f64, end: f64, pad_start: f64, pad_end: f64, size: f64| match a {
                "start" => Some(start - pad_start),
                "end" => Some(end - (size - pad_end)),
                "center" => Some((start + end) / 2.0 - (pad_start + (size - pad_start - pad_end) / 2.0)),
                _ => None,
            };
            let candidates = [
                (snap_x && own[0]).then(|| position(align_x, left, right, pl, pr, width)).flatten(),
                (snap_y && own[1]).then(|| position(align_y, top, bottom, pt, pb, height)).flatten(),
            ];
            // A snap area larger than the snapport on an axis can be scrolled within: any target
            // that keeps the snapport inside it is a snap position (CSS Scroll Snap 1 § 6.2.1).
            let covering = [
                snap_x && own[0] && right - left > width - pl - pr,
                snap_y && own[1] && bottom - top > height - pt - pb,
            ];
            let spans = [(left - pl, right - (width - pr)), (top - pt, bottom - (height - pb))];
            areas.push((id, candidates, covering, spans, [(left, right), (top, bottom)], [align_x, align_y], always));
        };
        let source = self.external.as_ref().filter(|s| s.active());
        let may_have_pseudo_boxes = self.style.may_have_generated_before_after(dom);
        for id in nodes {
            if dom.element(id).is_err() {
                continue;
            }
            let is_scroller = Some(id) == scroller;
            let align = if is_scroller { String::new() } else { value(id, "scroll-snap-align") };
            let element_area = !(align.is_empty() || align == "none");
            // pyro: its `::before` and `::after` boxes (1, 2) are snap areas of their own with their own
            // `scroll-snap-align` (a snap event reports the element as their target; WPT css-scroll-snap
            // `snap-to-visible-areas-both-pseudo`).
            let pseudo_boxes = [(1u8, style::selector_parser::PseudoElement::Before), (2, style::selector_parser::PseudoElement::After)]
                .into_iter()
                .filter_map(|(n, pseudo)| {
                    // (Neither lookup below runs for a pseudo-element no rule generates a box for.)
                    if !may_have_pseudo_boxes || self.style.stylo_pseudo_style(dom, id, &pseudo, true).is_none() {
                        return None;
                    }
                    let b = source?.element_box(crate::snapshot::pseudo_render_key(id, n))?;
                    let align = self.computed_pseudo_style_value(dom, id, &pseudo, "scroll-snap-align");
                    (!(align.is_empty() || align == "none")).then_some((b, pseudo, align))
                })
                .collect::<Vec<_>>();
            // pyro: the `::column` boxes of a multi-column scroll container below this scroller:
            // each of its axes that does not scroll (`overflow: auto clip`) hands them to the
            // scroller above on that axis (CSS Scroll Snap 2 "single-axis scroll containers";
            // WPT css-scroll-snap `single-axis-003`, `-008`).
            let mut columns: Vec<[f64; 4]> = Vec::new();
            if !is_scroller
                && (snap_x || snap_y)
                && (!matches!(value(id, "column-count").as_str(), "auto" | "")
                    || !matches!(value(id, "column-width").as_str(), "auto" | ""))
            {
                if let Some(source) = source {
                    columns = source.column_boxes(crate::snapshot::render_key(id));
                }
            }
            let marker_areas = if !is_scroller && (snap_x || snap_y) && self.has_scroll_marker_group(dom, id) {
                source.map_or_else(Vec::new, |s| s.scroll_marker_snap_areas(crate::snapshot::render_key(id)))
            } else {
                Vec::new()
            };
            if !element_area && pseudo_boxes.is_empty() && columns.is_empty() && marker_areas.is_empty() {
                continue;
            }
            // Which axes of this scroller own the area. Each axis has its own scroll container: the
            // nearest ancestor whose overflow on THAT axis scrolls (`hidden` is one too; `clip` is
            // not), so a single-axis scroller (`overflow: auto clip`) does not trap the area on the
            // axis it cannot scroll: the area goes on to the next scroller there (CSS Scroll Snap 2
            // "single-axis scroll containers"; WPT css-scroll-snap `single-axis-*`). The root element
            // and a body whose overflow went to the viewport end the walk at the viewport.
            // (The scroller's own pseudo-elements are its snap areas.)
            // An absolutely (fixed) positioned box is scrolled only by the scroll containers from its
            // containing block up: one between them does not move it (CSS Scroll Snap 1 § 6.1; WPT
            // css-scroll-snap `snap-after-relayout/multiple-aligned-targets/prefer-first-in-tree-order`).
            let out_of_flow = self.position_of(dom, id);
            let owns_axis = |overflow: &str| {
                let mut cur = flat_parent_element(dom, id);
                let mut skipping = matches!(out_of_flow, Position::Absolute | Position::Fixed);
                loop {
                    if let (true, Some(p)) = (skipping, cur) {
                        let c = self.computed(dom, p);
                        if if out_of_flow == Position::Fixed { c.contains_fixed } else { c.contains_absolute } {
                            skipping = false;
                        } else {
                            cur = flat_parent_element(dom, p);
                            continue;
                        }
                    }
                    match cur {
                        None => break scroller.is_none(),
                        // (The scroller owns the axes it scrolls on; a clipped one is the next scroller's.)
                        Some(p) if Some(p) == scroller => break value(p, overflow) != "clip",
                        Some(p) if self.is_root_container(dom, p) || flat_parent_element(dom, p).is_none() => {
                            break scroller.is_none()
                        }
                        Some(p) => {
                            if !matches!(value(p, overflow).as_str(), "" | "visible" | "clip") {
                                break false;
                            }
                            cur = flat_parent_element(dom, p);
                        }
                    }
                }
            };
            let own = if is_scroller { [true, true] } else { [owns_axis("overflow-x"), owns_axis("overflow-y")] };
            if !own[0] && !own[1] {
                continue;
            }
            // pyro: CSS Scroll Snap 2 ("single-axis scroll containers"; WPT `single-axis-008`):
            // when a snap area propagates through a single-axis scroll container's clipped axis,
            // resolve logical `scroll-snap-align` against the inner scroll container's writing mode.
            let align_mode = if is_scroller {
                mode
            } else {
                let mut cur = flat_parent_element(dom, id);
                let mut skipping = matches!(out_of_flow, Position::Absolute | Position::Fixed);
                let mut found = None;
                while let Some(p) = cur {
                    if skipping {
                        let c = self.computed(dom, p);
                        if if out_of_flow == Position::Fixed { c.contains_fixed } else { c.contains_absolute } {
                            skipping = false;
                        } else {
                            cur = flat_parent_element(dom, p);
                            continue;
                        }
                    }
                    if Some(p) == scroller {
                        break;
                    }
                    if !matches!(value(p, "overflow-x").as_str(), "" | "visible" | "clip")
                        || !matches!(value(p, "overflow-y").as_str(), "" | "visible" | "clip")
                    {
                        found = Some(p);
                        break;
                    }
                    cur = flat_parent_element(dom, p);
                }
                found
                    .and_then(|ns| self.style.stylo_style(dom, ns))
                    .map_or(mode, |s| s.writing_mode)
            };
            if !columns.is_empty() {
                let column_own = ["overflow-x", "overflow-y"]
                    .map(|overflow| matches!(value(id, overflow).as_str(), "" | "visible" | "clip"));
                let column_own = [own[0] && column_own[0], own[1] && column_own[1]];
                let align = self.computed_pseudo_style_value(dom, id, &style::selector_parser::PseudoElement::Column, "scroll-snap-align");
                if (column_own[0] || column_own[1]) && !align.is_empty() && align != "none" {
                    let r = self.bounding_client_rect(dom, id);
                    for (index, [cx, cy, cw, ch]) in columns.iter().copied().enumerate() {
                        let rect = Rect { x: r.x + cx, y: r.y + cy, width: cw, height: ch };
                        push_area((id, Some(index)), rect, [0.0; 4], &align, align_mode, false, column_own);
                    }
                }
            }
            if element_area {
                let r = self.bounding_client_rect(dom, id);
                let zoom = zoom_of(id);
                let margin = |side: &str| px(&value(id, &format!("scroll-margin-{side}")), 0.0) * zoom;
                let always = dir.is_some() && value(id, "scroll-snap-stop") == "always";
                push_area((id, None), r, [margin("top"), margin("right"), margin("bottom"), margin("left")], &align, align_mode, always, own);
            }
            for (b, pseudo, align) in pseudo_boxes {
                let (dx, dy) = self.ancestor_scroll_offset(dom, id);
                // (A scroller's own pseudo-element is scrolled by its offset too.)
                let (dx, dy) = if is_scroller { (dx + current.0 as f64, dy + current.1 as f64) } else { (dx, dy) };
                let (sx, sy) = if b.fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
                let r = Rect { x: b.x - sx - dx, y: b.y - sy - dy, width: b.width, height: b.height };
                let zoom = zoom_of(id);
                let margin = |side: &str| px(&self.computed_pseudo_style_value(dom, id, &pseudo, &format!("scroll-margin-{side}")), 0.0) * zoom;
                let always = dir.is_some() && self.computed_pseudo_style_value(dom, id, &pseudo, "scroll-snap-stop") == "always";
                push_area((id, Some(if matches!(pseudo, style::selector_parser::PseudoElement::Before) { SNAP_BEFORE } else { SNAP_AFTER })), r, [margin("top"), margin("right"), margin("bottom"), margin("left")], &align, align_mode, always, own);
            }
            for (index, (target_key, [mx, my, mw, mh], fixed, align, always)) in marker_areas.into_iter().enumerate() {
                let Some(target_id) = crate::geometry::node_of(dom, target_key) else { continue };
                let (dx, dy) = self.ancestor_scroll_offset(dom, id);
                let (sx, sy) = if fixed { (0.0, 0.0) } else { (self.window_scroll.0 as f64, self.window_scroll.1 as f64) };
                let r = Rect { x: mx - sx - dx, y: my - sy - dy, width: mw, height: mh };
                push_area((target_id, Some(SNAP_MARKER_BASE + index)), r, [0.0; 4], &align, align_mode, dir.is_some() && always, own);
            }
        }
        for &(sb, candidates, covering, spans, bounds, align, always) in &areas {
            let mut mine = [None, None];
            let mut position_of_area = [None, None];
            for axis in 0..2 {
                if still(axis) {
                    continue;
                }
                // (A re-snap to one box still notes where the others are, for the peers below.)
                let not_only = only.is_some_and(|o| o[axis].is_some_and(|b| b != sb));
                let (Some(mut c), Some(t)) = (candidates[axis], target[axis]) else { continue };
                // A scroller that snaps one axis snaps to the areas visible on the other at the scroll
                // offset it ends at, not to a nearer one out of sight (CSS Scroll Snap 1 § 6.1; WPT
                // css-scroll-snap `snap-to-visible-areas-x-axis`, `-y-axis`). An area touching the
                // snapport counts as visible.
                if snap_x != snap_y && only.is_none() {
                    let other = 1 - axis;
                    let cross = target[other].unwrap_or(from[other]);
                    let (pad_start, pad_end, size) = if other == 0 { (pl, pr, width) } else { (pt, pb, height) };
                    if bounds[other].1 < cross + pad_start || bounds[other].0 > cross + size - pad_end {
                        continue;
                    }
                }
                if covering[axis] && t >= spans[axis].0 - 1.0 && t <= spans[axis].1 + 1.0 {
                    let other = 1 - axis;
                    let (start, end) = bounds[axis];
                    let mut occupied: Vec<_> = areas.iter().filter_map(|(_, points, _, _, rect, _, _)| {
                        let (lo, hi) = rect[axis];
                        (points[axis].is_some() && lo >= start && hi <= end && (lo > start || hi < end)
                            && rect[other].1 >= bounds[other].0 && rect[other].0 <= bounds[other].1).then_some((lo, hi))
                    }).collect();
                    occupied.sort_unstable_by(|first, second| first.0.total_cmp(&second.0));
                    let pad = [pl, pt][axis];
                    let far = [width - pr, height - pb][axis];
                    let mut cursor = start;
                    let mut nearest: Option<f64> = None;
                    for (lo, hi) in occupied.into_iter().chain(std::iter::once((end, end))) {
                        if cursor < lo {
                            let near_edge = cursor - pad;
                            let far_edge = lo - far;
                            let gap = if near_edge <= far_edge { t.clamp(near_edge, far_edge) } else {
                                match align[axis] { "end" => far_edge, "center" => (near_edge + far_edge) / 2.0, _ => near_edge }
                            }.clamp(spans[axis].0, spans[axis].1);
                            if nearest.is_none_or(|prior| (gap - t).abs() < (prior - t).abs()) {
                                nearest = Some(gap);
                            }
                        }
                        cursor = cursor.max(hi);
                    }
                    if only.is_some() && nearest.is_none_or(|n| (n - t).abs() > 1.0) {
                        continue;
                    }
                    c = nearest.unwrap_or(c);
                } else if (dir.is_some() || is_resnap) && covering[axis] {
                    // A directional scroll or resnap past its span: the span's nearer end.
                    c = t.clamp(spans[axis].0, spans[axis].1);
                }
                let c = reachable(axis, c);
                position_of_area[axis] = Some(c);
                if not_only {
                    continue;
                }
                mine[axis] = Some(c);
                if let (true, Some(p)) = (always, candidates[axis]) {
                    stops[axis].push((reachable(axis, p), sb));
                }
                if !ahead(axis, c) {
                    if fallback[axis].is_none_or(|(f, _)| (c - from[axis]).abs() < (f - from[axis]).abs()) {
                        fallback[axis] = Some((c, sb));
                    }
                    continue;
                }
                if best[axis].is_none_or(|(b, _)| (c - t).abs() < (b - t).abs()) {
                    best[axis] = Some((c, sb));
                }
            }
            all.push((sb, mine));
            peer_positions.push((sb, position_of_area));
        }
        // pyro: the columns of a multi-column scroll container are snap areas when its `::column`
        // has a `scroll-snap-align` (CSS Multicol 2 § 4; WPT css-overflow
        // `column-style-change-triggers-relayout`).
        if let (Some(container), Some(source)) = (scroller, self.external.as_ref()) {
            let columns = source.column_boxes(crate::snapshot::render_key(container));
            let align = if columns.is_empty() {
                String::new()
            } else {
                self.computed_pseudo_style_value(dom, container, &style::selector_parser::PseudoElement::Column, "scroll-snap-align")
            };
            if !align.is_empty() && align != "none" {
                let [align_x, align_y] = snap_alignment(&align, mode);
                let (bl, bt) = (px(&value(container, "border-left-width"), 0.0), px(&value(container, "border-top-width"), 0.0));
                let position = |a: &str, start: f64, end: f64, pad_start: f64, pad_end: f64, size: f64| match a {
                    "start" => Some(start - pad_start),
                    "end" => Some(end - (size - pad_end)),
                    "center" => Some((start + end) / 2.0 - (pad_start + (size - pad_start - pad_end) / 2.0)),
                    _ => None,
                };
                // (Each column by its index, which a re-snap follows: review of round 6.)
                for (index, [cx, cy, cw, ch]) in columns.into_iter().enumerate() {
                    let (left, right, top, bottom) = (cx - bl, cx - bl + cw, cy - bt, cy - bt + ch);
                    let candidates = [
                        snap_x.then(|| position(align_x, left, right, pl, pr, width)).flatten(),
                        snap_y.then(|| position(align_y, top, bottom, pt, pb, height)).flatten(),
                    ];
                    for axis in 0..2 {
                        if only.is_some_and(|o| o[axis].is_some_and(|b| b != (container, Some(index)))) || still(axis) {
                            continue;
                        }
                        let (Some(c), Some(t)) = (candidates[axis], target[axis]) else { continue };
                        let c = reachable(axis, c);
                        if !ahead(axis, c) {
                            if fallback[axis].is_none_or(|(f, _)| (c - from[axis]).abs() < (f - from[axis]).abs()) {
                                fallback[axis] = Some((c, (container, Some(index))));
                            }
                            continue;
                        }
                        if best[axis].is_none_or(|(b, _)| (c - t).abs() < (b - t).abs()) {
                            best[axis] = Some((c, (container, Some(index))));
                        }
                    }
                }
            }
        }
        // `scroll-snap-type: pair`: one area aligned on both axes (the others are ignored): the one
        // nearest the end position, or for a directional scroll the one whose direction from the
        // scroll offset is nearest the scroll's (the greatest cosine; WPT css-scroll-snap
        // `scroll-snap-type-pair-001`..`-007`).
        if pair {
            let only_box = only.and_then(|o| o[0].or(o[1]));
            let goal = [target[0].unwrap_or(from[0]), target[1].unwrap_or(from[1])];
            let mut by_direction: Option<(f64, [f64; 2], SnapBox)> = None;
            let mut nearest: Option<(f64, [f64; 2], SnapBox)> = None;
            for &(sb, candidates, _, _, _, _, _) in &areas {
                let (Some(c0), Some(c1)) = (candidates[0], candidates[1]) else { continue };
                if only_box.is_some_and(|b| b != sb) {
                    continue;
                }
                let point = [reachable(0, c0), reachable(1, c1)];
                let distance = (point[0] - goal[0]).hypot(point[1] - goal[1]);
                if nearest.is_none_or(|(d, _, _)| distance < d) {
                    nearest = Some((distance, point, sb));
                }
                if let Some(d) = dir {
                    let (vx, vy) = (point[0] - from[0], point[1] - from[1]);
                    let (dx, dy) = (d[0] as f64, d[1] as f64);
                    let (length, scroll_length) = (vx.hypot(vy), dx.hypot(dy));
                    if length > 0.0 && scroll_length > 0.0 {
                        let cosine = (vx * dx + vy * dy) / (length * scroll_length);
                        if cosine > 0.0 && by_direction.is_none_or(|(c, _, _)| cosine > c) {
                            by_direction = Some((cosine, point, sb));
                        }
                    }
                }
            }
            let picked = if dir.is_some() { by_direction.or(if mandatory { nearest } else { None }) } else { nearest };
            best = match picked {
                Some((_, point, id)) => [Some((point[0], id)), Some((point[1], id))],
                None => [None, None],
            };
        }
        if dir.is_some() && !pair {
            for axis in 0..2 {
                // (Only `mandatory` must rest on a snap position: `proximity` with nothing ahead
                // lands where it was sent, not back where it was.)
                if best[axis].is_none() && mandatory {
                    best[axis] = fallback[axis];
                }
                // A `scroll-snap-stop: always` position strictly between the scroll offset now
                // and the chosen one stops the scroll: the nearest such (CSS Scroll Snap 1 § 5.2).
                let Some((b, _)) = best[axis] else { continue };
                let (lo, hi) = if b.round() > from[axis] { (from[axis], b.round()) } else { (b.round(), from[axis]) };
                let passed = stops[axis].iter().filter(|(p, _)| p.round() > lo && p.round() < hi);
                if let Some(&stop) = passed.min_by(|first, second| (first.0 - from[axis]).abs().total_cmp(&(second.0 - from[axis]).abs())) {
                    best[axis] = Some(stop);
                }
            }
        }
        // A scroller snapping both axes ends on a visible area: when the nearest position of each axis
        // together show none, the axis nearer its target snaps as it is and the other snaps among the
        // areas visible there (WPT css-scroll-snap `snap-to-visible-areas-both`).
        if snap_x && snap_y && !pair && dir.is_none() && only.is_none() {
            if let ([Some((bx, _sb_x)), Some((by, _sb_y))], [Some(target_x), Some(target_y)]) = (best, target) {
                let vis_axis = |lo: f64, hi: f64, port_lo: f64, port_hi: f64| {
                    if hi > lo { hi > port_lo && lo < port_hi } else { lo >= port_lo && lo <= port_hi }
                };
                let visible = |px: f64, py: f64, bounds: &[(f64, f64); 2]| {
                    vis_axis(bounds[0].0, bounds[0].1, px + pl, px + width - pr)
                        && vis_axis(bounds[1].0, bounds[1].1, py + pt, py + height - pb)
                };
                let has_visible = |axis: usize, pos: f64, px: f64, py: f64| {
                    areas.iter().any(|a| {
                        let matches_pos = a.1[axis].is_some_and(|p| (reachable(axis, p) - pos).abs() < 1.0)
                            || (a.2[axis] && pos >= reachable(axis, a.3[axis].0) - 1.0 && pos <= reachable(axis, a.3[axis].1) + 1.0);
                        matches_pos && visible(px, py, &a.4)
                    })
                };
                let valid = has_visible(0, bx, bx, by) && has_visible(1, by, bx, by);
                if !valid && !areas.is_empty() {
                    let best_for = |first: usize, fixed: f64, aim: f64| -> Option<(f64, SnapBox)> {
                        let second = 1 - first;
                        let mut pick: Option<(f64, SnapBox)> = None;
                        for &(sb, points, _, _, bounds, _, _) in &areas {
                            let Some(point) = points[second] else { continue };
                            let point = reachable(second, point);
                            let (px, py) = if first == 0 { (fixed, point) } else { (point, fixed) };
                            if !visible(px, py, &bounds) || !has_visible(first, fixed, px, py) {
                                continue;
                            }
                            if pick.is_none_or(|(p, _)| (point - aim).abs() < (p - aim).abs()) {
                                pick = Some((point, sb));
                            }
                        }
                        pick
                    };
                    let cand_y = best_for(0, bx, target_y);
                    let cand_x = best_for(1, by, target_x);
                    match (cand_y, cand_x) {
                        (Some((py, sy)), Some((px, sx))) => {
                            let d0 = (bx - target_x).hypot(py - target_y);
                            let d1 = (px - target_x).hypot(by - target_y);
                            if d0 < d1 - 1e-6 {
                                best[1] = Some((py, sy));
                            } else {
                                best[0] = Some((px, sx));
                            }
                        }
                        (Some(py), None) => best[1] = Some(py),
                        (None, Some(px)) => best[0] = Some(px),
                        (None, None) => {}
                    }
                }
            }
        }
        // Several boxes at the same position on an axis: the box at the snap position on both axes
        // wins (Chromium picks a box aligned on both before one aligned on a single axis).
        let picked = [best[0].map(|b| b.0), best[1].map(|b| b.0)];
        // pyro: of the areas aligned at the chosen position on an axis, the one that holds the
        // focused element, then the one holding the `:target`, then an innermost one (no other
        // candidate inside it), then one aligned on both axes, then the first in tree order (CSS
        // Scroll Snap 1 § 6.2.3; WPT css-scroll-snap `snap-after-relayout/multiple-aligned-targets`).
        // The focused and the targeted must be in the snapport.
        if only.is_none() && !pair {
            let focused = dom.focused(doc).ok().flatten();
            let url_target = dom.url_target_element(doc);
            let contains = |outer: NodeId, inner: NodeId| dom.contains(outer, inner).unwrap_or(false);
            for axis in 0..2 {
                let other = 1 - axis;
                let Some(p) = picked[axis] else { continue };
                if best[axis].is_some_and(|(_, (_, column))| column.is_some_and(|c| c < SNAP_BEFORE)) {
                    continue;
                }
                let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 0.5);
                let aligned: Vec<SnapBox> = all.iter().filter(|(_, c)| close(c[axis], p)).map(|(id, _)| *id).collect();
                if aligned.len() < 2 {
                    continue;
                }
                let cross = picked[other].or(target[other]).unwrap_or(from[other]);
                let (pad_start, pad_end, size) = if other == 0 { (pl, pr, width) } else { (pt, pb, height) };
                let in_view = |id: SnapBox| {
                    areas.iter().find(|area| area.0 == id).is_some_and(|area| area.4[other].1 >= cross + pad_start && area.4[other].0 <= cross + size - pad_end)
                };
                let mut chosen: Option<((bool, bool, bool, bool), SnapBox)> = None;
                for &id in &aligned {
                    let key = (
                        focused.is_some_and(|f| contains(id.0, f)) && in_view(id),
                        url_target.is_some_and(|t| contains(id.0, t)) && in_view(id),
                        !aligned.iter().any(|&inner| inner.0 != id.0 && contains(id.0, inner.0)),
                        picked[other].is_some_and(|q| all.iter().any(|(a, c)| *a == id && close(c[other], q))),
                    );
                    if chosen.is_none_or(|(best_key, _)| key > best_key) {
                        chosen = Some((key, id));
                    }
                }
                if let Some((_, id)) = chosen {
                    best[axis] = Some((p, id));
                }
            }
        }
        for axis in 0..2 {
            let other = 1 - axis;
            let (Some(p), Some(q)) = (picked[axis], picked[other]) else { continue };
            if only.is_none() {
                continue;
            }
            let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 0.5);
            if let Some((id, _)) = all.iter().find(|(_, c)| close(c[axis], p) && close(c[other], q)) {
                best[axis] = Some((p, *id));
            }
        }
        let mut chosen = none;
        let mut snap = |axis: usize, t: Option<i64>, size: f64| match (t, best[axis]) {
            (Some(_), Some((b, id))) if mandatory || only.is_some_and(|o| o[axis].is_some()) || target[axis].is_some_and(|t| (b - t).abs() <= size / 3.0) => {
                chosen[axis] = Some(id);
                Some(b.round() as i64)
            }
            _ => t,
        };
        let x = snap(0, tx, width);
        let y = snap(1, ty, height);
        // The boxes aligned at the position each axis snapped to (CSS Scroll Snap 1 § 6.2.3: any of
        // them may be preferred when the layout changes, one holding the focused element first).
        let mut peers: [Vec<SnapBox>; 2] = [Vec::new(), Vec::new()];
        for axis in 0..2 {
            if let (Some(_), Some((p, _))) = (chosen[axis], best[axis]) {
                peers[axis] = peer_positions.iter().filter(|(_, c)| c[axis].is_some_and(|c| (c - p).abs() < 0.5)).map(|(sb, _)| *sb).collect();
            }
        }
            let vis_x = x.map_or(from[0], |v| v as f64);
            let vis_y = y.map_or(from[1], |v| v as f64);
            let area_visible = |sb: SnapBox| {
                areas.iter().find(|a| a.0 == sb).is_some_and(|a| {
                    a.4[0].1 >= vis_x + pl && a.4[0].0 <= vis_x + width - pr
                        && a.4[1].1 >= vis_y + pt && a.4[1].0 <= vis_y + height - pb
                })
            };
            let any_visible = match (chosen[0], chosen[1]) {
                (Some(a), Some(b)) => area_visible(a) || area_visible(b),
                (Some(a), None) | (None, Some(a)) => area_visible(a),
                (None, None) => true,
            };
            self.last_snap_visible.set(any_visible);
            *self.last_peers.borrow_mut() = peers;
        (x, y, chosen)
    }

    /// pyro: after a layout change, each scroller that snapped snaps again to the box it snapped
    /// to (or, when that box no longer has a snap position, to the nearest one), as Chromium
    /// re-snaps (CSS Scroll Snap 1 § 6.2.3). Adds the scrollers that moved to `moved`.
    fn resnap(&mut self, dom: &Dom, moved: &mut Vec<ScrollTarget>) {
        let contains = |ancestor: NodeId, desc: NodeId| {
            let mut cur = Some(desc);
            for _ in 0..256 {
                let Some(id) = cur else { break };
                if id == ancestor {
                    return true;
                }
                cur = dom.parent(id).ok().flatten().or_else(|| dom.fragment_host(id).ok().flatten());
            }
            false
        };
        let mut snapped: Vec<(Option<NodeId>, [Option<SnapBox>; 2])> = self.snapped.iter().map(|(k, v)| (*k, *v)).collect();
        snapped.sort_by_key(|(k, _)| k.map(|k| (k.idx, k.gen)));
        for (scroller, targets) in snapped {
            // (A smooth scroll or active touch pan is moving it: it keeps its committed snap target.)
            if self.smooth_targets.contains(&scroller) || self.active_pan_snaps.contains_key(&scroller) {
                continue;
            }
            if let Some(el) = scroller {
                if !dom.is_connected(el).unwrap_or(false) || !self.is_visible(dom, el) {
                    self.store_snap(scroller, None);
                    continue;
                }
            }
            let current = match scroller {
                Some(el) => self.element_scroll.get(&el).copied().unwrap_or((0, 0)),
                None => self.window_scroll,
            };
            let (tx, ty) = (Some(current.0 as i64), Some(current.1 as i64));
            let mut alive = targets.map(|t| t.filter(|(el, _)| dom.is_connected(*el).unwrap_or(false)));
            let doc = self.style.document();
            let focused = dom.focused(doc).ok().flatten();
            let url_target = dom.url_target_element(doc);
            let focus_changed = self.snap_focus.get(&scroller) != Some(&(focused, url_target));
            if focus_changed {
                if let Some(peers) = self.snap_peers.get(&scroller) {
                    for axis in 0..2 {
                        if peers[axis].len() <= 1 {
                            continue;
                        }
                        let pick = |wanted: Option<NodeId>| {
                            let wanted = wanted?;
                            peers[axis]
                                .iter()
                                .copied()
                                .find(|&(el, _)| dom.is_connected(el).unwrap_or(false) && contains(el, wanted))
                        };
                        if let Some(preferred) = pick(focused).or_else(|| pick(url_target)) {
                            alive[axis] = Some(preferred);
                        }
                    }
                }
            }
            let (mut x, mut y, mut chosen) = self.snap_positions(dom, scroller, current, tx, ty, Some(alive), None, true);
            // If two distinct targets on X and Y are no longer simultaneously visible in the snapport,
            // keep one target and re-snap the other axis among areas visible there (CSS Scroll Snap 1 §6.2.3).
            let mut fell_back = false;
            if alive[0].is_some() && alive[1].is_some() && alive[0] != alive[1] && !self.last_snap_visible.get() {
                let (x0, y0, c0) = self.snap_positions(dom, scroller, current, tx, ty, Some([alive[0], None]), None, true);
                if self.last_snap_visible.get() && c0.iter().any(Option::is_some) {
                    (x, y, chosen) = (x0, y0, c0);
                    fell_back = true;
                } else {
                    let (x1, y1, c1) = self.snap_positions(dom, scroller, current, tx, ty, Some([None, alive[1]]), None, true);
                    if self.last_snap_visible.get() && c1.iter().any(Option::is_some) {
                        (x, y, chosen) = (x1, y1, c1);
                        fell_back = true;
                    }
                }
            }
            // The box it snapped to has no snap position any more: the nearest one.
            if chosen[0].is_none() && chosen[1].is_none() {
                (x, y, chosen) = self.snap_positions(dom, scroller, current, tx, ty, None, None, true);
                fell_back = true;
            }
            if chosen.iter().all(Option::is_none) {
                self.store_snap(scroller, None);
                continue;
            }
            self.store_snap(scroller, Some(chosen));
            self.snap_focus.insert(scroller, (focused, url_target));
            let fresh_peers = self.last_peers.take();
            if fell_back {
                self.snap_peers.insert(scroller, fresh_peers);
            } else {
                // Keep only peers that were already aligned when the scroller snapped so a newly
                // aligned focused element does not steal the selected target across a layout shift.
                let prior = self.snap_peers.remove(&scroller).unwrap_or_default();
                let kept = [0, 1].map(|axis| {
                    if prior[axis].is_empty() {
                        fresh_peers[axis].clone()
                    } else {
                        fresh_peers[axis]
                            .iter()
                            .copied()
                            .filter(|p| {
                                prior[axis].contains(p)
                                    || (!focused.is_some_and(|f| contains(p.0, f))
                                        && !url_target.is_some_and(|u| contains(p.0, u)))
                            })
                            .collect()
                    }
                });
                self.snap_peers.insert(scroller, kept);
            }
            let (x, y) = (x.unwrap_or(current.0 as i64), y.unwrap_or(current.1 as i64));
            match scroller {
                Some(el) => {
                    let next = (self.clamp_scroll(dom, el, Axis::Width, x), self.clamp_scroll(dom, el, Axis::Height, y));
                    if next != current {
                        self.element_scroll.insert(el, next);
                        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
                        self.scroll_generation = self.scroll_generation.wrapping_add(1);
                        if !moved.contains(&ScrollTarget::Container(el)) {
                            moved.push(ScrollTarget::Container(el));
                        }
                    }
                }
                None => {
                    let (rx, ry) = self.viewport_scroll_range(dom);
                    let next = (
                        x.clamp(rx.0 as i64, rx.1 as i64) as i32,
                        y.clamp(ry.0 as i64, ry.1 as i64) as i32,
                    );
                    if next != self.window_scroll {
                        self.window_scroll = next;
                        self.scroll_generation = self.scroll_generation.wrapping_add(1);
                        if !moved.contains(&ScrollTarget::Viewport) {
                            moved.push(ScrollTarget::Viewport);
                        }
                    }
                }
            }
        }
        // Re-evaluate pending snap targets for scrollers in an active touch pan (for
        // `scrollsnapchanging` after a layout change while the pointer is still down).
        let pan_scrollers: Vec<Option<NodeId>> = self.active_pan_snaps.keys().copied().collect();
        for scroller in pan_scrollers {
            if let Some(el) = scroller {
                if !dom.is_connected(el).unwrap_or(false) || !self.is_visible(dom, el) {
                    self.active_pan_snaps.insert(scroller, [None, None]);
                    continue;
                }
            }
            let current = self.scroll_position(scroller);
            let (_, _, chosen) = self.snap_positions(
                dom,
                scroller,
                current,
                Some(current.0 as i64),
                Some(current.1 as i64),
                None,
                None,
                true,
            );
            self.active_pan_snaps.insert(scroller, chosen);
        }
    }

    /// pyro: whether the document has an element styled with a `scroll-snap-type` (as of the last
    /// sync): its scroll offsets are re-clamped after DOM changes though none is scrolled, for
    /// [`Self::snap_unsnapped`].
    pub fn snap_owed(&self) -> bool {
        if self.external.as_ref().filter(|s| s.active()).is_some_and(|s| s.uses_scroll_snap()) || !self.snapped.is_empty() {
            self.ever_used_scroll_snap.set(true);
            return true;
        }
        self.ever_used_scroll_snap.get()
    }

    /// pyro: CSS Scroll Snap 1 § 6.2.3: a mandatory snap container that is not snapped (it had no
    /// snap position when it last snapped, or its `scroll-snap-type` just became mandatory) snaps
    /// at its scroll position after the DOM or a style changes, as Chromium snaps after layout: an
    /// area added or given a `scroll-snap-align`, or the snap type set or changed, snaps it (WPT
    /// css-scroll-snap `snap-after-relayout/*`). Snapped ones re-snap in [`Self::resnap`]. Looked
    /// for once per DOM version. Adds the scrollers that moved to `moved`.
    fn snap_unsnapped(&mut self, dom: &Dom, moved: &mut Vec<ScrollTarget>) {
        if !self.snap_owed() {
            return;
        }
        let version = dom.version();
        if self.unsnapped_checked.replace(version) == Some(version) {
            return;
        }
        let Some(source) = self.synced_geometry_source(dom).cloned() else { return };
        // (The source lists every snapping container, for the initial snap; this one is for mandatory ones.)
        let mut containers: Vec<NodeId> = source
            .mandatory_snap_containers()
            .into_iter()
            .filter_map(|key| node_of(dom, key))
            .filter(|&el| {
                let st = self.style.computed_value(dom, el, "scroll-snap-type").unwrap_or_default();
                !st.is_empty() && st != "none"
            })
            .collect();
        containers.sort_by_key(|k| (k.idx, k.gen));
        containers.dedup();
        let doc = self.style.document();
        let root = dom.document_element(doc).ok().flatten();
        for el in containers {
            // (The root's snap type is the viewport's, below.)
            if Some(el) == root
                || self.snapped.contains_key(&Some(el))
                || self.smooth_targets.contains(&Some(el))
                || self.active_pan_snaps.contains_key(&Some(el))
                || !dom.is_connected(el).unwrap_or(false)
                || !self.is_visible(dom, el)
            {
                continue;
            }
            let current = self.element_scroll.get(&el).copied().unwrap_or((0, 0));
            let (cx, cy) = (Some(current.0 as i64), Some(current.1 as i64));
            let (tx, ty) = self.snap_scroll(dom, Some(el), current, cx, cy, None);
            let x = tx.map_or(current.0, |t| self.clamp_scroll(dom, el, Axis::Width, t));
            let y = ty.map_or(current.1, |t| self.clamp_scroll(dom, el, Axis::Height, t));
            if (x, y) != current {
                self.element_scroll.insert(el, (x, y));
        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
        self.saved_element_scroll.remove(&el);
                self.scroll_generation = self.scroll_generation.wrapping_add(1);
                if !moved.contains(&ScrollTarget::Container(el)) {
                    moved.push(ScrollTarget::Container(el));
                }
                if !self.unsnapped_moves.contains(&ScrollTarget::Container(el)) {
                    self.unsnapped_moves.push(ScrollTarget::Container(el));
                }
            }
        }
        // The viewport, when the root's `scroll-snap-type` snaps (mandatory or proximity).
        if !self.snapped.contains_key(&None)
            && !self.smooth_targets.contains(&None)
            && !self.active_pan_snaps.contains_key(&None)
        {
            let snaps = root.is_some_and(|root| {
                let st = self.style.computed_value(dom, root, "scroll-snap-type").unwrap_or_default();
                !st.is_empty() && st != "none"
            });
            if snaps {
                let (x, y) = self.window_scroll;
                // (A snap that does not move it keeps its scroll target.)
                let target = self.scroll_targets.get(&None).copied();
                if self.window_scroll_to(dom, Some(x), Some(y)) {
                    if !moved.contains(&ScrollTarget::Viewport) {
                        moved.push(ScrollTarget::Viewport);
                    }
                    if !self.unsnapped_moves.contains(&ScrollTarget::Viewport) {
                        self.unsnapped_moves.push(ScrollTarget::Viewport);
                    }
                } else if let Some(target) = target {
                    self.scroll_targets.insert(None, target);
                    self.scroll_targets_generation += 1;
                }
            }
        }
    }

    /// pyro: computes and records the pending snap targets for `scroller` at `pos` during an
    /// active un-snapped touch pan (for `scrollsnapchanging`), without snapping or moving it.
    pub fn update_pan_snap(&mut self, dom: &Dom, scroller: Option<NodeId>, pos: (i32, i32)) {
        let (_, _, chosen) =
            self.snap_positions(dom, scroller, pos, Some(pos.0 as i64), Some(pos.1 as i64), None, None, false);
        self.active_pan_snaps.insert(scroller, chosen);
    }

    /// pyro: clears the active touch pan pending snap state for `scroller` when the pan ends.
    pub fn clear_pan_snap(&mut self, scroller: Option<NodeId>) {
        self.active_pan_snaps.remove(&scroller);
    }

    pub fn take_unsnapped_moves(&mut self) -> Vec<ScrollTarget> {
        std::mem::take(&mut self.unsnapped_moves)
    }

    pub fn take_wheel_snap_backs(&mut self) -> Vec<(ScrollTarget, (i32, i32), (i32, i32))> {
        std::mem::take(&mut self.wheel_snap_backs)
    }

    fn push_wheel_snap_back(&mut self, target: ScrollTarget, un_snapped: (i32, i32), cur: (i32, i32)) {
        if let Some((_, from, _)) = self.wheel_snap_backs.iter_mut().find(|(t, _, _)| *t == target) {
            if un_snapped.0 != cur.0 {
                from.0 = un_snapped.0;
            }
            if un_snapped.1 != cur.1 {
                from.1 = un_snapped.1;
            }
        } else {
            self.wheel_snap_backs.push((target, un_snapped, cur));
        }
    }

    /// pyro: CSS Scroll Snap 2 § 5.1: the scrollers (`None`: the viewport) whose snap targets
    /// (`scrollsnapchanging` and/or `scrollsnapchange`) changed since their snap events last
    /// reported them, with their new targets (block, inline; `None`: not snapped on that axis),
    /// in element order, the viewport first. Each is taken as reported. A disconnected scroller
    /// is dropped unreported.
    pub fn take_snap_changes(&mut self, dom: &Dom) -> Vec<(Option<NodeId>, [Option<NodeId>; 2], bool, bool)> {
        if self.snapped.is_empty()
            && self.reported_snaps.is_empty()
            && self.active_pan_snaps.is_empty()
            && self.reported_changing_snaps.is_empty()
        {
            return Vec::new();
        }
        let mut scrollers: Vec<Option<NodeId>> = self
            .snapped
            .keys()
            .chain(self.reported_snaps.keys())
            .chain(self.active_pan_snaps.keys())
            .chain(self.reported_changing_snaps.keys())
            .copied()
            .collect();
        scrollers.sort_by_key(|k| k.map(|k| (k.idx, k.gen)));
        scrollers.dedup();
        let doc = self.style.document();
        let mut changes = Vec::new();
        for scroller in scrollers {
            // (A smooth scroll is moving it: its targets are reported when it lands, before its
            // `scrollend`; the instant write that started it already chose where it snaps.)
            if self.smooth_targets.contains(&scroller) {
                continue;
            }
            let panning = self.active_pan_snaps.get(&scroller).copied();
            // (By box, not element: ::before and ::after of one element are two targets, which a snap
            // event reports though both name the element.)
            let now_changing = panning.unwrap_or_else(|| self.snapped.get(&scroller).copied().unwrap_or([None, None]));
            let before_changing = self.reported_changing_snaps.get(&scroller).copied().unwrap_or([None, None]);
            let changing = now_changing != before_changing;
            if changing {
                if now_changing == [None, None] {
                    self.reported_changing_snaps.remove(&scroller);
                } else {
                    self.reported_changing_snaps.insert(scroller, now_changing);
                }
            }

            let (now_changed, changed) = if panning.is_some() {
                ([None, None], false)
            } else {
                let now = self.snapped.get(&scroller).copied().unwrap_or([None, None]);
                let before = self.reported_snaps.get(&scroller).copied().unwrap_or([None, None]);
                let changed = now != before;
                if changed {
                    if now == [None, None] {
                        self.reported_snaps.remove(&scroller);
                    } else {
                        self.reported_snaps.insert(scroller, now);
                    }
                }
                (now, changed)
            };

            if !changing && !changed {
                continue;
            }
            if scroller.is_some_and(|el| !dom.is_connected(el).unwrap_or(false)) {
                continue;
            }
            let styled = scroller.or_else(|| dom.document_element(doc).ok().flatten());
            let mode = styled
                .and_then(|el| self.style.stylo_style(dom, el).map(|style| style.writing_mode))
                .unwrap_or_else(style::logical_geometry::WritingMode::horizontal_tb);
            let resolve = |raw: [Option<SnapBox>; 2]| {
                let [x, y] = raw.map(|t| t.map(|(id, _)| snap_event_target(dom, scroller.unwrap_or(doc), id)));
                if mode.is_vertical() { [x, y] } else { [y, x] }
            };
            if changing && changed && now_changing == now_changed {
                changes.push((scroller, resolve(now_changed), true, true));
            } else {
                if changing {
                    changes.push((scroller, resolve(now_changing), true, false));
                }
                if changed {
                    changes.push((scroller, resolve(now_changed), false, true));
                }
            }
        }
        changes
    }

    /// CSS Scroll Anchoring: block-start physical side of `scroller` (`None`: the viewport).
    fn anchor_block_side(&self, dom: &Dom, scroller: Option<NodeId>) -> style::logical_geometry::PhysicalSide {
        let el = scroller.or_else(|| self.viewport_style_element(dom));
        el.and_then(|node| self.style.stylo_style(dom, node))
            .map_or_else(
                style::logical_geometry::WritingMode::horizontal_tb,
                |style| style.writing_mode,
            )
            .block_start_physical_side()
    }

    /// Whether `offset` has moved past the origin along `scroller`'s block axis.
    fn is_anchor_scrolled(&self, dom: &Dom, scroller: Option<NodeId>, offset: (i32, i32)) -> bool {
        use style::logical_geometry::PhysicalSide;
        match self.anchor_block_side(dom, scroller) {
            PhysicalSide::Top => offset.1 > 0,
            PhysicalSide::Bottom => offset.1 < 0,
            PhysicalSide::Left => offset.0 > 0,
            PhysicalSide::Right => offset.0 < 0,
        }
    }

    /// Records the layout `scroller` (`None`: the viewport) is settled in and the
    /// anchor it would keep there (anything at the block-start origin clears it).
    fn capture_scroll_anchor(&mut self, dom: &Dom, scroller: Option<NodeId>) {
        let offset = match scroller {
            Some(el) => self.element_scroll.get(&el).copied().unwrap_or((0, 0)),
            None => self.window_scroll,
        };
        if !self.is_anchor_scrolled(dom, scroller, offset) {
            self.scroll_anchors.remove(&scroller);
            return;
        }
        let sync = self.syncs.get();
        let result = self.layout_result(dom);
        let anchor = self
            .scroll_anchor(dom, &result, scroller, &|_| true, None)
            .map(|anchor| (anchor, self.anchor_fingerprint(dom, scroller, anchor)));
        let viewport = self.without_scrollbars(dom, self.window_size());
        self.scroll_anchors.insert(scroller, ScrollAnchorState { sync, layout: result, captured: anchor, viewport });
    }

    /// pyro: the computed values of the properties whose change is a suppression trigger (CSS
    /// Scroll Anchoring 1 § 2.4: position, insets, margin, padding, sizes, transforms) of `anchor`
    /// and its ancestors up to `scroller`. A change between selecting the anchor and adjusting for
    /// it suppresses the adjustment (WPT scroll-animations `view-timeline-subject-bounds-update`:
    /// the anchor's own height and margin change).
    fn anchor_fingerprint(&self, dom: &Dom, scroller: Option<NodeId>, anchor: NodeId) -> String {
        const PROPERTIES: &[&str] = &[
            "position", "top", "right", "bottom", "left", "margin-top", "margin-right", "margin-bottom",
            "margin-left", "padding-top", "padding-right", "padding-bottom", "padding-left", "width", "height",
            "min-width", "min-height", "max-width", "max-height", "transform", "translate", "rotate", "scale",
        ];
        let mut out = String::new();
        let mut current = Some(anchor);
        while let Some(el) = current.filter(|&el| Some(el) != scroller) {
            for property in PROPERTIES {
                let value = self.style.computed_value(dom, el, property).unwrap_or_default();
                // Any change of `position` of the anchor or an ancestor is a trigger, `relative` to
                // `static` too (WPT css-scroll-anchoring `ancestor-change-heuristic`: layout5).
                out.push_str(&value);
                out.push('|');
            }
            current = dom.parent_element(el).ok().flatten();
        }
        out
    }

    /// The scroll anchor of a vertically scrolled `scroller` (CSS Scroll
    /// Anchoring 2.2, as Chromium selects it): in tree order, the first
    /// element entirely inside the scrollport, descending into a partly
    /// visible one, which is the anchor when none of its descendants is.
    /// `overflow-anchor: none` excludes an element and its subtree;
    /// out-of-flow boxes are skipped and nested scrollers not entered. Like
    /// Chromium, which selects before layout, the geometry is `flow` (the
    /// previous layout) with the current tree and styles; `keep` rejects
    /// elements the new layout no longer boxes.
    fn scroll_anchor(
        &self,
        dom: &Dom,
        flow: &LayoutResult,
        scroller: Option<NodeId>,
        keep: &dyn Fn(NodeId) -> bool,
        vw_override: Option<f64>,
    ) -> Option<NodeId> {
        let Some(scroller) = scroller else {
            // pyro: the viewport (CSS Scroll Anchoring 1 § 2.2: the document scroller): the
            // scrollport is the viewport rect in document coordinates, the search starts at the
            // document element, and `overflow-anchor: none` on it or on `<body>` (the element the
            // viewport's overflow propagates from) opts the document out (WPT `opt-out`).
            let root = dom.document_element(self.document()).ok().flatten()?;
            if self.overflow_anchor_none(dom, root) || self.viewport_style_element(dom).is_some_and(|el| self.overflow_anchor_none(dom, el)) {
                return None;
            }
            let (left, top) = (self.window_scroll.0 as f64, self.window_scroll.1 as f64);
            let (cur_w, height) = self.without_scrollbars(dom, self.window_size());
            let width = vw_override.unwrap_or(cur_w);
            // (An absolute box's containing block is inside the document: `positioned`.)
            let (pad_top, pad_bottom, pad_left, pad_right) = if matches!(
                self.anchor_block_side(dom, None),
                style::logical_geometry::PhysicalSide::Left | style::logical_geometry::PhysicalSide::Right
            ) {
                let (pl, pr) = self.scroll_padding_horizontal(dom, root, width);
                (0.0, 0.0, pl, pr)
            } else {
                let (pt, pb) = self.scroll_padding_vertical(dom, root, height);
                (pt, pb, 0.0, 0.0)
            };
            let port = [
                left + pad_left,
                top + pad_top,
                (left + width - pad_right).max(left + pad_left),
                (top + height - pad_bottom).max(top + pad_top),
            ];
            return self
                .focused_anchor(dom, flow, None, port, keep)
                .or_else(|| self.anchor_in(dom, flow, self.document(), port, true, keep));
        };
        if self.overflow_anchor_none(dom, scroller) {
            return None;
        }
        let sb = flow.get(scroller)?;
        let top = sb.rect.y + sb.border[TOP] + self.scroll_top(scroller) as f64;
        let left = sb.rect.x + sb.border[LEFT] + self.scroll_left(scroller) as f64;
        let positioned = self.forms_containing_block(dom, scroller, sb);
        let (pad_top, pad_bottom, pad_left, pad_right) = if matches!(
            self.anchor_block_side(dom, Some(scroller)),
            style::logical_geometry::PhysicalSide::Left | style::logical_geometry::PhysicalSide::Right
        ) {
            let (pl, pr) = self.scroll_padding_horizontal(dom, scroller, sb.client_width);
            (0.0, 0.0, pl, pr)
        } else {
            let (pt, pb) = self.scroll_padding_vertical(dom, scroller, sb.client_height);
            (pt, pb, 0.0, 0.0)
        };
        let port = [
            left + pad_left,
            top + pad_top,
            (left + sb.client_width - pad_right).max(left + pad_left),
            (top + sb.client_height - pad_bottom).max(top + pad_top),
        ];
        self.focused_anchor(dom, flow, Some(scroller), port, keep)
            .or_else(|| self.anchor_in(dom, flow, scroller, port, positioned, keep))
    }

    fn is_editable_anchor(&self, dom: &Dom, el: NodeId) -> bool {
        dom.element(el).is_ok_and(|e| matches!(&*e.name.local, "input" | "textarea"))
            || dom.get_attribute(el, "contenteditable").ok().flatten().is_some_and(|v| !v.eq_ignore_ascii_case("false"))
    }

    /// Whether `overflow-anchor: none` is unset on `anchor` and every ancestor up to `scroller`
    /// (inclusive of `scroller`, or the root / viewport style element when `scroller` is `None`).
    fn anchor_chain_allows(&self, dom: &Dom, scroller: Option<NodeId>, anchor: NodeId) -> bool {
        match scroller {
            None => {
                let Some(root) = dom.document_element(self.document()).ok().flatten() else {
                    return false;
                };
                if self.overflow_anchor_none(dom, root)
                    || self.viewport_style_element(dom).is_some_and(|el| self.overflow_anchor_none(dom, el))
                {
                    return false;
                }
            }
            Some(sc) => {
                if self.overflow_anchor_none(dom, sc) {
                    return false;
                }
            }
        }
        let mut cur = Some(anchor);
        while let Some(el) = cur.filter(|&el| Some(el) != scroller) {
            if self.overflow_anchor_none(dom, el) {
                return false;
            }
            cur = dom.parent_element(el).ok().flatten();
        }
        scroller.is_none() || cur == scroller
    }

    /// The focused element when it is editable (a text control or an element with
    /// `contenteditable`), inside `scroller` (`None`: the document) and in `port`: it is chosen
    /// before the tree order's first candidate, so the caret stays where it is (CSS Scroll
    /// Anchoring 1 § 2.2: "priority candidate"; WPT `focus-prioritized`).
    fn focused_anchor(&self, dom: &Dom, flow: &LayoutResult, scroller: Option<NodeId>, port: [f64; 4], keep: &dyn Fn(NodeId) -> bool) -> Option<NodeId> {
        let focused = dom.focused(self.document()).ok().flatten()?;
        if !self.is_editable_anchor(dom, focused) || self.overflow_anchor_none(dom, focused) {
            return None;
        }
        if let Some(scroller) = scroller {
            let mut cur = dom.parent_element(focused).ok().flatten();
            while cur != Some(scroller) {
                cur = dom.parent_element(cur?).ok().flatten();
            }
        }
        let b = flow.get(focused)?;
        let [left, top, right, bottom] = port;
        let visible = b.rect.height > 0.0
            && b.rect.width > 0.0
            && b.rect.y + b.rect.height > top
            && b.rect.y < bottom
            && b.rect.x + b.rect.width > left
            && b.rect.x < right;
        (keep(focused) && b.position != crate::geometry::BoxPosition::Fixed && visible).then_some(focused)
    }

    /// `scroll-padding-top` and `-bottom` of `el` (CSS px) against a scrollport `height` tall: the
    /// optimal viewing region the anchor must be inside (CSS Scroll Anchoring 1 § 2.2 refers to
    /// CSS Scroll Snap 1; WPT `scroll-padding-affects-anchoring`).
    fn scroll_padding_vertical(&self, dom: &Dom, el: NodeId, height: f64) -> (f64, f64) {
        use app_units::Au;
        let Some(style) = self.style.stylo_style(dom, el) else { return (0.0, 0.0) };
        let padding = style.get_padding();
        let basis = Au::from_f64_px(height);
        let [top, bottom] = [&padding.scroll_padding_top, &padding.scroll_padding_bottom]
            .map(|value| value.to_used_value(basis).map_or(0.0, Au::to_f64_px));
        (top, bottom)
    }

    fn scroll_padding_horizontal(&self, dom: &Dom, el: NodeId, width: f64) -> (f64, f64) {
        use app_units::Au;
        let Some(style) = self.style.stylo_style(dom, el) else { return (0.0, 0.0) };
        let padding = style.get_padding();
        let basis = Au::from_f64_px(width);
        let [left, right] = [&padding.scroll_padding_left, &padding.scroll_padding_right]
            .map(|value| value.to_used_value(basis).map_or(0.0, Au::to_f64_px));
        (left, right)
    }

    /// Total used `scroll-padding` along `axis` for `el` (`None`: the root element) against
    /// scrollport size `extent` (CSS px).
    pub fn scroll_padding_sum(&self, dom: &Dom, el: Option<NodeId>, axis: Axis, extent: f64) -> f64 {
        let Some(styled) = el.or_else(|| dom.document_element(self.document()).ok().flatten()) else {
            return 0.0;
        };
        let (start, end) = match axis {
            Axis::Width => self.scroll_padding_horizontal(dom, styled, extent),
            Axis::Height => self.scroll_padding_vertical(dom, styled, extent),
        };
        (start + end).max(0.0)
    }

    /// Whether `el` (laid out as `b`) is a containing block for absolutely positioned
    /// descendants: positioned or transformed (CSS Position 3 § 3.1; the other triggers, such as
    /// `contain` and `filter`, are not considered).
    fn forms_containing_block(&self, dom: &Dom, el: NodeId, b: &LayoutBox) -> bool {
        b.position != crate::geometry::BoxPosition::Static
            || self.style.computed_value(dom, el, "transform").is_some_and(|v| !v.trim().eq_ignore_ascii_case("none"))
    }

    /// `port`: the scrollport in document coordinates (left, top, right, bottom). `positioned`: an
    /// absolutely positioned box among `parent`'s descendants has its containing block inside the
    /// scroller (`parent` or an ancestor up to the scroller forms one), so it moves with the
    /// scroller's content and may be the anchor (CSS Scroll Anchoring 1 § 2.2; WPT
    /// `abspos-containing-block-outside-scroller`). The viewport always is.
    fn anchor_in(
        &self,
        dom: &Dom,
        flow: &LayoutResult,
        parent: NodeId,
        port: [f64; 4],
        positioned: bool,
        keep: &dyn Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        for child in dom.children(parent).ok()? {
            if !dom.n(dom.check(child).ok()?).is_element() || self.overflow_anchor_none(dom, child) {
                continue;
            }
            let Some(b) = flow.get(child) else {
                // No box then (display: contents, or added since): its
                // children may have one.
                if let Some(a) = self.anchor_in(dom, flow, child, port, positioned, keep) {
                    return Some(a);
                }
                continue;
            };
            // Fixed boxes are skipped themselves, absolute ones unless their containing block is
            // inside the scroller (`b.fixed` also marks every box inside a fixed ancestor, which
            // anchors normally when the scroller is inside it too: a scroller in a fixed drawer).
            let fixed = self.style.computed_value(dom, child, "position").is_some_and(|v| v.trim().eq_ignore_ascii_case("fixed"));
            if !keep(child) || fixed || (!positioned && self.style.computed(dom, child).is_some_and(|c| c.absolutely_positioned)) {
                continue;
            }
            // CSS Scroll Anchoring 1 § 2.2: sticky-positioned boxes are not candidates either
            // (WPT `exclude-sticky`).
            if self.style.computed_value(dom, child, "position").is_some_and(|v| v.trim().eq_ignore_ascii_case("sticky")) {
                continue;
            }
            // (The root's and `<body>`'s overflow is the viewport's, which does not clip them.)
            let clips = self.style.overflow_clip_axes(dom, child);
            let propagated = dom.element(child).is_ok_and(|e| matches!(&*e.name.local, "html" | "body"));
            let clipped = !propagated && (clips.x || clips.y || self.contains_paint(dom, child));
            // The bounds of a box that does not clip include the layout overflow of its
            // descendants (floats, positioned ones, the children of a zero-height container: WPT
            // `descend-into-container-with-overflow`, `-with-float`); the root's and `<body>`'s
            // are the document's.
            let [left, top, right, bottom] = port;
            let (x0, y0) = (b.rect.x, b.rect.y);
            let (mut x1, mut y1) = (b.rect.x + b.rect.width, b.rect.y + b.rect.height);
            if propagated {
                (x1, y1) = (x1.max(flow.document_width), y1.max(flow.document_height));
            } else if !clipped {
                x1 = x1.max(b.rect.x + b.border[LEFT] + b.scroll_width);
                y1 = y1.max(b.rect.y + b.border[TOP] + b.scroll_height);
            }
            // Chromium: a candidate must occupy space and intersect the scrollport on both axes
            // (WPT `negative-layout-overflow-on-anchor`: an anchor's child left of the viewport is
            // not the anchor). A zero-height container may still hold out-of-flow content that
            // is visible (WPT `abspos-contributes-to-static-parent-bounds`).
            let intersects = y1 > top && y0 < bottom && x1 > left && x0 < right && y1 > y0 && x1 > x0;
            if !intersects {
                if !clipped && b.rect.height == 0.0 {
                    let inside = positioned || self.forms_containing_block(dom, child, b);
                    if let Some(a) = self.anchor_in(dom, flow, child, port, inside, keep) {
                        return Some(a);
                    }
                }
                continue;
            }
            if y0 >= top && y1 <= bottom && x0 >= left && x1 <= right {
                return Some(child);
            }
            // A box that clips without scrolling (`overflow: hidden`) is searched too: its partly
            // visible children can be the anchor (Chromium constrains the search to the clip, it
            // does not stop there; WPT `position-change-heuristic-in-nested-scroll-box`). A scroll
            // container or a paint-contained one is the anchor itself.
            let scrolls = self.style.overflow_axes(dom, child);
            let child_scrolled = self.element_scroll.get(&child).is_some_and(|&(sx, sy)| sx != 0 || sy != 0);
            let opaque = !propagated && (self.contains_paint(dom, child) || ((scrolls.x || scrolls.y) && child_scrolled));
            if !opaque {
                let inside = positioned || self.forms_containing_block(dom, child, b);
                let child_port = if clipped {
                    let cx0 = b.rect.x + b.border[LEFT];
                    let cy0 = b.rect.y + b.border[TOP];
                    [
                        port[0].max(cx0),
                        port[1].max(cy0),
                        port[2].min(cx0 + b.client_width),
                        port[3].min(cy0 + b.client_height),
                    ]
                } else {
                    port
                };
                if child_port[2] > child_port[0] && child_port[3] > child_port[1] {
                    if let Some(a) = self.anchor_in(dom, flow, child, child_port, inside, keep) {
                        return Some(a);
                    }
                }
            }
            return Some(child);
        }
        None
    }

    /// Whether a box inside `scroller` (`None`: any) changed between in-flow and out-of-flow
    /// positioning (absolute or fixed) from `old` to `flow`: Chromium suppresses the adjustment
    /// then, whichever box it is (CSS Scroll Anchoring 1 § 2.4; WPT `position-change-heuristic`).
    fn out_of_flow_changed(&self, dom: &Dom, old: &LayoutResult, flow: &LayoutResult, scroller: Option<NodeId>) -> bool {
        use crate::geometry::BoxPosition;
        let out_of_flow = |p: BoxPosition| matches!(p, BoxPosition::Absolute | BoxPosition::Fixed);
        old.boxes.iter().any(|(&id, before)| {
            let Some(now) = flow.get(id) else { return false };
            if out_of_flow(before.position) == out_of_flow(now.position) {
                return false;
            }
            let Some(scroller) = scroller else { return true };
            let mut cur = dom.parent_element(id).ok().flatten();
            while let Some(el) = cur {
                if el == scroller {
                    return true;
                }
                cur = dom.parent_element(el).ok().flatten();
            }
            false
        })
    }

    /// pyro: whether a scroller's anchor was selected in a layout that is not the current one: a
    /// geometry read then owes the adjustment (Chromium adjusts during layout, before the read).
    pub fn scroll_anchors_owed(&self, dom: &Dom) -> bool {
        if self.scroll_anchors.is_empty() || self.synced_geometry_source(dom).is_none() {
            return false;
        }
        let cur = self.syncs.get();
        self.scroll_anchors.values().any(|s| s.sync != cur)
    }

    /// `contain: paint` (also `strict`, `content`): the box clips its descendants' overflow.
    fn contains_paint(&self, dom: &Dom, el: NodeId) -> bool {
        self.style
            .computed_value(dom, el, "contain")
            .is_some_and(|v| v.split_ascii_whitespace().any(|t| matches!(t, "paint" | "strict" | "content")))
    }

    fn overflow_anchor_none(&self, dom: &Dom, el: NodeId) -> bool {
        self.style.computed_value(dom, el, "overflow-anchor").is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
    }

    /// Scroll anchoring after a layout change: each scroller selects its
    /// anchor in the layout it was settled in and moves by however far that
    /// anchor moved within it, as Chromium adjusts before painting (and
    /// fires `scroll`). Returns scrollers whose anchor was confirmed unchanged
    /// (`delta == 0`) or whose `sync` is already current.
    fn apply_scroll_anchors(&mut self, dom: &Dom, moved: &mut Vec<ScrollTarget>) -> Vec<Option<NodeId>> {
        if self.scroll_anchors.is_empty() || self.synced_geometry_source(dom).is_none() {
            return Vec::new();
        }
        let cur_sync = self.syncs.get();
        let new_vp = self.without_scrollbars(dom, self.window_size());
        let focused_editable = dom
            .focused(self.document())
            .ok()
            .flatten()
            .is_some_and(|f| self.is_editable_anchor(dom, f));
        let mut anchors: Vec<(Option<NodeId>, ScrollAnchorState)> =
            self.scroll_anchors.iter().map(|(&k, s)| (k, s.clone())).collect();
        anchors.sort_by_key(|(k, _)| k.map(|k| (k.idx, k.gen)));
        let mut flow_cache: Option<Rc<LayoutResult>> = None;
        let mut unchanged: Vec<Option<NodeId>> = Vec::new();
        for (scroller, state) in anchors {
            let ScrollAnchorState { sync, layout: old, captured, viewport: old_vp } = state;
            if sync == cur_sync {
                unchanged.push(scroller);
                continue;
            }
            let (x, y) = match scroller {
                Some(el) => {
                    let Some(&offset) = self.element_scroll.get(&el) else { continue };
                    if !dom.is_connected(el).unwrap_or(false) || self.contents_skipped(dom, el) {
                        continue;
                    }
                    offset
                }
                None => self.window_scroll,
            };
            if !self.is_anchor_scrolled(dom, scroller, (x, y)) {
                continue;
            }
            let el = scroller;
            use style::logical_geometry::PhysicalSide;
            let block_side = self.anchor_block_side(dom, el);
            let (horizontal, reversed) = match block_side {
                PhysicalSide::Top => (false, false),
                PhysicalSide::Bottom => (false, true),
                PhysicalSide::Left => (true, false),
                PhysicalSide::Right => (true, true),
            };
            let edge = |b: &LayoutBox| {
                let pos = if horizontal { b.rect.x } else { b.rect.y };
                let size = if horizontal { b.rect.width } else { b.rect.height };
                if reversed { pos + size } else { pos }
            };
            // Fast path: when no carry is pending, the viewport size matches, focus cannot change
            // the priority candidate, and the previously selected anchor still exists at the exact
            // same relative block-start offset (delta == 0.0), avoid building a full-document LayoutResult.
            if !focused_editable && !self.scroll_anchor_carry.contains_key(&el) && new_vp == old_vp {
                if let Some((anchor, _)) = &captured {
                    if !self.is_editable_anchor(dom, *anchor)
                        && dom.is_connected(*anchor).unwrap_or(false)
                        && !self.contents_skipped(dom, *anchor)
                        && !self.is_display_contents(dom, *anchor)
                        && self.is_visible(dom, *anchor)
                        && self.anchor_chain_allows(dom, el, *anchor)
                    {
                        if let (Some(ab), Some(oab)) = (self.layout_box(dom, *anchor), old.get(*anchor)) {
                            let fast_delta = match el {
                                Some(el) => {
                                    match (self.layout_box(dom, el), old.get(el)) {
                                        (Some(sb), Some(osb)) => Some((edge(&ab) - edge(&sb)) - (edge(oab) - edge(osb))),
                                        _ => None,
                                    }
                                }
                                None => {
                                    let origin = |vp: (f64, f64)| if !reversed { 0.0 } else if horizontal { vp.0 } else { vp.1 };
                                    Some((edge(&ab) - origin(new_vp)) - (edge(oab) - origin(old_vp)))
                                }
                            };
                            if fast_delta == Some(0.0) {
                                if let Some(slot) = self.scroll_anchors.get_mut(&el) {
                                    slot.sync = cur_sync;
                                }
                                unchanged.push(el);
                                continue;
                            }
                        }
                    }
                }
            }
            let flow = flow_cache.get_or_insert_with(|| self.layout_result(dom)).clone();
            if Rc::ptr_eq(&old, &flow) {
                if let Some(slot) = self.scroll_anchors.get_mut(&el) {
                    slot.sync = cur_sync;
                }
                unchanged.push(el);
                continue;
            }
            let keep = |n: NodeId| flow.get(n).is_some();
            let Some(anchor) = self.scroll_anchor(dom, &old, el, &keep, Some(old_vp.0)) else { continue };
            // A suppression trigger on the anchor or an ancestor since: no adjustment.
            let suppressed = captured.as_ref().is_some_and(|(captured, fingerprint)| {
                *captured == anchor && self.anchor_fingerprint(dom, el, anchor) != *fingerprint
            });
            if suppressed || self.out_of_flow_changed(dom, &old, &flow, el) {
                continue;
            }
            let (Some(ab), Some(oab)) = (flow.get(anchor), old.get(anchor)) else { continue };
            let delta = match el {
                Some(el) => {
                    let (Some(sb), Some(osb)) = (flow.get(el), old.get(el)) else { continue };
                    (edge(ab) - edge(sb)) - (edge(oab) - edge(osb))
                }
                // The viewport's block-start origin sits at `0`, or at the viewport extent along
                // a reversed block axis (`vertical-rl` / `bottom`).
                None => {
                    let origin = |vp: (f64, f64)| if !reversed { 0.0 } else if horizontal { vp.0 } else { vp.1 };
                    (edge(ab) - origin(new_vp)) - (edge(oab) - origin(old_vp))
                }
            };
            let cur_axis = if horizontal { x } else { y };
            let total = cur_axis as f64 + self.scroll_anchor_carry.get(&el).copied().unwrap_or(0.0) + delta;
            let (min_clamp, max_clamp) = if reversed { (-(i32::MAX as f64), 0.0) } else { (0.0, i32::MAX as f64) };
            let next_axis = total.round().clamp(min_clamp, max_clamp) as i32;
            let rest = if delta != 0.0 { (total - next_axis as f64).clamp(-0.5, 0.5) } else { 0.0 };
            if rest != 0.0 {
                self.scroll_anchor_carry.insert(el, rest);
            } else {
                self.scroll_anchor_carry.remove(&el);
            }
            let (nx, ny) = if horizontal { (next_axis, y) } else { (x, next_axis) };
            if (nx, ny) != (x, y) {
                match el {
                    Some(el) => {
                        self.element_scroll.insert(el, (nx, ny));
                        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
                        moved.push(ScrollTarget::Container(el));
                    }
                    None => {
                        // Within the new scroll range (WPT `anchoring-with-bounds-clamping`: the
                        // anchor's move is applied before the range clamps the offset).
                        let (rx, ry) = self.viewport_scroll_range(dom);
                        self.window_scroll = (nx.clamp(rx.0, rx.1), ny.clamp(ry.0, ry.1));
                        if self.window_scroll == (x, y) {
                            continue;
                        }
                        moved.push(ScrollTarget::Viewport);
                    }
                }
                self.scroll_generation = self.scroll_generation.wrapping_add(1);
            }
        }
        unchanged
    }

    /// Elements scrolled away from their origin, by render key
    /// (`snapshot::render_key`), with their offset (CSS px).
    pub fn scrolled_elements(&self) -> Vec<(u64, (f64, f64))> {
        if !self.has_scroll_offsets() {
            return Vec::new();
        }
        self.element_scroll
            .iter()
            .filter(|(_, &o)| o != (0, 0))
            .map(|(&el, &(x, y))| (crate::snapshot::render_key(el), (x as f64, y as f64)))
            .chain(
                self.pseudo_scroll
                    .iter()
                    .filter(|(_, &o)| o != (0, 0))
                    .map(|(&(el, p), &(x, y))| (crate::snapshot::pseudo_render_key(el, p), (x as f64, y as f64))),
            )
            .collect()
    }

    /// The `position: sticky` elements that scrolling holds away from where
    /// they are laid out, by render key, each with its own offset (CSS px;
    /// its sticky ancestors' are theirs): what painting moves them by.
    pub fn sticky_offsets(&self, dom: &Dom) -> Vec<(u64, (f64, f64))> {
        let sticky = self.sticky_map(dom);
        if sticky.is_empty() {
            return Vec::new();
        }
        let mut memo = FxHashMap::default();
        let mut out: Vec<(u64, (f64, f64))> = sticky
            .keys()
            .filter_map(|&el| {
                let offset =
                    self.sticky_delta(dom, el, &|n| sticky.get(&n).copied(), &|n| self.layout_box(dom, n), &mut memo);
                (offset != (0.0, 0.0)).then(|| (crate::snapshot::render_key(el), offset))
            })
            .collect();
        out.sort_by_key(|&(key, _)| key);
        out
    }

    /// pyro: CSS Scroll Snap 1 § 6.3: a scroll container that snaps mandatorily and was not
    /// scrolled starts at a snap position (Chromium snaps it at its first layout). Looked for once
    /// per DOM version. Whether a scroll offset changed.
    ///
    /// pyro: CSS Scroll Snap 2 § 3 first: a scroll container not yet scrolled starts scrolled to
    /// its `scroll-initial-target` ([`Self::scroll_to_initial_targets`]), from where it then snaps.
    pub fn snap_initial_positions(&mut self, dom: &Dom) -> bool {
        // pyro: free for a document no element of which was styled with a `scroll-snap-type` or
        // a `scroll-initial-target` as of the last sync (looked for again after the next: the
        // version is not marked checked).
        let Some((snap, targets)) = self
            .external
            .as_ref()
            .filter(|s| s.active())
            .map(|s| (s.uses_scroll_snap(), s.uses_scroll_initial_target()))
        else {
            return false;
        };
        if !snap && !targets {
            return false;
        }
        let version = dom.version();
        if self.initial_snap_checked.replace(Some(version)) == Some(version) {
            return false;
        }
        let Some(source) = self.synced_geometry_source(dom).cloned() else { return false };
        let mut moved = false;
        if targets {
            moved |= self.scroll_to_initial_targets(dom, &source);
        }
        if !snap {
            return moved;
        }
        for key in source.mandatory_snap_containers() {
            let Some(el) = crate::geometry::node_of(dom, key) else { continue };
            if Some(el) == dom.document_element(self.document()).ok().flatten() {
                continue;
            }
            // (An offset of zero is no scroll: a script read or a reveal that found nothing to do.)
            // (Nor one a smooth scroll moves, put back where it was: script scrolled it.)
            if self.element_scroll.get(&el).is_some_and(|&o| o != (0, 0))
                || !self.initially_snapped.insert(el)
                || self.smooth_targets.contains(&Some(el))
            {
                continue;
            }
            let (tx, ty) = self.snap_scroll(dom, Some(el), (0, 0), Some(0), Some(0), None);
            let x = tx.map_or(0, |t| self.clamp_scroll(dom, el, Axis::Width, t));
            let y = ty.map_or(0, |t| self.clamp_scroll(dom, el, Axis::Height, t));
            if (x, y) != (0, 0) {
                self.element_scroll.insert(el, (x, y));
        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
        self.saved_element_scroll.remove(&el);
                self.scroll_generation = self.scroll_generation.wrapping_add(1);
                if !self.initial_target_moves.contains(&ScrollTarget::Container(el)) {
                    self.initial_target_moves.push(ScrollTarget::Container(el));
                }
                moved = true;
            }
        }
        // pyro: the viewport too, when the root's `scroll-snap-type` snaps mandatorily.
        // (A smooth scroll moving it, put back where it was: script scrolled it.)
        if self.smooth_targets.contains(&None) {
            self.viewport_initially_snapped = true;
        }
        if self.window_scroll == (0, 0) && !self.viewport_initially_snapped {
            let doc = self.style.document();
            let snaps = dom.document_element(doc).ok().flatten().is_some_and(|root| {
                let st = self.style.computed_value(dom, root, "scroll-snap-type").unwrap_or_default();
                !st.is_empty() && st != "none"
            });
            if snaps {
                self.viewport_initially_snapped = true;
                if self.window_scroll_to(dom, Some(0), Some(0)) {
                    if !self.initial_target_moves.contains(&ScrollTarget::Viewport) {
                        self.initial_target_moves.push(ScrollTarget::Viewport);
                    }
                    moved = true;
                }
            }
        }
        moved
    }

    /// pyro: CSS Scroll Snap 2 § 3: each element styled `scroll-initial-target: nearest` scrolls
    /// its nearest scroll container (or the viewport) to it, aligned to its start edges in the
    /// container's writing mode (its `scroll-snap-align` where the container snaps that axis), as
    /// Chromium does. Only a container nobody scrolled yet, once, by its first target in tree order
    /// (a script or user scroll before it keeps its own offset). Whether a scroll offset changed.
    fn scroll_to_initial_targets(&mut self, dom: &Dom, source: &Rc<dyn GeometrySource>) -> bool {
        let mut moved = false;
        let mut winners: Vec<(Option<NodeId>, NodeId, String)> = Vec::new();
        for key in source.initial_scroll_targets() {
            let Some(el) = crate::geometry::node_of(dom, key) else { continue };
            let boxed = dom.is_connected(el).unwrap_or(false) && self.is_visible(dom, el) && self.layout_box(dom, el).is_some();
            if !boxed {
                continue;
            }
            let mut container = None;
            let mut cur = flat_parent_element(dom, el);
            while let Some(node) = cur {
                if self.is_root_container(dom, node) {
                    break;
                }
                if self.is_scroll_container(dom, node) {
                    container = Some(node);
                    break;
                }
                cur = flat_parent_element(dom, node);
            }
            if winners.iter().any(|(c, _, _)| *c == container) {
                continue;
            }
            let align = self.style.computed_value(dom, el, "scroll-snap-align").unwrap_or_default();
            winners.push((container, el, align));
        }
        // Any previously targeted container that currently has no boxed target records `None`
        // so that when a target returns to it (display toggled, intermediate scroller removed,
        // or a new target added), it scrolls again.
        self.initial_target_state.retain(|container, state| {
            if !winners.iter().any(|(c, _, _)| c == container) {
                *state = None;
            }
            container.is_none_or(|el| dom.is_connected(el).unwrap_or(false))
        });
        for (container, el, align) in winners {
            let next_state = Some((el, align));
            let prev_state = self.initial_target_state.get(&container).cloned();
            let again = prev_state.as_ref().is_some_and(|before| *before != next_state);
            if !again && self.initially_targeted.contains(&container) {
                continue;
            }
            let alignment = RevealAlignment::logical(ScrollAlign::Start, ScrollAlign::Start);
            let target = self.scroll_margin_rect(dom, el);
            match container {
                Some(node) => {
                    // (An offset of zero is no scroll: a script read or a reveal that found nothing to do.)
                    if !again && self.element_scroll.get(&node).is_some_and(|&o| o != (0, 0)) {
                        self.initially_targeted.insert(container);
                        continue;
                    }
                    let (offset_x, offset_y) =
                        alignment.offsets(|| self.style.stylo_style(dom, node).map(|style| style.writing_mode));
                    // (The target's own `scroll-snap-align` aligns it, though the container does not snap.)
                    let (offset_x, offset_y) = self.snap_aligned_offsets(dom, node, el, offset_x, offset_y, [true, true]);
                    let (x, width, y, height) = self.rect_in_scrollport(dom, node, target);
                    let (port_width, port_height) = (self.client_width(dom, node), self.client_height(dom, node));
                    let [pl, pt, pr, pb] = self.reveal_scroll_padding(dom, alignment, Some(node), port_width, port_height);
                    let left = offset_x(x - pl, width, (port_width - pl - pr).max(0.0), self.scroll_left(node) as i64);
                    let top = offset_y(y - pt, height, (port_height - pt - pb).max(0.0), self.scroll_top(node) as i64);
                    self.initially_targeted.insert(container);
                    self.initial_target_state.insert(container, next_state);
                    // (It snaps from there: `element_scroll_to` lands on a snap position.)
                    if self.element_scroll_to(dom, node, left, top) {
                        self.initially_snapped.insert(node);
                        self.initial_target_moves.push(ScrollTarget::Container(node));
                        moved = true;
                    }
                }
                None => {
                    if !again && self.window_scroll != (0, 0) {
                        self.initially_targeted.insert(None);
                        continue;
                    }
                    if self.layout_box(dom, el).is_some_and(|b| b.fixed) {
                        continue;
                    }
                    let [gl, gt, gr, gb] =
                        self.synced_geometry_source(dom).and_then(|s| s.viewport_gutters()).unwrap_or([0.0; 4]);
                    let (offset_x, offset_y) = alignment.offsets(|| {
                        self.viewport_style_element(dom).and_then(|node| self.style.stylo_style(dom, node)).map(|style| style.writing_mode)
                    });
                    let root = dom.document_element(self.document()).ok().flatten();
                    let (offset_x, offset_y) = if let Some(container) = root.or_else(|| self.viewport_style_element(dom)) {
                        self.snap_aligned_offsets(dom, container, el, offset_x, offset_y, [true, true])
                    } else {
                        (offset_x, offset_y)
                    };
                    let (width, height) = (self.inner_width() as f64 - gl - gr, self.inner_height() as f64 - gt - gb);
                    let [pl, pt, pr, pb] = self.reveal_scroll_padding(dom, alignment, root, width, height);
                    let left = offset_x(target.left() - gl - pl, target.width, (width - pl - pr).max(0.0), self.window_scroll.0 as i64);
                    let top = offset_y(target.top() - gt - pt, target.height, (height - pt - pb).max(0.0), self.window_scroll.1 as i64);
                    self.initially_targeted.insert(None);
                    self.initial_target_state.insert(None, next_state);
                    // (It snaps from there: `window_scroll_to` lands on a snap position.)
                    if self.window_scroll_to(dom, left, top) {
                        self.viewport_initially_snapped = true;
                        self.initial_target_moves.push(ScrollTarget::Viewport);
                        moved = true;
                    }
                }
            }
        }
        moved
    }

    /// pyro: the scrollers a `scroll-initial-target` scrolled since this was last asked, each once:
    /// the scroll is a scroll like any, which fires `scroll` (CSS Scroll Snap 2 § 3; WPT
    /// css-scroll-snap `scroll-initial-target-shadow-dom`).
    pub fn take_initial_target_moves(&mut self) -> Vec<ScrollTarget> {
        let mut moves = std::mem::take(&mut self.initial_target_moves);
        moves.dedup();
        moves
    }

    pub fn has_scroll_offsets(&self) -> bool {
        self.window_scroll != (0, 0)
            || self.element_scroll.values().any(|&o| o != (0, 0))
            || !self.saved_element_scroll.is_empty()
            || !self.snapped.is_empty()
            || self.pseudo_scroll.values().any(|&o| o != (0, 0))
    }

    /// Re-clamps scroll offsets to the current scrollable extents and
    /// returns the targets that moved (in element order, the viewport last).
    /// Chromium clamps a scroll position when layout shrinks the scrollable
    /// overflow below it and fires `scroll` (react-aria's virtualizer reads
    /// its window from that event when measured rows shrink the content).
    /// Flow geometry only; hidden or detached elements keep their offsets.
    pub fn clamp_scroll_offsets(&mut self, dom: &Dom) -> Vec<ScrollTarget> {
        let mut moved = Vec::new();
        self.snap_unsnapped(dom, &mut moved);
        if !self.snapped.is_empty() || !self.active_pan_snaps.is_empty() {
            self.resnap(dom, &mut moved);
        }
        if !self.has_scroll_offsets() {
            return moved;
        }
        let unchanged = self.apply_scroll_anchors(dom, &mut moved);
        // Restore saved scroll offsets for elements that became scrollable again.
        if !self.saved_element_scroll.is_empty() {
            let saved: Vec<(NodeId, (i32, i32))> = self.saved_element_scroll.iter().map(|(&k, &v)| (k, v)).collect();
            for (el, (sx, sy)) in saved {
                if !dom.is_connected(el).unwrap_or(false) || !self.is_visible(dom, el) || self.contents_skipped(dom, el) {
                    continue;
                }
                let can_x = sx != 0 && self.axis_scrolls(dom, el, Axis::Width);
                let can_y = sy != 0 && self.axis_scrolls(dom, el, Axis::Height);
                if can_x || can_y {
                    let cur = self.element_scroll.get(&el).copied().unwrap_or((0, 0));
                    let nx = if can_x { self.clamp_scroll(dom, el, Axis::Width, sx as i64) } else { cur.0 };
                    let ny = if can_y { self.clamp_scroll(dom, el, Axis::Height, sy as i64) } else { cur.1 };
                    let rem = (if can_x { 0 } else { sx }, if can_y { 0 } else { sy });
                    if rem == (0, 0) {
                        self.saved_element_scroll.remove(&el);
                    } else {
                        self.saved_element_scroll.insert(el, rem);
                    }
                    if (nx, ny) != cur {
                        self.element_scroll.insert(el, (nx, ny));
                        self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
                        self.scroll_generation = self.scroll_generation.wrapping_add(1);
                        if !moved.contains(&ScrollTarget::Container(el)) {
                            moved.push(ScrollTarget::Container(el));
                        }
                    }
                }
            }
        }
        let mut scrolled: Vec<(NodeId, (i32, i32))> =
            self.element_scroll.iter().filter(|(_, &o)| o != (0, 0)).map(|(&k, &v)| (k, v)).collect();
        scrolled.sort_by_key(|(k, _)| (k.idx, k.gen));
        for (el, (x, y)) in scrolled {
            if !dom.is_connected(el).unwrap_or(false) || !self.is_visible(dom, el) || self.contents_skipped(dom, el) {
                continue;
            }
            if x != 0 && !self.axis_scrolls(dom, el, Axis::Width) {
                self.saved_element_scroll.entry(el).or_insert((0, 0)).0 = x;
            }
            if y != 0 && !self.axis_scrolls(dom, el, Axis::Height) {
                self.saved_element_scroll.entry(el).or_insert((0, 0)).1 = y;
            }
            let limit = |layout: &Self, axis: Axis, v: i32| {
                if v == 0 {
                    return 0;
                }
                layout.clamp_scroll(dom, el, axis, v as i64)
            };
            let (nx, ny) = (limit(self, Axis::Width, x), limit(self, Axis::Height, y));
            if (nx, ny) != (x, y) {
                self.element_scroll.insert(el, (nx, ny));
                self.element_scroll_gen = self.element_scroll_gen.wrapping_add(1);
                self.scroll_generation = self.scroll_generation.wrapping_add(1);
                if !moved.contains(&ScrollTarget::Container(el)) {
                    moved.push(ScrollTarget::Container(el));
                }
            }
        }
        let mut anchored: Vec<Option<NodeId>> = self
            .element_scroll
            .iter()
            .filter(|&(&k, &o)| self.is_anchor_scrolled(dom, Some(k), o))
            .map(|(&k, _)| Some(k))
            .collect();
        // (The viewport last: after its offset is clamped below.)
        if self.is_anchor_scrolled(dom, None, self.window_scroll) {
            anchored.push(None);
        }
        self.scroll_anchors.retain(|k, _| anchored.contains(k));
        self.scroll_anchor_carry.retain(|k, _| anchored.contains(k));
        for el in anchored.iter().copied().filter(Option::is_some) {
            if unchanged.contains(&el) && !moved.contains(&ScrollTarget::Container(el.unwrap())) {
                continue;
            }
            self.capture_scroll_anchor(dom, el);
        }
        if self.window_scroll != (0, 0) {
            let (rx, ry) = self.viewport_scroll_range(dom);
            let clamped = (self.window_scroll.0.clamp(rx.0, rx.1), self.window_scroll.1.clamp(ry.0, ry.1));
            if clamped != self.window_scroll {
                self.window_scroll = clamped;
                self.scroll_generation = self.scroll_generation.wrapping_add(1);
                moved.push(ScrollTarget::Viewport);
            }
        }
        if anchored.contains(&None) && (!unchanged.contains(&None) || moved.contains(&ScrollTarget::Viewport)) {
            self.capture_scroll_anchor(dom, None);
        }
        moved
    }

    /// `clampScroll` (Element.zig:2261-2270). Zero needs no extent (no
    /// layout): `scrollTop = 0` on a container at the top stays a no-op.
    ///
    /// pyro: an axis whose scroll origin is at its end (`direction: rtl`, `row-reverse`,
    /// `column-reverse`, `wrap-reverse`) scrolls from 0 down to minus its extent, as in CSSOM
    /// View (it stayed at 0, its overflow on the start side unreachable).
    fn clamp_scroll(&self, dom: &Dom, el: NodeId, axis: Axis, target: i64) -> i32 {
        let clamped = if target == 0 {
            0
        } else if self.scroll_reversed(dom, el, axis) {
            if target >= 0 {
                0
            } else {
                let extent = self.scroll_extent(dom, el, axis).map_or(0, |e| e.floor() as i64);
                target.max(-extent)
            }
        } else if target < 0 {
            0
        } else if let Some(extent) = self.scroll_extent(dom, el, axis) {
            target.min(extent.floor() as i64)
        } else {
            target
        };
        clamped.clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }

    /// pyro: whether `el` scrolls from the end of `axis` (its scroll origin there).
    fn scroll_reversed(&self, dom: &Dom, el: NodeId, axis: Axis) -> bool {
        self.layout_box(dom, el).is_some_and(|b| match axis {
            Axis::Width => b.scroll_reversed[0],
            Axis::Height => b.scroll_reversed[1],
        })
    }

    /// `scrollContainer` (Element.zig:1788-1801): nearest ancestor-or-self
    /// whose own overflow scrolls on one of `axes`; html/body and detached
    /// chains land on the viewport.
    pub fn scroll_container(&self, dom: &Dom, el: NodeId, axes: ScrollAxes) -> ScrollTarget {
        if !axes.x && !axes.y {
            return ScrollTarget::Viewport;
        }
        if self.owned(dom, el).is_none() {
            return ScrollTarget::Viewport;
        }
        let mut cur = Some(el);
        while let Some(e) = cur {
            if self.is_root_container(dom, e) {
                break;
            }
            let s = self.style.overflow_axes(dom, e);
            if (axes.x && s.x) || (axes.y && s.y) {
                return ScrollTarget::Container(e);
            }
            cur = dom.parent_element(e).ok().flatten();
        }
        ScrollTarget::Viewport
    }

    /// `containsOverscroll` (Element.zig:1805-1809).
    pub fn contains_overscroll(&self, dom: &Dom, el: NodeId, axes: ScrollAxes) -> bool {
        let c = self.style.overscroll_contain_axes(dom, el);
        (axes.x && c.x) || (axes.y && c.y)
    }

    /// Whether the viewport's root element has `overscroll-behavior: contain | none`
    /// on any axis in `axes` (CSS Overscroll Behavior Level 1 § 2).
    pub fn viewport_contains_overscroll(&self, dom: &Dom, axes: ScrollAxes) -> bool {
        dom.document_element(self.document())
            .ok()
            .flatten()
            .is_some_and(|root| self.contains_overscroll(dom, root, axes))
    }

    /// The scroll part of a wheel over `target` (frame/user_input.zig:571-615):
    /// each axis' whole delta latches to the nearest container that can still
    /// move, else the viewport. Returns the scrollers that moved. Dispatching
    /// the cancelable `wheel` event first is the caller's job.
    /// [`Self::wheel_scroll`] at the client point (`x`, `y`) over `target`: a `::before` or
    /// `::after` box of `target` that is a scroll container under the point scrolls first, on each
    /// axis it can still move on (WPT css-overflow `before-after-pseudo-element-scrolling`).
    pub fn wheel_scroll_at(
        &mut self,
        dom: &Dom,
        target: NodeId,
        point: (f64, f64),
        delta_x: f64,
        delta_y: f64,
    ) -> Vec<ScrollTarget> {
        self.wheel_scroll_at_status(dom, target, point, delta_x, delta_y).0
    }

    /// Like [`Self::wheel_scroll_at`], also returning unconsumed `(delta_x, delta_y)` when an
    /// axis neither moved a scroll target nor hit `overscroll-behavior: contain | none`, so
    /// an ancestor frame can chain the scroll.
    pub fn wheel_scroll_at_status(
        &mut self,
        dom: &Dom,
        target: NodeId,
        point: (f64, f64),
        delta_x: f64,
        delta_y: f64,
    ) -> (Vec<ScrollTarget>, f64, f64) {
        let (mut dx, mut dy) = (delta_to_scroll(delta_x), delta_to_scroll(delta_y));
        let mut pseudo_moved = false;
        if let Some(source) = self.synced_geometry_source(dom).cloned() {
            for (pseudo, which) in [
                (1u8, style::selector_parser::PseudoElement::Before),
                (2u8, style::selector_parser::PseudoElement::After),
            ] {
                if dx == 0 && dy == 0 {
                    break;
                }
                let scrolls = |name: &str| {
                    matches!(self.computed_pseudo_style_value(dom, target, &which, name).as_str(), "hidden" | "scroll" | "auto")
                };
                if !scrolls("overflow-x") && !scrolls("overflow-y") {
                    continue;
                }
                let Some(b) = source.element_box(crate::snapshot::pseudo_render_key(target, pseudo)) else { continue };
                let (px, py) = if b.fixed {
                    point
                } else {
                    (point.0 + self.window_scroll.0 as f64, point.1 + self.window_scroll.1 as f64)
                };
                if px < b.x || py < b.y || px >= b.x + b.width || py >= b.y + b.height {
                    continue;
                }
                let max_x = (b.scroll_width - b.client_width).round().max(0.0) as i32;
                let max_y = (b.scroll_height - b.client_height).round().max(0.0) as i32;
                let current = self.pseudo_scroll.get(&(target, pseudo)).copied().unwrap_or((0, 0));
                let next = (
                    current.0.saturating_add(dx).clamp(0, max_x),
                    current.1.saturating_add(dy).clamp(0, max_y),
                );
                if next.0 != current.0 {
                    dx = 0;
                }
                if next.1 != current.1 {
                    dy = 0;
                }
                if next != current {
                    self.pseudo_scroll.insert((target, pseudo), next);
                    self.scroll_generation = self.scroll_generation.wrapping_add(1);
                    pseudo_moved = true;
                }
            }
        }
        // (A pseudo-element's scroll events go to its originating element, as Chromium sends them.)
        let mut moved = if pseudo_moved { vec![ScrollTarget::Container(target)] } else { Vec::new() };
        let (rem_x, rem_y) = self.wheel_scroll_axes(dom, target, dx, dy, delta_x, delta_y, &mut moved);
        (moved, rem_x, rem_y)
    }

    pub fn wheel_scroll(&mut self, dom: &Dom, target: NodeId, delta_x: f64, delta_y: f64) -> Vec<ScrollTarget> {
        self.wheel_scroll_status(dom, target, delta_x, delta_y).0
    }

    /// Like [`Self::wheel_scroll`], returning moved targets and unconsumed `(delta_x, delta_y)`
    /// for cross-frame scroll chaining.
    pub fn wheel_scroll_status(
        &mut self,
        dom: &Dom,
        target: NodeId,
        delta_x: f64,
        delta_y: f64,
    ) -> (Vec<ScrollTarget>, f64, f64) {
        let mut moved = Vec::new();
        let (dx, dy) = (delta_to_scroll(delta_x), delta_to_scroll(delta_y));
        let (rem_x, rem_y) = self.wheel_scroll_axes(dom, target, dx, dy, delta_x, delta_y, &mut moved);
        (moved, rem_x, rem_y)
    }

    fn wheel_scroll_axes(
        &mut self,
        dom: &Dom,
        target: NodeId,
        dx: i32,
        dy: i32,
        delta_x: f64,
        delta_y: f64,
        moved: &mut Vec<ScrollTarget>,
    ) -> (f64, f64) {
        let mut unconsumed = [0.0, 0.0];
        for (idx, (axis, d, raw)) in [
            (Axis::Width, dx, delta_x),
            (Axis::Height, dy, delta_y),
        ]
        .into_iter()
        .enumerate()
        {
            let (hit, rem) = self.scroll_axis(dom, target, axis, d);
            if let Some(t) = hit {
                if !moved.contains(&t) {
                    moved.push(t);
                }
            }
            if rem != 0 {
                unconsumed[idx] = raw;
            }
        }
        (unconsumed[0], unconsumed[1])
    }

    fn scroll_axis(&mut self, dom: &Dom, target: NodeId, axis: Axis, delta: i32) -> (Option<ScrollTarget>, i32) {
        if delta == 0 {
            return (None, 0);
        }
        let axes = match axis {
            Axis::Width => ScrollAxes { x: true, y: false },
            Axis::Height => ScrollAxes { x: false, y: true },
        };
        let mut cur = Some(target);
        while let Some(el) = cur {
            if self.is_root_container(dom, el) {
                break;
            }
            let s = self.style.overflow_axes(dom, el);
            if (axes.x && s.x) || (axes.y && s.y) {
                let cur = self.scroll_position(Some(el));
                let want = match axis {
                    Axis::Width => (cur.0.saturating_add(delta), cur.1),
                    Axis::Height => (cur.0, cur.1.saturating_add(delta)),
                };
                let un_snapped = self.clamp_scroll_position(dom, Some(el), want);
                let moved = match axis {
                    Axis::Width => self.element_scroll_to(dom, el, Some(want.0), None),
                    Axis::Height => self.element_scroll_to(dom, el, None, Some(want.1)),
                };
                if moved {
                    let next = self.scroll_position(Some(el));
                    self.note_scroll_direction(Some(el), cur, next);
                    return (Some(ScrollTarget::Container(el)), 0);
                }
                if un_snapped != cur {
                    self.push_wheel_snap_back(ScrollTarget::Container(el), un_snapped, cur);
                    return (Some(ScrollTarget::Container(el)), 0);
                }
            }
            if self.is_scroll_container_axis(dom, el, axes) && self.contains_overscroll(dom, el, axes) {
                return (None, 0);
            }
            cur = dom.parent_element(el).ok().flatten();
        }
        let cur = self.window_scroll;
        let want = match axis {
            Axis::Width => (cur.0.saturating_add(delta), cur.1),
            Axis::Height => (cur.0, cur.1.saturating_add(delta)),
        };
        let un_snapped = self.clamp_scroll_position(dom, None, want);
        let moved = match axis {
            Axis::Width => self.window_scroll_to(dom, Some(want.0), None),
            Axis::Height => self.window_scroll_to(dom, None, Some(want.1)),
        };
        if moved {
            self.note_scroll_direction(None, cur, self.window_scroll);
            (Some(ScrollTarget::Viewport), 0)
        } else if un_snapped != cur {
            self.push_wheel_snap_back(ScrollTarget::Viewport, un_snapped, cur);
            (Some(ScrollTarget::Viewport), 0)
        } else if self.viewport_contains_overscroll(dom, axes) {
            (None, 0)
        } else {
            (None, delta)
        }
    }

    /// Reveal a clipped target inside overflow ancestors, innermost
    /// first. Recompute relative geometry after each move so an inner offset is
    /// not counted again by an outer container. Explicitly scrolled containers
    /// retain the previous reveal behavior even without an overflow declaration.
    /// `target` (a client rect) inside `node`'s scrollport, in `node`'s own
    /// CSS px: (left, width, top, height) from the padding box's top-left.
    /// A transformed (scaled) container or ancestor shows its scroll offsets
    /// scaled, so client distances divide by the container's scale, as
    /// Blink's scroll into view maps the rect into the scroller's space.
    fn rect_in_scrollport(&self, dom: &Dom, node: NodeId, target: Rect) -> (f64, f64, f64, f64) {
        let container = self.bounding_client_rect(dom, node);
        let scale = |client: f64, local: f64| if client > 0.0 && local > 0.0 { client / local } else { 1.0 };
        let (width, height) = self.untransformed_size(dom, node);
        let sx = scale(container.width, width);
        let sy = scale(container.height, height);
        let legend_extra = if dom.element(node).is_ok_and(|e| e.is_html() && &*e.name.local == "fieldset") {
            self.synced_geometry_source(dom).map_or(0.0, |s| s.fieldset_legend_extra(crate::snapshot::render_key(node)))
        } else {
            0.0
        };
        (
            (target.left() - container.left()) / sx - self.client_left(dom, node),
            target.width / sx,
            (target.top() - container.top()) / sy - self.client_top(dom, node) - legend_extra,
            target.height / sy,
        )
    }

    /// Whether `node` is a scroll container on either axis (`hidden`,
    /// `scroll` or `auto`): scroll into view scrolls every one, `hidden`
    /// included, as Chromium does for script and for an action's reveal.
    fn is_scroll_container(&self, dom: &Dom, node: NodeId) -> bool {
        self.is_scroll_container_axis(dom, node, ScrollAxes { x: true, y: true })
    }

    fn is_scroll_container_axis(&self, dom: &Dom, node: NodeId, axes: ScrollAxes) -> bool {
        use style::values::specified::box_::Overflow as O;
        let scroller = |o: O| matches!(o, O::Hidden | O::Scroll | O::Auto);
        self.style.stylo_style(dom, node).is_some_and(|s| {
            let b = s.get_box();
            (axes.x && scroller(b.overflow_x)) || (axes.y && scroller(b.overflow_y))
        })
    }

    fn reveal_in_scroll_ancestors(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        let mut moved = Vec::new();
        let mut cur = dom.parent_element(el).ok().flatten();
        while let Some(node) = cur {
            if self.is_root_container(dom, node) {
                break;
            }
            let any = self.is_scroll_container(dom, node);
            let axes = ScrollAxes { x: any, y: any };
            let explicit = self.element_scroll.contains_key(&node);
            if axes.x || axes.y || explicit {
                let target = self.bounding_client_rect(dom, el);
                let (x, width, offset, height) = self.rect_in_scrollport(dom, node, target);
                let left = (axes.x || explicit)
                    .then(|| nearest_scroll_offset(x, width, self.client_width(dom, node), self.scroll_left(node) as i64))
                    .flatten();
                let visible = self.client_height(dom, node);
                let top = ((axes.y || explicit) && (offset < 0.0 || offset + height > visible)).then(|| {
                    (offset + self.scroll_top(node) as f64).trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i32
                });
                if self.element_scroll_to(dom, node, left, top) {
                    moved.push(ScrollTarget::Container(node));
                }
            }
            cur = dom.parent_element(node).ok().flatten();
        }
        moved
    }

    /// Reveal a newly focused element before focus events. Center an axis only
    /// when the box is not fully in its visible range; preserve visible axes.
    /// Uses existing synthetic boxes and scroll limits, not fabricated geometry.
    /// Auto/scroll ancestors are processed inside-out, then the viewport.
    pub fn reveal_for_focus(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        if !self.is_visible(dom, el) {
            return Vec::new();
        }
        // pyro: a `position: fixed` element whose containing block is the viewport (or a
        // descendant of one) does not move with ancestor scroll containers, and only moves with
        // viewport scroll on axes where it is anchor-scrolled to a viewport-scrolling anchor
        // (WPT css-anchor-position `scroll-to-anchored-fixed-*`).
        let fixed_to_viewport = {
            let mut found = None;
            let mut cur = Some(el);
            while let Some(n) = cur {
                if self.is_root_container(dom, n) {
                    break;
                }
                if self.position_of(dom, n) == Position::Fixed
                    && dom.check(n).ok().is_some_and(|idx| !self.has_fixed_containing_block(dom, idx))
                {
                    found = Some(n);
                    break;
                }
                cur = dom.parent_element(n).ok().flatten();
            }
            found
        };
        let mut moved = Vec::new();
        let mut parent = if fixed_to_viewport == Some(el) {
            None
        } else {
            dom.parent_element(el).ok().flatten()
        };
        while let Some(node) = parent {
            if self.is_root_container(dom, node) {
                break;
            }
            // pyro: an `overflow: hidden` axis too (Chromium's focus scrolls it; WPT css-contain
            // `contain-body-overflow-002`), on which the element fits: a visually hidden wrapper
            // (a 1px overflow: hidden box around a native control) is left alone, as an action's
            // reveal leaves it (`scroll_into_view_offset_targets`).
            let mut axes = self.style.overflow_axes(dom, node);
            if self.is_scroll_container(dom, node) {
                let target = self.bounding_client_rect(dom, el);
                axes.x = axes.x || target.width.abs() <= self.client_width(dom, node);
                axes.y = axes.y || target.height.abs() <= self.client_height(dom, node);
            }
            if axes.x || axes.y {
                // pyro: the target's `scroll-margin` grows it and the scroller's `scroll-padding`
                // shrinks the part of the scrollport that counts as visible (CSS Scroll Snap 1 § 3, § 4;
                // WPT css-scroll-snap `scroll-margin-focus`, `scroll-padding-focus`).
                let mut target = self.unshifted_sticky_scroll_margin_rect(dom, el, Some(node));
                // pyro: focusing a `<textarea>` with a non-zero selection reveals the caret line
                // (not just the top of the textarea) in ancestor scroll containers.
                if dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "textarea") {
                    if let (Ok(sel), Ok(val)) = (dom.selection_snapshot(el), dom.value(el)) {
                        let end = sel.range.1 as usize;
                        if end > 0 && target.height > 0.0 {
                            let mut u16_pos = 0usize;
                            let mut lines = 0usize;
                            for ch in val.chars() {
                                if u16_pos >= end {
                                    break;
                                }
                                if ch == '\n' {
                                    lines += 1;
                                }
                                u16_pos += ch.len_utf16();
                            }
                            let line_h = (self.style.computed_font_size(dom, Some(el)) * 1.2).max(1.0);
                            let caret_y = (lines as f64 * line_h).min((target.height - line_h).max(0.0));
                            target.y += caret_y;
                            target.height = line_h.min(target.height);
                        }
                    }
                }
                let (x, width, y, height) = self.rect_in_scrollport(dom, node, target);
                let (port_width, port_height) = (self.client_width(dom, node), self.client_height(dom, node));
                let alignment = RevealAlignment::logical(ScrollAlign::Nearest, ScrollAlign::Nearest);
                let [pad_left, pad_top, pad_right, pad_bottom] = self.reveal_scroll_padding(dom, alignment, Some(node), port_width, port_height);
                let left = axes
                    .x
                    .then(|| focus_scroll_offset(x, width, port_width, self.scroll_left(node) as i64, pad_left, pad_right))
                    .flatten();
                let top = axes
                    .y
                    .then(|| focus_scroll_offset(y, height, port_height, self.scroll_top(node) as i64, pad_top, pad_bottom))
                    .flatten();
                if (left.is_some() || top.is_some()) && self.element_scroll_to(dom, node, left, top) {
                    moved.push(ScrollTarget::Container(node));
                }
            }
            if fixed_to_viewport == Some(node) {
                break;
            }
            parent = dom.parent_element(node).ok().flatten();
        }
        let (scroll_vp_x, scroll_vp_y) = if let Some(fixed) = fixed_to_viewport {
            self.external.as_ref().map_or((false, false), |source| {
                let (dx, dy) = source.anchor_scroll_shift(
                    crate::snapshot::render_key(fixed),
                    &|key| if key.is_none() { (1.0, 1.0) } else { (0.0, 0.0) },
                    &|_| (0.0, 0.0),
                );
                (dx != 0.0, dy != 0.0)
            })
        } else {
            (true, true)
        };
        if scroll_vp_x || scroll_vp_y {
            let target = self.unshifted_sticky_scroll_margin_rect(dom, el, None);
            let root = dom.document_element(self.document()).ok().flatten();
            let alignment = RevealAlignment::logical(ScrollAlign::Nearest, ScrollAlign::Nearest);
            let [pad_left, pad_top, pad_right, pad_bottom] =
                self.reveal_scroll_padding(dom, alignment, root, self.inner_width() as f64, self.inner_height() as f64);
            let left = scroll_vp_x
                .then(|| focus_scroll_offset(target.left(), target.width, self.inner_width() as f64, self.window_scroll.0 as i64, pad_left, pad_right))
                .flatten();
            let top = scroll_vp_y
                .then(|| focus_scroll_offset(target.top(), target.height, self.inner_height() as f64, self.window_scroll.1 as i64, pad_top, pad_bottom))
                .flatten();
            if self.window_scroll_to(dom, left, top) {
                moved.push(ScrollTarget::Viewport);
            }
        }
        moved
    }

    /// `scrollIntoView` keeps the existing vertical start alignment for the
    /// viewport, after revealing clipped overflow ancestors inside-out.
    /// pyro: the activation of a `::scroll-marker` scrolls the scroll container holding its target
    /// (not the container's own ancestors, nor the viewport past it) to bring the target's scroll
    /// snap area to its `scroll-snap-align` position, `start` where it has none (CSS Overflow 5
    /// § 3.2; WPT css-overflow `scroll-marker-activation-scroll`, `-default-direction-position`,
    /// `-specified-direction-position`). A target in the viewport scrolls it as `scrollIntoView`.
    fn scroll_marker_target_into_view(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        if self.in_hidden_contents(dom, el) {
            return Vec::new();
        }
        self.force_content_visibility(dom, el);
        if !self.is_visible(dom, el) {
            return Vec::new();
        }
        let mut cur = flat_parent_element(dom, el);
        while let Some(node) = cur {
            if self.is_root_container(dom, node) || self.is_scroll_container(dom, node) {
                break;
            }
            cur = flat_parent_element(dom, node);
        }
        let Some(node) = cur.filter(|&node| !self.is_root_container(dom, node)) else {
            return self.scroll_into_view_targets(dom, el);
        };
        let mode = self.style.stylo_style(dom, node).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |style| style.writing_mode);
        let align = self.style.computed_value(dom, el, "scroll-snap-align").unwrap_or_default();
        let [align_x, align_y] = snap_alignment(&align, mode);
        let pick = |keyword: &str| -> ScrollOffsetFn {
            match keyword {
                "center" => ScrollAlign::Center,
                "end" => ScrollAlign::End,
                _ => ScrollAlign::Start,
            }
            .offset_fn()
        };
        let target = self.scroll_margin_rect(dom, el);
        let (x, width, y, height) = self.rect_in_scrollport(dom, node, target);
        let (port_width, port_height) = (self.client_width(dom, node), self.client_height(dom, node));
        let alignment = RevealAlignment::logical(ScrollAlign::Start, ScrollAlign::Start);
        let [pl, pt, pr, pb] = self.reveal_scroll_padding(dom, alignment, Some(node), port_width, port_height);
        let left = pick(align_x)(x - pl, width, (port_width - pl - pr).max(0.0), self.scroll_left(node) as i64);
        let top = pick(align_y)(y - pt, height, (port_height - pt - pb).max(0.0), self.scroll_top(node) as i64);
        if self.element_scroll_to(dom, node, left, top) {
            vec![ScrollTarget::Container(node)]
        } else {
            Vec::new()
        }
    }

    /// pyro: a click's default action on a `::scroll-marker` at the client point: scrolls to its
    /// target (CSS Overflow 5 § 3.2). A column's container scrolls the column into its
    /// scrollport as its `::column`'s `scroll-snap-align` aligns it (start without one); an
    /// element scrolls into view. Returns the scrollers that moved (WPT css-overflow
    /// `column-scroll-marker-002`, `column-scroll-marker-activation-target-current`).
    pub fn activate_scroll_marker_at(&mut self, dom: &Dom, point: (f64, f64)) -> Vec<ScrollTarget> {
        let doc_point = (point.0 + self.window_scroll.0 as f64, point.1 + self.window_scroll.1 as f64);
        let Some((key, column)) = self
            .synced_geometry_source(dom)
            .and_then(|source| source.scroll_marker_at(doc_point.0, doc_point.1))
        else {
            return Vec::new();
        };
        let Some(source) = self.synced_geometry_source(dom).cloned() else { return Vec::new() };
        self.activate_marker_target(dom, &source, key, column)
    }

    /// pyro: the target element and column index (if a `::column::scroll-marker`) of the
    /// `::scroll-marker` at viewport point `point`.
    pub fn scroll_marker_target_at(&self, dom: &Dom, point: (f64, f64)) -> Option<(NodeId, Option<u32>)> {
        let source = self.synced_geometry_source(dom)?;
        let doc_point = (point.0 + self.window_scroll.0 as f64, point.1 + self.window_scroll.1 as f64);
        let (key, column) = source.scroll_marker_at(doc_point.0, doc_point.1)?;
        Some((crate::geometry::node_of(dom, key)?, column))
    }

    /// pyro: the 0-based column ordinal in multi-column `container` where `node`'s first fragment
    /// starts, in strip/column box coordinates.
    pub fn node_starts_in_column(&self, dom: &Dom, container: NodeId, node: NodeId) -> Option<u32> {
        let source = self.synced_geometry_source(dom)?;
        let c_key = crate::snapshot::render_key(container);
        let cols = source.column_boxes(c_key);
        if cols.is_empty() {
            return None;
        }
        let c_box = self.layout_box(dom, container)?;
        let n_key = crate::snapshot::render_key(node);
        let first = source
            .element_fragments(n_key)
            .and_then(|mut frags| (!frags.is_empty()).then(|| frags.remove(0)))
            .or_else(|| self.layout_box(dom, node).map(|b| [b.rect.x, b.rect.y, b.rect.width, b.rect.height]))?;
        let sx = self.scroll_left(container) as f64;
        let sy = self.scroll_top(container) as f64;
        let fx = first[0] - c_box.rect.x + sx;
        let fy = first[1] - c_box.rect.y + sy;
        let px = fx + (first[2] * 0.5).min(1.0);
        let py = fy + (first[3] * 0.5).min(1.0);
        if let Some(i) = cols.iter().position(|&[cx, cy, cw, ch]| px >= cx && px < cx + cw && py >= cy && py < cy + ch) {
            return Some(i as u32);
        }
        cols.iter()
            .enumerate()
            .min_by(|(_, &[ax, ay, aw, ah]), (_, &[bx, by, bw, bh])| {
                let dist = |v: f64, lo: f64, size: f64| {
                    if v < lo { lo - v } else if v >= lo + size { v - (lo + size) } else { 0.0 }
                };
                dist(py, ay, ah).total_cmp(&dist(py, by, bh)).then_with(|| dist(px, ax, aw).total_cmp(&dist(px, bx, bw)))
            })
            .map(|(i, _)| i as u32)
    }

    /// pyro: the scroll container whose `::scroll-marker-group` holds the marker at the client point
    /// (the group the press on it focuses), and whether the group is in tabs mode (its markers
    /// take the focus: CSS Overflow 5 § 3.1, `scroll-marker-group: tabs`).
    pub fn scroll_marker_group_at(&self, dom: &Dom, point: (f64, f64)) -> Option<(NodeId, bool)> {
        let source = self.synced_geometry_source(dom)?;
        let doc_point = (point.0 + self.window_scroll.0 as f64, point.1 + self.window_scroll.1 as f64);
        let owner = crate::geometry::node_of(dom, source.scroll_marker_group_at(doc_point.0, doc_point.1)?)?;
        Some((owner, self.scroll_marker_group_is_tabs(dom, owner)))
    }

    /// Whether `el` has a `::scroll-marker-group` (`scroll-marker-group: before | after [tabs]`): one
    /// lookup of its style, no string.
    pub fn has_scroll_marker_group(&self, dom: &Dom, el: NodeId) -> bool {
        self.style.stylo_style(dom, el).is_some_and(|style| style.get_box().slow_clone_scroll_marker_group().generates_group())
    }

    /// Whether the `scroll-marker-group` of `owner` is in `tabs` mode.
    pub fn scroll_marker_group_is_tabs(&self, dom: &Dom, owner: NodeId) -> bool {
        self.style.computed_value(dom, owner, "scroll-marker-group").is_some_and(|v| v.split_whitespace().any(|w| w == "tabs"))
    }

    /// pyro: an arrow key at the focused marker group of `owner` (tabs mode) moves to the next
    /// marker (the arrow points to the end of the container's inline or block axis) or the previous
    /// one (to its start), cycling, and activates it: scrolls to its target (CSS Overflow 5 § 3.2;
    /// WPT css-overflow `scroll-marker-navigation-cycles`). `arrow` is the physical direction the key points to
    /// (`(dx, dy)`). Returns the scrollers that moved; `None` when the group has no markers.
    pub fn step_scroll_marker(
        &mut self,
        dom: &Dom,
        owner: NodeId,
        arrow: (i8, i8),
    ) -> Option<Vec<ScrollTarget>> {
        use style::logical_geometry::PhysicalSide;
        let side = match arrow {
            (0, -1) => PhysicalSide::Top,
            (0, 1) => PhysicalSide::Bottom,
            (-1, 0) => PhysicalSide::Left,
            (1, 0) => PhysicalSide::Right,
            _ => return None,
        };
        let source = self.synced_geometry_source(dom).cloned()?;
        let (targets, active) = source.scroll_marker_group_targets(crate::snapshot::render_key(owner))?;
        let count = targets.len();
        if count == 0 {
            return None;
        }
        let mode = self.style.stylo_style(dom, owner).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |style| style.writing_mode);
        let forward = side == mode.inline_end_physical_side() || side == mode.block_end_physical_side();
        let next = match (active, forward) {
            (Some(i), true) => (i + 1) % count,
            (Some(i), false) => (i + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        let (key, column) = targets[next]?;
        Some(self.activate_marker_target(dom, &source, key, column))
    }

    /// The default action of activating the marker that targets the element `key` (or its column
    /// `column`): scrolls to it.
    fn activate_marker_target(&mut self, dom: &Dom, source: &Rc<dyn GeometrySource>, key: u64, column: Option<u32>) -> Vec<ScrollTarget> {
        let Some(target) = crate::geometry::node_of(dom, key) else { return Vec::new() };
        let Some(index) = column else {
            return self.scroll_marker_target_into_view(dom, target);
        };
        let Some(&[cx, cy, cw, ch]) = source.column_boxes(key).get(index as usize) else { return Vec::new() };
        let mut cur = Some(target);
        while let Some(node) = cur {
            if self.is_root_container(dom, node) || self.is_scroll_container(dom, node) {
                break;
            }
            cur = flat_parent_element(dom, node);
        }
        let align = self.computed_pseudo_style_value(dom, target, &style::selector_parser::PseudoElement::Column, "scroll-snap-align");
        let align_offsets = |mode| {
            let [align_x, align_y] = snap_alignment(&align, mode);
            let pick = |keyword: &str| -> ScrollOffsetFn {
                match keyword {
                    "center" => ScrollAlign::Center,
                    "end" => ScrollAlign::End,
                    _ => ScrollAlign::Start,
                }
                .offset_fn()
            };
            (pick(align_x), pick(align_y))
        };
        let Some(node) = cur.filter(|&node| !self.is_root_container(dom, node)) else {
            let mode = self.style.stylo_style(dom, target).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |s| s.writing_mode);
            let (ox, oy) = align_offsets(mode);
            let b = self.bounding_client_rect(dom, target);
            let (vw, vh) = (self.inner_width() as f64, self.inner_height() as f64);
            let left = ox(b.left() + cx, cw, vw, self.window_scroll.0 as i64);
            let top = oy(b.top() + cy, ch, vh, self.window_scroll.1 as i64);
            return if self.window_scroll_to(dom, left, top) {
                vec![ScrollTarget::Viewport]
            } else {
                Vec::new()
            };
        };
        let mode = self.style.stylo_style(dom, node).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |s| s.writing_mode);
        let (ox, oy) = align_offsets(mode);
        let (x, width, y, height) = if node == target {
            (
                cx - self.client_left(dom, node) - self.scroll_left(node) as f64,
                cw,
                cy - self.client_top(dom, node) - self.scroll_top(node) as f64,
                ch,
            )
        } else {
            let target_box = self.bounding_client_rect(dom, target);
            let col_rect = Rect { x: target_box.left() + cx, y: target_box.top() + cy, width: cw, height: ch };
            self.rect_in_scrollport(dom, node, col_rect)
        };
        let (port_width, port_height) = (self.client_width(dom, node), self.client_height(dom, node));
        let alignment = RevealAlignment::logical(ScrollAlign::Start, ScrollAlign::Start);
        let [pl, pt, pr, pb] = self.reveal_scroll_padding(dom, alignment, Some(node), port_width, port_height);
        let left = ox(x - pl, width, (port_width - pl - pr).max(0.0), self.scroll_left(node) as i64);
        let top = oy(y - pt, height, (port_height - pt - pb).max(0.0), self.scroll_top(node) as i64);
        if self.element_scroll_to(dom, node, left, top) {
            vec![ScrollTarget::Container(node)]
        } else {
            Vec::new()
        }
    }

    /// pyro: the default action of a click on a `::scroll-button()` of `origin` scrolling in the
    /// physical direction `delta`: `origin` (the viewport for the root element) scrolls by a page,
    /// 87.5% of its scrollport on that axis (Chromium's minimum page step fraction), landing on a
    /// snap position past the current offset in that direction when it snaps (a directional
    /// scroll: an enabled button never snaps back to where it is). CSS Overflow 5 § 2.2; WPT
    /// css-overflow `scroll-buttons-activation`, `scroll-buttons-scroll-distance`,
    /// `root-scroll-button-activation`. Returns the scrollers that moved.
    pub fn activate_scroll_button(&mut self, dom: &Dom, origin: NodeId, delta: (i8, i8)) -> Vec<ScrollTarget> {
        const PAGE_FRACTION: f64 = 0.875;
        let root = dom.document_element(self.document()).ok().flatten();
        let step = |size: f64, sign: i8| (size * PAGE_FRACTION).round().max(1.0) as i32 * sign as i32;
        let moved = if Some(origin) == root {
            let left = (delta.0 != 0).then(|| step(self.inner_width() as f64, delta.0));
            let top = (delta.1 != 0).then(|| step(self.inner_height() as f64, delta.1));
            self.window_scroll_by(dom, left, top).then_some(ScrollTarget::Viewport)
        } else {
            let left = (delta.0 != 0).then(|| step(self.client_width(dom, origin), delta.0));
            let top = (delta.1 != 0).then(|| step(self.client_height(dom, origin), delta.1));
            self.element_scroll_by(dom, origin, left, top).then_some(ScrollTarget::Container(origin))
        };
        moved.into_iter().collect()
    }

    pub fn scroll_into_view(&mut self, dom: &Dom, el: NodeId) -> bool {
        !self.scroll_into_view_targets(dom, el).is_empty()
    }

    /// Changed targets in delivery order. Embedders use this to queue each
    /// container's scroll event followed by the document's viewport event.
    /// Vertical start reveal and horizontal nearest-edge reveal; not full CSS alignment.
    pub fn scroll_into_view_targets(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        if self.in_hidden_contents(dom, el) {
            return Vec::new();
        }
        self.force_content_visibility(dom, el);
        if !self.is_visible(dom, el) {
            return Vec::new();
        }
        let mut moved = self.reveal_in_scroll_ancestors(dom, el);
        let (_, dy) = self.ancestor_scroll_offset(dom, el);
        let y = match self.layout_box(dom, el) {
            // Fixed boxes do not move with the window.
            Some(b) if b.fixed => return moved,
            Some(b) => b.rect.y - dy,
            None => return moved,
        };
        let top = y.max(0.0).trunc().min(i32::MAX as f64) as i32;
        let target = self.bounding_client_rect(dom, el);
        let left =
            nearest_scroll_offset(target.left(), target.width, self.inner_width() as f64, self.window_scroll.0 as i64);
        if self.window_scroll_to(dom, left, Some(top)) {
            moved.push(ScrollTarget::Viewport);
        }
        moved
    }

    /// No-op while the target fits the viewport and its overflow ancestors.
    pub fn scroll_into_view_if_needed(&mut self, dom: &Dom, el: NodeId) -> bool {
        if !self.is_visible(dom, el) {
            return false;
        }
        let moved = self.reveal_in_scroll_ancestors(dom, el);
        let target = self.bounding_client_rect(dom, el);
        if target.top() >= 0.0
            && target.bottom() <= self.inner_height() as f64
            && nearest_scroll_offset(
                target.left(),
                target.width,
                self.inner_width() as f64,
                self.window_scroll.0 as i64,
            )
            .is_none()
        {
            return !moved.is_empty();
        }
        self.scroll_into_view(dom, el) || !moved.is_empty()
    }

    /// CDP `DOM.scrollIntoViewIfNeeded` (Blink's center-if-needed alignment),
    /// changed targets in delivery order: per axis, each overflow ancestor
    /// inside-out and then the viewport leave a box that is fully visible (or
    /// covers the scrollport) alone, center a box that is entirely hidden and
    /// bring a partly visible one in by its nearest edge. The approximate
    pub fn scroll_into_view_if_needed_targets(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        self.scroll_into_view_aligned_targets(dom, el, false)
    }

    pub fn scroll_into_view_centered_targets(&mut self, dom: &Dom, el: NodeId) -> Vec<ScrollTarget> {
        self.scroll_into_view_aligned_targets(dom, el, true)
    }

    fn scroll_into_view_aligned_targets(&mut self, dom: &Dom, el: NodeId, center: bool) -> Vec<ScrollTarget> {
        let offset: fn(f64, f64, f64, i64) -> Option<i32> =
            if center { centered_scroll_offset } else { center_if_needed_offset };
        self.scroll_into_view_offset_targets(dom, el, None, RevealAlignment::Physical(offset), false, false)
    }

    /// Script-facing `Element.scrollIntoView(options)` with an explicit
    /// alignment per logical axis (CSSOM View
    /// "scroll an element into view"), changed targets in delivery order.
    /// The default `{block: start, inline: nearest}` aligns in every scroll
    /// container on the way too, as Chromium does.
    pub fn scroll_into_view_aligned_script_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        block: ScrollAlign,
        inline: ScrollAlign,
    ) -> Vec<ScrollTarget> {
        self.scroll_into_view_script_targets(dom, el, block, inline, [true, true], false)
    }

    /// [`Self::scroll_into_view_aligned_script_targets`] with `container: "nearest"` (CSSOM View
    /// ScrollIntoViewOptions): only the nearest scroll container scrolls the element into view, or
    /// the viewport when it has none.
    pub fn scroll_into_view_nearest_script_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        block: ScrollAlign,
        inline: ScrollAlign,
    ) -> Vec<ScrollTarget> {
        self.scroll_into_view_script_targets(dom, el, block, inline, [true, true], true)
    }

    /// Script-facing `Element.scrollIntoView(options)` where `any_axes` (`[block, inline]`) marks
    /// axes whose alignment was omitted (so a non-snapping container still honors `scroll-snap-align`).
    pub fn scroll_into_view_script_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        block: ScrollAlign,
        inline: ScrollAlign,
        any_axes: [bool; 2],
        nearest: bool,
    ) -> Vec<ScrollTarget> {
        let alignment = RevealAlignment::Logical { block, inline, any_axes };
        let moved = self.scroll_into_view_offset_targets(dom, el, None, alignment, true, nearest);
        if !nearest {
            self.set_scroll_target(dom, el);
        }
        moved
    }

    /// Like [`Self::scroll_into_view_script_targets`], revealing an explicit `rect` (in this
    /// document's client coordinates) anchored to `el` (used when propagating `scrollIntoView` out
    /// of a child frame).
    pub fn scroll_into_view_rect_script_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        rect: Rect,
        block: ScrollAlign,
        inline: ScrollAlign,
        any_axes: [bool; 2],
        nearest: bool,
    ) -> Vec<ScrollTarget> {
        let alignment = RevealAlignment::Logical { block, inline, any_axes };
        let moved = self.scroll_into_view_offset_targets(dom, el, Some(rect), alignment, true, nearest);
        if !nearest {
            self.set_scroll_target(dom, el);
        }
        moved
    }

    /// CSS Overflow 5 § 2.1: `el` is the current scroll target of each scroll container it was
    /// scrolled into view in (and of the viewport).
    fn set_scroll_target(&mut self, dom: &Dom, el: NodeId) {
        if !self.is_visible(dom, el) || self.in_hidden_contents(dom, el) {
            return;
        }
        use style::values::specified::box_::Overflow as O;
        let scroller = |o: O| matches!(o, O::Hidden | O::Scroll | O::Auto);
        let mut cur = dom.parent_element(el).ok().flatten();
        while let Some(node) = cur {
            if self.is_root_container(dom, node) {
                break;
            }
            let scrolls = self.style.stylo_style(dom, node).is_some_and(|s| {
                let b = s.get_box();
                scroller(b.overflow_x) || scroller(b.overflow_y)
            });
            if scrolls {
                self.scroll_targets.insert(Some(node), el);
            }
            cur = dom.parent_element(node).ok().flatten();
        }
        self.scroll_targets.insert(None, el);
        self.scroll_targets_generation += 1;
    }

    /// [`Self::scroll_targets`] without the check that the nodes are alive (the engine drops a key
    /// it has no node for).
    fn scroll_target_keys(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = self
            .scroll_targets
            .iter()
            .map(|(scroller, &target)| {
                (scroller.map_or(u64::MAX, crate::snapshot::render_key), crate::snapshot::render_key(target))
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// Forgets the scroll target of `scroller` (`None`: the viewport): a scroll without one.
    fn clear_scroll_target(&mut self, scroller: Option<NodeId>) {
        if self.scroll_targets.remove(&scroller).is_some() {
            self.scroll_targets_generation += 1;
        }
    }

    /// The current scroll targets (CSS Overflow 5 § 2.1) by render key: each scroll container's
    /// (the viewport's under `u64::MAX`) and its target's. Elements no longer in the document drop.
    pub fn scroll_targets(&self, dom: &Dom) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = self
            .scroll_targets
            .iter()
            .filter(|&(scroller, &target)| {
                dom.check(target).is_ok() && scroller.is_none_or(|scroller| dom.check(scroller).is_ok())
            })
            .map(|(scroller, &target)| {
                (scroller.map_or(u64::MAX, crate::snapshot::render_key), crate::snapshot::render_key(target))
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// Script-facing `Element.scrollIntoViewIfNeeded(centerIfNeeded)`.
    /// Hidden overflow is programmatically scrollable; clip/visible is not.
    /// Keep this policy separate from the automation driver's reveal helpers.
    pub fn scroll_into_view_if_needed_script_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        center_if_needed: bool,
    ) -> Vec<ScrollTarget> {
        let offset: fn(f64, f64, f64, i64) -> Option<i32> =
            if center_if_needed { center_if_needed_offset } else { nearest_scroll_offset };
        let moved = self.scroll_into_view_offset_targets(dom, el, None, RevealAlignment::Physical(offset), true, false);
        self.set_scroll_target(dom, el);
        moved
    }

    /// The box that scrolling `el` into view brings in: its border box grown by its
    /// `scroll-margin` (CSS Scroll Snap 1 § 4.1, the scroll snap area, which CSSOM View's
    /// "scroll an element into view" aligns).
    fn scroll_margin_rect(&self, dom: &Dom, el: NodeId) -> Rect {
        self.scroll_margin_rect_clipped(dom, el, None)
    }

    fn unshifted_sticky_scroll_margin_rect(&self, dom: &Dom, el: NodeId, stop_at: Option<NodeId>) -> Rect {
        let mut r = self.scroll_margin_rect(dom, el);
        // CSS Position 3 § 3.1: focusing a sticky element reveals its unshifted (normal-flow) position
        // within `stop_at` without subtracting sticky shifts on `stop_at` or its outer ancestors.
        let sticky = self.sticky_map(dom);
        if !sticky.is_empty() {
            let (kx, ky) = self.sticky_only_shift_until(dom, &sticky, el, stop_at);
            r.x -= kx;
            r.y -= ky;
        }
        r
    }

    fn scroll_margin_rect_clipped(&self, dom: &Dom, el: NodeId, clip: Option<Rect>) -> Rect {
        let mut r = self.bounding_client_rect(dom, el);
        if let Some(c) = clip {
            let left = r.left().max(c.left());
            let top = r.top().max(c.top());
            let right = r.right().min(c.right()).max(left);
            let bottom = r.bottom().min(c.bottom()).max(top);
            r = Rect { x: left, y: top, width: right - left, height: bottom - top };
        }
        // (`getComputedStyle` gives the length unzoomed; the rect is in zoomed px.)
        let zoom = self.style.stylo_style(dom, el).map_or(1.0, |style| f64::from(style.effective_zoom.value()));
        let margin = |side: &str| {
            let v = self.style.computed_value(dom, el, &format!("scroll-margin-{side}")).unwrap_or_default();
            v.trim().trim_end_matches("px").parse::<f64>().unwrap_or(0.0) * zoom
        };
        let (top, right, bottom, left) = (margin("top"), margin("right"), margin("bottom"), margin("left"));
        if top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
            return r;
        }
        Rect { x: r.left() - left, y: r.top() - top, width: r.width.abs() + left + right, height: r.height.abs() + top + bottom }
    }

        /// `offset_x` aligns the horizontal axis, `offset_y` the vertical one.
    /// pyro: the alignment functions of `scrollIntoView` for the target `el` in the scroll container
    /// `container`: its `scroll-snap-align` on an axis the container snaps, else the ones asked for.
    #[allow(clippy::type_complexity)]
    fn snap_aligned_offsets(
        &self,
        dom: &Dom,
        container: NodeId,
        el: NodeId,
        offset_x: fn(f64, f64, f64, i64) -> Option<i32>,
        offset_y: fn(f64, f64, f64, i64) -> Option<i32>,
        any_axes: [bool; 2],
    ) -> (fn(f64, f64, f64, i64) -> Option<i32>, fn(f64, f64, f64, i64) -> Option<i32>) {
        let mode = self.style.stylo_style(dom, container).map_or_else(style::logical_geometry::WritingMode::horizontal_tb, |style| style.writing_mode);
        let snap_type = self.style.computed_value(dom, container, "scroll-snap-type").unwrap_or_default();
        let (snap_x, snap_y) = match snap_type.split_whitespace().next().filter(|axis| *axis != "none") {
            Some(axis) => snap_axes(axis, mode),
            None => {
                let (any_x, any_y) = if mode.is_vertical() { (any_axes[0], any_axes[1]) } else { (any_axes[1], any_axes[0]) };
                if !any_x && !any_y {
                    return (offset_x, offset_y);
                }
                (any_x, any_y)
            }
        };
        let align = self.style.computed_value(dom, el, "scroll-snap-align").unwrap_or_default();
        let [align_x, align_y] = snap_alignment(&align, mode);
        let pick = |keyword: &str, asked: fn(f64, f64, f64, i64) -> Option<i32>| -> fn(f64, f64, f64, i64) -> Option<i32> {
            match keyword {
                "start" => ScrollAlign::Start.offset_fn(),
                "center" => ScrollAlign::Center.offset_fn(),
                "end" => ScrollAlign::End.offset_fn(),
                _ => asked,
            }
        };
        (
            if snap_x { pick(align_x, offset_x) } else { offset_x },
            if snap_y { pick(align_y, offset_y) } else { offset_y },
        )
    }

    fn reveal_scroll_padding(&self, dom: &Dom, alignment: RevealAlignment, element: Option<NodeId>, width: f64, height: f64) -> [f64; 4] {
        use app_units::Au;
        if !matches!(alignment, RevealAlignment::Logical { .. }) { return [0.0; 4]; }
        let Some(style) = element.and_then(|node| self.style.stylo_style(dom, node)) else { return [0.0; 4] };
        let padding = style.get_padding();
        let horizontal = Au::from_f64_px(width);
        let vertical = Au::from_f64_px(height);
        [(&padding.scroll_padding_left, horizontal), (&padding.scroll_padding_top, vertical),
         (&padding.scroll_padding_right, horizontal), (&padding.scroll_padding_bottom, vertical)]
            .map(|(value, basis)| value.to_used_value(basis).map_or(0.0, Au::to_f64_px))
    }

    /// Whether `el` (or a `position: sticky` ancestor below `scroller`) is currently stuck
    /// along X or Y inside `scroller`, so `scroll-padding` on `scroller` does not pull it.
    fn target_stuck_in_scroller(&self, dom: &Dom, el: NodeId, scroller: NodeId) -> (bool, bool) {
        let mut any_sticky = false;
        let mut cur = Some(el);
        while let Some(n) = cur {
            if n == scroller {
                break;
            }
            if self.computed(dom, n).position == Position::Sticky {
                any_sticky = true;
                break;
            }
            cur = flat_parent_element(dom, n);
        }
        if !any_sticky {
            return (false, false);
        }
        let sticky = self.sticky_map(dom);
        let mut memo = FxHashMap::default();
        let (mut stuck_x, mut stuck_y) = (false, false);
        let mut cur = Some(el);
        while let Some(n) = cur {
            if n == scroller {
                break;
            }
            if sticky.contains_key(&n) {
                let (dx, dy) = self.sticky_delta(dom, n, &|k| sticky.get(&k).copied(), &|k| self.layout_box(dom, k), &mut memo);
                if dx != 0.0 || dy != 0.0 {
                    // Check that `scroller` is the first scroll container on `n`'s ancestor chain.
                    let mut p = dom.parent_element(n).ok().flatten();
                    while let Some(a) = p {
                        let Some(c) = self.style.computed(dom, a) else {
                            p = dom.parent_element(a).ok().flatten();
                            continue;
                        };
                        if c.scroll_container {
                            if a == scroller {
                                stuck_x |= dx != 0.0;
                                stuck_y |= dy != 0.0;
                            }
                            break;
                        }
                        p = dom.parent_element(a).ok().flatten();
                    }
                }
            }
            cur = flat_parent_element(dom, n);
        }
        (stuck_x, stuck_y)
    }

    /// pyro: whether `el` is in contents a `content-visibility: hidden` ancestor skips. The engine
    /// displays them, and a geometry query lays them out (unpainted, `layout_box`), but nothing
    /// scrolls to them: Chromium does not activate a hidden lock for scrollIntoView or a fragment
    /// (CSS Contain 2 § 4.1; WPT css-contain `content-visibility-056`, `-083`, `-084`).
    /// (Read from the engine's styles up the flat tree, deriving nothing: an action's reveal
    /// asks it at every click.)
    /// Whether `el`'s contents are skipped by `content-visibility: hidden` on it or on an
    /// ancestor: it has no scrollable overflow then, though it keeps the scroll offset it had
    /// (CSS Contain 2 § 4.1; WPT css-contain `content-visibility-081`).
    fn contents_skipped(&self, dom: &Dom, el: NodeId) -> bool {
        use style::values::specified::box_::ContentVisibility;
        self.style
            .stylo_style(dom, el)
            .is_some_and(|s| s.get_box().slow_clone_content_visibility() == ContentVisibility::Hidden)
            || self.in_hidden_contents(dom, el)
    }

    pub fn in_hidden_contents(&self, dom: &Dom, el: NodeId) -> bool {
        use style::values::specified::box_::ContentVisibility;
        let no_sheets = self.style.has_no_author_sheets(dom);
        let mut child = el;
        let mut cur = flat_parent_element(dom, el);
        while let Some(node) = cur {
            if crate::style::is_closed_details_hidden_child(dom, node, child) {
                if no_sheets {
                    return true;
                }
                let hidden = self
                    .style
                    .stylo_pseudo_style(dom, node, &style::selector_parser::PseudoElement::DetailsContent, false)
                    .map_or(true, |s| s.get_box().slow_clone_content_visibility() == ContentVisibility::Hidden);
                if hidden {
                    return true;
                }
            }
            if no_sheets {
                let maybe_hidden = dom
                    .element(node)
                    .is_ok_and(|e| e.attr("style").is_some() || e.attr("hidden").is_some());
                if !maybe_hidden {
                    child = node;
                    cur = flat_parent_element(dom, node);
                    continue;
                }
            }
            if self
                .style
                .stylo_style(dom, node)
                .is_some_and(|s| s.get_box().slow_clone_content_visibility() == ContentVisibility::Hidden)
            {
                return true;
            }
            child = node;
            cur = flat_parent_element(dom, node);
        }
        false
    }

    fn scroll_into_view_offset_targets(
        &mut self,
        dom: &Dom,
        el: NodeId,
        rect_override: Option<Rect>,
        alignment: RevealAlignment,
        script: bool,
        nearest: bool,
    ) -> Vec<ScrollTarget> {
        if self.in_hidden_contents(dom, el) {
            return Vec::new();
        }
        self.force_content_visibility(dom, el);
        if !self.is_visible(dom, el) {
            return Vec::new();
        }
        let mut moved = Vec::new();
        // pyro: up the flat tree: a slotted element's slot (and a shadow root's host) are
        // ancestors whose scroll containers scroll it (WPT cssom-view
        // `scrollIntoView-should-treat-slot-as-scroll-container`).
        let flat_parent = |node: NodeId| flat_parent_element(dom, node);
        let mut cur = flat_parent(el);
        let mut target_owns_snap_area = script;
        // CSSOM View "scroll an element into view": only the scroll containers in the element's
        // containing block chain scroll it (an absolutely positioned box is not moved by a scroller
        // between it and its containing block: the chain `for_each_clip` follows for clips).
        let mut escape = self.clip_escape(dom, el);
        let mut clip_nodes: Vec<NodeId> = Vec::new();
        let intersect_clip_nodes = |this: &Self, nodes: &[NodeId]| -> Option<Rect> {
            let mut acc: Option<Rect> = None;
            for &cn in nodes {
                let c = this.bounding_client_rect(dom, cn);
                let port = Rect {
                    x: c.left() + this.client_left(dom, cn),
                    y: c.top() + this.client_top(dom, cn),
                    width: this.client_width(dom, cn),
                    height: this.client_height(dom, cn),
                };
                acc = Some(match acc {
                    Some(prev) => {
                        let left = prev.left().max(port.left());
                        let top = prev.top().max(port.top());
                        let right = prev.right().min(port.right()).max(left);
                        let bottom = prev.bottom().min(port.bottom()).max(top);
                        Rect { x: left, y: top, width: right - left, height: bottom - top }
                    }
                    None => port,
                });
            }
            acc
        };
        while let Some(node) = cur {
            if self.is_root_container(dom, node) {
                break;
            }
            let held = self.computed(dom, node);
            let in_chain = !held.display_contents
                && match escape {
                    ClipEscape::None => true,
                    ClipEscape::Viewport => held.contains_fixed,
                    ClipEscape::Positioned => held.contains_absolute,
                };
            if !in_chain {
                cur = flat_parent(node);
                continue;
            }
            // A scroll container scrolls on both axes: the other axis's
            // `visible` computes to `auto` and `clip` to `hidden`. `hidden`
            // scrolls for an action's reveal too (Chromium's
            // DOM.scrollIntoViewIfNeeded brings a box past an overflow:
            // hidden stage's edge in).
            let any = self.is_scroll_container(dom, node);
            let mut axes = ScrollAxes { x: any, y: any };
            let explicit = !script && self.element_scroll.contains_key(&node);
            let clip_box = intersect_clip_nodes(self, &clip_nodes);
            let (stuck_x, stuck_y) = self.target_stuck_in_scroller(dom, el, node);
            let target = rect_override.unwrap_or_else(|| {
                let mut r = self.scroll_margin_rect_clipped(dom, el, clip_box);
                if script {
                    let sticky = self.sticky_map(dom);
                    if !sticky.is_empty() {
                        let (kx, ky) = self.sticky_only_shift_in(dom, &sticky, el);
                        if !stuck_x {
                            r.x -= kx;
                        }
                        if !stuck_y {
                            r.y -= ky;
                        }
                    }
                }
                r
            });
            // From the scrollport (the padding box) in the container's own px, as
            // Blink's scroll into view measures for script and for an action's reveal alike.
            let (x, width, y, height) = self.rect_in_scrollport(dom, node, target);
            if !script && any {
                // An action's reveal leaves a visually hidden wrapper (a 1px
                // overflow: hidden box around a native control) alone: on an
                // axis that does not scroll for the user it scrolls only a box
                // the target fits in, so a clipped control still falls back to
                // its label instead of showing a sliver.
                let user = self.style.overflow_axes(dom, node);
                axes.x = user.x || width <= self.client_width(dom, node);
                axes.y = user.y || height <= self.client_height(dom, node);
            }
            if axes.x || axes.y || explicit {
                let (offset_x, offset_y) = alignment.offsets(|| self.style.stylo_style(dom, node).map(|style| style.writing_mode));
                // pyro: a snap area of a snapping container is scrolled to its snap position (its
                // `scroll-snap-align` in place of the alignment asked for), as Chromium does (CSS
                // Scroll Snap 1 § 4; WPT css-overflow `targeted-column-scroll-marker-selection-001`).
                let any_axes = if script { alignment.any_axes() } else { [false, false] };
                let (offset_x, offset_y) = if target_owns_snap_area { self.snap_aligned_offsets(dom, node, el, offset_x, offset_y, any_axes) } else { (offset_x, offset_y) };
                target_owns_snap_area = false;
                let (port_width, port_height) = (self.client_width(dom, node), self.client_height(dom, node));
                let [mut pl, mut pt, mut pr, mut pb] = self.reveal_scroll_padding(dom, alignment, Some(node), port_width, port_height);
                if stuck_x { pl = 0.0; pr = 0.0; }
                if stuck_y { pt = 0.0; pb = 0.0; }
                let left = (axes.x || explicit)
                    .then(|| offset_x(x - pl, width, (port_width - pl - pr).max(0.0), self.scroll_left(node) as i64))
                    .flatten();
                let top = (axes.y || explicit)
                    .then(|| offset_y(y - pt, height, (port_height - pt - pb).max(0.0), self.scroll_top(node) as i64))
                    .flatten();
                if self.element_scroll_to(dom, node, left, top) {
                    moved.push(ScrollTarget::Container(node));
                }
                // ScrollIntoViewOptions `container: "nearest"`: only the nearest scroll container scrolls
                // (not its ancestors, nor the viewport).
                if nearest {
                    return moved;
                }
                if any {
                    clip_nodes.push(node);
                }
            }
            escape = self.clip_escape(dom, node);
            cur = flat_parent(node);
        }
        // Fixed boxes do not move with the window.
        if self.layout_box(dom, el).is_some_and(|b| b.fixed) {
            return moved;
        }
        let clip_box = intersect_clip_nodes(self, &clip_nodes);
        let root = dom.document_element(self.document()).ok().flatten();
        let (stuck_x, stuck_y) = root.map_or((false, false), |r| self.target_stuck_in_scroller(dom, el, r));
        let target = rect_override.unwrap_or_else(|| {
            let mut r = self.scroll_margin_rect_clipped(dom, el, clip_box);
            if script {
                let sticky = self.sticky_map(dom);
                if !sticky.is_empty() {
                    let (kx, ky) = self.sticky_only_shift_in(dom, &sticky, el);
                    if !stuck_x {
                        r.x -= kx;
                    }
                    if !stuck_y {
                        r.y -= ky;
                    }
                }
            }
            r
        });
        // pyro: into the viewport's scrollport: less its classic scrollbar gutters (Chrome: WPT
        // css-overflow `scrollbar-gutter-scroll-into-view`).
        let [gl, gt, gr, gb] =
            self.synced_geometry_source(dom).and_then(|s| s.viewport_gutters()).unwrap_or([0.0; 4]);
        let (offset_x, offset_y) = alignment.offsets(|| self.viewport_style_element(dom)
            .and_then(|node| self.style.stylo_style(dom, node)).map(|style| style.writing_mode));
        let any_axes = if script { alignment.any_axes() } else { [false, false] };
        let (offset_x, offset_y) = if target_owns_snap_area {
            if let Some(container) = root.or_else(|| self.viewport_style_element(dom)) {
                self.snap_aligned_offsets(dom, container, el, offset_x, offset_y, any_axes)
            } else {
                (offset_x, offset_y)
            }
        } else {
            (offset_x, offset_y)
        };
        let (width, height) = (self.inner_width() as f64 - gl - gr, self.inner_height() as f64 - gt - gb);
        let [mut pl, mut pt, mut pr, mut pb] = self.reveal_scroll_padding(dom, alignment, root, width, height);
        if stuck_x { pl = 0.0; pr = 0.0; }
        if stuck_y { pt = 0.0; pb = 0.0; }
        let left = offset_x(target.left() - gl - pl, target.width, (width - pl - pr).max(0.0), self.window_scroll.0 as i64);
        let top = offset_y(target.top() - gt - pt, target.height, (height - pt - pb).max(0.0), self.window_scroll.1 as i64);
        if self.window_scroll_to(dom, left, top) {
            moved.push(ScrollTarget::Viewport);
        }
        moved
    }

    // ----- getComputedStyle --------------------------------------------------

    /// The text a generated `::before` / `::after` of `el` adds to its
    /// accessible name (Playwright's `getPseudoContent`): see
    /// [`crate::style::StyleEngine::css_content`]; "" when there is none.
    pub fn pseudo_name_content(&self, dom: &Dom, el: NodeId, pseudo: &style::selector_parser::PseudoElement, chrome: bool) -> String {
        // Playwright's `getCSSContent`: alternative text after `/` wins.
        let pseudo = match pseudo {
            style::selector_parser::PseudoElement::Before => crate::style::PseudoElement::Before,
            style::selector_parser::PseudoElement::After => crate::style::PseudoElement::After,
            style::selector_parser::PseudoElement::Marker => crate::style::PseudoElement::Marker,
            _ => return String::new(),
        };
        self.style.css_content_in(dom, el, Some(pseudo), chrome).unwrap_or_default()
    }

    /// Whether `el` is an HTML replaced element or form control that generates no box for
    /// pseudo-elements (`pseudo == true`) or for child elements (`pseudo == false`).
    /// `<input type="checkbox|radio">` with `appearance: none` is non-replaced (WPT `pseudo-replaced-elements`).
    fn is_replaced_or_control_element(&self, dom: &Dom, el: NodeId, pseudo: bool) -> bool {
        let Ok(e) = dom.element(el) else { return false };
        if !e.is_html() {
            return false;
        }
        match &*e.name.local {
            "input" => {
                let checkbox_or_radio = matches!(
                    dom.input_type_idx(el.index()),
                    crate::forms::InputType::Checkbox | crate::forms::InputType::Radio
                );
                !(checkbox_or_radio
                    && self.style.stylo_style(dom, el).is_some_and(|s| {
                        matches!(s.get_box().get_appearance(), style::computed_values::appearance::T::None)
                    }))
            }
            "textarea" | "video" | "audio" | "img" | "embed" | "iframe" | "progress" | "meter" | "br" | "hr"
            | "wbr" => true,
            "select" | "button" | "canvas" | "object" => pseudo,
            _ => false,
        }
    }

    /// `getComputedStyle(el, pseudo).getPropertyValue(name)`: the computed
    /// value in the pseudo-element's style (Stylo's, from the layout
    /// engine). A `::before` / `::after` no rule generates reads `content:
    /// none`, as in Chromium. Lengths are the computed values: pseudo boxes
    /// have no resolved geometry here. "" where the element has no style.
    pub fn computed_nested_pseudo_style_value(
        &self,
        dom: &Dom,
        el: NodeId,
        outer: &style::selector_parser::PseudoElement,
        inner: &style::selector_parser::PseudoElement,
        name: &str,
    ) -> String {
        if self.owned(dom, el).is_none() || !dom.is_connected(el).unwrap_or(false) || !dom.in_flat_tree(el) {
            return String::new();
        }
        if !self.style.style_overridden() {
            let _ = self.synced_geometry_source(dom);
        }
        let Some(style) = self.style.stylo_nested_pseudo_style(dom, el, outer, inner, false) else {
            return String::new();
        };
        let name = resolved_property_name(name);
        crate::stylo::serialize(&style, &name).unwrap_or_default()
    }

    pub fn computed_pseudo_style_value(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: &style::selector_parser::PseudoElement,
        name: &str,
    ) -> String {
        if self.owned(dom, el).is_none() || !dom.is_connected(el).unwrap_or(false) || !dom.in_flat_tree(el) {
            return String::new();
        }
        if *pseudo == style::selector_parser::PseudoElement::PickerSelect
            && dom.element(el).is_ok_and(|e| e.is_html() && e.name.local == local_name!("select"))
            && !dom.is_select_dropdown_box(el)
        {
            return String::new();
        }
        if pseudo.is_scroll_marker()
            || *pseudo == style::selector_parser::PseudoElement::ScrollMarkerGroup
            || pseudo.is_scroll_button()
        {
            self.push_scroll();
            if !self.style.style_overridden() {
                let _ = self.synced_geometry_source(dom);
            }
        }
        let timing_pseudo = match pseudo {
            style::selector_parser::PseudoElement::Before => Some(crate::style::PseudoElement::Before),
            style::selector_parser::PseudoElement::After => Some(crate::style::PseudoElement::After),
            style::selector_parser::PseudoElement::Marker => Some(crate::style::PseudoElement::Marker),
            style::selector_parser::PseudoElement::Backdrop => Some(crate::style::PseudoElement::Backdrop),
            _ => None,
        };
        // Fast path for `getComputedStyle(el, '::before' | '::after').content`
        // (called by Playwright on every element during accessible-name walks):
        // when no author stylesheets exist (and no pseudo transition targets
        // `content`), `content` is always `"none"` without running a full Stylo
        // pseudo-element cascade.
        if let Some(p) = timing_pseudo {
            if matches!(p, crate::style::PseudoElement::Before | crate::style::PseudoElement::After)
                && name.eq_ignore_ascii_case("content")
                && self.style.has_no_author_sheets(dom)
                && self.style.pseudo_transition_value(el, p, "content").is_none()
            {
                return "none".into();
            }
        }
        let Some(style) = self.style.stylo_pseudo_style(dom, el, pseudo, false) else { return String::new() };
        let name = resolved_property_name(name);
        // The animation and transition properties of a `::before`/`::after`, from the page's own
        // timing cascade (the engine's has them all `none`), as the element's are.
        if let Some(value) = timing_pseudo.and_then(|p| self.style.timing_value_for(dom, el, Some(p), &name)) {
            return value;
        }
        // A running CSS transition of the pseudo-element: its value now (the layout engine samples
        // none), in the after-change style.
        if let Some(p) = timing_pseudo {
            match self.style.pseudo_transition_value(el, p, &name) {
                Some(crate::animation::TransitionValue::Text(v) | crate::animation::TransitionValue::TaintedText(v)) => return v,
                Some(crate::animation::TransitionValue::Style(style)) => {
                    return crate::stylo::serialize(&style, &name).unwrap_or_default();
                }
                None => {}
            }
        }
        let value = crate::stylo::serialize(&style, &name).unwrap_or_default();
        // An `anchor()` / `anchor-size()` of a `::before` / `::after` resolves like the element's does
        // (`resolved_value`): the used value from its box in the layout engine (render key: pseudo 1 / 2).
        // The same holds for an inset that is `auto` on a positioned pseudo-element, or that a
        // `position-try-fallbacks` option may replace: the used value is the rendered option's
        // (CSSOM: resolved value of an inset is its used value for a positioned box).
        let positioned_inset = matches!(&*name, "top" | "left" | "right" | "bottom")
            && style.get_box().position.is_absolutely_positioned()
            && (value == "auto" || !style.get_position().position_try_fallbacks.value.0.is_empty());
        if positioned_inset || value.contains("anchor(") || value.contains("anchor-size(") {
            let key = match pseudo {
                style::selector_parser::PseudoElement::Before => Some(crate::snapshot::pseudo_render_key(el, 1)),
                style::selector_parser::PseudoElement::After => Some(crate::snapshot::pseudo_render_key(el, 2)),
                _ => None,
            };
            let used = key.zip(self.synced_geometry_source(dom)).and_then(|(key, source)| source.resolved_style_value(key, &name));
            if let Some(used) = used.filter(|used| !used.is_empty() && !used.contains("anchor")) {
                return used;
            }
        }
        if name == "content" && pseudo.is_before_or_after() && value == "normal" {
            return "none".into();
        }
        // pyro: the width and height of a `::before` / `::after` that has a box (a block or inline-block
        // one) are its used size, as an element's are (CSSOM resolved value: Chromium `50px` for an
        // `auto`-sized `display: inline-block` pseudo-element; WPT css-conditional
        // `container-queries/counters-flex-circular` reads it). One that generates no box, or an
        // inline one, keeps its computed value, where the engine reports no used size.
        let is_marker = *pseudo == style::selector_parser::PseudoElement::Marker;
        if matches!(&*name, "width" | "height") && !value.ends_with("px") && !self.style.style_overridden() && {
            use style::values::specified::box_::{DisplayInside, DisplayOutside};
            let display = style.get_box().display;
            // (A box of its own: not `display: none` or `contents`, nor a plain inline unless an
            // outside `::marker`; and not on an element whose pseudo-elements the engine makes no
            // box for, a replaced element or form control: WPT css-pseudo `pseudo-replaced-elements`,
            // `marker-computed-size`, cssom `getComputedStyle-pseudo`.)
            !display.is_none()
                && !display.is_contents()
                && (is_marker || !(display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow))
                && dom.element(el).is_ok_and(|e| e.is_html())
                && !self.is_replaced_or_control_element(dom, el, true)
        } {
            if is_marker {
                if let Some(used) = self
                    .synced_geometry_source(dom)
                    .and_then(|source| source.marker_used_size(crate::snapshot::render_key(el), &name))
                    .filter(|used| used.ends_with("px"))
                {
                    return used;
                }
            } else {
                let key = match pseudo {
                    style::selector_parser::PseudoElement::Before => Some(crate::snapshot::pseudo_render_key(el, 1)),
                    style::selector_parser::PseudoElement::After => Some(crate::snapshot::pseudo_render_key(el, 2)),
                    _ => None,
                };
                let used = key.zip(self.synced_geometry_source(dom)).and_then(|(key, source)| source.resolved_style_value(key, &name));
                if let Some(used) = used.filter(|used| used.ends_with("px")) {
                    return used;
                }
            }
        }
        // A view-transition pseudo-element whose size is `auto` (`::view-transition` fills the
        // viewport by its insets) resolves to the used size of its box, like an element's
        // (cssom § resolved value; WPT css-view-transitions `finished-promise-defers-cleanup`).
        // A declared size keeps its computed value (the sampled animation's).
        if value == "auto" && (name == "width" || name == "height")
            && (pseudo.transition_argument().is_some() || *pseudo == style::selector_parser::PseudoElement::ViewTransition)
        {
            if let Some(used) = self.synced_geometry_source(dom).and_then(|source| source.transition_pseudo_used_size(crate::snapshot::render_key(el), pseudo, &name)) {
                return used;
            }
        }
        value
    }

    pub fn typed_computed_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        let computed = || {
            if name == "line-height" {
                // A unitless line-height stays a number in Typed OM.
                return self.style.used_value(dom, el, name);
            }
            let mut css = if name.ends_with("-color") || name == "color" || name.ends_with("-width") {
                self.style.typed_om_computed_value(dom, el, name)?
            } else {
                self.style.computed_value(dom, el, name)?
            };
            // `anchor()` / `anchor-size()` compute to pixels (css-anchor-position-1 § anchor-pos): the
            // used value of the layout engine, as getComputedStyle reports it.
            let mut used_value = false;
            if css.contains("anchor(") || css.contains("anchor-size(") || (matches!(name, "top" | "left" | "right" | "bottom") && self.has_position_try_fallbacks(dom, el))
                // (a size a fallback option sets: the declared `auto` is not what is in use)
                || (matches!(name, "width" | "height") && css == "auto" && self.has_position_try_fallbacks(dom, el)) {
                let used = self.computed_style_value(dom, el, name);
                if used.ends_with("px") && !used.contains("anchor") {
                    css = used;
                    used_value = true;
                }
            }
            // (The style's own typed value is the declared one, not the fallback option's used one.)
            if !used_value && (matches!(name, "letter-spacing" | "animation-duration") || css.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.')) {
                if let Some(value) = self.style.stylo_style(dom, el)
                    .and_then(|style| crate::stylo::precise_typed_numeric(&style, name, &css)) {
                    return Some(value);
                }
            }
            Some(css)
        };
        if !self.style.style_overridden() {
            match self.style.transition_value(el, name) {
                Some(crate::animation::TransitionValue::Text(value) | crate::animation::TransitionValue::TaintedText(value)) => return Some(value),
                Some(crate::animation::TransitionValue::Style(sample)) => {
                    return self.style.with_style_override(el, sample, computed).flatten();
                }
                None => {}
            }
        }
        computed()
    }

    /// `getComputedStyle(el).getPropertyValue(name)`
    /// (CSSStyleDeclaration.zig:76-151): display / visibility /
    /// pointer-events / text-transform from the cascade, custom properties,
    /// font-size in px, other properties from the generic cascade
    /// (`StyleEngine::computed_value`), width/height from a declared absolute
    /// Whether `el` is in a rendered document and flat tree so its computed style can be queried.
    #[inline]
    pub fn can_compute_style(&self, dom: &Dom, el: NodeId) -> bool {
        self.owned(dom, el).is_some() && dom.is_connected(el).unwrap_or(false) && dom.in_flat_tree(el)
    }

    /// length or the laid-out box, else the initial value.
    pub fn computed_style_value(&self, dom: &Dom, el: NodeId, name: &str) -> String {
        self.computed_style_value_cow(dom, el, name).into_owned()
    }

    /// [`Self::computed_style_value`] returning `Cow::Borrowed` for static CSS keywords and defaults.
    pub fn computed_style_value_cow(&self, dom: &Dom, el: NodeId, name: &str) -> std::borrow::Cow<'static, str> {
        // Chromium computes no style outside a rendered document: an element
        // that is disconnected, or in a document without a browsing context
        // (DOMParser, createHTMLDocument, template contents), reads "" for
        // every property.
        if !self.can_compute_style(dom, el) {
            return std::borrow::Cow::Borrowed("");
        }
        self.computed_style_value_resolved_cow(dom, el, name)
    }

    /// [`Self::computed_style_value_cow`] when the caller has already verified [`Self::can_compute_style`]
    /// for `(dom, el)` at the current observation stamp.
    pub fn computed_style_value_resolved_cow(&self, dom: &Dom, el: NodeId, name: &str) -> std::borrow::Cow<'static, str> {
        use std::borrow::Cow;
        let custom = name.starts_with("--");
        let name = resolved_property_name(name);
        let name: &str = &name;
        if matches!(name, "page-orientation" | "size") { return Cow::Borrowed(""); }
        // pyro: a running CSS transition's value now (the layout engine samples none), serialized
        // as this function serializes the after-change style with that value in it
        if !self.style.style_overridden() {
            match self.style.transition_value(el, name) {
                Some(crate::animation::TransitionValue::Text(v) | crate::animation::TransitionValue::TaintedText(v)) => return Cow::Owned(v),
                Some(crate::animation::TransitionValue::Style(style)) => {
                    if let Some(v) = self.style.with_style_override(el, style, || self.computed_style_value_resolved_cow(dom, el, name)) {
                        return v;
                    }
                }
                None => {}
            }
        }
        let name = if matches!(name, "inline-size" | "block-size" | "min-inline-size" | "min-block-size" | "max-inline-size" | "max-block-size") {
            self.style.stylo_style(dom, el).and_then(|style| crate::animation::physical_property(name, &style)).unwrap_or(name)
        } else {
            name
        };
        match name {
            "display" if self.style.has_display_none(dom, el) => return Cow::Borrowed("none"),
            "display" => return Cow::Owned(self.style.computed_display(dom, el).unwrap_or_default()),
            "color" => return Cow::Owned(self.style.computed_color(dom, el).unwrap_or_default()),
            "visibility" => return Cow::Borrowed(self.style.computed_visibility(dom, el).unwrap_or("")),
            "pointer-events" if self.style.has_pointer_events_none(dom, el) => return Cow::Borrowed("none"),
            "text-transform" => {
                return Cow::Owned(
                    self.style
                        .computed_value(dom, el, "text-transform")
                        .unwrap_or_else(|| self.style.text_transform(dom, el).keyword().into()),
                );
            }
            "overflow-x" | "overflow-y" | "overflow" => {
                let x = self.style.used_value(dom, el, "overflow-x");
                let y = self.style.used_value(dom, el, "overflow-y");
                let (x, y) = crate::style::computed_overflow_keywords(x.as_deref(), y.as_deref());
                return Cow::Owned(match name {
                    "overflow-x" => x,
                    "overflow-y" => y,
                    _ if x == y => x,
                    _ => format!("{x} {y}"),
                });
            }
            _ => {}
        }
        if custom {
            if let Some(v) = self.style.custom_property_value(dom, el, name) {
                return Cow::Owned(v);
            }
            // When Stylo styled this element and the property is absent, it is guaranteed-invalid
            // (e.g. syntax: '*' with an undefined var() or cycle), not unset to initial_value.
            if self.style.stylo_style(dom, el).is_some() {
                return Cow::Borrowed("");
            }
            return self.style.registered_property(name).and_then(|r| r.initial_value.clone()).map(Cow::Owned).unwrap_or(Cow::Borrowed(""));
        }
        if name == "font-size" {
            // The cascade (stylesheets, em/%/rem, keywords) when any author value applies; else the inline/attribute walk.
            return Cow::Owned(self
                .style
                .computed_value(dom, el, "font-size")
                .unwrap_or_else(|| format!("{}px", self.style.computed_font_size(dom, Some(el)))));
        }
        if let Some(v) = self.style.timing_value(dom, el, name) {
            return Cow::Owned(v);
        }
        let (declared, zoom) = self.style.computed_value_with_zoom(dom, el, name).unzip();
        if name == "line-height"
            && declared.as_deref().is_some_and(|value| value != "normal")
            && self.is_text_entry_input(dom, el)
        {
            if let Some(value) = self
                .synced_geometry_source(dom)
                .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), "line-height"))
                .filter(|value| !value.is_empty())
            {
                return Cow::Owned(value);
            }
        }
        if !self.style.style_overridden()
            && matches!(name, "margin" | "margin-inline" | "margin-block" | "margin-inline-start" | "margin-inline-end"
                | "margin-block-start" | "margin-block-end" | "margin-left" | "margin-right" | "margin-top" | "margin-bottom"
                | "padding" | "padding-inline" | "padding-block" | "padding-inline-start" | "padding-inline-end"
                | "padding-block-start" | "padding-block-end" | "padding-left" | "padding-right" | "padding-top" | "padding-bottom")
            && (declared.as_deref().is_some_and(|value| value.contains('%') || value.contains("auto"))
                || (name.starts_with("margin")
                    && self.style.stylo_style(dom, el).is_some_and(|s| {
                        !matches!(s.get_box().block_step_size, style::values::computed::Perspective::None)
                    })))
            && !self.style.has_display_none(dom, el) && !self.computed(dom, el).display_contents
        {
            if let Some(value) = self.synced_geometry_source(dom)
                .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                .filter(|value| !value.is_empty())
            {
                return Cow::Owned(value);
            }
        }
        // pyro: an SVG element below the outermost `<svg>` has no CSS box, so its percentage
        // `transform-origin` and `transform` resolve against the `transform-box` reference box
        // (css-transforms-1 "transform-box"; WPT css-transforms `transform-origin-014`, `transform-percent-009`)
        if matches!(name, "transform-origin" | "transform") {
            if let Some(value) = self.svg_transform_value(dom, el, name) {
                return Cow::Owned(value);
            }
        }
        // Resolve percentages against the renderer's actual reference box, also
        // for a sampled transition. Keep the sampled style read-only: the live
        // document must not be restyled to an intermediate animation value.
        if matches!(name, "transform-origin" | "perspective-origin") || (name == "transform" && declared.as_deref().is_some_and(|value| value != "none")) {
            if let Some(value) = self.synced_geometry_source(dom).and_then(|source| {
                let style = self.style.stylo_style(dom, el)?;
                source.resolved_transform_value(crate::snapshot::render_key(el), name, &style)
            }) {
                return Cow::Owned(value);
            }
        }
        // pyro: a list keeps no function that does nothing (`perspective(none)`, an identity matrix: what
        // composing and interpolating lists leave), as Chromium's one resolved matrix shows none of them
        if name == "transform" {
            if let Some(value) = declared.as_deref().and_then(without_identity_transforms) {
                return Cow::Owned(value);
            }
        }
        // CSS Grid 3: intrinsic auto-repeat (`repeat(auto-fill|auto-fit, <intrinsic>)`) resolves to
        // `none` when the element is not a `grid-lanes` container.
        if matches!(name, "grid-template-columns" | "grid-template-rows")
            && !self
                .style
                .computed_display(dom, el)
                .is_some_and(|display| display.ends_with("grid-lanes"))
            && self.style.is_intrinsic_auto_repeat_template(dom, el, name)
        {
            return Cow::Borrowed("none");
        }
        // pyro: a grid container's template resolves to its used tracks, each listed (css-grid-1 §7.2.6), and a
        // subgrid's to `subgrid` with each of its lines' names (css-grid-2 §7.2.6.2): only its layout knows
        // them (`repeat(auto-fill, …)` counts, implicit tracks, how many tracks a subgrid spans)
        if matches!(name, "grid-template-columns" | "grid-template-rows")
            && (declared.as_deref().is_some_and(|value| value.starts_with("subgrid"))
                || self
                    .style
                    .computed_display(dom, el)
                    .is_some_and(|display| display.ends_with("grid") || display.ends_with("grid-lanes")))
        {
            if let Some(value) = self
                .synced_geometry_source(dom)
                .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                .filter(|value| !value.is_empty())
            {
                return Cow::Owned(value);
            }
        }
        // pyro: a grid container with no explicit template (`grid-template: none`) reports the shorthand from
        // its longhands' used tracks, `rows / columns`, as Chromium does; a template that is set keeps its
        // computed value (WPT css-grid grid-layout-properties `grid-template.initial`)
        if name == "grid-template"
            && declared.as_deref() == Some("none")
            && !self.style.style_overridden()
            && self
                .style
                .computed_display(dom, el)
                .is_some_and(|display| display.ends_with("grid") || display.ends_with("grid-lanes"))
        {
            let rows = self.computed_style_value_resolved_cow(dom, el, "grid-template-rows");
            let columns = self.computed_style_value_resolved_cow(dom, el, "grid-template-columns");
            if rows != "none" || columns != "none" {
                return Cow::Owned(format!("{rows} / {columns}"));
            }
        }
        if name == "width" || name == "height" {
            if !self.is_visible(dom, el) {
                // No box (display: none, or inside one): the computed value,
                // as Chromium reports it (`7px`, `50%`, `auto`).
                return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
            }
            if self.style.style_overridden() && declared.as_deref().is_some_and(|v| v.starts_with("calc-size(") || v.contains('%') || matches!(v, "auto" | "min-content" | "max-content" | "fit-content" | "stretch")) {
                if let Some(size) = self.synced_geometry_source(dom).and_then(|source| {
                    let sampled = self.style.stylo_style(dom, el)?;
                    source.sampled_calc_size(crate::snapshot::render_key(el), name == "width", &sampled)
                }) {
                    return Cow::Owned(format!("{}px", crate::computed::fmt_num(f64::from(size))));
                }
            }
            // SVG 2: elements inside non-rendered SVG containers (e.g. `<pattern>`, `<defs>`,
            // `<radialGradient>`) generate no layout boxes, so their computed value stands.
            if crate::svg_geometry::has_non_rendered_svg_ancestor(dom, el) {
                return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
            }
            // SVG 2 geometry: a `rect`, `image` or `foreignObject` reports its used size (a percentage
            // resolved against the viewport, `auto` as 0).
            if let Some(value) = crate::svg_geometry::resolved_geometry_value(dom, self, el, name, declared.as_deref()) {
                return Cow::Owned(value);
            }
            // Inner SVG elements other than `rect`/`image`/`foreignObject` (e.g. `<g>`, `<text>`,
            // nested `<svg>`) have no CSS layout box for `width`/`height`: the computed value stands.
            if dom.element(el).ok().is_some_and(|e| e.namespace() == &markup5ever::ns!(svg))
                && dom.parent(el).ok().flatten().and_then(|p| dom.element(p).ok()).is_some_and(|p| p.namespace() == &markup5ever::ns!(svg))
            {
                return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
            }
            // `display: contents` generates no box: the computed value stands (CSSOM resolved value).
            if self.computed(dom, el).display_contents {
                return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
            }
            let el_style = self.style.stylo_style(dom, el);
            // Descendants of a replaced element (via CSS `content: <image>` or HTML replaced/void
            // controls/media) generate no box (css-content-3, css-pseudo `pseudo-replaced-elements`).
            // Also check ancestor transforms in the same single ancestor walk.
            let mut has_transform = false;
            if let Some(s) = el_style.as_ref() {
                use style::values::computed::{Rotate, Scale, Translate};
                let box_style = s.get_box();
                if !box_style.transform.0.is_empty()
                    || !matches!(box_style.scale, Scale::None)
                    || !matches!(box_style.rotate, Rotate::None)
                    || !matches!(box_style.translate, Translate::None)
                {
                    has_transform = true;
                }
            }
            {
                use style::values::computed::{Rotate, Scale, Translate};
                use style::values::generics::counters::{Content, ContentItem};
                let mut cur = dom.parent_element(el).ok().flatten();
                while let Some(anc) = cur {
                    if self.is_replaced_or_control_element(dom, anc, false) {
                        return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
                    }
                    if let Some(anc_style) = self.style.stylo_style(dom, anc) {
                        if matches!(
                            &anc_style.get_counters().content,
                            Content::Items(items) if matches!(&items.items[..items.alt_start.min(items.items.len())], [ContentItem::Image(_)])
                        ) {
                            return declared.map(Cow::Owned).unwrap_or(Cow::Borrowed("auto"));
                        }
                        if !has_transform {
                            let box_style = anc_style.get_box();
                            if !box_style.transform.0.is_empty()
                                || !matches!(box_style.scale, Scale::None)
                                || !matches!(box_style.rotate, Rotate::None)
                                || !matches!(box_style.translate, Translate::None)
                            {
                                has_transform = true;
                            }
                        }
                    }
                    cur = dom.parent_element(anc).ok().flatten();
                }
            }
            // A non-replaced inline box has no used width or height: the computed value stands (CSSOM
            // resolved value: the property does not apply; WPT cssom `getComputedStyle-resolved-min-max-clamping`).
            let is_inline = match el_style.as_ref() {
                Some(s) => s.get_box().display == style::values::specified::box_::Display::Inline,
                None => self.style.computed_display(dom, el).as_deref() == Some("inline"),
            };
            if is_inline {
                let is_rendered_legend = || {
                    dom.parent_element(el).ok().flatten().is_some_and(|p| {
                        dom.element(p).is_ok_and(|pe| pe.is_html() && &*pe.name.local == "fieldset")
                            && dom.children(p).ok().into_iter().flatten().find(|&c| {
                                dom.element(c).is_ok_and(|ce| ce.is_html() && &*ce.name.local == "legend")
                            }) == Some(el)
                    })
                };
                let atomic = dom.element(el).ok().is_some_and(|e| {
                    !e.is_html()
                        || !(matches!(&*e.name.local, "span" | "a" | "b" | "i" | "em" | "strong" | "code" | "small" | "label" | "font" | "u" | "s" | "sub" | "sup" | "abbr" | "cite" | "q" | "mark" | "bdi" | "bdo" | "kbd" | "samp" | "var" | "time" | "data" | "dfn" | "ins" | "del" | "wbr" | "slot" | "source" | "picture")
                            || (&*e.name.local == "legend" && !is_rendered_legend()))
                });
                if !atomic {
                    if let Some(declared) = declared.clone() {
                        return Cow::Owned(declared);
                    }
                }
            }
            // A declared absolute length is the used size the renderless layout cannot derive,
            // unless the box is flexed or a `min-*`/`max-*` of the axis may override it (a
            // fieldset's `min-inline-size: min-content`): the renderer's used size then.
            if let Some(px) = declared.filter(|v| v.ends_with("px")) {
                let (min, max) = if name == "width" { ("min-width", "max-width") } else { ("min-height", "max-height") };
                let constrained = || {
                    self.style.computed_value(dom, el, min).is_some_and(|v| !matches!(v.as_str(), "0px" | "auto"))
                        || self.style.computed_value(dom, el, max).is_some_and(|v| v != "none")
                };
                // (a fallback option may swap or resize it: the renderer's used size)
                let try_fallbacks = || matches!(self.position_of(dom, el), Position::Absolute | Position::Fixed) && self.has_position_try_fallbacks(dom, el);
                if !self.style.style_overridden() && (self.is_flex_item(dom, el) || constrained() || try_fallbacks()) {
                    if let Some(used) = self.synced_geometry_source(dom)
                        .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                        .filter(|value| value.ends_with("px"))
                    {
                        return Cow::Owned(used);
                    }
                }
                return Cow::Owned(px);
            }
            // pyro: a box a multi-column container shows in columns has the size of its one box in
            // the strip (a column wide, its whole block size tall), not the union of its fragments
            // that the box queries report (Chromium: `getComputedStyle` 300px x 240px, `offsetWidth`
            // 900 and `getBoundingClientRect` 900x100 for a box of four 60px blocks in three 300px
            // columns; WPT css-conditional `container-queries/column-spanner-in-container`).
            if !self.style.style_overridden() {
                let key = crate::snapshot::render_key(el);
                if let Some(used) = self.synced_geometry_source(dom)
                    .filter(|source| source.has_fragmented_boxes() && source.element_fragments(key).is_some_and(|pieces| pieces.len() > 1))
                    .and_then(|source| source.resolved_style_value(key, name))
                    .filter(|value| value.ends_with("px"))
                {
                    return Cow::Owned(used);
                }
            }
            // The used size: content box, or border box under `box-sizing: border-box`.
            let Some(b) = self.layout_box(dom, el) else { return Cow::Borrowed("auto") };
            if !self.style.style_overridden() && has_transform {
                if let Some(used) = self.synced_geometry_source(dom)
                    .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                    .filter(|value| value.ends_with("px"))
                {
                    return Cow::Owned(used);
                }
            }
            let border_box = match el_style.as_ref() {
                Some(s) => s.get_position().box_sizing == style::computed_values::box_sizing::T::BorderBox,
                None => self.style.computed_value(dom, el, "box-sizing").as_deref() == Some("border-box"),
            };
            let (size, start, end) =
                if name == "width" { (b.rect.width, LEFT, RIGHT) } else { (b.rect.height, TOP, BOTTOM) };
            let inset =
                if border_box { 0.0 } else { b.border[start] + b.border[end] + b.padding[start] + b.padding[end] };
            return Cow::Owned(format!("{}px", crate::computed::fmt_num((size - inset).max(0.0))));
        }
        // pyro: an `auto` or percentage margin of a rendered box resolves to its used value (Blink
        // reports the used margin then; WPT css-flexbox `auto-margins-001`)
        if let (Some(side), Some(value)) = (margin_side(name), declared.as_deref()) {
            // (and a margin of a box with `position-try-fallbacks`: the option in use may have changed it, WPT
            // `position-try-004`)
            if value == "auto" || value.contains('%') || value.contains('(')
                || (matches!(self.position_of(dom, el), Position::Absolute | Position::Fixed) && self.has_position_try_fallbacks(dom, el)) {
                if self.style.style_overridden() {
                    if let Some(used) = self
                        .synced_geometry_source(dom)
                        .and_then(|source| {
                            let sampled = self.style.stylo_style(dom, el)?;
                            source.resolved_transform_value(crate::snapshot::render_key(el), name, &sampled)
                        })
                        .filter(|used| !used.is_empty())
                    {
                        return Cow::Owned(used);
                    }
                }
                // An `auto` margin of a position-area / anchor-center box with a valid anchor is 0.
                if value == "auto" && matches!(self.position_of(dom, el), Position::Absolute | Position::Fixed) {
                    let zero = self.synced_geometry_source(dom)
                        .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                        .filter(|used| used == "0px");
                    if let Some(zero) = zero {
                        return Cow::Owned(zero);
                    }
                }
                if let Some(q) = self.box_quads(dom, el) {
                    return Cow::Owned(format!("{}px", crate::computed::fmt_num(q.margin[side])));
                }
            }
        }
        if let Some(v) = declared.as_deref().and_then(|v| self.resolved_value(dom, el, name, v, zoom.unwrap_or(1.0))) {
            return Cow::Owned(v);
        }
        if let Some(v) = declared {
            return Cow::Owned(v);
        }
        if let Some(v) = self.style.inline_style_value(dom, el, name) {
            return Cow::Owned(v);
        }
        Cow::Borrowed(default_property_value(dom, el, name))
    }
}

impl Layout {
    /// The resolved `transform-origin` or `transform` of an SVG element that is not the outermost
    /// `<svg>` (a CSS box, which the engine resolves): percentages against the size of its
    /// `transform-box` reference box, `view-box` the nearest viewport's `viewBox` (or its width and
    /// height) and `fill-box`/`content-box` its bounding box. `None`: not such an element, a
    /// `stroke-box`/`border-box` (the engine's answer stands), or nothing to resolve.
    fn svg_transform_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        use style::values::computed::{CSSPixelLength, TransformBox};
        let svg_name = |id: NodeId| dom.element(id).ok().is_some_and(|e| e.name.ns == markup5ever::ns!(svg));
        let is_outer_svg = svg_name(el) && !dom.parent_element(el).ok().flatten().is_some_and(svg_name);
        if !svg_name(el)
            || (is_outer_svg && (name != "transform" || dom.get_attribute(el, "transform").ok().flatten().is_none()))
            || self.style.has_display_none(dom, el)
        {
            return None;
        }
        let style = self.style.stylo_style(dom, el)?;
        let box_style = style.get_box();
        if name == "transform" && box_style.transform.0.is_empty() {
            return None;
        }
        let (width, height) = if is_outer_svg {
            (0.0, 0.0)
        } else {
            match box_style.transform_box {
                TransformBox::ViewBox => crate::svg_geometry::user_viewport(dom, self, el)?,
                TransformBox::FillBox | TransformBox::ContentBox => {
                    let b = crate::svg_geometry::bbox(dom, &self.style, el);
                    (b.width, b.height)
                }
                _ => return None,
            }
        };
        let num = |v: f64| -> String {
            if is_outer_svg {
                if v.abs() < 1e-12 { return "0".into(); }
                if (v - v.round()).abs() < 1e-9 { return format!("{}", v.round() as i64); }
                return (v as f32).to_string();
            }
            crate::computed::fmt_num(v)
        };
        if name == "transform-origin" {
            let origin = &box_style.transform_origin;
            let x = origin.horizontal.resolve(CSSPixelLength::new(width as f32)).px();
            let y = origin.vertical.resolve(CSSPixelLength::new(height as f32)).px();
            return Some(if origin.depth.px() == 0.0 {
                format!("{}px {}px", num(f64::from(x)), num(f64::from(y)))
            } else {
                format!("{}px {}px {}px", num(f64::from(x)), num(f64::from(y)), num(f64::from(origin.depth.px())))
            });
        }
        let reference = euclid::default::Rect::new(
            euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
            euclid::default::Size2D::new(CSSPixelLength::new(width as f32), CSSPixelLength::new(height as f32)),
        );
        let (m, _) = box_style.transform.to_transform_3d_matrix_f64(Some(&reference)).ok()?;
        Some(if m.is_2d() {
            format!("matrix({}, {}, {}, {}, {}, {})", num(m.m11), num(m.m12), num(m.m21), num(m.m22), num(m.m41), num(m.m42))
        } else {
            let c = [
                m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34, m.m41, m.m42, m.m43, m.m44,
            ];
            format!("matrix3d({})", c.iter().map(|v| num(*v)).collect::<Vec<_>>().join(", "))
        })
    }
}

/// The side index ([`TOP`], [`RIGHT`], [`BOTTOM`], [`LEFT`]) of a physical margin property.
fn margin_side(name: &str) -> Option<usize> {
    match name {
        "margin-top" => Some(TOP),
        "margin-right" => Some(RIGHT),
        "margin-bottom" => Some(BOTTOM),
        "margin-left" => Some(LEFT),
        _ => None,
    }
}

/// A computed transform list without its functions that do nothing (`perspective(none)`, an
/// identity `matrix()`/`matrix3d()`), when it has others; `None`: nothing to leave out.
fn without_identity_transforms(value: &str) -> Option<String> {
    const NOOPS: [&str; 3] = [
        "perspective(none)",
        "matrix(1, 0, 0, 1, 0, 0)",
        "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1)",
    ];
    if !NOOPS.iter().any(|n| value.contains(n)) {
        return None;
    }
    // The list's functions, split at the spaces outside parentheses.
    let mut items = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, b) in value.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b' ' if depth == 0 => {
                items.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&value[start..]);
    let kept: Vec<&str> = items.iter().copied().filter(|item| !NOOPS.contains(item)).collect();
    (!kept.is_empty() && kept.len() < items.len()).then(|| kept.join(" "))
}

fn resolved_property_name(name: &str) -> Cow<'_, str> {
    if name.starts_with("--") {
        return Cow::Borrowed(name);
    }
    if name.starts_with('-') {
        if let Some(style::properties::PropertyId::NonCustom(property)) = crate::stylo::property_id(name) {
            return Cow::Borrowed(match property.unaliased().name() {
                "-webkit-transform" => "transform",
                "-webkit-perspective" => "perspective",
                canonical => canonical,
            });
        }
    }
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

impl Layout {
    fn is_flex_item(&self, dom: &Dom, el: NodeId) -> bool {
        if matches!(self.position_of(dom, el), Position::Absolute | Position::Fixed) || self.computed(dom, el).display_contents {
            return false;
        }
        let mut index = dom.check(el).ok();
        while let Some(parent) = index.and_then(|child| crate::style::flat_tree_parent_element(dom, child)) {
            let style = self.computed(dom, dom.id_of(parent));
            if !style.display_contents { return style.display == Display::Flex; }
            index = Some(parent);
        }
        false
    }

    /// getComputedStyle's resolved value where it differs from Stylo's
    /// computed one (CSSOM §resolved values, as Chromium reports them):
    /// `auto` minimum sizes outside flex and grid items, `auto` insets of
    /// relatively positioned boxes, lengths clamped to Blink's LayoutUnit
    /// range. `None`: the computed value stands.
    fn resolved_value(&self, dom: &Dom, el: NodeId, name: &str, value: &str, zoom: f32) -> Option<String> {
        let position = || self.position_of(dom, el);
        match name {
            // (a box with `position-try-fallbacks` reports the sizes of the option in use: `flip-start` swaps the
            // `min-*`/`max-*` pairs and an `@position-try` rule may set them)
            "min-width" | "min-height" | "max-width" | "max-height"
                if value.contains("anchor-size(")
                    || (matches!(position(), Position::Absolute | Position::Fixed) && self.has_position_try_fallbacks(dom, el)) => {
                self.synced_geometry_source(dom)?.resolved_style_value(crate::snapshot::render_key(el),name).filter(|used| !used.is_empty())
            }
            "min-width" | "min-height" if value == "auto" => {
                // The box's parent: display:contents ancestors generate none.
                let mut parent = dom.parent_element(el).ok().flatten();
                while let Some(p) = parent.filter(|&p| self.computed(dom, p).display_contents) {
                    parent = dom.parent_element(p).ok().flatten();
                }
                let item =
                    parent.is_some_and(|p| matches!(self.computed(dom, p).display, Display::Flex | Display::Grid));
                let out_of_flow = matches!(position(), Position::Absolute | Position::Fixed);
                // A box that is not rendered (display:none, or inside a display:none subtree) is no flex or
                // grid item either: Chromium reports `auto` only for a box that lays out as one (WPT css-grid
                // grid-item-min-auto-size-001).
                let mut unrendered = self.style.has_display_none(dom, el);
                let mut ancestor = dom.check(el).ok().and_then(|child| crate::style::flat_tree_parent_element(dom, child));
                while let Some(a) = ancestor.filter(|_| !unrendered) {
                    unrendered = self.style.has_display_none(dom, dom.id_of(a));
                    ancestor = crate::style::flat_tree_parent_element(dom, a);
                }
                let has_aspect_ratio = self.style.stylo_style(dom, el).is_some_and(|s| {
                    !matches!(
                        s.get_position().aspect_ratio.ratio,
                        style::values::generics::position::PreferredRatio::None
                    )
                });
                let preserves_auto = !unrendered && ((item && !out_of_flow) || has_aspect_ratio);
                (!preserves_auto).then(|| "0px".into())
            }
            "top" | "bottom" | "left" | "right" if value == "auto" || value.contains('%') || value.contains("anchor(") || value.contains("anchor-size(") || self.has_position_try_fallbacks(dom, el) => {
                self.resolved_inset(dom, el, name, value, position()).or_else(|| clamp_layout_units(value))
            }
            "top" | "bottom" | "left" | "right"
            | "inset-inline-start" | "inset-inline-end" | "inset-block-start" | "inset-block-end" => {
                serialize_large_inset(value, zoom).or_else(|| clamp_layout_units(value))
            }
            _ => clamp_layout_units(value),
        }
    }

    /// Whether `el` has a `position-try-fallbacks` list (its insets may come from a fallback option).
    fn has_position_try_fallbacks(&self, dom: &Dom, el: NodeId) -> bool {
        self.style.stylo_style(dom, el).is_some_and(|s| !s.get_position().position_try_fallbacks.value.0.is_empty())
    }

    /// The resolved value of an inset property that is `auto` or has a
    /// percentage (CSSOM: the used value for a positioned, rendered box).
    /// Relative and sticky boxes resolve percentages against their
    /// containing block's content box; an `auto` side of a relative box
    /// mirrors the other side, and one of a sticky box stays `auto`.
    /// Absolutely positioned boxes report the distance between their margin
    /// box and the padding box of their containing block.
    fn resolved_inset(&self, dom: &Dom, el: NodeId, name: &str, value: &str, position: Position) -> Option<String> {
        let style = &self.style;
        if style.has_display_none(dom, el) || !dom.is_connected(el).unwrap_or(false) {
            return None;
        }
        let horizontal = matches!(name, "left" | "right");
        let px = |v: f64| Some(format!("{}px", crate::computed::fmt_num(v)));
        let length = |el: NodeId, property: &str| -> f64 {
            style
                .computed_value(dom, el, property)
                .and_then(|v| v.strip_suffix("px").and_then(|n| n.parse::<f64>().ok()))
                .unwrap_or(0.0)
        };
        let is_inline_flow = |id: NodeId| -> bool {
            let replaced = dom
                .tag_name(id)
                .ok()
                .is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "img" | "input" | "textarea" | "select" | "button" | "video" | "canvas" | "iframe" | "svg" | "object" | "embed" | "audio"));
            !replaced
                && style.stylo_style(dom, id).is_some_and(|s| {
                    let d = s.get_box().display;
                    d.outside() == style::values::specified::box_::DisplayOutside::Inline
                        && d.inside() == style::values::specified::box_::DisplayInside::Flow
                })
        };
        match position {
            Position::Relative | Position::Sticky => {
                // The containing block: the nearest block-container ancestor (skipping `display:
                // contents` and non-replaced `display: inline`, CSS 2.1 § 10.1 / CSS Position 3).
                let mut parent = dom.parent_element(el).ok().flatten()?;
                while self.computed(dom, parent).display_contents || is_inline_flow(parent) {
                    parent = dom.parent_element(parent).ok().flatten()?;
                }
                // A sticky box's percentages resolve against the content box of its
                // nearest scroll container in the inset's axis, if it has one (as Chrome does).
                let mut scroller = None;
                if position == Position::Sticky {
                    let mut a = Some(parent);
                    while let Some(e) = a {
                        // (the one that scrolls in this inset's axis: `overflow: clip` in it makes none)
                        let scrolls = style
                            .computed_value(dom, e, if horizontal { "overflow-x" } else { "overflow-y" })
                            .is_some_and(|o| !matches!(o.as_str(), "visible" | "clip"));
                        if scrolls {
                            scroller = Some(e);
                            break;
                        }
                        a = dom.parent_element(e).ok().flatten();
                    }
                }
                let b = scroller.unwrap_or(parent);
                let basis = if horizontal {
                    self.client_width(dom, b) - length(b, "padding-left") - length(b, "padding-right")
                } else {
                    self.client_height(dom, b) - length(b, "padding-top") - length(b, "padding-bottom")
                };
                let resolve = |value: &str| -> Option<f64> {
                    let (px, percent) =
                        crate::computed::resolve_len(value, &crate::computed::LengthContext::fonts(16.0, 16.0))?;
                    Some(px + percent / 100.0 * basis)
                };
                if value != "auto" {
                    return px(resolve(value)?);
                }
                if position == Position::Sticky {
                    return None;
                }
                let opposite = match name {
                    "top" => "bottom",
                    "bottom" => "top",
                    "left" => "right",
                    _ => "left",
                };
                match style.computed_value(dom, el, opposite).as_deref() {
                    Some(o) if o != "auto" => px(-resolve(o)?),
                    _ => Some("0px".into()),
                }
            }
            Position::Absolute | Position::Fixed => {
                // The containing block's padding box, in viewport coordinates.
                let establishes = |a: NodeId| -> bool {
                    let Some(s) = style.stylo_style(dom, a) else { return false };
                    let b = s.get_box();
                    let transformed = !b.transform.0.is_empty()
                        || b.perspective != style::values::generics::box_::GenericPerspective::None
                        || !s.get_effects().filter.0.is_empty();
                    transformed || (position == Position::Absolute && b.position != PositionProperty::Static)
                };
                let mut ancestor = flat_parent_element(dom, el);
                while let Some(a) = ancestor.filter(|&a| !establishes(a)) {
                    ancestor = flat_parent_element(dom, a);
                }
                let block = match ancestor {
                    Some(a) => {
                        let r = self.bounding_client_rect(dom, a);
                        if is_inline_flow(a) {
                            let bl = length(a, "border-left-width");
                            let bt = length(a, "border-top-width");
                            let br = length(a, "border-right-width");
                            let bb = length(a, "border-bottom-width");
                            Rect {
                                x: r.x + bl,
                                y: r.y + bt,
                                width: (r.width - bl - br).max(0.0),
                                height: (r.height - bt - bb).max(0.0),
                            }
                        } else {
                            Rect {
                                x: r.x + self.client_left(dom, a),
                                y: r.y + self.client_top(dom, a),
                                width: self.client_width(dom, a),
                                height: self.client_height(dom, a),
                            }
                        }
                    }
                    None => {
                        Rect { x: 0.0, y: 0.0, width: self.inner_width() as f64, height: self.inner_height() as f64 }
                    }
                };
                // A box with `position-try-fallbacks` may be laid out with a fallback option's insets in
                // place of its own: the layout engine reports the ones in use.
                // Likewise, an out-of-flow grid item's containing block is its grid area.
                let is_oof_grid_item = ancestor.is_some_and(|a| {
                    matches!(self.computed(dom, a).display, Display::Grid) && {
                        let mut p = flat_parent_element(dom, el);
                        while let Some(node) = p.filter(|&n| self.computed(dom, n).display_contents) {
                            p = flat_parent_element(dom, node);
                        }
                        p == Some(a)
                    }
                });
                if is_oof_grid_item || self.has_position_try_fallbacks(dom, el) {
                    let used = self.synced_geometry_source(dom)
                        .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                        .filter(|used| used.ends_with("px"));
                    if used.is_some() {
                        return used;
                    }
                }
                // A specified inset (percentage or calc()) is the computed value
                // absolutized against the containing block, also when the box is
                // over-constrained; only `auto` reports the box's used position.
                if value != "auto" && !value.contains("anchor(") && !value.contains("anchor-size(") {
                    let basis = if horizontal { block.width } else { block.height };
                    let (len, percent) =
                        crate::computed::resolve_len(value, &crate::computed::LengthContext::fonts(16.0, 16.0))?;
                    return px(len + percent / 100.0 * basis);
                }
                // An `auto` inset of a box placed by position-area / anchor-center (valid anchor) is
                // 0px: the layout engine says so (css-anchor-position-1 § position-area).
                if value == "auto" {
                    let zero = self.synced_geometry_source(dom)
                        .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                        .filter(|used| used == "0px");
                    if zero.is_some() {
                        return zero;
                    }
                } else if value.contains("anchor(") && style.stylo_style(dom, el).is_some_and(|s| !s.get_position().position_area.is_none()) {
                    // An `anchor()` inset of a box placed by a position-area measures from the area.
                    let used = self.synced_geometry_source(dom)
                        .and_then(|source| source.resolved_style_value(crate::snapshot::render_key(el), name))
                        .filter(|used| used.ends_with("px"));
                    if used.is_some() {
                        return used;
                    }
                }
                let r = self.bounding_client_rect(dom, el);
                px(match name {
                    "top" => r.y - length(el, "margin-top") - block.y,
                    "left" => r.x - length(el, "margin-left") - block.x,
                    "bottom" => block.y + block.height - (r.y + r.height + length(el, "margin-bottom")),
                    _ => block.x + block.width - (r.x + r.width + length(el, "margin-right")),
                })
            }
            Position::Static => None,
        }
    }
}

/// Blink's layout coordinates use a signed 32-bit fixed point with six fractional bits.
/// CSSPrimitiveValue reserves two pixels at either end for float round trips.
pub(crate) fn bounded_layout_px(px: f32) -> f32 {
    const MIN: f32 = (i32::MIN / 64 + 2) as f32;
    const MAX: f32 = (i32::MAX / 64 - 2) as f32;
    px.clamp(MIN, MAX)
}

/// Resolved physical and logical inset lengths are exposed in unzoomed CSS pixels.
fn serialize_large_inset(value: &str, zoom: f32) -> Option<String> {
    let px = value.strip_suffix("px")?.parse::<f32>().ok()?;
    let zoom = if zoom > 0.0 { zoom } else { 1.0 };
    let zoomed = px * zoom;
    let bounded = bounded_layout_px(zoomed);
    if bounded == zoomed && px.abs() < 1e6 {
        return None;
    }
    let px = if bounded == zoomed { px } else { bounded / zoom };
    Some(format!("{}px", crate::computed::serialize_css_number(f64::from(px))))
}

/// `value` with every px length beyond Blink's LayoutUnit range (±2^25)
/// clamped as Chromium serializes it; `None` when none is.
fn clamp_layout_units(value: &str) -> Option<String> {
    const MAX: f64 = 33_554_431.0;
    if !value.contains("px") {
        return None;
    }
    let mut changed = false;
    let out: Vec<String> = value
        .split(' ')
        .map(|token| match token.strip_suffix("px").and_then(|n| n.parse::<f64>().ok()) {
            Some(n) if n.abs() > MAX => {
                changed = true;
                format!("{}3.35544e+07px", if n < 0.0 { "-" } else { "" })
            }
            _ => token.to_owned(),
        })
        .collect();
    changed.then(|| out.join(" "))
}

// Default inline alignment uses the nearer edge. A box spanning both edges
// stays put; an oversized box outside one edge aligns its opposite edge.
fn nearest_scroll_offset(start: f64, size: f64, viewport: f64, current: i64) -> Option<i32> {
    let end = start + size;
    if (start >= 0.0 && end <= viewport) || (start <= 0.0 && end >= viewport) {
        return None;
    }
    let delta =
        if (start < 0.0 && size <= viewport) || (end > viewport && size > viewport) { start } else { end - viewport };
    Some((current as f64 + delta).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

/// A `ScrollLogicalPosition` (`scrollIntoView` `block` / `inline`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    Nearest,
}

type ScrollOffsetFn = fn(f64, f64, f64, i64) -> Option<i32>;

#[derive(Clone, Copy)]
enum RevealAlignment {
    Physical(ScrollOffsetFn),
    Logical { block: ScrollAlign, inline: ScrollAlign, any_axes: [bool; 2] },
}

impl RevealAlignment {
    fn logical(block: ScrollAlign, inline: ScrollAlign) -> Self {
        Self::Logical { block, inline, any_axes: [true, true] }
    }

    fn any_axes(self) -> [bool; 2] {
        match self {
            Self::Physical(_) => [true, true],
            Self::Logical { any_axes, .. } => any_axes,
        }
    }

    fn offsets(self, writing_mode: impl FnOnce() -> Option<style::logical_geometry::WritingMode>) -> (ScrollOffsetFn, ScrollOffsetFn) {
        use style::logical_geometry::PhysicalSide::{Bottom, Right};
        let (block, inline) = match self {
            Self::Physical(offset) => return (offset, offset),
            Self::Logical { block, inline, .. } => (block, inline),
        };
        let Some(mode) = writing_mode() else { return (inline.offset_fn(), block.offset_fn()) };
        let physical = |align, side| match (align, side) {
            (ScrollAlign::Start, Right | Bottom) => ScrollAlign::End.offset_fn(),
            (ScrollAlign::End, Right | Bottom) => ScrollAlign::Start.offset_fn(),
            _ => align.offset_fn(),
        };
        let block = physical(block, mode.block_start_physical_side());
        let inline = physical(inline, mode.inline_start_physical_side());
        if mode.is_vertical() { (block, inline) } else { (inline, block) }
    }
}

impl ScrollAlign {
    /// The `ScrollLogicalPosition` enum value `s`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "start" => ScrollAlign::Start,
            "center" => ScrollAlign::Center,
            "end" => ScrollAlign::End,
            "nearest" => ScrollAlign::Nearest,
            _ => return None,
        })
    }

    fn offset_fn(self) -> fn(f64, f64, f64, i64) -> Option<i32> {
        match self {
            ScrollAlign::Start => start_scroll_offset,
            ScrollAlign::Center => centered_scroll_offset,
            ScrollAlign::End => end_scroll_offset,
            ScrollAlign::Nearest => nearest_scroll_offset,
        }
    }
}

/// The element whose box `idx` paints within: its slot when it is assigned to one (a slotted node is
/// laid out and painted in its slot's place, so in the stacking context of the shadow tree's boxes
/// around it, not its host's), else its flat tree parent.
fn paint_parent_element(dom: &Dom, idx: u32) -> Option<u32> {
    dom.find_slot(idx, false).or_else(|| crate::style::flat_tree_parent_element(dom, idx))
}

/// pyro: the parent of `node` in the flat tree: its slot when slotted (a closed shadow root's
/// too: script's `assignedSlot` hides it), else its parent element, or a shadow root's host.
fn flat_parent_element(dom: &Dom, node: NodeId) -> Option<NodeId> {
    if let Some(slot) = dom.flat_tree_slot(node) {
        return Some(slot);
    }
    match dom.parent_element(node).ok().flatten() {
        Some(parent) => Some(parent),
        None => dom
            .parent(node)
            .ok()
            .flatten()
            .filter(|&frag| dom.is_shadow_root(frag).unwrap_or(false))
            .and_then(|root| dom.fragment_host(root).ok().flatten()),
    }
}

fn is_unslotted_light_child(dom: &Dom, node: NodeId) -> bool {
    dom.flat_tree_slot(node).is_none()
        && dom
            .parent_element(node)
            .ok()
            .flatten()
            .is_some_and(|parent| dom.shadow_root(parent).ok().flatten().is_some())
}

/// pyro: `root` and its descendants in flat tree order: a shadow host's children are its shadow
/// root's, a slot's its assigned nodes (its own children when it has none).
fn flat_tree_nodes(dom: &Dom, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        out.push(node);
        let mut kids: Vec<NodeId> = match dom.shadow_root(node).ok().flatten() {
            Some(shadow) => dom.children(shadow).map(|c| c.collect::<Vec<_>>()).unwrap_or_default(),
            None => {
                let assigned = if dom.element(node).is_ok_and(|e| &*e.name.local == "slot") {
                    dom.assigned_nodes(node, false).unwrap_or_default()
                } else {
                    Vec::new()
                };
                if assigned.is_empty() { dom.children(node).map(|c| c.collect::<Vec<_>>()).unwrap_or_default() } else { assigned }
            }
        };
        kids.reverse();
        stack.extend(kids);
    }
    out
}

fn start_scroll_offset(start: f64, _size: f64, _viewport: f64, current: i64) -> Option<i32> {
    Some((current as f64 + start).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

fn end_scroll_offset(start: f64, size: f64, viewport: f64, current: i64) -> Option<i32> {
    Some((current as f64 + start + size - viewport).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

fn centered_scroll_offset(start: f64, size: f64, viewport: f64, current: i64) -> Option<i32> {
    Some((current as f64 + start + size / 2.0 - viewport / 2.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

// Blink's center-if-needed on one axis: a fully visible box, or one covering
// the scrollport, stays; a hidden box is centered; a partly visible one is
// brought in by its nearest edge.
fn center_if_needed_offset(start: f64, size: f64, viewport: f64, current: i64) -> Option<i32> {
    let end = start + size;
    if end <= 0.0 || start >= viewport {
        return Some(
            (current as f64 + start + size / 2.0 - viewport / 2.0).round().clamp(i32::MIN as f64, i32::MAX as f64)
                as i32,
        );
    }
    nearest_scroll_offset(start, size, viewport, current)
}

// Focusing a box already visible on an axis must not perturb that scroll.
fn focus_scroll_offset(start: f64, size: f64, viewport: f64, current: i64, pad_start: f64, pad_end: f64) -> Option<i32> {
    // (What counts as visible, and what is centered in, is the scrollport less its `scroll-padding`.)
    let end = viewport - pad_end;
    if start >= pad_start && start + size <= end {
        return None;
    }
    if start <= pad_start && start + size >= end {
        return None;
    }
    Some((current as f64 + start + size / 2.0 - (pad_start + end) / 2.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
}

/// frame/user_input.zig:612-615.
fn delta_to_scroll(d: f64) -> i32 {
    if d.is_nan() {
        return 0;
    }
    d.clamp(i32::MIN as f64, i32::MAX as f64).trunc() as i32
}

// ----- text measure (text_measure.zig) ---------------------------------------

fn is_ascii_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// text_measure.zig:40-45.
pub(crate) fn text_width(text: &str, font_size: f64) -> f64 {
    text.chars().map(|c| advance(c, font_size)).sum()
}

/// text_measure.zig:110-117.
fn advance(c: char, font_size: f64) -> f64 {
    let cp = c as u32;
    if is_zero_width(cp) || c == '\n' || c == '\r' {
        return 0.0;
    }
    if c == '\t' {
        return font_size * 1.32;
    }
    if cp < 0x80 && is_ascii_ws(c) {
        return font_size * 0.33;
    }
    if is_wide(cp) {
        return font_size;
    }
    font_size * 0.6
}

/// text_measure.zig:119-128.
fn is_zero_width(cp: u32) -> bool {
    cp == 0x200c
        || cp == 0x200d
        || (0x0300..=0x036f).contains(&cp)
        || (0x1ab0..=0x1aff).contains(&cp)
        || (0x1dc0..=0x1dff).contains(&cp)
        || (0x20d0..=0x20ff).contains(&cp)
        || (0xfe00..=0xfe0f).contains(&cp)
        || (0xfe20..=0xfe2f).contains(&cp)
        || (0xe0100..=0xe01ef).contains(&cp)
}

/// text_measure.zig:130-142.
fn is_wide(cp: u32) -> bool {
    (0x1100..=0x115f).contains(&cp)
        || cp == 0x2329
        || cp == 0x232a
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe19).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f000..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp)
}

// ----- computed-style defaults (CSSStyleDeclaration.zig:965-1103) -----------

/// Initial values of properties nothing declares, as Chrome reports them
/// (CSSStyleDeclaration.zig:969-1017).
const INITIAL_VALUES: &[(&str, &str)] = &[
    ("margin", "0px"),
    ("margin-top", "0px"),
    ("margin-right", "0px"),
    ("margin-bottom", "0px"),
    ("margin-left", "0px"),
    ("padding", "0px"),
    ("padding-top", "0px"),
    ("padding-right", "0px"),
    ("padding-bottom", "0px"),
    ("padding-left", "0px"),
    ("border-width", "0px"),
    ("border-top-width", "0px"),
    ("border-right-width", "0px"),
    ("border-bottom-width", "0px"),
    ("border-left-width", "0px"),
    ("border-style", "none"),
    ("border-top-style", "none"),
    ("border-right-style", "none"),
    ("border-bottom-style", "none"),
    ("border-left-style", "none"),
    ("border-radius", "0px"),
    ("border-top-left-radius", "0px"),
    ("border-top-right-radius", "0px"),
    ("border-bottom-right-radius", "0px"),
    ("border-bottom-left-radius", "0px"),
    ("font-weight", "400"),
    ("line-height", "normal"),
    ("letter-spacing", "normal"),
    ("word-spacing", "0px"),
    ("text-indent", "0px"),
    ("top", "auto"),
    ("right", "auto"),
    ("bottom", "auto"),
    ("left", "auto"),
    ("z-index", "auto"),
    ("box-sizing", "content-box"),
    ("min-width", "0px"),
    ("min-height", "0px"),
    ("max-width", "none"),
    ("max-height", "none"),
    ("flex-grow", "0"),
    ("flex-shrink", "1"),
    ("flex-basis", "auto"),
    ("transform", "none"),
    ("gap", "normal"),
    ("row-gap", "normal"),
    ("column-gap", "normal"),
];

/// getDefaultPropertyValue (CSSStyleDeclaration.zig:1019-1058).
fn default_property_value(dom: &Dom, el: NodeId, name: &str) -> &'static str {
    if let Some(&(_, v)) = INITIAL_VALUES.iter().find(|(n, _)| *n == name) {
        return v;
    }
    let element = dom.element(el).ok();
    match name {
        "color" => element.map_or("", |e| {
            if e.is_html() && e.name.local == local_name!("a") {
                "rgb(0, 0, 238)"
            } else {
                "rgb(0, 0, 0)"
            }
        }),
        "opacity" => "1",
        "display" => element.map_or("", default_display),
        "visibility" => "visible",
        "pointer-events" => "auto",
        "background-color" => "rgba(0, 0, 0, 0)",
        "fill" => "rgb(0, 0, 0)",
        "stroke" => "none",
        // Gecko-only in Stylo, so the cascade has no value.
        "resize" => match element {
            Some(e) if e.is_html() && e.name.local == local_name!("textarea") => "both",
            _ => "none",
        },
        _ => "",
    }
}

/// The UA default display: the flow layout's HTML table (`li` list-item,
/// table parts, form controls inline-block, unknown tags inline); SVG and
/// other namespaces `inline`.
fn default_display(e: &crate::node::ElementData) -> &'static str {
    if !e.is_html() {
        return "inline";
    }
    crate::style::ua_display(&e.name.local.to_ascii_lowercase())
}

pub(crate) mod flow_stats {
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::time::Duration;

    type Key = ((u64, u64, u32, u32), (u32, u32));

    #[derive(Default)]
    struct Stats {
        passes: u64,
        total: Duration,
        first: u64,
        version: u64,
        generation: u64,
        focus: u64,
        hover: u64,
        viewport: u64,
        // Since the last print.
        window: Duration,
    }

    thread_local! {
        static STATS: RefCell<Stats> = RefCell::new(Stats::default());
    }

    pub(crate) fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var("PYRO_FLOW_STATS").is_ok_and(|v| v == "1"))
    }

    pub(super) fn record(previous: Option<Key>, now: Key, took: Duration) {
        STATS.with(|s| {
            let mut s = s.borrow_mut();
            s.passes += 1;
            s.total += took;
            s.window += took;
            match previous {
                None => s.first += 1,
                Some((old, old_vp)) => {
                    let (o, n) = (old, now.0);
                    if o.0 != n.0 {
                        s.version += 1;
                    }
                    if o.1 != n.1 {
                        s.generation += 1;
                    }
                    if o.2 != n.2 {
                        s.focus += 1;
                    }
                    if o.3 != n.3 {
                        s.hover += 1;
                    }
                    if old_vp != now.1 {
                        s.viewport += 1;
                    }
                }
            }
            if s.passes % 25 == 0 {
                eprintln!(
                    "flow-stats passes={} total_ms={} avg_ms={:.1} first={} version={} generation={} focus={} hover={} viewport={}",
                    s.passes,
                    s.total.as_millis(),
                    s.total.as_secs_f64() * 1000.0 / s.passes as f64,
                    s.first,
                    s.version,
                    s.generation,
                    s.focus,
                    s.hover,
                    s.viewport
                );
                eprintln!("flow-stats last25 avg_ms={:.1}", s.window.as_secs_f64() * 1000.0 / 25.0);
                s.window = Duration::ZERO;
            }
        });
    }
}

impl Layout {
    /// Evaluates a parsed `Element.matchContainer` condition list against `el`'s
    /// flat-tree ancestors in this rendered document.
    pub fn matches_container_list(&self, dom: &Dom, el: NodeId, list: &crate::cssom::ContainerQueryList) -> bool {
        use style::values::specified::box_::Display;
        if !dom.is_connected(el).unwrap_or(false) {
            return false;
        }
        self.sync_before_rect_query(dom);
        let source = self.synced_geometry_source(dom);
        let flat_parent = |node: NodeId| -> Option<NodeId> {
            dom.assigned_slot_any(node).or_else(|| {
                let p = dom.parent(node).ok()??;
                if dom.is_shadow_root(p).unwrap_or(false) {
                    dom.fragment_host(p).ok().flatten()
                } else {
                    dom.element(p).ok().map(|_| p)
                }
            })
        };
        let mut ancestors = Vec::new();
        let mut cur = flat_parent(el);
        while let Some(anc) = cur {
            cur = flat_parent(anc);
            if self.style.engine_displayed(dom, anc) == Some(false) {
                continue;
            }
            let Some(anc_style) = self.style.stylo_style(dom, anc) else { continue };
            if anc_style.get_box().display == Display::None {
                continue;
            }
            let size = source
                .as_ref()
                .and_then(|src| src.element_box(crate::snapshot::render_key(anc)))
                .map(|b| {
                    let cw = (b.width - b.border[1] - b.border[3] - b.padding[1] - b.padding[3]).max(0.0);
                    let ch = (b.height - b.border[0] - b.border[2] - b.padding[0] - b.padding[2]).max(0.0);
                    euclid::default::Size2D::new(
                        style::values::computed::Au::from_f64_px(cw),
                        style::values::computed::Au::from_f64_px(ch),
                    )
                });
            let parent_style = flat_parent(anc).and_then(|p| self.style.stylo_style(dom, p));
            ancestors.push((anc_style, size, parent_style));
        }
        let device = self.style.device();
        list.conditions()
            .iter()
            .any(|c| c.matches_computed_ancestors(&device, ancestors.iter().cloned()))
    }
}

#[cfg(test)]
mod hit_test_geometry_work {
    use super::*;
    use std::cell::Cell;

    struct CountedGeometry {
        data: RefCell<ExternalGeometry>,
        reads: Cell<usize>,
        style: style::servo_arc::Arc<style::properties::ComputedValues>,
    }

    impl GeometrySource for CountedGeometry {
        fn sync(&self, _dom: &Dom, _layout: &Layout) {}
        fn element_box(&self, key: u64) -> Option<ExternalBox> {
            self.reads.set(self.reads.get() + 1);
            self.data.borrow().boxes.iter().find(|(k, _)| *k == key).map(|(_, b)| *b)
        }
        fn geometry(&self) -> Option<ExternalGeometry> {
            Some(self.data.borrow().clone())
        }
        fn document_size(&self) -> Option<(f64, f64)> {
            Some((800.0, 600.0))
        }
        fn has_sticky(&self) -> bool {
            false
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn element_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
            Some(self.style.clone())
        }
    }

    #[test]
    fn dense_hit_testing_reports_geometry_reads_and_refreshes_after_mutation() {
        use crate::parse::{parse_document, DomRef};
        let html = format!(
            "<!doctype html><body>{}</body>",
            (0..1000).map(|i| format!("<div id=c{i}></div>")).collect::<String>()
        );
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", &html);
        let mut dom = Rc::try_unwrap(dom_ref).ok().unwrap().into_inner();
        let nodes: Vec<_> = (0..1000).map(|i| dom.get_element_by_id(doc, &format!("c{i}")).unwrap().unwrap()).collect();
        let source = Rc::new(CountedGeometry {
            data: RefCell::new(ExternalGeometry {
                boxes: nodes
                    .iter()
                    .enumerate()
                    .map(|(i, &node)| {
                        (
                            crate::snapshot::render_key(node),
                            ExternalBox {
                                x: (i % 25 * 30) as f64,
                                y: (i / 25 * 12) as f64,
                                width: 30.0,
                                height: 12.0,
                                client_width: 30.0,
                                client_height: 12.0,
                                scroll_width: 30.0,
                                scroll_height: 12.0,
                                ..Default::default()
                            },
                        )
                    })
                    .collect(),
                document_width: 800.0,
                document_height: 600.0,
                ..Default::default()
            }),
            reads: Cell::new(0),
            style: style::properties::ComputedValues::initial_values_with_font_override(
                style::properties::style_structs::Font::initial_values(),
            ),
        });
        let mut layout = Layout::with_viewport(doc, Viewport::new(800, 600));
        layout.set_geometry_source(Some(source.clone()));
        let target = nodes[421];
        for _ in 0..10 {
            assert_eq!(layout.element_from_point(&dom, 635.0, 198.0), Some(target));
        }
        eprintln!("dense-hit-test: 1000 boxes, 10 hits, external element reads={}", source.reads.get());
        // A handler between input events can move a box. No cached client
        // rectangle from the previous hit test may survive the DOM change.
        {
            let mut geometry = source.data.borrow_mut();
            geometry.boxes[421].1.x = 0.0;
            geometry.boxes[421].1.y = 0.0;
        }
        dom.set_attribute(target, "data-moved", "yes").unwrap();
        assert_eq!(layout.element_from_point(&dom, 635.0, 198.0), None);
        assert_eq!(layout.element_from_point(&dom, 5.0, 5.0), Some(target));
    }
}

#[cfg(test)]
mod scroll_to_origin {
    use super::*;
    use std::cell::Cell;

    /// A 2000 px tall document that counts its syncs.
    struct Tall(Cell<usize>);

    impl GeometrySource for Tall {
        fn sync(&self, _dom: &Dom, _layout: &Layout) {
            self.0.set(self.0.get() + 1);
        }
        fn element_box(&self, _key: u64) -> Option<ExternalBox> {
            Some(ExternalBox {
                width: 800.0,
                height: 2000.0,
                scroll_height: 2000.0,
                client_height: 600.0,
                ..Default::default()
            })
        }
        fn geometry(&self) -> Option<ExternalGeometry> {
            Some(ExternalGeometry { document_width: 800.0, document_height: 2000.0, ..Default::default() })
        }
        fn document_size(&self) -> Option<(f64, f64)> {
            Some((800.0, 2000.0))
        }
        fn has_sticky(&self) -> bool {
            false
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[test]
    fn scrolling_to_the_origin_lays_nothing_out() {
        use crate::parse::{parse_document, DomRef};
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", "<!doctype html><body><div id=s></div></body>");
        let dom = Rc::try_unwrap(dom_ref).ok().unwrap().into_inner();
        let div = dom.get_element_by_id(doc, "s").unwrap().unwrap();
        let source = Rc::new(Tall(Cell::new(0)));
        let mut layout = Layout::with_viewport(doc, Viewport::new(800, 600));
        layout.set_geometry_source(Some(source.clone()));
        // At the origin already, or asked for it: no layout, no move.
        assert!(!layout.window_scroll_to(&dom, Some(0), Some(0)));
        assert!(!layout.window_scroll_to(&dom, Some(-5), None));
        assert!(!layout.window_scroll_by(&dom, Some(0), Some(-10)));
        assert!(!layout.set_scroll_top(&dom, div, 0));
        assert_eq!(source.0.get(), 0, "a scroll to the origin synced the layout");
        // A positive offset needs the document's size.
        assert!(layout.window_scroll_to(&dom, None, Some(500)));
        assert_eq!(layout.scroll_y(), 500);
        assert_eq!(source.0.get(), 1);
        // Back to the origin moves without laying out again.
        assert!(layout.window_scroll_to(&dom, Some(0), Some(0)));
        assert_eq!(layout.scroll_y(), 0);
        assert_eq!(source.0.get(), 1);
    }
}

#[cfg(test)]
mod hit_index_policy {
    use super::*;
    use crate::geometry::HitVisit;
    use std::cell::Cell;
    use std::time::Duration;

    /// Boxes of 30 x 12 px in rows of 25, with a descent that reads only
    /// the box at the point. Each stall is served once: the thread sleeps
    /// inside the next descent or the next read of every box, as one
    /// descheduled there would.
    struct Tiles {
        boxes: Vec<(u64, ExternalBox)>,
        stall_descent: Cell<Option<Duration>>,
        stall_geometry: Cell<Option<Duration>>,
        style: style::servo_arc::Arc<style::properties::ComputedValues>,
    }

    impl GeometrySource for Tiles {
        fn sync(&self, _dom: &Dom, _layout: &Layout) {}
        fn element_box(&self, key: u64) -> Option<ExternalBox> {
            self.boxes.iter().find(|(k, _)| *k == key).map(|(_, b)| *b)
        }
        fn geometry(&self) -> Option<ExternalGeometry> {
            if let Some(stall) = self.stall_geometry.take() {
                std::thread::sleep(stall);
            }
            Some(ExternalGeometry {
                boxes: self.boxes.clone(),
                document_width: 800.0,
                document_height: 600.0,
                ..Default::default()
            })
        }
        fn hit_candidates(
            &self,
            probe: &HitProbe,
            _offset: &dyn Fn(u64) -> (f64, f64),
            _shifted: &[u64],
        ) -> Option<Vec<HitVisit>> {
            if let Some(stall) = self.stall_descent.take() {
                std::thread::sleep(stall);
            }
            let at = (probe.y / 12.0) as usize * 25 + (probe.x / 30.0) as usize;
            Some(
                self.boxes
                    .get(at)
                    .map(|&(key, bounds)| HitVisit { key, order: at as u32, bounds, hit: true })
                    .into_iter()
                    .collect(),
            )
        }
        fn document_size(&self) -> Option<(f64, f64)> {
            Some((800.0, 600.0))
        }
        fn has_sticky(&self) -> bool {
            false
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn element_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
            Some(self.style.clone())
        }
    }

    fn tiles(count: usize) -> (Dom, Vec<NodeId>, Rc<Tiles>, Layout) {
        use crate::parse::{parse_document, DomRef};
        let html = format!(
            "<!doctype html><body>{}</body>",
            (0..count).map(|i| format!("<div id=c{i}></div>")).collect::<String>()
        );
        let dom_ref: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom_ref, "http://test/", &html);
        let dom = Rc::try_unwrap(dom_ref).ok().unwrap().into_inner();
        let nodes: Vec<_> =
            (0..count).map(|i| dom.get_element_by_id(doc, &format!("c{i}")).unwrap().unwrap()).collect();
        let boxes = nodes
            .iter()
            .enumerate()
            .map(|(i, &node)| {
                let bounds = ExternalBox {
                    x: (i % 25 * 30) as f64,
                    y: (i / 25 * 12) as f64,
                    width: 30.0,
                    height: 12.0,
                    ..Default::default()
                };
                (crate::snapshot::render_key(node), bounds)
            })
            .collect();
        let source = Rc::new(Tiles {
            boxes,
            stall_descent: Cell::new(None),
            stall_geometry: Cell::new(None),
            style: style::properties::ComputedValues::initial_values_with_font_override(
                style::properties::style_structs::Font::initial_values(),
            ),
        });
        let mut layout = Layout::with_viewport(doc, Viewport::new(800, 600));
        layout.set_geometry_source(Some(source.clone()));
        (dom, nodes, source, layout)
    }

    /// A large page that changes between pointer events is answered by
    /// descents. One descent that took long for a reason of its own (the
    /// thread was descheduled inside it) must not make every later pointer
    /// event read all the boxes of the page.
    #[test]
    fn one_slow_descent_does_not_index_a_large_changing_page_at_every_event() {
        let (mut dom, nodes, source, layout) = tiles(20_000);
        let target = nodes[421];
        let hit = |dom: &Dom| layout.element_from_point(dom, 635.0, 198.0);
        // The first index: two tests of one layout.
        assert_eq!(hit(&dom), Some(target));
        assert_eq!(hit(&dom), Some(target));
        assert_eq!(layout.hit_index_stats(&dom).0, 1);
        let mut round = 0;
        let mut change_and_hit = |dom: &mut Dom| {
            round += 1;
            dom.set_attribute(target, "data-round", &round.to_string()).unwrap();
            assert_eq!(layout.element_from_point(dom, 635.0, 198.0), Some(target));
        };
        for _ in 0..10 {
            change_and_hit(&mut dom);
        }
        let before = layout.hit_index_stats(&dom).0;
        source.stall_descent.set(Some(Duration::from_millis(1500)));
        for _ in 0..12 {
            change_and_hit(&mut dom);
        }
        let built = layout.hit_index_stats(&dom).0 - before;
        assert!(built <= 2, "{built} indexes of 20000 boxes built for 12 pointer events after one slow descent");
    }

    /// A small page whose click handler writes to the DOM is indexed at
    /// each click. One index that took long to build (the first: cold, or
    /// the thread was descheduled) must not leave the page to descents for
    /// good.
    #[test]
    fn one_slow_build_does_not_leave_a_small_page_without_an_index_for_good() {
        let (mut dom, nodes, source, layout) = tiles(8);
        let target = nodes[3];
        source.stall_geometry.set(Some(Duration::from_millis(4)));
        let mut builds = 0;
        for round in 0..200_000 {
            dom.set_attribute(target, "data-round", &round.to_string()).unwrap();
            assert_eq!(layout.element_from_point(&dom, 95.0, 5.0), Some(target));
            assert_eq!(layout.element_from_point(&dom, 95.0, 5.0), Some(target));
            builds = layout.hit_index_stats(&dom).0;
            if builds >= 3 {
                break;
            }
        }
        assert!(builds >= 3, "{builds} index(es) built: the slow one's price was never measured again");
    }
}
