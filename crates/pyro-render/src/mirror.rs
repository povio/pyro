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

struct Entry {
    id: NodeId,
    /// Element name; `None` for text.
    name: Option<QualName>,
    parent: Option<u64>,
    /// Whether this element currently has any engine-reserved / state attributes
    /// stored outside `el.attrs.inner` (so diffing must consult `el.attrs.wire`).
    has_reserved: bool,
}

/// Reusable scratch buffers kept on [`Mirror`] across `apply` diffs so
/// incremental diffs do not allocate fresh hash maps and sets every frame.
#[derive(Default)]
struct DiffScratch {
    index: FxHashMap<u64, usize>,
    kids: FxHashMap<u64, Vec<u64>>,
    removed: FxHashSet<u64>,
    replace: FxHashSet<u64>,
    created: FxHashSet<u64>,
    content_dirty: Vec<bool>,
}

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

pub(crate) struct Mirror {
    pub(crate) doc: BaseDocument,
    pub(crate) bridge: crate::net::Bridge,
    pub(crate) scope: String,
    pub(crate) base_url: String,
    pub(crate) document_url: Option<String>,
    /// The document facts it was built with ([`crate::Snapshot::xml_document`],
    /// [`crate::Snapshot::content_language`]).
    pub(crate) facts: (bool, Option<String>, bool, bool),
    pub(crate) viewport: crate::ViewportKey,
    pub(crate) sheets: HashMap<String, String>,
    tree: Option<Arc<Tree>>,
    nodes: FxHashMap<u64, Entry>,
    /// The key of each mirrored Blitz node, by the node id's slot (with the
    /// whole id, which a reused slot does not match): `nodes` reversed,
    /// maintained wherever an entry is added or removed.
    keys: Vec<(NodeId, u64)>,
    /// Dense O(1) forward map for regular DOM keys (`(key >> 59) == 0`),
    /// indexed by `key as u32 as usize`, storing `(key_gen, blitz_node_id)`.
    dom_slots: Vec<(u32, NodeId)>,
    /// Per-page geometry caches (boxes, transforms, inline fragments), stored
    /// directly on the mirror so queries do one page lookup instead of two.
    pub(crate) geometry: crate::geometry::Geometry,
    /// Metadata of the last `Area::Viewport` live capture cached on `RenderWorker`,
    /// enabling zero-copy dirty-rect partial rasterization without a second `BaseDocument`.
    pub(crate) live_fb_meta: Option<crate::LiveFbMeta>,
    /// Whether the most recent `sync_dom_fast(..., style_only=true)` restyled only within
    /// the mutated elements/subtrees without adding background images.
    pub(crate) last_fast_style_only_safe: bool,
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

fn create(m: &mut DocumentMutator<'_>, kind: &TreeKind) -> NodeId {
    note_sprite(kind);
    match kind {
        TreeKind::Text(t) => m.create_text_node(t),
        TreeKind::Element { name, attrs } => m.create_element(
            name.clone(),
            attrs.iter().map(|(name, value)| Attribute { name: name.clone(), value: value.clone() }).collect(),
        ),
    }
}

fn name_of(kind: &TreeKind) -> Option<QualName> {
    match kind {
        TreeKind::Element { name, .. } => Some(name.clone()),
        TreeKind::Text(_) => None,
    }
}

fn is_reserved_attr(nonce: &str, name: &QualName) -> bool {
    if blitz_dom::engine_field(nonce, name).is_some() {
        return true;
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

fn kind_has_reserved(nonce: &str, kind: &TreeKind) -> bool {
    match kind {
        TreeKind::Element { attrs, .. } => attrs.iter().any(|(a, _)| is_reserved_attr(nonce, a)),
        TreeKind::Text(_) => false,
    }
}

/// Keys of the children of each node, and of the top level, reusing `kids`.
fn children_of_into(tree: &Tree, kids: &mut FxHashMap<u64, Vec<u64>>) -> Vec<u64> {
    for v in kids.values_mut() {
        v.clear();
    }
    let mut top = Vec::new();
    for n in &tree.nodes {
        if n.parent == TOP {
            top.push(n.key);
        } else {
            kids.entry(tree.nodes[n.parent as usize].key).or_default().push(n.key);
        }
    }
    top
}

#[inline]
fn lookup_dom_slot(dom_slots: &[(u32, NodeId)], nodes: &FxHashMap<u64, Entry>, key: u64) -> Option<NodeId> {
    if (key >> 59) == 0 {
        let idx = key as u32 as usize;
        if let Some(&(gen, id)) = dom_slots.get(idx) {
            if id != NodeId::default() && gen == (key >> 32) as u32 {
                return Some(id);
            }
        }
    }
    nodes.get(&key).map(|e| e.id)
}

#[inline]
fn key_of_in(keys: &[(NodeId, u64)], id: NodeId) -> Option<u64> {
    let slot = id.as_u64() as u32 as usize;
    keys.get(slot).filter(|(at, _)| *at == id && id != NodeId::default()).map(|&(_, key)| key)
}

fn children_match(doc: &BaseDocument, keys: &[(NodeId, u64)], id: NodeId, want: &[u64]) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    if node.children.len() != want.len() {
        return false;
    }
    node.children.iter().zip(want).all(|(&cid, &wkey)| key_of_in(keys, cid) == Some(wkey))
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
    ) -> Result<Mirror, Rebuild> {
        let base_url = config.base_url.clone().unwrap_or_default();
        let document_url = config.document_url.clone();
        let facts = (config.xml_document, config.content_language.clone(), config.quirks_mode, config.line_height_quirk);
        let mut doc = BaseDocument::new(config);
        // Diagnostics: incremental restyle, full relayout every render (tells
        // a blitz-dom relayout difference from a mirroring one).
        if std::env::var_os("PYRO_MIRROR_FULL_LAYOUT").is_some() {
            doc.set_incremental_layout(false);
        }
        let root = doc.root_node().id;
        let top: Vec<u64> = tree.nodes.iter().filter(|n| n.parent == TOP).map(|n| n.key).collect();
        let mut nodes: FxHashMap<u64, Entry> =
            FxHashMap::with_capacity_and_hasher(tree.nodes.len(), Default::default());
        let mut keys = Vec::new();
        let mut dom_slots = Vec::new();
        let nonce = doc.snapshot_nonce().to_owned();
        {
            let mut m = doc.mutate();
            let mut ids = Vec::with_capacity(tree.nodes.len());
            let mut top_ids: Vec<NodeId> = Vec::new();
            let mut child_ids: Vec<Vec<NodeId>> = vec![Vec::new(); tree.nodes.len()];
            for n in &tree.nodes {
                let id = create(&mut m, &n.kind);
                ids.push(id);
                let parent_key = match n.parent {
                    TOP => {
                        top_ids.push(id);
                        None
                    }
                    p => {
                        child_ids[p as usize].push(id);
                        Some(tree.nodes[p as usize].key)
                    }
                };
                let entry = Entry {
                    id,
                    name: name_of(&n.kind),
                    parent: parent_key,
                    has_reserved: kind_has_reserved(&nonce, &n.kind),
                };
                if nodes.insert(n.key, entry).is_some() {
                    return Err(Rebuild::Malformed);
                }
                set_key(&mut keys, &mut dom_slots, id, Some(n.key));
            }
            if !top_ids.is_empty() {
                m.append_children(root, &top_ids);
            }
            for (i, cids) in child_ids.iter().enumerate() {
                if !cids.is_empty() {
                    m.append_children(ids[i], cids);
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
            sheets,
            tree: Some(tree),
            nodes,
            keys,
            dom_slots,
            geometry: Default::default(),
            live_fb_meta: None,
            last_fast_style_only_safe: false,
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
        };
        mirror.debug_check_keys();
        Ok(mirror)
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
    ) -> Result<Mirror, Rebuild> {
        use pyro_dom::snapshot::VisitNode;
        let base_url = config.base_url.clone().unwrap_or_default();
        let document_url = config.document_url.clone();
        let facts = (config.xml_document, config.content_language.clone(), config.quirks_mode, config.line_height_quirk);
        let mut doc = BaseDocument::new(config);
        if std::env::var_os("PYRO_MIRROR_FULL_LAYOUT").is_some() {
            doc.set_incremental_layout(false);
        }
        let root = doc.root_node().id;
        let mut nodes: FxHashMap<u64, Entry> = FxHashMap::default();
        let mut keys = Vec::new();
        let mut dom_slots = Vec::new();
        let mut top = Vec::new();
        let nonce = doc.snapshot_nonce().to_owned();
        let mut malformed = false;
        {
            let mut m = doc.mutate();
            let mut ids: Vec<NodeId> = Vec::new();
            let mut node_keys: Vec<u64> = Vec::new();
            let mut top_ids: Vec<NodeId> = Vec::new();
            let mut child_ids: Vec<Vec<NodeId>> = Vec::new();
            let visited_sheets = visit_fn(&mut |vn| {
                if malformed {
                    return;
                }
                let (key, parent, id, name, has_reserved) = match vn {
                    VisitNode::Text { key, parent, text } => {
                        let id = m.create_text_node(text);
                        (key, parent, id, None, false)
                    }
                    VisitNode::Element { key, parent, name, attrs } => {
                        note_sprite_parts(name, attrs.iter().map(|a| (&*a.name, &*a.value)));
                        let has_reserved = attrs.iter().any(|a| is_reserved_attr(&nonce, &a.name));
                        let blitz_attrs = attrs
                            .iter()
                            .map(|a| Attribute {
                                name: a.name.clone().into_owned(),
                                value: if a.valueless { String::new() } else { a.value.to_string() },
                            })
                            .collect();
                        let id = m.create_element(name.clone(), blitz_attrs);
                        (key, parent, id, Some(name.clone()), has_reserved)
                    }
                };
                ids.push(id);
                node_keys.push(key);
                child_ids.push(Vec::new());
                let parent_key = match parent {
                    TOP => {
                        top.push(key);
                        top_ids.push(id);
                        None
                    }
                    p => {
                        let pi = p as usize;
                        child_ids[pi].push(id);
                        Some(node_keys[pi])
                    }
                };
                let entry = Entry { id, name, parent: parent_key, has_reserved };
                if nodes.insert(key, entry).is_some() {
                    malformed = true;
                    return;
                }
                set_key(&mut keys, &mut dom_slots, id, Some(key));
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
            for (i, cids) in child_ids.iter().enumerate() {
                if !cids.is_empty() {
                    m.append_children(ids[i], cids);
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
            sheets,
            tree: None,
            nodes,
            keys,
            dom_slots,
            geometry: Default::default(),
            live_fb_meta: None,
            last_fast_style_only_safe: false,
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
        self.interest_popover_anchors.clear();
        let anchors = pairs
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
        self.doc.set_popover_anchors(anchors);
    }

    pub(crate) fn set_canvas_drawn_transforms(&mut self, items: &[(u64, u64, [f64; 6])]) {
        let transforms = items
            .iter()
            .filter_map(|&(el, canvas, mat)| Some((self.node(el)?, (self.node(canvas)?, mat))))
            .collect();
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
        if let Some(id) = lookup_dom_slot(&self.dom_slots, &self.nodes, key) {
            return Some(id);
        }
        if (key >> 59) == 0 {
            return None;
        }
        // pyro: a `::before` / `::after` box, by its element's key with the pseudo-element in the
        // top two bits (pyro-dom `snapshot::pseudo_render_key`).
        let base_key = key & !(3 << 62);
        let element = self.node(base_key)?;
        let node = self.doc.get_node(element)?;
        node.element_data()?;
        match key >> 62 {
            1 => node.before(),
            2 => node.after(),
            _ => None,
        }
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

    /// Checks `keys` against `nodes` (debug builds).
    fn debug_check_keys(&self) {
        if cfg!(debug_assertions) {
            let mapped = self.keys.iter().filter(|(id, _)| *id != NodeId::default()).count();
            debug_assert_eq!(mapped, self.nodes.len(), "every mirrored node has its key");
            for (k, e) in &self.nodes {
                debug_assert_eq!(self.key_of(e.id), Some(*k), "node {:?} maps to its key", e.id);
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
        let new = &tree.nodes;
        let Mirror { doc, nodes, keys, dom_slots, top: old_top, scratch, .. } = self;
        let nonce = doc.snapshot_nonce().to_owned();

        scratch.index.clear();
        scratch.index.reserve(new.len().saturating_sub(scratch.index.capacity()));
        for (i, n) in new.iter().enumerate() {
            if scratch.index.insert(n.key, i).is_some() {
                return Err(Rebuild::Malformed);
            }
        }
        let top = children_of_into(tree, &mut scratch.kids);

        // Gone, or now a node of another kind under the same key.
        scratch.removed.clear();
        for (key, e) in nodes.iter() {
            let gone = match scratch.index.get(key) {
                None => true,
                Some(&i) => e.name != name_of(&new[i].kind),
            };
            if gone {
                scratch.removed.insert(*key);
            }
        }
        // Elements blitz-dom sets up once, when it builds their box, are
        // replaced when they change: a `<textarea>` (its editor takes the
        // text) and an `<input>` whose type changed. Their children are kept
        // and moved into the new element.
        let empty = Vec::new();
        scratch.replace.clear();
        scratch.content_dirty.clear();
        scratch.content_dirty.resize(new.len(), false);
        for (i, n) in new.iter().enumerate() {
            let (content_dirty, children_dirty) = match nodes.get(&n.key) {
                None => (true, true),
                Some(e) => {
                    let cd = differs(doc, e.id, &n.kind, e.has_reserved);
                    scratch.content_dirty[i] = cd;
                    (cd, !children_match(doc, keys, e.id, scratch.kids.get(&n.key).unwrap_or(&empty)))
                }
            };
            if !(content_dirty || children_dirty) {
                continue;
            }
            let mut j = i as u32;
            let mut outer = None;
            // The textarea of a changed text node.
            while j != TOP {
                let node = &new[j as usize];
                if let TreeKind::Element { name, .. } = &node.kind {
                    if name.local == blitz_dom::local_name!("textarea") {
                        outer = Some(node.key);
                    }
                }
                j = node.parent;
            }
            if let TreeKind::Element { name, attrs } = &n.kind {
                if name.local == blitz_dom::local_name!("input") {
                    let is_type = |a: &QualName| a.local == blitz_dom::local_name!("type");
                    let now = attrs.iter().find(|(a, _)| is_type(a)).map(|(_, v)| v.to_ascii_lowercase());
                    let before = nodes.get(&n.key).and_then(|e| doc.get_node(e.id)).and_then(|node| {
                        let el = node.element_data()?;
                        el.attrs.iter().find(|a| is_type(&a.name)).map(|a| a.value.to_ascii_lowercase())
                    });
                    if now != before {
                        outer = Some(n.key);
                    }
                }
            }
            if let Some(key) = outer.filter(|k| nodes.contains_key(k)) {
                scratch.replace.insert(key);
            }
        }
        scratch.removed.extend(scratch.replace.iter().copied());
        let created_count =
            new.iter().filter(|n| !nodes.contains_key(&n.key) || scratch.removed.contains(&n.key)).count();
        if (scratch.removed.len() + created_count) * 2 > new.len().max(nodes.len()) {
            return Err(Rebuild::Changes);
        }

        let mut mutations = 0u32;
        let mut m = doc.mutate();

        // 1. Drop removed subtrees, keeping the nodes in them that survive
        // (moved elsewhere): they are detached first and placed below.
        for key in &scratch.removed {
            let parent_removed = nodes[key].parent.is_some_and(|p| scratch.removed.contains(&p));
            if parent_removed {
                continue;
            }
            let id = nodes[key].id;
            let mut stack: Vec<NodeId> =
                m.doc.get_node(id).map(|n| n.children.iter().copied().collect()).unwrap_or_default();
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
            m.remove_and_drop_node(id);
            mutations += 1;
        }
        for key in &scratch.removed {
            if let Some(e) = nodes.remove(key) {
                set_key(keys, dom_slots, e.id, None);
            }
        }

        // 2. Create new nodes (detached; placed below), update changed ones.
        scratch.created.clear();
        for (i, n) in new.iter().enumerate() {
            match nodes.get_mut(&n.key) {
                None => {
                    scratch.created.insert(n.key);
                    let id = create(&mut m, &n.kind);
                    let has_reserved = kind_has_reserved(&nonce, &n.kind);
                    nodes.insert(
                        n.key,
                        Entry { id, name: name_of(&n.kind), parent: None, has_reserved },
                    );
                    set_key(keys, dom_slots, id, Some(n.key));
                    mutations += 1;
                }
                Some(e) => {
                    if scratch.content_dirty[i] {
                        update_known_dirty(&mut m, e.id, &n.kind, &mut e.has_reserved);
                        mutations += 1;
                    }
                }
            }
        }

        // 3. Children in order, parents first (so a new subtree is attached
        // top-down, as a parser would).
        let root = m.doc.root_node().id;
        // A replaced node keeps its key: its parent's key list looks the same.
        let renewed = |want: &[u64]| want.iter().any(|k| scratch.created.contains(k));
        if *old_top != top || renewed(&top) {
            mutations += reorder(&mut m, root, &top, dom_slots, nodes);
            *old_top = top.clone();
        }
        for n in new {
            let want = scratch.kids.get(&n.key).unwrap_or(&empty);
            let id = lookup_dom_slot(dom_slots, nodes, n.key).expect("entry");
            if !children_match(m.doc, keys, id, want) || renewed(want) {
                mutations += reorder(&mut m, id, want, dom_slots, nodes);
            }
        }
        for n in new {
            let parent = (n.parent != TOP).then(|| new[n.parent as usize].key);
            nodes.get_mut(&n.key).expect("entry").parent = parent;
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
                                let id = lookup_dom_slot(dom_slots, nodes, n.key).expect("entry");
                                m.set_attribute(id, href.clone(), url);
                                mutations += 1;
                            }
                        }
                    }
                }
            }
        }
        drop(m);
        self.sheets.clone_from(sheets);
        self.tree = Some(tree.clone());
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
        // Validate every change up front so a fallback leaves the document untouched.
        for change in changes {
            match *change {
                FastDomChange::Text { key, .. } => {
                    let id = self.node(key).ok_or(Rebuild::Changes)?;
                    if !self.doc.get_node(id).is_some_and(|n| n.text_data().is_some()) {
                        return Err(Rebuild::Changes);
                    }
                }
                FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                    let id = self.node(key).ok_or(Rebuild::Changes)?;
                    let e = self.nodes.get(&key).ok_or(Rebuild::Changes)?;
                    if e.has_reserved {
                        return Err(Rebuild::Changes);
                    }
                    let nonce = self.doc.snapshot_nonce();
                    if attrs.iter().any(|a| is_reserved_attr(nonce, &a.name)) {
                        return Err(Rebuild::Changes);
                    }
                    if !self.doc.get_node(id).is_some_and(|n| n.element_data().is_some()) {
                        return Err(Rebuild::Changes);
                    }
                }
            }
        }
        let mut mutations = 0u32;
        let Mirror { doc, dom_slots, nodes, .. } = self;
        let lookup = |key: u64| -> NodeId {
            let idx = key as u32 as usize;
            if (key >> 59) == 0 {
                if let Some(&(gen, id)) = dom_slots.get(idx) {
                    if id != NodeId::default() && gen == (key >> 32) as u32 {
                        return id;
                    }
                }
            }
            nodes[&key].id
        };
        let mut m = doc.mutate();
        for change in changes {
            match *change {
                FastDomChange::Text { key, text } => {
                    let id = lookup(key);
                    let unchanged = m.doc.get_node(id).and_then(|n| n.text_data()).is_some_and(|t| t.content == text);
                    if !unchanged {
                        m.set_node_text(id, text);
                        mutations += 1;
                    }
                }
                FastDomChange::PlainElementAttrs { key, attrs, .. } => {
                    let id = lookup(key);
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
                    let e = self.nodes.get(key).ok_or(Rebuild::Changes)?;
                    if e.name != name_of(kind) || self.needs_replacing(e.id, kind) {
                        return Err(Rebuild::Changes);
                    }
                }
                DeltaOp::Children { parent, nodes, kids } => {
                    if parent.is_some_and(|p| !self.nodes.contains_key(&p)) {
                        return Err(Rebuild::Changes);
                    }
                    // Every kid is a node already mirrored or created by
                    // this op or an earlier one.
                    created.extend(nodes.iter().map(|n| n.key));
                    if kids.iter().any(|k| !self.nodes.contains_key(k) && !created.contains(k)) {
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
                        if let Some(e) = self.nodes.get(&n.key) {
                            if e.name != name_of(&n.kind) || self.needs_replacing(e.id, &n.kind) {
                                return Err(Rebuild::Changes);
                            }
                        }
                    }
                }
            }
        }
        let mut mutations = 0u32;
        let nonce = self.doc.snapshot_nonce().to_owned();
        let Mirror { doc, nodes, keys, dom_slots, top, .. } = self;
        let mut m = doc.mutate();
        let mut dropped: Vec<(u64, Option<u64>)> = Vec::new();
        for op in ops {
            match op {
                DeltaOp::Node { key, kind } => {
                    let e = nodes.get_mut(key).expect("entry");
                    mutations += update(&mut m, e.id, kind, &mut e.has_reserved) as u32;
                }
                DeltaOp::Children { parent, kids, nodes: sub } => {
                    // The inserted subtrees: new nodes created, moved ones updated.
                    for n in sub {
                        match nodes.get_mut(&n.key) {
                            None => {
                                let id = create(&mut m, &n.kind);
                                let has_reserved = kind_has_reserved(&nonce, &n.kind);
                                nodes.insert(
                                    n.key,
                                    Entry {
                                        id,
                                        name: name_of(&n.kind),
                                        parent: None,
                                        has_reserved,
                                    },
                                );
                                set_key(keys, dom_slots, id, Some(n.key));
                                mutations += 1;
                            }
                            Some(e) => mutations += update(&mut m, e.id, &n.kind, &mut e.has_reserved) as u32,
                        }
                    }
                    let mut kids_of: FxHashMap<u64, Vec<u64>> = FxHashMap::default();
                    for n in sub {
                        let p = if n.parent == TOP { None } else { Some(sub[n.parent as usize].key) };
                        if let Some(p) = p {
                            kids_of.entry(p).or_default().push(n.key);
                        }
                        nodes.get_mut(&n.key).expect("entry").parent = p.or(*parent);
                    }
                    for n in sub {
                        let want = kids_of.remove(&n.key).unwrap_or_default();
                        let id = lookup_dom_slot(dom_slots, nodes, n.key).expect("entry");
                        let old_kids: Vec<u64> =
                            m.child_ids(id).iter().filter_map(|&cid| key_of_in(keys, cid)).collect();
                        for old in missing_from(&old_kids, &want) {
                            dropped.push((old, Some(n.key)));
                        }
                        if old_kids != want || !want.is_empty() {
                            mutations += reorder(&mut m, id, &want, dom_slots, nodes);
                        }
                    }
                    // The parent's own list.
                    let pid = match parent {
                        Some(p) => {
                            let pid = lookup_dom_slot(dom_slots, nodes, *p).expect("entry");
                            let old_kids: Vec<u64> =
                                m.child_ids(pid).iter().filter_map(|&cid| key_of_in(keys, cid)).collect();
                            for k in missing_from(&old_kids, kids) {
                                dropped.push((k, *parent));
                            }
                            pid
                        }
                        None => {
                            for k in missing_from(top, kids) {
                                dropped.push((k, None));
                            }
                            m.doc.root_node().id
                        }
                    };
                    mutations += reorder(&mut m, pid, kids, dom_slots, nodes);
                    if parent.is_none() {
                        top.clone_from(kids);
                    }
                    for k in kids {
                        nodes.get_mut(k).expect("entry").parent = *parent;
                    }
                }
            }
        }
        // Children dropped from a list and not placed in another: removed
        // with their subtrees.
        for (key, from) in dropped {
            let Some(e) = nodes.get(&key) else { continue };
            if e.parent != from {
                continue;
            }
            let e_id = e.id;
            let on_list = |p: &Option<u64>| match p {
                Some(p) => lookup_dom_slot(dom_slots, nodes, *p)
                    .and_then(|pid| m.doc.get_node(pid))
                    .is_some_and(|pn| pn.children.contains(&e_id)),
                None => top.contains(&key),
            };
            if on_list(&e.parent) {
                continue;
            }
            // Collect the subtree to drop while the nodes are still in `m.doc`.
            // A detached parent's child list can still name subtrees moved earlier
            // in this delta; their new parent now owns their key mappings.
            let mut to_drop = vec![key];
            let mut i = 0;
            while i < to_drop.len() {
                let k = to_drop[i];
                i += 1;
                if let Some(e) = nodes.get(&k) {
                    if let Some(node) = m.doc.get_node(e.id) {
                        for &cid in &node.children {
                            if let Some(child_key) = key_of_in(keys, cid) {
                                if nodes.get(&child_key).is_some_and(|entry| entry.parent == Some(k)) {
                                    to_drop.push(child_key);
                                }
                            }
                        }
                    }
                }
            }
            m.remove_and_drop_node(e_id);
            mutations += 1;
            for k in to_drop {
                if let Some(e) = nodes.remove(&k) {
                    set_key(keys, dom_slots, e.id, None);
                }
            }
        }
        drop(m);
        // The kept tree no longer describes the document: the next whole
        // tree is diffed in full.
        self.tree = None;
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

/// The keys of `old` that are not in `new`, in `old`'s order. Keys are
/// unique within a list, so the two lists' common prefix and suffix hold
/// none of them: only what lies between is compared, and an append, or an
/// edit near either end, of a long children list costs what changed, not
/// `old.len() * new.len()`.
fn missing_from(old: &[u64], new: &[u64]) -> Vec<u64> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[..old.len() - suffix], &new[..new.len() - suffix]);
    if old.is_empty() {
        return Vec::new();
    }
    if old.len().saturating_mul(new.len()) <= 256 {
        return old.iter().copied().filter(|k| !new.contains(k)).collect();
    }
    let new: FxHashSet<u64> = new.iter().copied().collect();
    old.iter().copied().filter(|k| !new.contains(k)).collect()
}

/// Max `dom_slots` index for O(1) dense lookup (guards against arbitrary synthetic/test keys).
const MAX_DENSE_DOM_SLOT: usize = 4_000_000;

/// Records `key` (or none) as the key of Blitz node `id`, keeping `dom_slots` in sync.
fn set_key(keys: &mut Vec<(NodeId, u64)>, dom_slots: &mut Vec<(u32, NodeId)>, id: NodeId, key: Option<u64>) {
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
                }
            }
        }
        None => {
            if let Some(&(at, old_key)) = keys.get(slot) {
                if at == id {
                    keys[slot] = (NodeId::default(), 0);
                    if (old_key >> 59) == 0 {
                        let idx = old_key as u32 as usize;
                        if let Some(entry) = dom_slots.get_mut(idx) {
                            if entry.1 == id {
                                *entry = (0, NodeId::default());
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Whether Blitz node `id` differs from `kind`: its text, or its attributes
/// (one not wanted, or a wanted name and value missing), as [`update`]
/// brings them over. A node of the other kind differs.
fn differs(doc: &BaseDocument, id: NodeId, kind: &TreeKind, has_reserved: bool) -> bool {
    let Some(node) = doc.get_node(id) else { return true };
    match kind {
        TreeKind::Text(t) => node.text_data().is_none_or(|text| text.content != *t),
        TreeKind::Element { attrs, .. } => match node.element_data() {
            None => true,
            Some(el) => {
                let nonce = doc.snapshot_nonce();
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

/// Brings an existing node to `kind` (same element name or both text),
/// comparing against what Blitz holds now. Returns whether it changed it.
fn update(m: &mut DocumentMutator<'_>, id: NodeId, kind: &TreeKind, has_reserved: &mut bool) -> bool {
    if !differs(m.doc, id, kind, *has_reserved) {
        return false;
    }
    update_known_dirty(m, id, kind, has_reserved);
    true
}

/// Applies `kind` to an existing node that [`differs`] already determined has
/// changed, without running `differs` a second time.
fn update_known_dirty(m: &mut DocumentMutator<'_>, id: NodeId, kind: &TreeKind, has_reserved: &mut bool) {
    note_sprite(kind);
    match kind {
        TreeKind::Text(t) => m.set_node_text(id, t),
        TreeKind::Element { name: tag, attrs } => {
            let nonce = m.doc.snapshot_nonce().to_owned();
            let incoming_reserved = attrs.iter().any(|(n, _)| is_reserved_attr(&nonce, n));
            let el = m.doc.get_node(id).and_then(|n| n.element_data());
            let has_checkbox = el.is_some_and(|e| e.checkbox_input_checked().is_some());
            if !*has_reserved && !incoming_reserved {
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
                *has_reserved = incoming_reserved;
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
    dom_slots: &[(u32, NodeId)],
    nodes: &FxHashMap<u64, Entry>,
) -> u32 {
    let want: Vec<NodeId> = want.iter().map(|&k| lookup_dom_slot(dom_slots, nodes, k).expect("entry")).collect();
    let have = m.child_ids(parent);
    if have == want {
        return 0;
    }
    if have.is_empty() {
        m.append_children(parent, &want);
        return 1;
    }
    if want.is_empty() {
        let ops = have.len() as u32;
        for id in have {
            m.remove_node(id);
        }
        return ops;
    }
    if have.len() < want.len() && want[..have.len()] == have[..] {
        m.append_children(parent, &want[have.len()..]);
        return 1;
    }
    let wanted: FxHashSet<NodeId> = want.iter().copied().collect();
    let mut ops = 0;
    // Position of each staying child among the staying children.
    let mut current: FxHashMap<NodeId, usize> = FxHashMap::default();
    let mut leaving: Vec<NodeId> = Vec::new();
    for id in have {
        if wanted.contains(&id) {
            let next = current.len();
            current.insert(id, next);
        } else {
            leaving.push(id);
        }
    }
    let at: Vec<Option<usize>> = want.iter().map(|id| current.get(id).copied()).collect();
    let keep = longest_increasing(&at);
    for i in (0..want.len()).rev() {
        if keep[i] {
            continue;
        }
        match want.get(i + 1) {
            Some(&next) => m.insert_nodes_before(next, &[want[i]]),
            None => m.append_children(parent, &[want[i]]),
        }
        ops += 1;
    }
    for id in leaving {
        m.remove_node(id);
        ops += 1;
    }
    debug_assert_eq!(m.child_ids(parent).as_slice(), want.as_slice());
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
            let mut nodes: FxHashMap<u64, Entry> = FxHashMap::default();
            let mut entry = |m: &mut DocumentMutator<'_>, key: u64| {
                let id = m.create_element(blitz_dom::qual_name!("span"), vec![]);
                nodes.insert(key, Entry { id, name: None, parent: None, has_reserved: false });
                id
            };
            // Children 0..5 and 9 (dropped); 7 is new.
            let old: Vec<NodeId> = (0..5).chain([9]).map(|k| entry(&mut m, k)).collect();
            m.append_children(parent, &old);
            entry(&mut m, 7);
            let mut want: Vec<u64> = perm.iter().map(|&k| k as u64).collect();
            want.insert(2, 7);
            let ops = reorder(&mut m, parent, &want, &[], &nodes);
            let ids: Vec<NodeId> = want.iter().map(|k| nodes[k].id).collect();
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
        let mut nodes: FxHashMap<u64, Entry> = FxHashMap::default();
        let mut entry = |m: &mut DocumentMutator<'_>, key: u64, tag: &str| {
            let name = QualName::new(None, blitz_dom::ns!(html), tag.into());
            let id = m.create_element(name, vec![]);
            nodes.insert(key, Entry { id, name: None, parent: None, has_reserved: false });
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
        reorder(&mut m, parent, &[2, 3], &[], &nodes);
        assert_eq!(m.child_ids(parent).to_vec(), vec![moved, stays]);
        assert!(m.doc.get_node(leaving).unwrap().parent.is_none());
        drop(m);
        assert_eq!(doc.focused_node(), Some(moved), "the moved node never left the document");
    }
}
