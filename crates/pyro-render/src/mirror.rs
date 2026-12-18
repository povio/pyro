//! A Blitz document kept per page between renders ([`crate::Live`]).
//!
//! Each render brings the page's [`Tree`] (pyro-dom's `Dom::render_tree`:
//! nodes in document order with stable keys). The first one builds the
//! document through blitz-dom's `DocumentMutator`, as its HTML parser does;
//! later ones are diffed against the previous tree by key and only the
//! differences are applied (attributes, text, inserted, removed and moved
//! nodes), so Stylo restyles and Taffy re-lays out what changed and keeps the
//! rest. A tree that shares too little with the previous one, a different
//! document (navigation) or a different base URL builds a new document.

use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

use blitz_dom::node::Attribute;
use blitz_dom::{BaseDocument, DocumentConfig, DocumentMutator, NodeId, QualName};

pub use pyro_dom::snapshot::{DeltaOp, RenderNode as TreeNode, RenderNodeKind as TreeKind, TOP};

/// A document as pyro-dom serializes it for rendering: nodes in document order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: Vec<TreeNode>,
}

impl From<pyro_dom::snapshot::RenderTree> for Tree {
    #[inline]
    fn from(t: pyro_dom::snapshot::RenderTree) -> Self {
        Self { nodes: t.nodes }
    }
}

/// Why a render built its document from scratch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rebuild {
    /// The page's first render (or the first after the mirror was dropped).
    First,
    /// Another document: navigation, or a new base URL.
    Document,
    /// More than half of the nodes were added or removed.
    Changes,
    /// The tree repeats a key.
    Malformed,
}

/// How a render used the page's mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorStats {
    /// `Some`: built from scratch.
    pub rebuilt: Option<Rebuild>,
    /// Mutations applied (0 when the tree was unchanged).
    pub mutations: u32,
    /// Persistent documents the renderer holds after this render.
    pub pages: u32,
}

/// Reusable scratch buffers kept on [`Mirror`] across `apply` diffs so
/// incremental diffs do not allocate fresh hash maps and sets every frame.
#[derive(Default)]
struct DiffScratch {
    index: FxHashMap<u64, usize>,
    removed: FxHashSet<u64>,
    replace: FxHashSet<u64>,
    created: FxHashSet<u64>,
    content_dirty: Vec<bool>,
    visit_keys: Vec<u64>,
    visit_parents: Vec<u32>,
    visit_is_textarea: Vec<bool>,
    visit_first_child: Vec<u32>,
    visit_last_child: Vec<u32>,
    visit_next_sibling: Vec<u32>,
    visit_kids_buf: Vec<u64>,
    visit_kinds: Vec<Option<TreeKind>>,
    visit_top: Vec<u64>,
    visit_links: Vec<(u64, String, String)>,
}

const NO_CHILD: u32 = u32::MAX;

/// Cache key for the last `Painted` scene hash computed on a `Mirror`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedSceneHashKey {
    pub area_tag: u8,
    pub width: u32,
    pub height: u32,
    pub dpr_bits: u64,
    pub scroll_x_bits: u64,
    pub scroll_y_bits: u64,
    pub background: Option<[u8; 4]>,
    pub clip: Option<u64>,
    pub geometry_generation: u64,
    pub page_dark: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct CachedSceneHash {
    pub key: CachedSceneHashKey,
    pub width: u32,
    pub height: u32,
    pub hash: u64,
}

/// The damage of the fast changes ([`crate::Renderer::sync_dom_fast`]) applied since the
/// mirror's last live viewport paint, judged at each sync (its layout and styles, which a
/// paint after a task-end sync can no longer compare with before the change).
#[derive(Clone, Copy)]
pub(crate) enum PendingTile {
    /// Something other than a verified fast change touched the document: no tile.
    Poisoned,
    /// Only verified fast changes did: the union of their ink on screen before and after.
    Clean(Option<kurbo::Rect>),
}

#[derive(Clone, Copy)]
pub(crate) struct ListMarkerHitBox {
    pub(crate) x0: f64,
    pub(crate) y0: f64,
    pub(crate) x1: f64,
    pub(crate) y1: f64,
    pub(crate) prefix_max_y1: f64,
    pub(crate) key: u64,
    pub(crate) order: u32,
}

pub(crate) struct Mirror {
    pub(crate) doc: BaseDocument,
    pub(crate) bridge: crate::net::Bridge,
    pub(crate) scope: String,
    pub(crate) base_url: String,
    pub(crate) document_url: Option<String>,
    /// The document facts it was built with ([`crate::Snapshot::xml_document`],
    /// [`crate::Snapshot::content_language`], quirks, line-height quirk, ISO-8859-8).
    pub(crate) facts: (bool, Option<String>, bool, bool, bool),
    pub(crate) charset: Option<String>,
    pub(crate) viewport: crate::ViewportKey,
    pub(crate) sheets: HashMap<String, String>,
    tree: Option<Arc<Tree>>,
    /// The key of each mirrored Blitz node, by the node id's slot (with the
    /// whole id, which a reused slot does not match), maintained wherever a
    /// node is added or removed.
    keys: Vec<(NodeId, u64)>,
    /// Dense O(1) forward map for regular DOM keys (`(key >> 59) == 0`),
    /// indexed by `key as u32 as usize`, storing `(key_gen, blitz_node_id)`.
    dom_slots: Vec<(u32, NodeId)>,
    /// Sparse fallback forward map ONLY for synthetic non-DOM keys (`(key >> 59) != 0`)
    /// or keys whose slot index exceeds `MAX_DENSE_DOM_SLOT` (usually 0 entries).
    extra_nodes: FxHashMap<u64, NodeId>,
    /// Per-page geometry caches (boxes, transforms, inline fragments), stored
    /// directly on the mirror so queries do one page lookup instead of two.
    pub(crate) geometry: crate::geometry::Geometry,
    /// Screen viewport saved by `paint_paper` while the mirror stays in print
    /// layout; restored lazily on the next screen-mode sync or paint.
    pub(crate) pending_screen_viewport: Option<blitz_traits::shell::Viewport>,
    /// `((initial, holds), shrink)` cached while the mirror stays in print
    /// layout (`pending_screen_viewport.is_some()`).
    pub(crate) print_layout_size: Option<(((f32, f32), (f32, f32)), f64)>,
    /// Metadata of the last `Area::Viewport` live capture cached on `RenderWorker`,
    /// enabling zero-copy dirty-rect partial rasterization without a second `BaseDocument`.
    pub(crate) live_fb_meta: Option<crate::LiveFbMeta>,
    /// Whether the most recent `sync_dom_fast(..., style_only=true)` restyled only within
    /// the mutated elements/subtrees without adding background images.
    pub(crate) last_fast_style_only_safe: bool,
    /// What the fast changes synced since the last live viewport paint repaint.
    pub(crate) pending_tile: PendingTile,
    /// Whether `doc` (or a sub-document) may currently have VTT cue overlays attached.
    pub(crate) has_vtt_overlays: bool,
    /// Cached `Painted` scene hash for `Area::Viewport` / `Area::FullPage` / `Area::Element`
    /// when `geometry_generation()` and paint options match.
    pub(crate) cached_scene_hash: Option<CachedSceneHash>,
    top: Vec<u64>,
    /// Nodes given a scroll offset by [`Mirror::set_element_scroll`].
    scrolled: Vec<NodeId>,
    /// The nodes given a sticky offset ([`Mirror::set_sticky_offsets`]).
    stuck: Vec<NodeId>,
    /// Canvas and video elements given a bitmap by [`Mirror::set_canvases`],
    /// with it and, for a video, the poster image it replaced.
    canvases: Vec<CanvasEntry>,
    /// External SVG `<image>`/`<feImage>` hrefs whose async fetch was still in flight.
    pub(crate) pending_svg_images: Vec<String>,
    /// External SVG `<use>` sprite hrefs whose async fetch was still in flight.
    pub(crate) pending_sprites: Vec<String>,
    /// Styles and selector caches of `display: none` subtrees resolved on
    /// demand (`getComputedStyle`), kept until the embedder's next sync
    /// ([`crate::Renderer::clear_undisplayed`]).
    pub(crate) undisplayed: std::cell::RefCell<blitz_dom::UndisplayedCaches>,
    /// Saved old-state view-transition group styles and classes by scope origin, preserved across
    /// per-frame temporary transition-tree clears until the transition ends.
    pub(crate) transition_old_styles: FxHashMap<NodeId, Vec<(String, String)>>,
    pub(crate) transition_old_classes: FxHashMap<NodeId, Vec<(String, Vec<style::Atom>)>>,
    /// Scratch buffers reused across [`Mirror::apply`] calls.
    scratch: DiffScratch,
    /// `true` once the mirror's `BaseDocument` has been given the full system
    /// `FontContext` (deferred when built for `style_only` queries).
    pub(crate) has_system_fonts: bool,
    /// Showing popovers whose implicit anchor is the `::interest-button` pseudo-element
    /// of `base_source` (which may not exist until `doc.resolve()` constructs it).
    pub(crate) interest_popover_anchors: Vec<(NodeId, NodeId)>,
    /// Cached tree-order lists of `(generation, nodes_len, interest_button_owners, outside_list_markers)`
    /// so `elementFromPoint` skips full-DOM DFS when unused.
    pub(crate) hit_special_nodes: std::cell::RefCell<Option<(u64, usize, Vec<NodeId>, Vec<ListMarkerHitBox>)>>,
    /// Detached Blitz subtrees kept parked across `apply_delta` calls so temporary remove/re-append
    /// preserves Stylo computed values, Taffy caches, and Parley inline layouts.
    parked: std::collections::VecDeque<(NodeId, usize)>,
    parked_count: usize,
    /// Whether `scroll_directions` / `snapped` / `stuck` / `scroll_targets` need to be
    /// re-pushed into `doc` on the next `apply_animations` (true on new mirror or structural add).
    pub(crate) scroll_meta_dirty: bool,
    has_popover_anchors: bool,
    has_canvas_drawn_transforms: bool,
}

const PARK_CAP: usize = 8192;

fn parkable_subtree(doc: &BaseDocument, root: NodeId) -> (usize, bool) {
    let mut stack = vec![root];
    let mut count = 0usize;
    let mut parkable = true;
    while let Some(id) = stack.pop() {
        count += 1;
        if count > PARK_CAP {
            parkable = false;
            break;
        }
        let Some(node) = doc.get_node(id) else {
            parkable = false;
            break;
        };
        if let Some(el) = node.element_data() {
            if matches!(
                el.name.local.as_ref(),
                "iframe" | "frame" | "style" | "link" | "object" | "embed" | "canvas" | "video" | "audio" | "svg"
            ) {
                parkable = false;
                break;
            }
        }
        stack.extend(node.children.iter().copied());
    }
    (count, parkable)
}

impl Mirror {
    /// Returns cached `(interest_button_owners, outside_list_marker_hit_boxes)` for
    /// the current layout geometry generation, refreshing in one DFS when stale.
    /// `outside_list_marker_hit_boxes` is sorted by `y0` with `prefix_max_y1` for O(log N) queries.
    pub(crate) fn hit_special_nodes(&self) -> std::cell::Ref<'_, (u64, usize, Vec<NodeId>, Vec<ListMarkerHitBox>)> {
        use blitz_dom::node::{ListItemLayoutPosition, Marker};
        use style::computed_values::{pointer_events::T as PointerEvents, visibility::T as Visibility};
        let gen = self.doc.root_node().tree().geometry_generation();
        let len = self.doc.root_node().tree().len();
        let needs_rebuild = self
            .hit_special_nodes
            .borrow()
            .as_ref()
            .is_none_or(|(g, l, _, _)| *g != gen || *l != len);
        if needs_rebuild {
            let mut interest_buttons = Vec::new();
            let mut outside_list_markers: Vec<ListMarkerHitBox> = Vec::new();
            let mut stack: Vec<NodeId> = self.doc.try_root_element().map(|r| r.id).into_iter().collect();
            let mut order: u32 = 0;
            while let Some(id) = stack.pop() {
                let Some(node) = self.doc.get_node(id) else { continue };
                if node.interest_button().is_some() {
                    interest_buttons.push(id);
                }
                if let Some(el) = node.element_data() {
                    if let Some(item) = el.list_item_data() {
                        if let ListItemLayoutPosition::Outside(ref layout) = item.position {
                            if let Some(style) = node.primary_styles() {
                                if style.get_inherited_ui().pointer_events != PointerEvents::None
                                    && style.get_inherited_box().visibility == Visibility::Visible
                                {
                                    if let Some(b) = self.geometry.element_box(&self.doc, id) {
                                        let scale = layout.scale().max(1e-6);
                                        let mh = f64::from((layout.height() / scale).max(b.height as f32));
                                        let mw = match item.marker {
                                            Marker::Image { width, .. } => f64::from(width + item.image_gap),
                                            Marker::Char(_) => (f64::from(layout.full_width() / scale) + 8.0).max(20.0),
                                            Marker::String(_) => f64::from(layout.full_width() / scale),
                                        };
                                        if mw > 0.0 && mh > 0.0 {
                                            let rtl = !style.writing_mode.is_bidi_ltr();
                                            let (x0, x1) = if rtl {
                                                (b.x + b.width, b.x + b.width + mw)
                                            } else {
                                                (b.x - mw, b.x)
                                            };
                                            let mut cur = Some(id);
                                            let mut key = None;
                                            while let Some(cid) = cur {
                                                if let Some(k) = self.key_of(cid) {
                                                    key = Some(k);
                                                    break;
                                                }
                                                cur = self.doc.get_node(cid).and_then(|n| n.parent);
                                            }
                                            if let Some(key) = key {
                                                outside_list_markers.push(ListMarkerHitBox {
                                                    x0,
                                                    y0: b.y,
                                                    x1,
                                                    y1: b.y + mh,
                                                    prefix_max_y1: 0.0,
                                                    key,
                                                    order,
                                                });
                                                order += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(after) = node.after() {
                    stack.push(after);
                }
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
                if let Some(before) = node.before() {
                    stack.push(before);
                }
            }
            outside_list_markers.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0).then_with(|| a.order.cmp(&b.order)));
            let mut max_y1 = f64::NEG_INFINITY;
            for b in &mut outside_list_markers {
                max_y1 = max_y1.max(b.y1);
                b.prefix_max_y1 = max_y1;
            }
            *self.hit_special_nodes.borrow_mut() = Some((gen, len, interest_buttons, outside_list_markers));
        }
        std::cell::Ref::map(self.hit_special_nodes.borrow(), |opt| opt.as_ref().expect("populated"))
    }
}

/// A bitmap given to an element, and the poster image it replaced (videos).
type CanvasEntry = (NodeId, Arc<Vec<u8>>, Option<Box<blitz_dom::node::ImageData>>);

thread_local! {
    /// External `<use href>` values seen by the mirrors since the last
    /// [`take_sprite_hrefs`].
    static SPRITE_HREFS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// External SVG `<image>`/`<feImage>` hrefs seen by the mirrors since the last
    /// [`take_svg_image_hrefs`].
    static SVG_IMAGE_HREFS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Notes `kind`'s href when it is a `<use>` referring to another document, or an SVG `<image>` or
/// `<feImage>` showing a resource that is no `data:` URL ([`take_svg_image_hrefs`]).
fn note_sprite(kind: &TreeKind) {
    let TreeKind::Element { name, attrs } = kind else { return };
    note_sprite_parts(name, attrs.iter().map(|(a, v)| (a, v.as_str())));
}

fn note_sprite_parts<'a>(name: &QualName, attrs: impl Iterator<Item = (&'a QualName, &'a str)>) {
    if name.ns == blitz_dom::ns!(svg) && matches!(&*name.local, "image" | "feImage") {
        for (attr, value) in attrs {
            if attr.local == blitz_dom::local_name!("href") && crate::svg_use::is_external_image(value) {
                SVG_IMAGE_HREFS.with(|h| h.borrow_mut().push(value.to_owned()));
            }
        }
        return;
    }
    if name.local != blitz_dom::local_name!("use") {
        return;
    }
    for (attr, value) in attrs {
        if attr.local == blitz_dom::local_name!("href") && !value.starts_with('#') && !value.is_empty() {
            SPRITE_HREFS.with(|h| h.borrow_mut().push(value.to_owned()));
        }
    }
}

/// The external SVG `<image href>`/`<feImage href>` values created or changed since the last call.
pub(crate) fn take_svg_image_hrefs() -> Vec<String> {
    SVG_IMAGE_HREFS.with(|h| std::mem::take(&mut *h.borrow_mut()))
}

/// The external `<use href>` values created or changed since the last call.
pub(crate) fn take_sprite_hrefs() -> Vec<String> {
    SPRITE_HREFS.with(|h| std::mem::take(&mut *h.borrow_mut()))
}

fn create_with_key(m: &mut DocumentMutator<'_>, key: u64, kind: &TreeKind) -> NodeId {
    note_sprite(kind);
    let id = match kind {
        TreeKind::Text(t) => m.create_text_node(t),
        TreeKind::Element { name, attrs } => m.create_element(
            name.clone(),
            attrs.iter().map(|(name, value)| Attribute { name: name.clone(), value: value.clone() }).collect(),
        ),
    };
    if (key >> 62) == 1 {
        m.doc.mark_adopted_stylesheet(id, true);
    }
    id
}

#[inline]
fn same_kind(doc: &BaseDocument, id: NodeId, kind: &TreeKind) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    match kind {
        TreeKind::Text(_) => node.text_data().is_some(),
        TreeKind::Element { name, .. } => node.element_data().is_some_and(|el| el.name == *name),
    }
}

#[inline]
fn is_reserved_attr(nonce: &str, name: &QualName) -> bool {
    if name.ns == blitz_dom::ns!() {
        if nonce == blitz_dom::REJECT_ALL_NONCE {
            return false;
        }
        let local = &*name.local;
        if !local.starts_with("data-pyro-") {
            return false;
        }
        if nonce.is_empty() {
            return blitz_dom::ENGINE_FIELDS.contains(&local);
        }
        let rest = &local["data-pyro-".len()..];
        return rest.strip_prefix(nonce).is_some_and(|after| after.starts_with('-') && after.len() > 1);
    }
    if nonce.is_empty() {
        &*name.ns == blitz_dom::PYRO_STATE_NS
    } else {
        name.ns
            .strip_prefix(blitz_dom::PYRO_STATE_NS)
            .and_then(|rest| rest.strip_prefix(':'))
            == Some(nonce)
    }
}

fn children_match_tree_linked(
    doc: &BaseDocument,
    keys: &[(NodeId, u64)],
    id: NodeId,
    first_child: u32,
    next_sibling: &[u32],
    nodes: &[TreeNode],
) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    let mut c = first_child;
    for &cid in &node.children {
        let Some(k) = key_of_in(keys, cid) else { continue };
        if c == NO_CHILD || nodes[c as usize].key != k {
            return false;
        }
        c = next_sibling[c as usize];
    }
    c == NO_CHILD
}

#[inline]
fn lookup_node(dom_slots: &[(u32, NodeId)], extra_nodes: &FxHashMap<u64, NodeId>, key: u64) -> Option<NodeId> {
    if (key >> 59) == 0 {
        let idx = key as u32 as usize;
        if let Some(&(gen, id)) = dom_slots.get(idx) {
            if id != NodeId::default() && gen == (key >> 32) as u32 {
                return Some(id);
            }
            return None;
        }
        if !extra_nodes.is_empty() {
            return extra_nodes.get(&key).copied();
        }
        return None;
    }
    extra_nodes.get(&key).copied()
}

#[inline]
fn key_of_in(keys: &[(NodeId, u64)], id: NodeId) -> Option<u64> {
    let slot = id.as_u64() as u32 as usize;
    keys.get(slot).filter(|(at, _)| *at == id && id != NodeId::default()).map(|&(_, key)| key)
}

fn children_match(doc: &BaseDocument, keys: &[(NodeId, u64)], id: NodeId, want: &[u64]) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    // Preserve unkeyed synthetic children created by blitz-dom (e.g. button `<input>` label text).
    node.children.iter().filter_map(|&cid| key_of_in(keys, cid)).eq(want.iter().copied())
}

fn children_match_linked(
    doc: &BaseDocument,
    keys: &[(NodeId, u64)],
    id: NodeId,
    first_child: u32,
    next_sibling: &[u32],
    visit_keys: &[u64],
) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    let mut c = first_child;
    for &cid in &node.children {
        let Some(k) = key_of_in(keys, cid) else { continue };
        if c == NO_CHILD || visit_keys[c as usize] != k {
            return false;
        }
        c = next_sibling[c as usize];
    }
    c == NO_CHILD
}

impl Mirror {
    /// Builds the document of `tree`.
    pub(crate) fn build(
        tree: Arc<Tree>,
        config: DocumentConfig,
        bridge: crate::net::Bridge,
        scope: String,
        sheets: HashMap<String, String>,
        viewport: crate::ViewportKey,
        charset: Option<String>,
    ) -> Result<Mirror, Rebuild> {
        let base_url = config.base_url.clone().unwrap_or_default();
        let document_url = config.document_url.clone();
        let facts = (
            config.xml_document,
            config.content_language.clone(),
            config.quirks_mode,
            config.line_height_quirk,
            config.ua_stylesheets.contains(&*crate::ISO_8859_8_BIDI),
        );
        let mut doc = BaseDocument::new(config);
        doc.set_url_query_encoder(charset.as_deref().and_then(pyro_dom::Dom::url_query_encoder));
        // Diagnostics: incremental restyle, full relayout every render (tells
        // a blitz-dom relayout difference from a mirroring one).
        if std::env::var_os("PYRO_MIRROR_FULL_LAYOUT").is_some() {
            doc.set_incremental_layout(false);
        }
        let root = doc.root_node().id;
        let top: Vec<u64> = tree.nodes.iter().filter(|n| n.parent == TOP).map(|n| n.key).collect();
        let mut keys = Vec::new();
        let mut dom_slots = Vec::new();
        let mut extra_nodes: FxHashMap<u64, NodeId> = FxHashMap::default();
        {
            let mut m = doc.mutate();
            let n_nodes = tree.nodes.len();
            let mut ids = Vec::with_capacity(n_nodes);
            let mut top_ids: Vec<NodeId> = Vec::new();
            let mut first_child = vec![NO_CHILD; n_nodes];
            let mut last_child = vec![NO_CHILD; n_nodes];
            let mut next_sibling = vec![NO_CHILD; n_nodes];
            for (idx, n) in tree.nodes.iter().enumerate() {
                if lookup_node(&dom_slots, &extra_nodes, n.key).is_some() {
                    return Err(Rebuild::Malformed);
                }
                let id = create_with_key(&mut m, n.key, &n.kind);
                ids.push(id);
                match n.parent {
                    TOP => top_ids.push(id),
                    p => {
                        let p = p as usize;
                        let idx_u = idx as u32;
                        let prev = last_child[p];
                        if prev == NO_CHILD {
                            first_child[p] = idx_u;
                        } else {
                            next_sibling[prev as usize] = idx_u;
                        }
                        last_child[p] = idx_u;
                    }
                }
                set_key(&mut keys, &mut dom_slots, &mut extra_nodes, id, Some(n.key));
            }
            if !top_ids.is_empty() {
                m.append_children(root, &top_ids);
            }
            let mut buf: Vec<NodeId> = Vec::new();
            for i in 0..n_nodes {
                let mut c = first_child[i];
                if c != NO_CHILD {
                    buf.clear();
                    while c != NO_CHILD {
                        buf.push(ids[c as usize]);
                        c = next_sibling[c as usize];
                    }
                    m.append_children(ids[i], &buf);
                }
            }
        }
        let mirror = Mirror {
            doc,
            bridge,
            scope,
            base_url,
            document_url,
            facts,
            charset,
            viewport,
            sheets,
            tree: Some(tree),
            keys,
            dom_slots,
            extra_nodes,
            geometry: Default::default(),
            pending_screen_viewport: None,
            print_layout_size: None,
            live_fb_meta: None,
            last_fast_style_only_safe: false,
            pending_tile: PendingTile::Poisoned,
            has_vtt_overlays: false,
            cached_scene_hash: None,
            top,
            scrolled: Vec::new(),
            stuck: Vec::new(),
            canvases: Vec::new(),
            pending_svg_images: Vec::new(),
            pending_sprites: Vec::new(),
            undisplayed: Default::default(),
            transition_old_styles: Default::default(),
            transition_old_classes: Default::default(),
            scratch: DiffScratch::default(),
            has_system_fonts: true,
            interest_popover_anchors: Vec::new(),
            hit_special_nodes: std::cell::RefCell::new(None),
            parked: std::collections::VecDeque::new(),
            parked_count: 0,
            scroll_meta_dirty: true,
            has_popover_anchors: false,
            has_canvas_drawn_transforms: false,
        };
        mirror.debug_check_keys();
        Ok(mirror)
    }

    pub(crate) fn apply_canvas_placeholders(&mut self, placeholders: &[(u64, (u32, u32))]) {
        if placeholders.is_empty() {
            return;
        }
        let mut m = self.doc.mutate();
        for &(key, size) in placeholders {
            if let Some(id) = lookup_node(&self.dom_slots, &self.extra_nodes, key) {
                m.set_canvas_placeholder_size(id, Some(size));
            }
        }
    }

    /// Builds the document directly from a zero-copy `Dom::visit_render_tree` stream
    /// without allocating an intermediate `RenderTree` (`Vec<RenderNode>`) or `Vec<(QualName, String)>`.
    pub(crate) fn build_from_visit(
        visit_fn: &mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>,
        config: DocumentConfig,
        bridge: crate::net::Bridge,
        scope: String,
        mut sheets: HashMap<String, String>,
        viewport: crate::ViewportKey,
        charset: Option<String>,
    ) -> Result<Mirror, Rebuild> {
        use pyro_dom::snapshot::VisitNode;
        let base_url = config.base_url.clone().unwrap_or_default();
        let document_url = config.document_url.clone();
        let facts = (
            config.xml_document,
            config.content_language.clone(),
            config.quirks_mode,
            config.line_height_quirk,
            config.ua_stylesheets.contains(&*crate::ISO_8859_8_BIDI),
        );
        let mut doc = BaseDocument::new(config);
        doc.set_url_query_encoder(charset.as_deref().and_then(pyro_dom::Dom::url_query_encoder));
        if std::env::var_os("PYRO_MIRROR_FULL_LAYOUT").is_some() {
            doc.set_incremental_layout(false);
        }
        let root = doc.root_node().id;
        let mut keys = Vec::new();
        let mut dom_slots = Vec::new();
        let mut extra_nodes: FxHashMap<u64, NodeId> = FxHashMap::default();
        let mut top = Vec::new();
        let mut malformed = false;
        {
            let mut m = doc.mutate();
            let mut ids: Vec<NodeId> = Vec::new();
            let mut top_ids: Vec<NodeId> = Vec::new();
            let mut first_child: Vec<u32> = Vec::new();
            let mut last_child: Vec<u32> = Vec::new();
            let mut next_sibling: Vec<u32> = Vec::new();
            let visited_sheets = visit_fn(&mut |vn| {
                if malformed {
                    return;
                }
                let (key, parent, id) = match vn {
                    VisitNode::Text { key, parent, text } => {
                        if lookup_node(&dom_slots, &extra_nodes, key).is_some() {
                            malformed = true;
                            return;
                        }
                        let id = m.create_text_node(text);
                        (key, parent, id)
                    }
                    VisitNode::Element { key, parent, name, attrs } => {
                        if lookup_node(&dom_slots, &extra_nodes, key).is_some() {
                            malformed = true;
                            return;
                        }
                        note_sprite_parts(name, attrs.iter().map(|a| (&*a.name, &*a.value)));
                        let blitz_attrs = attrs
                            .iter()
                            .map(|a| Attribute {
                                name: a.name.clone().into_owned(),
                                value: if a.valueless { String::new() } else { a.value.to_string() },
                            })
                            .collect();
                        let id = m.create_element(name.clone(), blitz_attrs);
                        if (key >> 62) == 1 {
                            m.doc.mark_adopted_stylesheet(id, true);
                        }
                        (key, parent, id)
                    }
                };
                let idx = ids.len() as u32;
                ids.push(id);
                first_child.push(NO_CHILD);
                last_child.push(NO_CHILD);
                next_sibling.push(NO_CHILD);
                match parent {
                    TOP => {
                        top.push(key);
                        top_ids.push(id);
                    }
                    p => {
                        let p = p as usize;
                        let prev = last_child[p];
                        if prev == NO_CHILD {
                            first_child[p] = idx;
                        } else {
                            next_sibling[prev as usize] = idx;
                        }
                        last_child[p] = idx;
                    }
                }
                set_key(&mut keys, &mut dom_slots, &mut extra_nodes, id, Some(key));
            });
            if malformed {
                return Err(Rebuild::Malformed);
            }
            if !visited_sheets.is_empty() {
                bridge.set_sheets(visited_sheets.clone());
                sheets = visited_sheets;
            }
            if !top_ids.is_empty() {
                m.append_children(root, &top_ids);
            }
            let mut buf: Vec<NodeId> = Vec::new();
            for i in 0..ids.len() {
                let mut c = first_child[i];
                if c != NO_CHILD {
                    buf.clear();
                    while c != NO_CHILD {
                        buf.push(ids[c as usize]);
                        c = next_sibling[c as usize];
                    }
                    m.append_children(ids[i], &buf);
                }
            }
        }
        let mirror = Mirror {
            doc,
            bridge,
            scope,
            base_url,
            document_url,
            facts,
            viewport,
            charset,
            sheets,
            tree: None,
            keys,
            dom_slots,
            extra_nodes,
            geometry: Default::default(),
            pending_screen_viewport: None,
            print_layout_size: None,
            live_fb_meta: None,
            last_fast_style_only_safe: false,
            pending_tile: PendingTile::Poisoned,
            has_vtt_overlays: false,
            cached_scene_hash: None,
            top,
            scrolled: Vec::new(),
            stuck: Vec::new(),
            canvases: Vec::new(),
            pending_svg_images: Vec::new(),
            pending_sprites: Vec::new(),
            undisplayed: Default::default(),
            transition_old_styles: Default::default(),
            transition_old_classes: Default::default(),
            scratch: DiffScratch::default(),
            has_system_fonts: true,
            interest_popover_anchors: Vec::new(),
            hit_special_nodes: std::cell::RefCell::new(None),
            parked: std::collections::VecDeque::new(),
            parked_count: 0,
            scroll_meta_dirty: true,
            has_popover_anchors: false,
            has_canvas_drawn_transforms: false,
        };
        mirror.debug_check_keys();
        Ok(mirror)
    }

    /// The nodes [`Mirror::set_element_scroll`] scrolled last.
    pub(crate) fn scrolled_nodes(&self) -> &[NodeId] {
        &self.scrolled
    }

    /// The Blitz node of `key`.
    /// Scrolls the elements keyed in `offsets` (CSS px) and puts the ones
    /// scrolled last time and absent now back at the origin.
    pub(crate) fn set_element_scroll(&mut self, offsets: &[(u64, (f64, f64))]) {
        if offsets.is_empty() && self.scrolled.is_empty() {
            return;
        }
        let now: Vec<(NodeId, (f64, f64))> =
            offsets.iter().filter_map(|&(key, o)| Some((self.node(key)?, o))).collect();
        // Each scroll offset that changes is told to Blitz: a scrolled box with a `perspective`
        // has the transforms under it resolved again.
        let set = |node: &mut blitz_dom::Node, offset: blitz_dom::Point<f64>| {
            if *node.scroll_offset() != offset {
                *node.scroll_offset_mut() = offset;
                node.scroll_offset_changed();
            }
        };
        for id in std::mem::take(&mut self.scrolled) {
            if !now.iter().any(|(n, _)| *n == id) {
                if let Some(node) = self.doc.get_node_mut(id) {
                    set(node, blitz_dom::Point { x: 0.0, y: 0.0 });
                }
            }
        }
        for (id, (x, y)) in now {
            if let Some(node) = self.doc.get_node_mut(id) {
                set(node, blitz_dom::Point { x, y });
                self.scrolled.push(id);
            }
        }
        // pyro: the active scroll markers follow the scroll positions (a group that scrolls keeps
        // its active marker in view), without waiting for a layout.
        self.doc.update_scroll_marker_states();
    }

    /// Gives the document the current scroll targets in `targets` (by key; `u64::MAX`: the
    /// viewport's, which is the root element's), for scroll marker selection.
    pub(crate) fn set_popover_anchors(&mut self, pairs: &[(u64, u64)]) {
        if pairs.is_empty() && !self.has_popover_anchors && self.interest_popover_anchors.is_empty() {
            return;
        }
        self.interest_popover_anchors.clear();
        let anchors: HashMap<NodeId, NodeId> = pairs
            .iter()
            .filter_map(|&(popover, source)| {
                let popover_id = self.node(popover)?;
                let base_source = self.node(source & !(3 << 62))?;
                let source_id = if source >> 62 == 3 {
                    self.interest_popover_anchors.push((popover_id, base_source));
                    self.doc.get_node(base_source)?.interest_button().unwrap_or(base_source)
                } else {
                    base_source
                };
                Some((popover_id, source_id))
            })
            .collect();
        self.has_popover_anchors = !anchors.is_empty();
        self.doc.set_popover_anchors(anchors);
    }

    pub(crate) fn set_canvas_drawn_transforms(&mut self, items: &[(u64, u64, [f64; 6])]) {
        if items.is_empty() && !self.has_canvas_drawn_transforms {
            return;
        }
        let transforms: HashMap<NodeId, (NodeId, [f64; 6])> = items
            .iter()
            .filter_map(|&(el, canvas, mat)| Some((self.node(el)?, (self.node(canvas)?, mat))))
            .collect();
        self.has_canvas_drawn_transforms = !transforms.is_empty();
        self.doc.set_canvas_drawn_transforms(transforms);
    }

    /// Gives the document the directions of the scroll containers' last scrolls (by key;
    /// `u64::MAX`: the viewport's, which is the root element's), for `scroll-state(scrolled)`.
    /// Whether they changed.
    pub(crate) fn set_scroll_directions(&mut self, directions: &[(u64, (i8, i8))]) -> bool {
        let root = self.doc.try_root_element().map(|root| root.id);
        let directions = directions
            .iter()
            .filter_map(|&(key, dirs)| {
                let id = if key == u64::MAX { root? } else { self.node(key)? };
                Some((id, dirs))
            })
            .collect();
        self.doc.set_scroll_directions(directions)
    }

    /// Gives the document the elements that are a scroll container's snap target, with the axes
    /// (x, y) they are snapped on, for `scroll-state(snapped)`. Whether they changed.
    pub(crate) fn set_snapped(&mut self, snapped: &[(u64, (bool, bool))]) -> bool {
        let snapped = snapped.iter().filter_map(|&(key, axes)| Some((self.node(key)?, axes))).collect();
        self.doc.set_snapped(snapped)
    }

    /// Gives the document the sticky boxes held at an edge by their insets, with the edges (bit 0
    /// top, 1 right, 2 bottom, 3 left), for `scroll-state(stuck)`. Whether they changed.
    pub(crate) fn set_stuck(&mut self, stuck: &[(u64, u8)]) -> bool {
        let stuck = stuck.iter().filter_map(|&(key, edges)| Some((self.node(key)?, edges))).collect();
        self.doc.set_stuck(stuck)
    }

    pub(crate) fn set_scroll_targets(&mut self, targets: &[(u64, u64)]) -> bool {
        let root = self.doc.try_root_element().map(|root| root.id);
        let targets: Vec<(NodeId, NodeId)> = targets
            .iter()
            .filter_map(|&(scroller, target)| {
                let scroller = if scroller == u64::MAX { root? } else { self.node(scroller)? };
                Some((scroller, self.node(target)?))
            })
            .collect();
        self.doc.set_scroll_targets(targets)
    }

    /// Gives the `position: sticky` elements in `offsets` (by key) their
    /// offset from where they are laid out, and takes it from those given one
    /// last time and absent now. Painting moves them by it.
    pub(crate) fn set_sticky_offsets(&mut self, offsets: &[(u64, (f64, f64))]) {
        if offsets.is_empty() && self.stuck.is_empty() {
            return;
        }
        let now: Vec<(NodeId, (f64, f64))> =
            offsets.iter().filter_map(|&(key, o)| Some((self.node(key)?, o))).collect();
        for id in std::mem::take(&mut self.stuck) {
            if !now.iter().any(|(n, _)| *n == id) {
                if let Some(node) = self.doc.get_node_mut(id) {
                    node.set_sticky_offset(blitz_dom::Point { x: 0.0, y: 0.0 });
                }
            }
        }
        for (id, (x, y)) in now {
            if let Some(node) = self.doc.get_node_mut(id) {
                node.set_sticky_offset(blitz_dom::Point { x, y });
                self.stuck.push(id);
            }
        }
    }

    /// Gives the canvases and videos in `canvases` their bitmap (a video's
    /// current frame) as their content (a raster image, painted like an
    /// `<img>`'s) and takes it from those given one last time and absent
    /// now: a canvas then paints nothing, a video its poster again.
    /// Unchanged bitmaps (the same `Arc`) are left as they are.
    pub(crate) fn set_canvases(&mut self, canvases: &[crate::CanvasImage]) {
        use blitz_dom::node::{ImageData, RasterImageData, SpecialElementData};
        if canvases.is_empty() && self.canvases.is_empty() {
            return;
        }
        let now: Vec<(NodeId, &crate::CanvasImage)> =
            canvases.iter().filter_map(|c| Some((self.node(c.key)?, c))).collect();
        let mut posters = Vec::new();
        for (id, rgba, poster) in std::mem::take(&mut self.canvases) {
            if now.iter().any(|(n, _)| *n == id) {
                posters.push((id, rgba, poster));
            } else if let Some(element) = self.doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
                element.special_data = match poster {
                    Some(image) => SpecialElementData::Image(image),
                    None => SpecialElementData::None,
                };
            }
        }
        for (id, canvas) in now {
            let Some(element) = self.doc.get_node_mut(id).and_then(|n| n.element_data_mut()) else { continue };
            let video = &*element.name.local == "video";
            if !(video || &*element.name.local == "canvas")
                || canvas.rgba.len() != canvas.width as usize * canvas.height as usize * 4
            {
                continue;
            }
            let ours = |image: &ImageData, rgba: &Arc<Vec<u8>>| matches!(image, ImageData::Raster(r) if std::ptr::eq(r.data.data().as_ptr(), rgba.as_ptr()));
            let (previous, mut poster) = match posters.iter_mut().find(|(n, _, _)| *n == id) {
                Some((_, rgba, poster)) => (Some(rgba.clone()), poster.take()),
                None => (None, None),
            };
            let same = matches!(&element.special_data, SpecialElementData::Image(image)
                if matches!(&**image, ImageData::Raster(r) if r.width == canvas.width && r.height == canvas.height && r.tainting == canvas.tainting && r.premultiplied == canvas.premultiplied)
                    && ours(image, &canvas.rgba));
            if !same {
                let replaced = std::mem::take(&mut element.special_data);
                // A video's poster (loaded before the frame, or since) comes
                // back when it shows no frame.
                if let SpecialElementData::Image(image) = replaced {
                    if video && !previous.as_ref().is_some_and(|p| ours(&image, p)) {
                        poster = Some(image);
                    }
                }
                let mut raster = RasterImageData::new(canvas.width, canvas.height, canvas.rgba.clone());
                raster.tainting = canvas.tainting;
                raster.premultiplied = canvas.premultiplied;
                element.special_data = SpecialElementData::Image(Box::new(ImageData::Raster(raster)));
            }
            self.canvases.push((id, canvas.rgba.clone(), poster));
        }
    }

    #[inline]
    pub(crate) fn node(&self, key: u64) -> Option<NodeId> {
        if let Some(id) = lookup_node(&self.dom_slots, &self.extra_nodes, key) {
            return self.doc.get_node(id).is_some_and(|n| n.flags.is_in_document()).then_some(id);
        }
        if (key >> 54) == 0 {
            return None;
        }
        // pyro: a `::before` / `::after` / `::scroll-button(...)` / `::marker` / `::scroll-marker`
        // box, by its element's key with the pseudo-element in the top bits (pyro-dom `snapshot::pseudo_render_key`).
        let tag = key >> 62;
        if tag != 0 {
            let base_key = key & !(3 << 62);
            let element = self.node(base_key)?;
            let node = self.doc.get_node(element)?;
            node.element_data()?;
            return match tag {
                1 => node.before(),
                2 => node.after(),
                3 => node.picker(),
                _ => None,
            };
        }
        let sb_tag = (key >> 59) & 7;
        if sb_tag >= 4 {
            let base_key = key & !(7 << 59);
            let element = self.node(base_key)?;
            let node = self.doc.get_node(element)?;
            return node.scroll_buttons().and_then(|buttons| buttons[(sb_tag - 4) as usize]);
        }
        let ext_tag = (key >> 54) & 0x1f;
        if ext_tag >= 8 {
            let base_key = key & !(0x1f << 54);
            let element = self.node(base_key)?;
            let node = self.doc.get_node(element)?;
            let marker_of = |id: NodeId| {
                self.doc
                    .get_node(id)?
                    .element_data()
                    .and_then(|e| e.marker_combined_box.or(e.marker_style))
            };
            return match ext_tag {
                8 => marker_of(element),
                9 => marker_of(node.before()?),
                10 => marker_of(node.after()?),
                11 => node.scroll_marker(),
                12 => node.scroll_marker_group(),
                _ => None,
            };
        }
        None
    }

    /// The key of the mirrored Blitz node `id`.
    pub(crate) fn key_of(&self, id: NodeId) -> Option<u64> {
        key_of_in(&self.keys, id)
    }

    /// pyro: the key of `id`, or its originating element's key tagged with `::before` / `::after` / `::first-letter` bits.
    pub(crate) fn key_or_pseudo(&self, id: NodeId) -> Option<u64> {
        if let Some(key) = self.key_of(id) {
            return Some(key);
        }
        let parent_id = self.doc.get_node(id)?.parent?;
        if let Some(parent_key) = self.key_of(parent_id) {
            let parent = self.doc.get_node(parent_id)?;
            if parent.before() == Some(id) {
                return Some(parent_key | (1 << 62));
            } else if parent.after() == Some(id) {
                return Some(parent_key | (2 << 62));
            } else if parent.element_data().is_some_and(|e| e.first_letter == Some(id)) {
                return Some(parent_key | (3 << 62));
            }
        }
        // `::first-letter` may have an inline child as `node.parent` while living on an ancestor block's `first_letter`.
        let mut cur = Some(parent_id);
        while let Some(anc_id) = cur {
            let anc = self.doc.get_node(anc_id)?;
            if anc.element_data().is_some_and(|e| e.first_letter == Some(id)) {
                return Some(self.key_of(anc_id)? | (3 << 62));
            }
            cur = anc.parent;
        }
        None
    }

    /// pyro: resolves a key returned by [`Self::key_or_pseudo`] back to its Blitz `NodeId`.
    pub(crate) fn node_or_pseudo(&self, key: u64) -> Option<NodeId> {
        let tag = key >> 62;
        let base = self.node(key & !(3 << 62))?;
        match tag {
            0 => Some(base),
            1 => self.doc.get_node(base)?.before(),
            2 => self.doc.get_node(base)?.after(),
            3 => self.doc.get_node(base)?.element_data()?.first_letter,
            _ => None,
        }
    }

    /// pyro: installs pre-rendered CSS Painting API (`paint()`) images on the document.
    pub(crate) fn set_paint_worklets(&mut self, images: &[pyro_dom::geometry::PaintWorkletImage]) {
        use blitz_dom::node::RasterImageData;
        if images.is_empty() && self.doc.paint_worklet_images.is_empty() {
            return;
        }
        self.doc.paint_worklet_images.clear();
        for img in images {
            let Some(node_id) = self.node_or_pseudo(img.key) else { continue };
            if img.rgba.len() != img.width as usize * img.height as usize * 4 {
                continue;
            }
            let slot = match img.slot {
                pyro_dom::geometry::PaintWorkletSlot::Background(i) => blitz_dom::PaintWorkletSlot::Background(i),
                pyro_dom::geometry::PaintWorkletSlot::BorderImage => blitz_dom::PaintWorkletSlot::BorderImage,
                pyro_dom::geometry::PaintWorkletSlot::Mask(i) => blitz_dom::PaintWorkletSlot::Mask(i),
            };
            let raster = Arc::new(RasterImageData::new(img.width, img.height, img.rgba.clone()));
            self.doc.paint_worklet_images.insert((node_id, slot), raster);
        }
    }

    /// pyro: installs precomputed CSS Layout API (`display: layout(...)`) snapshots on the document.
    pub(crate) fn set_layout_worklets(
        &mut self,
        items: &[(u64, blitz_dom::custom_layout::CustomLayoutSnapshot)],
    ) {
        if items.is_empty() && self.doc.layout_worklet_snapshots.is_empty() {
            return;
        }
        self.doc.layout_worklet_snapshots.clear();
        for (key, snap) in items {
            let Some(node_id) = self.node_or_pseudo(*key) else { continue };
            self.doc.layout_worklet_snapshots.insert(node_id, snap.clone());
            blitz_dom::custom_layout::mark_relayout(&mut self.doc, node_id);
        }
    }

    /// Checks `keys` against `dom_slots` / `extra_nodes` (debug builds).
    fn debug_check_keys(&self) {
        if cfg!(debug_assertions) {
            let mapped = self.keys.iter().filter(|(id, _)| *id != NodeId::default()).count();
            let dom_count = self.dom_slots.iter().filter(|&&(_, id)| id != NodeId::default()).count();
            debug_assert_eq!(mapped, dom_count + self.extra_nodes.len(), "every mirrored node has its key");
            for &(id, key) in &self.keys {
                if id != NodeId::default() {
                    debug_assert_eq!(
                        lookup_node(&self.dom_slots, &self.extra_nodes, key),
                        Some(id),
                        "key {key:#x} maps to node {id:?}"
                    );
                }
            }
        }
    }

    fn evict_all_parked(&mut self) {
        if self.parked.is_empty() {
            return;
        }
        let Mirror { doc, keys, dom_slots, extra_nodes, parked, parked_count, .. } = self;
        *parked_count = 0;
        let mut m = doc.mutate();
        while let Some((old_id, _)) = parked.pop_front() {
            if m.doc.get_node(old_id).is_some_and(|n| n.parent.is_none() && !n.flags.is_in_document()) {
                m.remove_and_drop_node_with(old_id, &mut |dropped_id| {
                    set_key(keys, dom_slots, extra_nodes, dropped_id, None);
                });
            }
        }
    }

    /// Applies `tree` (the page now) and `sheets` (linked sheet texts by
    /// URL). Returns the number of mutations, or why the document must be
    /// built anew instead.
    pub(crate) fn apply(&mut self, tree: &Arc<Tree>, sheets: &HashMap<String, String>) -> Result<u32, Rebuild> {
        let changed_sheets: Vec<String> =
            sheets.iter().filter(|(url, text)| self.sheets.get(*url) != Some(text)).map(|(u, _)| u.clone()).collect();
        if self.tree.as_ref().is_some_and(|t| Arc::ptr_eq(t, tree))
            && changed_sheets.is_empty()
            && sheets.len() == self.sheets.len()
        {
            return Ok(0);
        }
        self.evict_all_parked();
        let new = &tree.nodes;
        let Mirror { doc, keys, dom_slots, extra_nodes, top: old_top, scratch, .. } = self;

        scratch.index.clear();
        scratch.index.reserve(new.len().saturating_sub(scratch.index.capacity()));
        scratch.visit_first_child.clear();
        scratch.visit_first_child.resize(new.len(), NO_CHILD);
        scratch.visit_last_child.clear();
        scratch.visit_last_child.resize(new.len(), NO_CHILD);
        scratch.visit_next_sibling.clear();
        scratch.visit_next_sibling.resize(new.len(), NO_CHILD);
        let mut top = Vec::new();
        let mut has_textarea = false;
        for (i, n) in new.iter().enumerate() {
            if scratch.index.insert(n.key, i).is_some() {
                return Err(Rebuild::Malformed);
            }
            if n.parent == TOP {
                top.push(n.key);
            } else {
                let p = n.parent as usize;
                let idx_u = i as u32;
                let prev = scratch.visit_last_child[p];
                if prev == NO_CHILD {
                    scratch.visit_first_child[p] = idx_u;
                } else {
                    scratch.visit_next_sibling[prev as usize] = idx_u;
                }
                scratch.visit_last_child[p] = idx_u;
            }
            if !has_textarea {
                if let TreeKind::Element { name, .. } = &n.kind {
                    if name.local == blitz_dom::local_name!("textarea") {
                        has_textarea = true;
                    }
                }
            }
        }

        // Gone, or now a node of another kind under the same key.
        let mut old_len = 0usize;
        scratch.removed.clear();
        for &(id, key) in keys.iter() {
            if id == NodeId::default() {
                continue;
            }
            old_len += 1;
            let gone = match scratch.index.get(&key) {
                None => true,
                Some(&i) => !same_kind(doc, id, &new[i].kind),
            };
            if gone {
                scratch.removed.insert(key);
            }
        }
        // Elements blitz-dom sets up once, when it builds their box, are
        // replaced when they change: a `<textarea>` (its editor takes the
        // text) and an `<input>` whose type changed. Their children are kept
        // and moved into the new element.
        scratch.replace.clear();
        scratch.content_dirty.clear();
        scratch.content_dirty.resize(new.len(), false);
        for (i, n) in new.iter().enumerate() {
            let (content_dirty, children_dirty) = match lookup_node(dom_slots, extra_nodes, n.key) {
                None => (true, true),
                Some(id) => {
                    let cd = differs(doc, id, &n.kind);
                    scratch.content_dirty[i] = cd;
                    let ch = if has_textarea && !cd {
                        !children_match_tree_linked(
                            doc,
                            keys,
                            id,
                            scratch.visit_first_child[i],
                            &scratch.visit_next_sibling,
                            new,
                        )
                    } else {
                        false
                    };
                    (cd, ch)
                }
            };
            if !(content_dirty || children_dirty) {
                continue;
            }
            let mut outer = None;
            // The textarea of a changed text node.
            if has_textarea {
                let mut j = i as u32;
                while j != TOP {
                    let node = &new[j as usize];
                    if let TreeKind::Element { name, .. } = &node.kind {
                        if name.local == blitz_dom::local_name!("textarea") {
                            outer = Some(node.key);
                        }
                    }
                    j = node.parent;
                }
            }
            if let TreeKind::Element { name, attrs } = &n.kind {
                if name.local == blitz_dom::local_name!("input") {
                    let is_type = |a: &QualName| a.local == blitz_dom::local_name!("type");
                    let now = attrs.iter().find(|(a, _)| is_type(a)).map(|(_, v)| v.to_ascii_lowercase());
                    let before = lookup_node(dom_slots, extra_nodes, n.key)
                        .and_then(|id| doc.get_node(id))
                        .and_then(|node| {
                            let el = node.element_data()?;
                            el.attrs.iter().find(|a| is_type(&a.name)).map(|a| a.value.to_ascii_lowercase())
                        });
                    if now != before {
                        outer = Some(n.key);
                    }
                }
            }
            if let Some(key) = outer.filter(|&k| lookup_node(dom_slots, extra_nodes, k).is_some()) {
                scratch.replace.insert(key);
            }
        }
        scratch.removed.extend(scratch.replace.iter().copied());
        let created_count = new
            .iter()
            .filter(|n| lookup_node(dom_slots, extra_nodes, n.key).is_none() || scratch.removed.contains(&n.key))
            .count();
        if (scratch.removed.len() + created_count) * 2 > new.len().max(old_len) {
            return Err(Rebuild::Changes);
        }

        let mut mutations = 0u32;
        let mut m = doc.mutate();

        // 1. Drop removed subtrees, keeping the nodes in them that survive
        // (moved elsewhere): they are detached first and placed below.
        let mut drop_by_parent: FxHashMap<Option<NodeId>, Vec<NodeId>> = FxHashMap::default();
        let mut parent_order: Vec<Option<NodeId>> = Vec::new();
        for key in &scratch.removed {
            let Some(id) = lookup_node(dom_slots, extra_nodes, *key) else { continue };
            let Some(node) = m.doc.get_node(id) else { continue };
            let parent_removed = node
                .parent
                .and_then(|pid| key_of_in(keys, pid))
                .is_some_and(|p| scratch.removed.contains(&p));
            if parent_removed {
                continue;
            }
            let parent_id = node.parent;
            let mut stack: Vec<NodeId> = node.children.iter().copied().collect();
            while let Some(cid) = stack.pop() {
                if let Some(ckey) = key_of_in(keys, cid) {
                    if scratch.removed.contains(&ckey) {
                        if let Some(cn) = m.doc.get_node(cid) {
                            stack.extend(cn.children.iter().copied());
                        }
                    } else {
                        m.remove_node(cid);
                    }
                }
            }
            drop_by_parent
                .entry(parent_id)
                .or_insert_with(|| {
                    parent_order.push(parent_id);
                    Vec::new()
                })
                .push(id);
            mutations += 1;
        }
        for parent_id in parent_order {
            let ids = drop_by_parent.remove(&parent_id).unwrap();
            match (parent_id, ids.len() > 1) {
                (Some(pid), true) => m.remove_and_drop_children(pid, &ids),
                _ => {
                    for id in ids {
                        m.remove_and_drop_node(id);
                    }
                }
            }
        }
        for key in &scratch.removed {
            if let Some(id) = lookup_node(dom_slots, extra_nodes, *key) {
                if (*key >> 62) == 1 {
                    m.doc.mark_adopted_stylesheet(id, false);
                }
                set_key(keys, dom_slots, extra_nodes, id, None);
            }
        }

        // 2. Create new nodes (detached; placed below), update changed ones.
        scratch.created.clear();
        for (i, n) in new.iter().enumerate() {
            match lookup_node(dom_slots, extra_nodes, n.key) {
                None => {
                    scratch.created.insert(n.key);
                    let id = create_with_key(&mut m, n.key, &n.kind);
                    set_key(keys, dom_slots, extra_nodes, id, Some(n.key));
                    mutations += 1;
                }
                Some(id) => {
                    if scratch.content_dirty[i] {
                        update_known_dirty(&mut m, id, &n.kind);
                        mutations += 1;
                    }
                }
            }
        }

        // 3. Children in order, parents first (so a new subtree is attached
        // top-down, as a parser would).
        let root = m.doc.root_node().id;
        // A replaced node keeps its key: its parent's key list looks the same.
        let has_created = !scratch.created.is_empty();
        if *old_top != top || (has_created && top.iter().any(|k| scratch.created.contains(k))) {
            mutations += reorder(&mut m, root, &top, keys, dom_slots, extra_nodes);
            *old_top = top;
        }
        for (i, n) in new.iter().enumerate() {
            let id = lookup_node(dom_slots, extra_nodes, n.key).expect("entry");
            let first = scratch.visit_first_child[i];
            let mut need_reorder = !children_match_tree_linked(
                m.doc,
                keys,
                id,
                first,
                &scratch.visit_next_sibling,
                new,
            );
            if !need_reorder && has_created {
                let mut c = first;
                while c != NO_CHILD {
                    if scratch.created.contains(&new[c as usize].key) {
                        need_reorder = true;
                        break;
                    }
                    c = scratch.visit_next_sibling[c as usize];
                }
            }
            if need_reorder {
                scratch.visit_kids_buf.clear();
                let mut c = first;
                while c != NO_CHILD {
                    scratch.visit_kids_buf.push(new[c as usize].key);
                    c = scratch.visit_next_sibling[c as usize];
                }
                mutations += reorder(&mut m, id, &scratch.visit_kids_buf, keys, dom_slots, extra_nodes);
            }
        }

        // 4. Linked sheets whose text changed: setting `href` again reloads
        // them through the provider, which serves the new text.
        if !changed_sheets.is_empty() {
            let href = QualName::new(None, blitz_dom::ns!(), blitz_dom::local_name!("href"));
            // pyro: the engine's sheet key travels under the document's nonce name.
            let nonce = m.doc.snapshot_nonce().to_owned();
            for n in new {
                if let TreeKind::Element { name, attrs } = &n.kind {
                    if name.local == blitz_dom::local_name!("link") {
                        // pyro: by its sheet key (the link's engine attribute), never its URL.
                        let sheet = attrs
                            .iter()
                            .find(|(a, _)| blitz_dom::engine_field(&nonce, a).as_deref() == Some(blitz_dom::SHEET_ATTRIBUTE))
                            .map(|(_, v)| v);
                        let url = attrs.iter().find(|(a, _)| a.local == href.local).map(|(_, v)| v);
                        if let (Some(sheet), Some(url)) = (sheet, url) {
                            if changed_sheets.contains(sheet) {
                                let id = lookup_node(dom_slots, extra_nodes, n.key).expect("entry");
                                m.set_attribute(id, href.clone(), url);
                                mutations += 1;
                            }
                        }
                    }
                }
            }
        }
        drop(m);
        if !changed_sheets.is_empty() || self.sheets.len() != sheets.len() {
            self.sheets.clone_from(sheets);
        }
        self.tree = (tree.nodes.len() <= 256).then(|| tree.clone());
        *self.hit_special_nodes.borrow_mut() = None;
        self.debug_check_keys();
        Ok(mutations)
    }

    /// Zero-copy [`Self::apply`] using `Dom::visit_render_tree`: compares borrowed `VisitNode`
    /// data directly against the existing mirror and only allocates `TreeKind` for new or
    /// changed nodes.
    pub(crate) fn apply_from_visit(
        &mut self,
        visit_fn: &mut dyn FnMut(&mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)) -> HashMap<String, String>,
    ) -> Result<u32, Rebuild> {
        use pyro_dom::snapshot::VisitNode;
        self.evict_all_parked();
        let Mirror { doc, keys, dom_slots, extra_nodes, top: old_top, scratch, .. } = self;

        let nonce = doc.snapshot_nonce().to_owned();
        let mut has_textarea = false;
        let mut malformed = false;

        scratch.index.clear();
        scratch.replace.clear();
        scratch.visit_keys.clear();
        scratch.visit_parents.clear();
        scratch.content_dirty.clear();
        scratch.visit_is_textarea.clear();
        scratch.visit_first_child.clear();
        scratch.visit_last_child.clear();
        scratch.visit_next_sibling.clear();
        scratch.visit_kinds.clear();
        scratch.visit_top.clear();
        scratch.visit_links.clear();

        let sheets = visit_fn(&mut |vn| {
            if malformed {
                return;
            }
            let (key, parent) = match &vn {
                VisitNode::Text { key, parent, .. } => (*key, *parent),
                VisitNode::Element { key, parent, .. } => (*key, *parent),
            };
            let idx = scratch.visit_keys.len();
            if scratch.index.insert(key, idx).is_some() {
                malformed = true;
                return;
            }
            scratch.visit_keys.push(key);
            scratch.visit_parents.push(parent);
            scratch.visit_first_child.push(NO_CHILD);
            scratch.visit_last_child.push(NO_CHILD);
            scratch.visit_next_sibling.push(NO_CHILD);
            match parent {
                TOP => scratch.visit_top.push(key),
                p => {
                    let p = p as usize;
                    let idx_u = idx as u32;
                    let prev = scratch.visit_last_child[p];
                    if prev == NO_CHILD {
                        scratch.visit_first_child[p] = idx_u;
                    } else {
                        scratch.visit_next_sibling[prev as usize] = idx_u;
                    }
                    scratch.visit_last_child[p] = idx_u;
                }
            }

            let existing = lookup_node(dom_slots, extra_nodes, key);
            let mut is_ta = false;
            if let VisitNode::Element { name, attrs, .. } = &vn {
                if name.local == blitz_dom::local_name!("textarea") {
                    has_textarea = true;
                    is_ta = true;
                } else if name.local == blitz_dom::local_name!("link") {
                    let sheet = attrs
                        .iter()
                        .find(|a| blitz_dom::engine_field(&nonce, &a.name).as_deref() == Some(blitz_dom::SHEET_ATTRIBUTE))
                        .map(|a| a.value.as_ref());
                    let url = attrs
                        .iter()
                        .find(|a| a.name.local == blitz_dom::local_name!("href"))
                        .map(|a| a.value.as_ref());
                    if let (Some(s), Some(u)) = (sheet, url) {
                        scratch.visit_links.push((key, s.to_owned(), u.to_owned()));
                    }
                } else if name.local == blitz_dom::local_name!("input") {
                    if let Some(id) = existing {
                        let is_type = |a: &QualName| a.local == blitz_dom::local_name!("type");
                        let now = attrs.iter().find(|a| is_type(&a.name)).map(|a| a.value.to_ascii_lowercase());
                        let before = doc.get_node(id).and_then(|node| {
                            node.element_data()?
                                .attrs
                                .iter()
                                .find(|a| is_type(&a.name))
                                .map(|a| a.value.to_ascii_lowercase())
                        });
                        if now != before {
                            scratch.replace.insert(key);
                        }
                    }
                }
            }
            scratch.visit_is_textarea.push(is_ta);

            let (dirty, need_kind) = match existing {
                Some(id) if same_kind_visit(doc, id, &vn) => {
                    let cd = differs_visit(doc, id, &vn);
                    (cd, cd || is_ta)
                }
                _ => (true, true),
            };
            scratch.content_dirty.push(dirty);
            scratch.visit_kinds.push(need_kind.then(|| visit_to_tree_kind(&vn)));
        });

        if malformed {
            return Err(Rebuild::Malformed);
        }

        let changed_sheets: Vec<String> = sheets
            .iter()
            .filter(|(url, text)| self.sheets.get(*url) != Some(text))
            .map(|(u, _)| u.clone())
            .collect();

        // Gone, or now a node of another kind under the same key.
        let mut old_len = 0usize;
        scratch.removed.clear();
        for &(id, key) in keys.iter() {
            if id == NodeId::default() {
                continue;
            }
            old_len += 1;
            let gone = match scratch.index.get(&key) {
                None => true,
                Some(&i) => {
                    // If `kinds[i]` is `Some` only because `same_kind_visit` was false (or new/dirty),
                    // check `same_kind` when `kinds[i]` is `Some` and `!content_dirty[i]` wasn't verified.
                    match &scratch.visit_kinds[i] {
                        Some(k) => !same_kind(doc, id, k),
                        None => false, // `None` guarantees `same_kind_visit` was true.
                    }
                }
            };
            if gone {
                scratch.removed.insert(key);
            }
        }

        // The `<textarea>` of a changed text node or child list.
        if has_textarea {
            for (i, &key) in scratch.visit_keys.iter().enumerate() {
                let cd = scratch.content_dirty[i];
                let ch_dirty = match lookup_node(dom_slots, extra_nodes, key) {
                    None => true,
                    Some(id) => !children_match_linked(
                        doc,
                        keys,
                        id,
                        scratch.visit_first_child[i],
                        &scratch.visit_next_sibling,
                        &scratch.visit_keys,
                    ),
                };
                if !(cd || ch_dirty) {
                    continue;
                }
                let mut outer = None;
                let mut j = i as u32;
                while j != TOP {
                    if scratch.visit_is_textarea[j as usize] {
                        outer = Some(scratch.visit_keys[j as usize]);
                    }
                    j = scratch.visit_parents[j as usize];
                }
                if let Some(k) = outer.filter(|&k| lookup_node(dom_slots, extra_nodes, k).is_some()) {
                    scratch.replace.insert(k);
                }
            }
        }

        scratch.removed.extend(scratch.replace.iter().copied());
        let created_count = scratch
            .visit_keys
            .iter()
            .filter(|k| lookup_node(dom_slots, extra_nodes, **k).is_none() || scratch.removed.contains(*k))
            .count();
        if (scratch.removed.len() + created_count) * 2 > scratch.visit_keys.len().max(old_len) {
            return Err(Rebuild::Changes);
        }

        let mut mutations = 0u32;
        let mut m = doc.mutate();

        // 1. Drop removed subtrees, keeping surviving moved nodes.
        let mut drop_by_parent: FxHashMap<Option<NodeId>, Vec<NodeId>> = FxHashMap::default();
        let mut parent_order: Vec<Option<NodeId>> = Vec::new();
        for key in &scratch.removed {
            let Some(id) = lookup_node(dom_slots, extra_nodes, *key) else { continue };
            let Some(node) = m.doc.get_node(id) else { continue };
            let parent_removed = node
                .parent
                .and_then(|pid| key_of_in(keys, pid))
                .is_some_and(|p| scratch.removed.contains(&p));
            if parent_removed {
                continue;
            }
            let parent_id = node.parent;
            let mut stack: Vec<NodeId> = node.children.iter().copied().collect();
            while let Some(cid) = stack.pop() {
                if let Some(ckey) = key_of_in(keys, cid) {
                    if scratch.removed.contains(&ckey) {
                        if let Some(cn) = m.doc.get_node(cid) {
                            stack.extend(cn.children.iter().copied());
                        }
                    } else {
                        m.remove_node(cid);
                    }
                }
            }
            drop_by_parent
                .entry(parent_id)
                .or_insert_with(|| {
                    parent_order.push(parent_id);
                    Vec::new()
                })
                .push(id);
            mutations += 1;
        }
        for parent_id in parent_order {
            let ids = drop_by_parent.remove(&parent_id).unwrap();
            match (parent_id, ids.len() > 1) {
                (Some(pid), true) => m.remove_and_drop_children(pid, &ids),
                _ => {
                    for id in ids {
                        m.remove_and_drop_node(id);
                    }
                }
            }
        }
        for key in &scratch.removed {
            if let Some(id) = lookup_node(dom_slots, extra_nodes, *key) {
                if (*key >> 62) == 1 {
                    m.doc.mark_adopted_stylesheet(id, false);
                }
                set_key(keys, dom_slots, extra_nodes, id, None);
            }
        }

        // 2. Create new nodes, update changed ones.
        scratch.created.clear();
        for (i, &key) in scratch.visit_keys.iter().enumerate() {
            match lookup_node(dom_slots, extra_nodes, key) {
                None => {
                    scratch.created.insert(key);
                    let kind = scratch.visit_kinds[i].as_ref().expect("created node has kind");
                    let id = create_with_key(&mut m, key, kind);
                    set_key(keys, dom_slots, extra_nodes, id, Some(key));
                    mutations += 1;
                }
                Some(id) => {
                    if scratch.content_dirty[i] {
                        let kind = scratch.visit_kinds[i].as_ref().expect("dirty node has kind");
                        update_known_dirty(&mut m, id, kind);
                        mutations += 1;
                    }
                }
            }
        }

        // 3. Children in order, parents first.
        let root = m.doc.root_node().id;
        let has_created = !scratch.created.is_empty();
        if *old_top != scratch.visit_top
            || (has_created && scratch.visit_top.iter().any(|k| scratch.created.contains(k)))
        {
            mutations += reorder(&mut m, root, &scratch.visit_top, keys, dom_slots, extra_nodes);
            old_top.clone_from(&scratch.visit_top);
        }
        for i in 0..scratch.visit_keys.len() {
            let key = scratch.visit_keys[i];
            let id = lookup_node(dom_slots, extra_nodes, key).expect("entry");
            let first = scratch.visit_first_child[i];
            let matches = children_match_linked(
                m.doc,
                keys,
                id,
                first,
                &scratch.visit_next_sibling,
                &scratch.visit_keys,
            );
            let mut need_reorder = !matches;
            if !need_reorder && has_created {
                let mut c = first;
                while c != NO_CHILD {
                    if scratch.created.contains(&scratch.visit_keys[c as usize]) {
                        need_reorder = true;
                        break;
                    }
                    c = scratch.visit_next_sibling[c as usize];
                }
            }
            if need_reorder {
                scratch.visit_kids_buf.clear();
                let mut c = first;
                while c != NO_CHILD {
                    scratch.visit_kids_buf.push(scratch.visit_keys[c as usize]);
                    c = scratch.visit_next_sibling[c as usize];
                }
                mutations += reorder(&mut m, id, &scratch.visit_kids_buf, keys, dom_slots, extra_nodes);
            }
        }

        // 4. Linked sheets whose text changed.
        if !changed_sheets.is_empty() {
            let href = QualName::new(None, blitz_dom::ns!(), blitz_dom::local_name!("href"));
            for (key, sheet, url) in &scratch.visit_links {
                if changed_sheets.iter().any(|s| s == sheet) {
                    if let Some(id) = lookup_node(dom_slots, extra_nodes, *key) {
                        m.set_attribute(id, href.clone(), url);
                        mutations += 1;
                    }
                }
            }
        }
        drop(m);
        if !changed_sheets.is_empty() || self.sheets.len() != sheets.len() {
            self.sheets = sheets;
        }
        self.tree = None;
        *self.hit_special_nodes.borrow_mut() = None;
        self.debug_check_keys();
        Ok(mutations)
    }
}

impl Mirror {
    /// Zero-copy fast path for in-place text and plain-element attribute changes
    /// read directly from `pyro_dom::Dom::fast_dom_changes`.
    /// Returns `Ok(mutations)` when all changes were applied directly, or `Err(Rebuild::Changes)`
    /// to fall back to `render_delta` / `render_tree`.
    pub(crate) fn apply_fast_dom_changes(
        &mut self,
        changes: &[pyro_dom::snapshot::FastDomChange<'_>],
    ) -> Result<u32, Rebuild> {
        use pyro_dom::snapshot::FastDomChange;
        if changes.is_empty() {
            return Ok(0);
        }
        let nonce = self.doc.snapshot_nonce();
        // Validate every change up front so a fallback leaves the document untouched.
        for change in changes {
            match *change {
                FastDomChange::Text { key, .. } => {
                    let id = lookup_node(&self.dom_slots, &self.extra_nodes, key).ok_or(Rebuild::Changes)?;
                    if !self.doc.get_node(id).is_some_and(|n| n.flags.is_in_document() && n.text_data().is_some()) {
                        return Err(Rebuild::Changes);
                    }
                }
                FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                    let id = lookup_node(&self.dom_slots, &self.extra_nodes, key).ok_or(Rebuild::Changes)?;
                    let node = self.doc.get_node(id).filter(|n| n.flags.is_in_document()).ok_or(Rebuild::Changes)?;
                    let el = node.element_data().ok_or(Rebuild::Changes)?;
                    if !el.attrs.reserved_slice().is_empty() {
                        return Err(Rebuild::Changes);
                    }
                    if attrs.iter().any(|a| is_reserved_attr(nonce, &a.name)) {
                        return Err(Rebuild::Changes);
                    }
                }
                FastDomChange::ReplaceSingleText { parent_key, old_text_key, new_text_key, .. } => {
                    let parent_id = lookup_node(&self.dom_slots, &self.extra_nodes, parent_key).ok_or(Rebuild::Changes)?;
                    let old_text_id = lookup_node(&self.dom_slots, &self.extra_nodes, old_text_key).ok_or(Rebuild::Changes)?;
                    if lookup_node(&self.dom_slots, &self.extra_nodes, new_text_key).is_some() {
                        return Err(Rebuild::Changes);
                    }
                    if !self
                        .doc
                        .get_node(old_text_id)
                        .is_some_and(|n| n.flags.is_in_document() && n.text_data().is_some() && n.parent == Some(parent_id))
                    {
                        return Err(Rebuild::Changes);
                    }
                    if !self
                        .doc
                        .get_node(parent_id)
                        .is_some_and(|p| p.flags.is_in_document() && p.children.len() == 1 && p.children[0] == old_text_id)
                    {
                        return Err(Rebuild::Changes);
                    }
                }
            }
        }
        let mut mutations = 0u32;
        let Mirror { doc, keys, dom_slots, extra_nodes, .. } = self;
        let mut m = doc.mutate();
        for change in changes {
            match *change {
                FastDomChange::Text { key, text } => {
                    let id = lookup_node(dom_slots, extra_nodes, key).expect("validated node");
                    let unchanged = m.doc.get_node(id).and_then(|n| n.text_data()).is_some_and(|t| t.content == text);
                    if !unchanged {
                        m.set_node_text(id, text);
                        mutations += 1;
                    }
                }
                FastDomChange::ReplaceSingleText { old_text_key, new_text_key, text, .. } => {
                    let id = lookup_node(dom_slots, extra_nodes, old_text_key).expect("validated node");
                    let unchanged = m.doc.get_node(id).and_then(|n| n.text_data()).is_some_and(|t| t.content == text);
                    if !unchanged {
                        m.set_node_text(id, text);
                        mutations += 1;
                    }
                    set_key(keys, dom_slots, extra_nodes, id, None);
                    set_key(keys, dom_slots, extra_nodes, id, Some(new_text_key));
                }
                FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                    let id = lookup_node(dom_slots, extra_nodes, key).expect("validated node");
                    let Some(el) = m.doc.get_node(id).and_then(|n| n.element_data()) else { continue };
                    let have = el.attrs.as_slice();
                    let same = have.len() == attrs.len()
                        && have.iter().all(|a| attrs.iter().any(|b| b.name == a.name && &*b.value == a.value.as_str()));
                    if same {
                        continue;
                    }
                    let to_clear: Vec<QualName> = have
                        .iter()
                        .filter(|a| !attrs.iter().any(|b| b.name == a.name))
                        .map(|a| a.name.clone())
                        .collect();
                    let to_set: Vec<usize> = attrs
                        .iter()
                        .enumerate()
                        .filter(|(_, b)| !have.iter().any(|a| a.name == b.name && a.value.as_str() == &*b.value))
                        .map(|(i, _)| i)
                        .collect();
                    for name in to_clear {
                        m.clear_attribute(id, name);
                    }
                    for i in to_set {
                        let a = &attrs[i];
                        m.set_attribute(id, a.name.clone(), &a.value);
                    }
                    mutations += 1;
                }
            }
        }
        drop(m);
        *self.hit_special_nodes.borrow_mut() = None;
        self.debug_check_keys();
        Ok(mutations)
    }

    /// Applies changes since the last tree or delta: nodes changed in place,
    /// and new children lists with the inserted subtrees. Children dropped
    /// from a list and not placed elsewhere are removed. `Err`: the delta
    /// does not fit this document (the caller sends the whole tree).
    pub(crate) fn apply_delta(&mut self, ops: &[DeltaOp]) -> Result<u32, Rebuild> {
        if ops.is_empty() {
            return Ok(0);
        }
        // Check first: nothing is applied from a delta that does not fit.
        // Nodes the ops before (and the current one) create.
        let mut created: FxHashSet<u64> = FxHashSet::default();
        for op in ops {
            match op {
                DeltaOp::Node { key, kind } => {
                    let id = lookup_node(&self.dom_slots, &self.extra_nodes, *key).ok_or(Rebuild::Changes)?;
                    if !self.doc.get_node(id).is_some_and(|n| n.flags.is_in_document())
                        || !same_kind(&self.doc, id, kind)
                        || self.needs_replacing(id, kind)
                    {
                        return Err(Rebuild::Changes);
                    }
                }
                DeltaOp::Children { parent, nodes, kids } => {
                    if parent.is_some_and(|p| {
                        lookup_node(&self.dom_slots, &self.extra_nodes, p)
                            .and_then(|id| self.doc.get_node(id))
                            .is_none_or(|n| !n.flags.is_in_document())
                    }) {
                        return Err(Rebuild::Changes);
                    }
                    // Every kid is a node already mirrored or created by
                    // this op or an earlier one.
                    created.extend(nodes.iter().map(|n| n.key));
                    if kids.iter().any(|k| lookup_node(&self.dom_slots, &self.extra_nodes, *k).is_none() && !created.contains(k)) {
                        if std::env::var_os("PYRO_MIRRORDBG").is_some() {
                            eprintln!(
                                "mirror-profile unknown kid parent={parent:x?} kids={} new={}",
                                kids.len(),
                                nodes.len()
                            );
                        }
                        return Err(Rebuild::Changes);
                    }
                    for n in nodes {
                        if let Some(id) = lookup_node(&self.dom_slots, &self.extra_nodes, n.key) {
                            if !same_kind(&self.doc, id, &n.kind) || self.needs_replacing(id, &n.kind) {
                                return Err(Rebuild::Changes);
                            }
                        }
                    }
                }
            }
        }
        let mut mutations = 0u32;
        let Mirror { doc, keys, dom_slots, extra_nodes, top, parked, parked_count, .. } = self;
        let mut m = doc.mutate();
        let mut dropped: Vec<(u64, Option<u64>)> = Vec::new();
        for op in ops {
            match op {
                DeltaOp::Node { key, kind } => {
                    let id = lookup_node(dom_slots, extra_nodes, *key).expect("entry");
                    mutations += update(&mut m, id, kind) as u32;
                }
                DeltaOp::Children { parent, kids, nodes: sub } => {
                    // The inserted subtrees: new nodes created, moved ones updated.
                    for n in sub {
                        match lookup_node(dom_slots, extra_nodes, n.key) {
                            None => {
                                let id = create_with_key(&mut m, n.key, &n.kind);
                                set_key(keys, dom_slots, extra_nodes, id, Some(n.key));
                                mutations += 1;
                            }
                            Some(id) => mutations += update(&mut m, id, &n.kind) as u32,
                        }
                    }
                    if sub.len() > 1 {
                        let mut kids_of: FxHashMap<u64, Vec<u64>> = FxHashMap::default();
                        for n in sub {
                            if n.parent != TOP {
                                kids_of.entry(sub[n.parent as usize].key).or_default().push(n.key);
                            }
                        }
                        for n in sub {
                            let want = kids_of.remove(&n.key).unwrap_or_default();
                            let id = lookup_node(dom_slots, extra_nodes, n.key).expect("entry");
                            if children_match(m.doc, keys, id, &want) {
                                continue;
                            }
                            mutations += reorder_and_record(
                                &mut m,
                                id,
                                &want,
                                keys,
                                dom_slots,
                                extra_nodes,
                                Some((&mut dropped, Some(n.key))),
                            );
                        }
                    } else if let Some(n) = sub.first() {
                        let id = lookup_node(dom_slots, extra_nodes, n.key).expect("entry");
                        if !children_match(m.doc, keys, id, &[]) {
                            mutations += reorder_and_record(
                                &mut m,
                                id,
                                &[],
                                keys,
                                dom_slots,
                                extra_nodes,
                                Some((&mut dropped, Some(n.key))),
                            );
                        }
                    }
                    // The parent's own list.
                    let pid = match parent {
                        Some(p) => lookup_node(dom_slots, extra_nodes, *p).expect("entry"),
                        None => m.doc.root_node().id,
                    };
                    mutations += reorder_and_record(
                        &mut m,
                        pid,
                        kids,
                        keys,
                        dom_slots,
                        extra_nodes,
                        Some((&mut dropped, *parent)),
                    );
                    if parent.is_none() {
                        top.clone_from(kids);
                    }
                }
            }
        }
        // Children dropped from a list and not placed in another: park small
        // subtrees or drop them immediately if oversized or resource-bearing.
        for (key, _from) in dropped {
            let Some(e_id) = lookup_node(dom_slots, extra_nodes, key) else { continue };
            if m.doc.get_node(e_id).is_some_and(|n| n.parent.is_some()) || top.contains(&key) {
                continue;
            }
            let (count, parkable) = parkable_subtree(m.doc, e_id);
            if parkable {
                parked.push_back((e_id, count));
                *parked_count += count;
                while *parked_count > PARK_CAP {
                    let Some((old_id, old_count)) = parked.pop_front() else { break };
                    *parked_count = parked_count.saturating_sub(old_count);
                    if m.doc.get_node(old_id).is_some_and(|n| n.parent.is_none() && !n.flags.is_in_document()) {
                        m.remove_and_drop_node_with(old_id, &mut |dropped_id| {
                            set_key(keys, dom_slots, extra_nodes, dropped_id, None);
                        });
                    }
                }
            } else {
                m.remove_and_drop_node_with(e_id, &mut |dropped_id| {
                    set_key(keys, dom_slots, extra_nodes, dropped_id, None);
                });
                mutations += 1;
            }
        }
        drop(m);
        // The kept tree no longer describes the document: the next whole
        // tree is diffed in full.
        self.tree = None;
        *self.hit_special_nodes.borrow_mut() = None;
        self.debug_check_keys();
        Ok(mutations)
    }

    /// blitz-dom sets up an `<input>` once, when it builds its box: a new
    /// `type` replaces the element (the whole-tree path does that).
    fn needs_replacing(&self, id: NodeId, kind: &TreeKind) -> bool {
        needs_replacing_doc(&self.doc, id, kind)
    }
}

fn needs_replacing_doc(doc: &BaseDocument, id: NodeId, kind: &TreeKind) -> bool {
    let TreeKind::Element { name, attrs } = kind else { return false };
    if name.local != blitz_dom::local_name!("input") {
        return false;
    }
    let is_type = |a: &QualName| a.local == blitz_dom::local_name!("type");
    let now = attrs.iter().find(|(a, _)| is_type(a)).map(|(_, v)| v.to_ascii_lowercase());
    let before = doc.get_node(id).and_then(|node| {
        let el = node.element_data()?;
        el.attrs.iter().find(|a| is_type(&a.name)).map(|a| a.value.to_ascii_lowercase())
    });
    // pyro: within the plain text field states (no type, text, search, tel, url, email) the
    // element keeps the same text input data, so a switch updates in place. Danex's search box
    // toggles text/search as it is used, and each switch rebuilt the whole document.
    let text_field =
        |t: &Option<String>| matches!(t.as_deref(), None | Some("text" | "search" | "tel" | "url" | "email"));
    if text_field(&now) && text_field(&before) {
        return false;
    }
    now != before
}

/// Max `dom_slots` index for O(1) dense lookup (guards against arbitrary synthetic/test keys).
const MAX_DENSE_DOM_SLOT: usize = 4_000_000;

/// Records `key` (or none) as the key of Blitz node `id`, keeping `dom_slots` and `extra_nodes` in sync.
fn set_key(
    keys: &mut Vec<(NodeId, u64)>,
    dom_slots: &mut Vec<(u32, NodeId)>,
    extra_nodes: &mut FxHashMap<u64, NodeId>,
    id: NodeId,
    key: Option<u64>,
) {
    let slot = id.as_u64() as u32 as usize;
    match key {
        Some(key) => {
            if slot >= keys.len() {
                keys.resize(slot + 1, (NodeId::default(), 0));
            }
            keys[slot] = (id, key);
            if (key >> 59) == 0 {
                let idx = key as u32 as usize;
                if idx < MAX_DENSE_DOM_SLOT {
                    if idx >= dom_slots.len() {
                        dom_slots.resize(idx + 1, (0, NodeId::default()));
                    }
                    dom_slots[idx] = ((key >> 32) as u32, id);
                    return;
                }
            }
            extra_nodes.insert(key, id);
        }
        None => {
            if let Some(&(at, old_key)) = keys.get(slot) {
                if at == id {
                    keys[slot] = (NodeId::default(), 0);
                    if (old_key >> 59) == 0 {
                        let idx = old_key as u32 as usize;
                        if idx < MAX_DENSE_DOM_SLOT {
                            if let Some(entry) = dom_slots.get_mut(idx) {
                                if entry.1 == id {
                                    *entry = (0, NodeId::default());
                                }
                            }
                            return;
                        }
                    }
                    extra_nodes.remove(&old_key);
                }
            }
        }
    }
}

/// Whether Blitz node `id` differs from `kind`: its text, or its attributes
/// (one not wanted, or a wanted name and value missing), as [`update`]
/// brings them over. A node of the other kind differs.
fn differs(doc: &BaseDocument, id: NodeId, kind: &TreeKind) -> bool {
    let Some(node) = doc.get_node(id) else { return true };
    match kind {
        TreeKind::Text(t) => node.text_data().is_none_or(|text| text.content != *t),
        TreeKind::Element { attrs, .. } => match node.element_data() {
            None => true,
            Some(el) => {
                let nonce = doc.snapshot_nonce();
                let has_reserved = !el.attrs.reserved_slice().is_empty();
                if !has_reserved && !attrs.iter().any(|(n, _)| is_reserved_attr(nonce, n)) {
                    let have = el.attrs.as_slice();
                    // Fast path: identical length and order (99%+ of unchanged elements).
                    if have.len() == attrs.len()
                        && have.iter().zip(attrs).all(|(a, (n, v))| a.name == *n && a.value == *v)
                    {
                        return false;
                    }
                    return have.iter().any(|a| !attrs.iter().any(|(n, _)| *n == a.name))
                        || attrs.iter().any(|(n, v)| !have.iter().any(|a| a.name == *n && a.value == *v));
                }
                // pyro: as the tree carries them: the engine's under their nonce names
                // (`Attributes::wire`), which the element keeps apart from its own.
                let have = el.attrs.wire(nonce);
                have.iter().any(|(a, _)| !attrs.iter().any(|(n, _)| n == a))
                    || attrs.iter().any(|(n, v)| !have.iter().any(|(a, w)| a == n && w == v))
            }
        },
    }
}

#[inline]
fn same_kind_visit(doc: &BaseDocument, id: NodeId, vn: &pyro_dom::snapshot::VisitNode<'_>) -> bool {
    use pyro_dom::snapshot::VisitNode;
    let Some(node) = doc.get_node(id) else { return false };
    match vn {
        VisitNode::Text { .. } => node.text_data().is_some(),
        VisitNode::Element { name, .. } => node.element_data().is_some_and(|el| el.name == **name),
    }
}

fn differs_visit(doc: &BaseDocument, id: NodeId, vn: &pyro_dom::snapshot::VisitNode<'_>) -> bool {
    use pyro_dom::snapshot::VisitNode;
    let Some(node) = doc.get_node(id) else { return true };
    match vn {
        VisitNode::Text { text, .. } => node.text_data().is_none_or(|t| t.content != *text),
        VisitNode::Element { attrs, .. } => match node.element_data() {
            None => true,
            Some(el) => {
                let nonce = doc.snapshot_nonce();
                fn val_of<'a>(a: &'a pyro_dom::snapshot::RAttr<'_>) -> &'a str {
                    if a.valueless { "" } else { a.value.as_ref() }
                }
                let has_reserved = !el.attrs.reserved_slice().is_empty();
                if !has_reserved && !attrs.iter().any(|a| is_reserved_attr(nonce, &a.name)) {
                    let have = el.attrs.as_slice();
                    if have.len() == attrs.len()
                        && have.iter().zip(attrs.iter()).all(|(a, b)| a.name == *b.name && a.value == val_of(b))
                    {
                        return false;
                    }
                    return have.iter().any(|a| !attrs.iter().any(|b| *b.name == a.name))
                        || attrs.iter().any(|b| !have.iter().any(|a| a.name == *b.name && a.value == val_of(b)));
                }
                let have = el.attrs.wire(nonce);
                have.iter().any(|(a, _)| !attrs.iter().any(|b| *b.name == *a))
                    || attrs.iter().any(|b| !have.iter().any(|(a, w)| *a == *b.name && w == val_of(b)))
            }
        },
    }
}

fn visit_to_tree_kind(vn: &pyro_dom::snapshot::VisitNode<'_>) -> TreeKind {
    use pyro_dom::snapshot::VisitNode;
    match vn {
        VisitNode::Text { text, .. } => TreeKind::Text((*text).to_owned()),
        VisitNode::Element { name, attrs, .. } => TreeKind::Element {
            name: (*name).clone(),
            attrs: attrs
                .iter()
                .map(|a| {
                    let v = if a.valueless { String::new() } else { a.value.to_string() };
                    (a.name.clone().into_owned(), v)
                })
                .collect(),
        },
    }
}
/// comparing against what Blitz holds now. Returns whether it changed it.
fn update(m: &mut DocumentMutator<'_>, id: NodeId, kind: &TreeKind) -> bool {
    if !differs(m.doc, id, kind) {
        return false;
    }
    update_known_dirty(m, id, kind);
    true
}

/// Applies `kind` to an existing node that [`differs`] already determined has
/// changed, without running `differs` a second time.
fn update_known_dirty(m: &mut DocumentMutator<'_>, id: NodeId, kind: &TreeKind) {
    note_sprite(kind);
    match kind {
        TreeKind::Text(t) => m.set_node_text(id, t),
        TreeKind::Element { name: tag, attrs } => {
            let incoming_reserved = {
                let nonce = m.doc.snapshot_nonce();
                attrs.iter().any(|(n, _)| is_reserved_attr(nonce, n))
            };
            let el = m.doc.get_node(id).and_then(|n| n.element_data());
            let has_reserved = el.is_some_and(|e| !e.attrs.reserved_slice().is_empty());
            let has_checkbox = el.is_some_and(|e| e.checkbox_input_checked().is_some());
            if !has_reserved && !incoming_reserved {
                // Zero-clone diff against `el.attrs.as_slice()`: only collect the
                // attribute names to clear and indices of `attrs` to set.
                let (to_clear, to_set): (Vec<QualName>, Vec<usize>) = match el {
                    Some(e) => {
                        let have = e.attrs.as_slice();
                        let clear = have
                            .iter()
                            .filter(|a| !attrs.iter().any(|(n, _)| *n == a.name))
                            .map(|a| a.name.clone())
                            .collect();
                        let set = attrs
                            .iter()
                            .enumerate()
                            .filter(|(_, (n, v))| !have.iter().any(|a| a.name == *n && a.value == *v))
                            .map(|(i, _)| i)
                            .collect();
                        (clear, set)
                    }
                    None => (Vec::new(), (0..attrs.len()).collect()),
                };
                for name in to_clear {
                    m.clear_attribute(id, name);
                }
                for i in to_set {
                    let (name, value) = &attrs[i];
                    if has_checkbox
                        && tag.local == blitz_dom::local_name!("input")
                        && name.local == blitz_dom::local_name!("checked")
                    {
                        m.set_attribute(id, name.clone(), "true");
                    }
                    m.set_attribute(id, name.clone(), value);
                }
            } else {
                let nonce = m.doc.snapshot_nonce().to_owned();
                let current: Vec<(QualName, String)> = el.map(|e| e.attrs.wire(&nonce)).unwrap_or_default();
                for (name, _) in &current {
                    if !attrs.iter().any(|(n, _)| n == name) {
                        m.clear_attribute(id, name.clone());
                    }
                }
                for (name, value) in attrs {
                    if !current.iter().any(|(n, v)| n == name && v == value) {
                        if has_checkbox
                            && tag.local == blitz_dom::local_name!("input")
                            && name.local == blitz_dom::local_name!("checked")
                        {
                            // blitz-dom checks a built box only for a value that
                            // parses as a bool, while a parsed `checked=""` checks
                            // it. Before the box is built the attribute is what it
                            // reads, and a bool there would make blitz-dom push a
                            // second, HTML-namespaced `checked` that the next sync
                            // would take away again.
                            m.set_attribute(id, name.clone(), "true");
                        }
                        m.set_attribute(id, name.clone(), value);
                    }
                }
            }
        }
    }
}

/// Makes `want` the children of `parent`, moving as few nodes as it can
/// (an insertion, removal or move costs one operation). Of the children
/// that stay, the longest run already in the wanted order (a longest
/// increasing subsequence of their current positions) stays put and every
/// other wanted node is placed right before its wanted successor, from the
/// end backwards: a rotation by one is one move, not one per node it
/// shifted. Children that do not belong here any more are detached last
/// (their new parent places them), so a wanted node moved out of one of
/// them never leaves the document on the way.
fn reorder(
    m: &mut DocumentMutator<'_>,
    parent: NodeId,
    want: &[u64],
    keys: &[(NodeId, u64)],
    dom_slots: &[(u32, NodeId)],
    extra_nodes: &FxHashMap<u64, NodeId>,
) -> u32 {
    reorder_and_record(m, parent, want, keys, dom_slots, extra_nodes, None)
}

fn reorder_and_record(
    m: &mut DocumentMutator<'_>,
    parent: NodeId,
    want: &[u64],
    keys: &[(NodeId, u64)],
    dom_slots: &[(u32, NodeId)],
    extra_nodes: &FxHashMap<u64, NodeId>,
    mut dropped: Option<(&mut Vec<(u64, Option<u64>)>, Option<u64>)>,
) -> u32 {
    let want: Vec<NodeId> = want.iter().map(|&k| lookup_node(dom_slots, extra_nodes, k).expect("entry")).collect();
    // Only manage mirrored (keyed) children; leave blitz-dom's unkeyed synthetic children (e.g. button labels) untouched.
    let have: Vec<NodeId> = m
        .doc
        .get_node(parent)
        .map(|n| n.children.iter().copied().filter(|&cid| key_of_in(keys, cid).is_some()).collect())
        .unwrap_or_default();
    if have == want {
        return 0;
    }
    if have.is_empty() {
        m.append_children(parent, &want);
        return 1;
    }
    if want.is_empty() {
        if let Some((out, pkey)) = dropped.as_mut() {
            for &id in &have {
                if let Some(k) = key_of_in(keys, id) {
                    out.push((k, *pkey));
                }
            }
        }
        let ops = have.len() as u32;
        if have.len() > 1 {
            m.remove_nodes(parent, &have);
        } else {
            for id in have.into_iter().rev() {
                m.remove_node(id);
            }
        }
        return ops;
    }
    // Strip unchanged common prefix and suffix so single/local edits in long child lists
    // avoid hash-set/hash-map/LIS work over the entire list.
    let min_len = have.len().min(want.len());
    let mut prefix = 0usize;
    while prefix < min_len && have[prefix] == want[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while prefix + suffix < min_len && have[have.len() - 1 - suffix] == want[want.len() - 1 - suffix] {
        suffix += 1;
    }
    let have_mid = &have[prefix..have.len() - suffix];
    let want_mid = &want[prefix..want.len() - suffix];
    let after_mid = (suffix > 0).then(|| want[want.len() - suffix]);

    if have_mid.is_empty() {
        // Pure insertion of `want_mid` before `after_mid` (or at tail).
        match after_mid {
            Some(next) => m.insert_nodes_before(next, want_mid),
            None => m.append_children(parent, want_mid),
        }
        debug_assert_eq!(
            m.child_ids(parent).into_iter().filter(|&cid| key_of_in(keys, cid).is_some()).collect::<Vec<_>>(),
            want
        );
        return 1;
    }
    if want_mid.is_empty() {
        // Pure removal of `have_mid`.
        if let Some((out, pkey)) = dropped.as_mut() {
            for &id in have_mid {
                if let Some(k) = key_of_in(keys, id) {
                    out.push((k, *pkey));
                }
            }
        }
        let ops = have_mid.len() as u32;
        if have_mid.len() > 1 {
            m.remove_nodes(parent, have_mid);
        } else {
            m.remove_node(have_mid[0]);
        }
        debug_assert_eq!(
            m.child_ids(parent).into_iter().filter(|&cid| key_of_in(keys, cid).is_some()).collect::<Vec<_>>(),
            want
        );
        return ops;
    }

    let wanted: FxHashSet<NodeId> = want_mid.iter().copied().collect();
    let mut ops = 0;
    // Position of each staying child among the staying children in the changed slice.
    let mut current: FxHashMap<NodeId, usize> = FxHashMap::default();
    let mut leaving: Vec<NodeId> = Vec::new();
    for &id in have_mid {
        if wanted.contains(&id) {
            let next = current.len();
            current.insert(id, next);
        } else {
            leaving.push(id);
        }
    }
    if let Some((out, pkey)) = dropped.as_mut() {
        for &id in &leaving {
            if let Some(k) = key_of_in(keys, id) {
                out.push((k, *pkey));
            }
        }
    }
    let at: Vec<Option<usize>> = want_mid.iter().map(|id| current.get(id).copied()).collect();
    let keep = longest_increasing(&at);
    // Keep leaving children attached until after `want_mid` is placed so nodes moved
    // out of a leaving subtree stay connected (preserve focus/selection/state).
    // When nothing is kept and `leaving` is non-empty, insert before `leaving[0]`
    // so `leaving.into_iter().rev()` pops cleanly.
    let no_kept = keep.iter().all(|&k| !k);
    if no_kept && !leaving.is_empty() {
        m.insert_nodes_before(leaving[0], want_mid);
        ops += want_mid.len() as u32;
    } else {
        let mut i = want_mid.len();
        while i > 0 {
            if keep[i - 1] {
                i -= 1;
                continue;
            }
            let mut start = i - 1;
            while start > 0 && !keep[start - 1] {
                start -= 1;
            }
            match want_mid.get(i).copied().or(after_mid) {
                Some(next) => m.insert_nodes_before(next, &want_mid[start..i]),
                None => m.append_children(parent, &want_mid[start..i]),
            }
            ops += (i - start) as u32;
            i = start;
        }
    }
    if leaving.len() > 1 {
        ops += leaving.len() as u32;
        m.remove_nodes(parent, &leaving);
    } else {
        for id in leaving.into_iter().rev() {
            m.remove_node(id);
            ops += 1;
        }
    }
    debug_assert_eq!(
        m.child_ids(parent).into_iter().filter(|&cid| key_of_in(keys, cid).is_some()).collect::<Vec<_>>(),
        want
    );
    ops
}

/// Marks the entries (among the `Some`s, which are distinct) that form one
/// longest strictly increasing subsequence.
fn longest_increasing(at: &[Option<usize>]) -> Vec<bool> {
    // tails[k]: index into `at` of the smallest tail of an increasing run of
    // length k + 1; prev[i]: the entry before `i` in its run.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; at.len()];
    for (i, v) in at.iter().enumerate() {
        let Some(v) = *v else { continue };
        let k = tails.partition_point(|&t| at[t].expect("tail") < v);
        prev[i] = k.checked_sub(1).map(|k| tails[k]);
        if k == tails.len() {
            tails.push(i);
        } else {
            tails[k] = i;
        }
    }
    let mut keep = vec![false; at.len()];
    let mut next = tails.last().copied();
    while let Some(i) = next {
        keep[i] = true;
        next = prev[i];
    }
    keep
}

#[cfg(test)]
mod reorder_tests {
    use super::*;

    #[test]
    fn longest_increasing_keeps_one_longest_run() {
        let keep = |at: &[Option<usize>]| -> Vec<usize> {
            longest_increasing(at).iter().enumerate().filter(|(_, k)| **k).map(|(i, _)| i).collect()
        };
        assert_eq!(keep(&[]), Vec::<usize>::new());
        assert_eq!(keep(&[Some(0), Some(1), Some(2)]), vec![0, 1, 2]);
        // A rotation: all but the moved one stay.
        assert_eq!(keep(&[Some(3), Some(0), Some(1), Some(2)]), vec![1, 2, 3]);
        assert_eq!(keep(&[Some(1), Some(2), Some(3), Some(0)]), vec![0, 1, 2]);
        // New nodes (`None`) are never kept and do not break a run.
        assert_eq!(keep(&[None, Some(0), None, Some(1)]), vec![1, 3]);
        assert_eq!(keep(&[Some(2), Some(1), Some(0)]).len(), 1);
        assert_eq!(keep(&[Some(0), Some(4), Some(1), Some(2), Some(5), Some(3)]), vec![0, 2, 3, 5]);
    }

    /// Every permutation of five children (plus a new one and a dropped
    /// one) reaches the wanted order, with one operation per node outside
    /// the kept run.
    #[test]
    fn reorder_reaches_every_order_with_the_fewest_moves() {
        fn permutations(n: usize) -> Vec<Vec<usize>> {
            if n == 0 {
                return vec![vec![]];
            }
            let mut out = Vec::new();
            for p in permutations(n - 1) {
                for at in 0..=p.len() {
                    let mut q = p.clone();
                    q.insert(at, n - 1);
                    out.push(q);
                }
            }
            out
        }
        for perm in permutations(5) {
            let mut doc = BaseDocument::new(DocumentConfig::default());
            let root = doc.root_node().id;
            let mut m = doc.mutate();
            let parent = m.create_element(blitz_dom::qual_name!("div"), vec![]);
            m.append_children(root, &[parent]);
            let mut keys = Vec::new();
            let mut dom_slots = Vec::new();
            let mut extra_nodes: FxHashMap<u64, NodeId> = FxHashMap::default();
            let mut entry = |m: &mut DocumentMutator<'_>, key: u64| {
                let id = m.create_element(blitz_dom::qual_name!("span"), vec![]);
                set_key(&mut keys, &mut dom_slots, &mut extra_nodes, id, Some(key));
                id
            };
            // Children 0..5 and 9 (dropped); 7 is new.
            let old: Vec<NodeId> = (0..5).chain([9]).map(|k| entry(&mut m, k)).collect();
            m.append_children(parent, &old);
            entry(&mut m, 7);
            let mut want: Vec<u64> = perm.iter().map(|&k| k as u64).collect();
            want.insert(2, 7);
            let ops = reorder(&mut m, parent, &want, &keys, &dom_slots, &extra_nodes);
            let ids: Vec<NodeId> = want.iter().map(|&k| lookup_node(&dom_slots, &extra_nodes, k).unwrap()).collect();
            assert_eq!(m.child_ids(parent).to_vec(), ids, "{perm:?}");
            assert!(m.doc.get_node(old[5]).unwrap().parent.is_none(), "dropped child detached");
            let at: Vec<Option<usize>> = perm.iter().map(|&k| Some(k)).collect();
            let kept = longest_increasing(&at).iter().filter(|k| **k).count() as u32;
            // One removal, the new node, and every moved node.
            assert_eq!(ops, 1 + 1 + (5 - kept), "{perm:?}");
        }
    }

    /// A wanted node that sits inside a child leaving the list stays in the
    /// document while it moves: it is placed before the leaving child is
    /// detached, as the DOM moved it (`parent.append(x); c.remove()`), so
    /// its subtree is not torn down and set up again (focus, selection,
    /// stylesheets, subdocuments).
    #[test]
    fn a_node_moved_out_of_a_leaving_child_stays_in_the_document() {
        let mut doc = BaseDocument::new(DocumentConfig::default());
        let root = doc.root_node().id;
        let mut m = doc.mutate();
        let html = m.create_element(blitz_dom::qual_name!("html"), vec![]);
        m.append_children(root, &[html]);
        let mut keys = Vec::new();
        let mut dom_slots = Vec::new();
        let mut extra_nodes: FxHashMap<u64, NodeId> = FxHashMap::default();
        let mut entry = |m: &mut DocumentMutator<'_>, key: u64, tag: &str| {
            let name = QualName::new(None, blitz_dom::ns!(html), tag.into());
            let id = m.create_element(name, vec![]);
            set_key(&mut keys, &mut dom_slots, &mut extra_nodes, id, Some(key));
            id
        };
        let parent = entry(&mut m, 0, "div");
        let leaving = entry(&mut m, 1, "div");
        let moved = entry(&mut m, 2, "input");
        let stays = entry(&mut m, 3, "span");
        m.append_children(html, &[parent]);
        m.append_children(leaving, &[moved]);
        m.append_children(parent, &[leaving, stays]);
        drop(m);
        doc.set_focus_to(moved);
        assert_eq!(doc.focused_node(), Some(moved));

        let mut m = doc.mutate();
        reorder(&mut m, parent, &[2, 3], &keys, &dom_slots, &extra_nodes);
        assert_eq!(m.child_ids(parent).to_vec(), vec![moved, stays]);
        assert!(m.doc.get_node(leaving).unwrap().parent.is_none());
        drop(m);
        assert_eq!(doc.focused_node(), Some(moved), "the moved node never left the document");
    }
}
