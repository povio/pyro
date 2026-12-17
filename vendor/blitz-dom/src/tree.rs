//! Versioned storage for the nodes of the DOM tree.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use blitz_traits::node_id::NodeId;
use slotmap::{Key as _, KeyData, SlotMap};

use crate::Node;

slotmap::new_key_type! {
    /// The internal [`slotmap`] key for node storage. Only used at the
    /// storage boundary: all public APIs use [`NodeId`].
    struct NodeKey;
}

#[inline(always)]
fn to_key(id: NodeId) -> NodeKey {
    NodeKey::from(KeyData::from_ffi(id.as_u64()))
}

#[inline(always)]
fn to_id(key: NodeKey) -> NodeId {
    NodeId::from_u64(key.data().as_ffi())
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ContainerQuerySize {
    pub axes: euclid::default::Size2D<bool>,
    pub size: euclid::default::Size2D<Option<app_units::Au>>,
    /// pyro: the container's writing mode was vertical when last refreshed: a change moves its
    /// logical axes (`inline-size` is the height) under an unchanged physical size.
    pub vertical: bool,
}

/// pyro: what the scroll-state features of one query container read at its last layout
/// (`resolve::refresh_scroll_state_queries`): `scrollable` (edges with room to scroll towards),
/// `scrolled` (the edges of its last scroll) and `snapped` (the axes it is a snap target on) and `stuck` (the edges it is a stuck sticky box on).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ScrollStateEntry {
    pub(crate) scrollable: style::stylesheets::container_rule::ScrollableEdges,
    pub(crate) scrolled: style::stylesheets::container_rule::ScrollableEdges,
    pub(crate) snapped: style::stylesheets::container_rule::SnappedAxes,
    /// The edges it is stuck to when it is a sticky box (`stuck`).
    pub(crate) stuck: style::stylesheets::container_rule::ScrollableEdges,
    /// The physical sides its block start and inline start are at (its writing mode and
    /// direction): they resolve the logical `<scroll-state>` values, and a change of them changes
    /// what the queries match while every physical edge stays (WPT scroll-state
    /// `stuck-writing-direction`).
    pub(crate) logical_sides: (u8, u8),
}

/// The versioned map in which the nodes of the DOM tree are stored, backed by
/// a [`slotmap::SlotMap`].
///
/// Nodes are addressed by [`NodeId`], which carries the slot's version in
/// addition to its index: when a node is dropped and its slot reused, ids
/// referring to the dropped node no longer resolve ([`NodeTree::get`] returns
/// `None`, and indexing panics) instead of aliasing the new occupant.
pub struct NodeTree {
    pub(crate) raster_budget: pyro_raster::PageRasters,
    map: SlotMap<NodeKey, Node>,
    // Sparse: only containers actually queried by Stylo occupy an entry. Style
    // workers can ask about the same container concurrently.
    pub(crate) container_query_sizes: Mutex<HashMap<NodeId, ContainerQuerySize>>,
    pub(crate) anchor_query_choices: Mutex<HashMap<NodeId, Option<style::values::specified::position::PositionTryFallbacksItem>>>,
    /// pyro: the scroll-state query containers Stylo queried, with the edges each could be
    /// scrolled towards when it last styled (`resolve::refresh_scroll_state_queries`).
    pub(crate) scroll_state_queries: Mutex<HashMap<NodeId, ScrollStateEntry>>,
    pub(crate) anchor_query_samples: AtomicU64,
    /// Bumped whenever box geometry may have moved (layout ran or a scroll
    /// offset changed). Values derived from `final_layout()` (e.g. hoisted
    /// paint child offsets) are memoised against it. Starts at 1 so that a
    /// stamp of 0 is never current.
    geometry_generation: AtomicU64,
    /// Bumped whenever geometry or non-geometric hit-testable paint state
    /// (`REPAINT` / `REBUILD_STACKING_CONTEXT`) changes; unchanged on no-op and
    /// text-only resolves so `element_from_point` caches stay warm.
    hit_generation: AtomicU64,
    pub(crate) anchor_clip_steps: AtomicU64,
    /// pyro: a box of this tree has been hidden by `position-visibility` (or `anchors-valid`) or
    /// queried a visibility anchor: until then `Node::hidden_by_anchor` has no ancestor to look at.
    pub(crate) anchor_hiding: std::sync::atomic::AtomicBool,
    pub(crate) anchor_visibility: Mutex<(u64, HashMap<NodeId,bool>)>,
    pub(crate) anchor_offsets: Mutex<(u64, HashMap<NodeId,crate::Point<f64>>)>,
    /// Scroll offset of the viewport (the root element scrolls the viewport,
    /// so its offset lives here rather than on the node).
    viewport_scroll: crate::Point<f64>,
    /// pyro: live scroll offsets from `BaseDocument::set_timeline_scroll`, read by
    /// `Node::anchor_scroll_offset` between captures.
    pub(crate) timeline_scroll: Option<(HashMap<NodeId, (f64, f64)>, (f64, f64))>,
    /// pyro: [`crate::DocumentConfig::xml_document`].
    pub(crate) xml_document: bool,
    /// pyro: [`crate::DocumentConfig::quirks_mode`].
    pub(crate) quirks_mode: bool,
    /// pyro: [`crate::DocumentConfig::line_height_quirk`].
    pub(crate) line_height_quirk: bool,
    /// pyro: [`crate::DocumentConfig::content_language`].
    pub(crate) content_language: Option<Box<str>>,
    /// pyro: [`crate::DocumentConfig::frame_margin_width`].
    pub frame_margin_width: Option<f32>,
    /// pyro: [`crate::DocumentConfig::frame_margin_height`].
    pub frame_margin_height: Option<f32>,
    /// pyro: the styles of each shadow root, by host (`crate::shadow`).
    pub(crate) shadow_roots: HashMap<NodeId, crate::shadow::ShadowStyles>,
    /// pyro: an element of this tree has been a shadow host (`crate::shadow`): until then,
    /// every node is in the document's tree and its DOM parent is its parent.
    pub(crate) has_shadow_hosts: bool,
    /// pyro: the document's base URL without its fragment (`BaseDocument::url`), which a `url()`
    /// naming an element of this document (`url(#m)`) resolves to.
    pub(crate) base_url: String,
    /// pyro: the URL data object of the document's own CSS (`BaseDocument::inline_urls`, by
    /// identity), which a `url()` of a presentation attribute (`<body background>`) is parsed
    /// with: it was written in the document, so its request keeps the document as referrer with
    /// its policy (`net::url_fetch_options`), not a placeholder URL no referrer can come from.
    pub(crate) inline_url_data: Option<style::servo_arc::Arc<url::Url>>,
    /// pyro: document-encoding URL query encoder for non-UTF-8 documents (HTML encoding-parse a URL).
    pub(crate) url_query_encoder: Option<crate::url::UrlQueryEncoder>,
    /// pyro: the document lays out classic scrollbars (`stylo_taffy::scrollbars`): the process's
    /// mode when it was made, or [`crate::BaseDocument::set_classic_scrollbars`]'s.
    pub(crate) classic_scrollbars: bool,
    /// pyro: whether `forced-colors: active` is enabled on this document.
    pub(crate) forced_colors: bool,
    /// pyro: shared font context from `BaseDocument` for SVG text layout.
    pub(crate) font_ctx: Option<std::sync::Arc<Mutex<parley::FontContext>>>,
}

impl NodeTree {
    pub(crate) fn new(raster_budget: pyro_raster::PageRasters) -> Self {
        Self {
            raster_budget,
            map: SlotMap::with_key(),
            container_query_sizes: Mutex::new(HashMap::new()),
            anchor_query_choices: Default::default(),
            scroll_state_queries: Default::default(),
            anchor_query_samples: Default::default(),
            geometry_generation: AtomicU64::new(1),
            hit_generation: AtomicU64::new(1),
            anchor_clip_steps: AtomicU64::new(0),
            anchor_hiding: std::sync::atomic::AtomicBool::new(false),
            anchor_visibility: Default::default(),
            anchor_offsets: Default::default(),
            viewport_scroll: crate::Point::ZERO,
            timeline_scroll: None,
            xml_document: false,
            quirks_mode: false,
            line_height_quirk: false,
            content_language: None,
            frame_margin_width: None,
            frame_margin_height: None,
            shadow_roots: HashMap::new(),
            has_shadow_hosts: false,
            base_url: String::new(),
            inline_url_data: None,
            url_query_encoder: None,
            classic_scrollbars: stylo_taffy::scrollbars::scrollbar_mode() == stylo_taffy::scrollbars::ScrollbarMode::Classic,
            forced_colors: false,
            font_ctx: None,
        }
    }

    pub(crate) fn resolve_url_against(&self, base: &str, raw: &str) -> Option<url::Url> {
        let base_url = url::Url::parse(base).ok()?;
        crate::url::resolve_with_encoder(&base_url, raw, self.url_query_encoder.as_ref())
    }

    pub fn viewport_scroll(&self) -> crate::Point<f64> {
        self.viewport_scroll
    }

    /// Memoised paint geometry may depend on the viewport scroll, so this
    /// bumps the geometry generation like any other scroll write.
    pub(crate) fn set_viewport_scroll(&mut self, scroll: crate::Point<f64>) {
        self.viewport_scroll = scroll;
        self.bump_geometry_generation();
    }

    /// See the `geometry_generation` field.
    pub fn geometry_generation(&self) -> u64 {
        self.geometry_generation.load(Ordering::Relaxed)
    }

    pub(crate) fn bump_geometry_generation(&self) {
        self.geometry_generation.fetch_add(1, Ordering::Relaxed);
        self.hit_generation.fetch_add(1, Ordering::Relaxed);
    }

    /// See the `hit_generation` field.
    pub fn hit_generation(&self) -> u64 {
        self.hit_generation.load(Ordering::Relaxed)
    }

    pub(crate) fn bump_hit_generation(&self) {
        self.hit_generation.fetch_add(1, Ordering::Relaxed);
    }

    /// pyro: forgets the anchor visibility and scroll offsets memoised for this generation (a
    /// layout pass changed what they were computed from).
    pub(crate) fn clear_anchor_caches(&self) {
        self.anchor_visibility.lock().unwrap().1.clear();
        self.anchor_offsets.lock().unwrap().1.clear();
    }

    /// The number of live nodes in the map.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn slot_bytes(&self) -> usize {
        (self.map.capacity() + 1).saturating_mul(std::mem::size_of::<(Node, u32)>())
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Whether `id` resolves to a live node.
    pub fn contains_key(&self, id: NodeId) -> bool {
        self.map.contains_key(to_key(id))
    }

    /// Get a reference to the node with the given id, if it is still live.
    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.map.get(to_key(id))
    }

    /// Get a mutable reference to the node with the given id, if it is still live.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.map.get_mut(to_key(id))
    }

    /// Insert a node constructed with knowledge of its own id.
    pub(crate) fn insert_with_key(&mut self, f: impl FnOnce(NodeId) -> Node) -> NodeId {
        to_id(self.map.insert_with_key(|key| f(to_id(key))))
    }

    /// Remove the node with the given id, returning it if it was still live.
    pub(crate) fn remove(&mut self, id: NodeId) -> Option<Node> {
        self.container_query_sizes.get_mut().unwrap().remove(&id);
        self.anchor_query_choices.get_mut().unwrap().remove(&id);
        self.scroll_state_queries.get_mut().unwrap().remove(&id);
        self.map.remove(to_key(id))
    }

    /// Iterate over all live `(NodeId, &Node)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Node)> {
        self.map.iter().map(|(key, node)| (to_id(key), node))
    }

    /// Iterate over all live `(NodeId, &mut Node)` pairs.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (NodeId, &mut Node)> {
        self.map.iter_mut().map(|(key, node)| (to_id(key), node))
    }
}

impl Index<NodeId> for NodeTree {
    type Output = Node;

    #[track_caller]
    #[inline]
    fn index(&self, id: NodeId) -> &Node {
        &self.map[to_key(id)]
    }
}

impl IndexMut<NodeId> for NodeTree {
    #[track_caller]
    #[inline]
    fn index_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.map[to_key(id)]
    }
}
