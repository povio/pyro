//! The geometry layout queries report: what an external engine (Blitz, in
//! pyro-render) laid the document out as. pyro-dom has no layout of its own; a
//! [`GeometrySource`] answers per element, and a [`LayoutResult`] holds the
//! whole document's boxes and words for queries that need them all (hit
//! testing, text ranges, carets, scroll anchoring).

use std::cell::RefCell;
use std::ops::{Deref, Index};
use std::rc::Rc;

use rustc_hash::FxHashSet;

use crate::dom::Dom;
use crate::layout::{Layout, Rect};
use crate::node::NodeId;

/// Dense sparse-set map keyed by [`NodeId`], using `NodeId::idx` for O(1)
/// two-read lookups without hashing and contiguous slice iteration.
#[derive(Clone, Debug)]
pub struct SlotNodeMap<V> {
    sparse: Vec<u32>,
    dense: Vec<(NodeId, V)>,
}

impl<V> Default for SlotNodeMap<V> {
    #[inline]
    fn default() -> Self {
        Self { sparse: Vec::new(), dense: Vec::new() }
    }
}

impl<V: PartialEq> PartialEq for SlotNodeMap<V> {
    fn eq(&self, other: &Self) -> bool {
        if self.dense.len() != other.dense.len() {
            return false;
        }
        self.dense.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

pub enum SlotNodeEntry<'a, V> {
    Occupied(&'a mut V),
    Vacant { map: &'a mut SlotNodeMap<V>, key: NodeId },
}

impl<'a, V> SlotNodeEntry<'a, V> {
    #[inline]
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            SlotNodeEntry::Occupied(v) => v,
            SlotNodeEntry::Vacant { map, key } => map.insert_vacant_mut(key, default()),
        }
    }

    #[inline]
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            SlotNodeEntry::Occupied(v) => v,
            SlotNodeEntry::Vacant { map, key } => map.insert_vacant_mut(key, default),
        }
    }

    #[inline]
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        match self {
            SlotNodeEntry::Occupied(v) => v,
            SlotNodeEntry::Vacant { map, key } => map.insert_vacant_mut(key, V::default()),
        }
    }
}

impl<V> SlotNodeMap<V> {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self { sparse: Vec::new(), dense: Vec::with_capacity(cap) }
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.dense.reserve(additional);
    }

    #[inline]
    pub fn reserve_slots(&mut self, max_slot: usize) {
        if max_slot > self.sparse.len() {
            self.sparse.resize(max_slot, u32::MAX);
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.dense.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.dense.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dense.is_empty()
    }

    #[inline]
    pub fn get(&self, k: &NodeId) -> Option<&V> {
        let i = *self.sparse.get(k.idx as usize)? as usize;
        self.dense.get(i).filter(|(id, _)| *id == *k).map(|(_, v)| v)
    }

    #[inline]
    pub fn get_mut(&mut self, k: &NodeId) -> Option<&mut V> {
        let i = *self.sparse.get(k.idx as usize)? as usize;
        self.dense.get_mut(i).filter(|(id, _)| *id == *k).map(|(_, v)| v)
    }

    #[inline]
    pub fn contains_key(&self, k: &NodeId) -> bool {
        self.get(k).is_some()
    }

    #[inline]
    pub fn insert(&mut self, k: NodeId, v: V) -> Option<V> {
        let slot = k.idx as usize;
        if slot >= self.sparse.len() {
            self.sparse.resize(slot + 1, u32::MAX);
        }
        let i = self.sparse[slot] as usize;
        if let Some(entry) = self.dense.get_mut(i).filter(|(id, _)| *id == k) {
            return Some(std::mem::replace(&mut entry.1, v));
        }
        self.sparse[slot] = self.dense.len() as u32;
        self.dense.push((k, v));
        None
    }

    #[inline]
    fn insert_vacant_mut(&mut self, k: NodeId, v: V) -> &mut V {
        let slot = k.idx as usize;
        if slot >= self.sparse.len() {
            self.sparse.resize(slot + 1, u32::MAX);
        }
        let idx = self.dense.len();
        self.sparse[slot] = idx as u32;
        self.dense.push((k, v));
        &mut self.dense[idx].1
    }

    #[inline]
    pub fn entry(&mut self, k: NodeId) -> SlotNodeEntry<'_, V> {
        let slot = k.idx as usize;
        if let Some(&i) = self.sparse.get(slot) {
            let i = i as usize;
            if i < self.dense.len() && self.dense[i].0 == k {
                return SlotNodeEntry::Occupied(&mut self.dense[i].1);
            }
        }
        SlotNodeEntry::Vacant { map: self, key: k }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (&NodeId, &V)> {
        self.dense.iter().map(|(k, v)| (k, v))
    }

    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = &NodeId> {
        self.dense.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.dense.iter().map(|(_, v)| v)
    }
}

impl<V> Index<&NodeId> for SlotNodeMap<V> {
    type Output = V;
    #[inline]
    fn index(&self, k: &NodeId) -> &V {
        self.get(k).expect("no entry found for NodeId")
    }
}

impl<V> IntoIterator for SlotNodeMap<V> {
    type Item = (NodeId, V);
    type IntoIter = std::vec::IntoIter<(NodeId, V)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.dense.into_iter()
    }
}

pub struct SlotNodeMapIter<'a, V>(std::slice::Iter<'a, (NodeId, V)>);

impl<'a, V> Iterator for SlotNodeMapIter<'a, V> {
    type Item = (&'a NodeId, &'a V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, v)| (k, v))
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<'a, V> IntoIterator for &'a SlotNodeMap<V> {
    type Item = (&'a NodeId, &'a V);
    type IntoIter = SlotNodeMapIter<'a, V>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        SlotNodeMapIter(self.dense.iter())
    }
}

impl<V> FromIterator<(NodeId, V)> for SlotNodeMap<V> {
    fn from_iter<T: IntoIterator<Item = (NodeId, V)>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let (lo, _) = iter.size_hint();
        let mut map = Self::with_capacity(lo);
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl<V> Extend<(NodeId, V)> for SlotNodeMap<V> {
    fn extend<T: IntoIterator<Item = (NodeId, V)>>(&mut self, iter: T) {
        let iter = iter.into_iter();
        let (lo, _) = iter.size_hint();
        self.reserve(lo);
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

/// Dense sparse-set keyed by [`NodeId`], O(1) lookup and O(1) clear.
#[derive(Clone, Debug, Default)]
pub(crate) struct SlotNodeSet {
    sparse: Vec<u32>,
    dense: Vec<NodeId>,
}

impl SlotNodeSet {
    #[inline]
    pub(crate) fn contains(&self, k: &NodeId) -> bool {
        let Some(&i) = self.sparse.get(k.idx as usize) else { return false };
        self.dense.get(i as usize).is_some_and(|id| *id == *k)
    }

    #[inline]
    pub(crate) fn insert(&mut self, k: NodeId) -> bool {
        let slot = k.idx as usize;
        if slot >= self.sparse.len() {
            self.sparse.resize(slot + 1, u32::MAX);
        }
        let i = self.sparse[slot] as usize;
        if self.dense.get(i).is_some_and(|id| *id == k) {
            return false;
        }
        self.sparse[slot] = self.dense.len() as u32;
        self.dense.push(k);
        true
    }
}

/// Compact inline-capable stacking-order key (avoids `Rc<[PaintEntry]>` heap
/// allocation for the common <= 4 stacking-entry depth).
#[derive(Clone, Debug)]
pub(crate) enum PaintKey {
    Inline { len: u8, buf: [PaintEntry; 4] },
    Heap(Rc<[PaintEntry]>),
}

impl Default for PaintKey {
    #[inline]
    fn default() -> Self {
        PaintKey::Inline { len: 0, buf: [(0, 0, 0); 4] }
    }
}

impl Deref for PaintKey {
    type Target = [PaintEntry];
    #[inline]
    fn deref(&self) -> &[PaintEntry] {
        match self {
            PaintKey::Inline { len, buf } => &buf[..*len as usize],
            PaintKey::Heap(rc) => rc,
        }
    }
}

impl PartialEq for PaintKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for PaintKey {}

impl PartialOrd for PaintKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PaintKey {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (**self).cmp(&**other)
    }
}

impl PaintKey {
    #[inline]
    pub(crate) fn from_slice(entries: &[PaintEntry]) -> Self {
        if entries.len() <= 4 {
            let mut buf = [(0, 0, 0); 4];
            buf[..entries.len()].copy_from_slice(entries);
            PaintKey::Inline { len: entries.len() as u8, buf }
        } else {
            PaintKey::Heap(Rc::from(entries))
        }
    }

    #[inline]
    pub(crate) fn push_entry(&self, extra: PaintEntry) -> Self {
        let base: &[PaintEntry] = self;
        if base.len() < 4 {
            let mut buf = [(0, 0, 0); 4];
            buf[..base.len()].copy_from_slice(base);
            buf[base.len()] = extra;
            PaintKey::Inline { len: (base.len() + 1) as u8, buf }
        } else {
            let mut vec = Vec::with_capacity(base.len() + 1);
            vec.extend_from_slice(base);
            vec.push(extra);
            PaintKey::Heap(vec.into())
        }
    }

    #[inline]
    pub(crate) fn with_extra(&self, a: Option<PaintEntry>, b: Option<PaintEntry>, tail: PaintEntry) -> Self {
        let base: &[PaintEntry] = self;
        let total = base.len() + usize::from(a.is_some()) + usize::from(b.is_some()) + 1;
        if total <= 4 {
            let mut buf = [(0, 0, 0); 4];
            buf[..base.len()].copy_from_slice(base);
            let mut i = base.len();
            if let Some(e) = a {
                buf[i] = e;
                i += 1;
            }
            if let Some(e) = b {
                buf[i] = e;
                i += 1;
            }
            buf[i] = tail;
            PaintKey::Inline { len: (i + 1) as u8, buf }
        } else {
            let mut vec = Vec::with_capacity(total);
            vec.extend_from_slice(base);
            if let Some(e) = a {
                vec.push(e);
            }
            if let Some(e) = b {
                vec.push(e);
            }
            vec.push(tail);
            PaintKey::Heap(vec.into())
        }
    }
}

/// An element's `position`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoxPosition {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// Sides of a box: top, right, bottom, left.
pub const TOP: usize = 0;
pub const RIGHT: usize = 1;
pub const BOTTOM: usize = 2;
pub const LEFT: usize = 3;

/// One element's boxes from the external engine (document CSS px).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExternalBox {
    /// Border box.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Padding box size (`clientWidth/Height`).
    pub client_width: f64,
    pub client_height: f64,
    /// `scrollWidth/Height`.
    pub scroll_width: f64,
    pub scroll_height: f64,
    /// Whether its scroll origin is at the end of the horizontal and the vertical axis (a
    /// right-to-left or reversed flex scroll container): it scrolls to negative offsets there.
    pub scroll_reversed: [bool; 2],
    /// Inside (or itself) a `position: fixed` box (then viewport coordinates).
    pub fixed: bool,
    /// Border and padding widths ([`TOP`], [`RIGHT`], [`BOTTOM`], [`LEFT`]).
    pub border: [f64; 4],
    pub padding: [f64; 4],
    pub position: BoxPosition,
    /// Discarded by a line clamp: laid out, not painted, not hit.
    pub hidden: bool,
    /// The border box's origin with no CSS transform applied, when a transform moves it
    /// (`offsetLeft`/`offsetTop` ignore transforms).
    pub layout_origin: Option<[f64; 2]>,
    /// A flex or grid container whose items paint with the inline content of its painter, its own
    /// box with the block backgrounds (the engine's paint phases; hit testing follows them).
    pub items_in_phases: bool,
}

/// One word of a text node on a line (document CSS px).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalWord {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub fixed: bool,
    pub vertical_edges: bool,
    /// UTF-16 offsets and their document coordinate on the physical inline axis.
    pub edges: Vec<(u32, f64)>,
}

/// A `position: sticky` element's inputs (its box is laid out as if static).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExternalSticky {
    /// [`TOP`], [`RIGHT`], [`BOTTOM`], [`LEFT`] insets: px plus a fraction
    /// of the scrollport (`None`: auto).
    pub insets: [Option<(f64, f64)>; 4],
    /// Its containing block's content box (x, y, width, height), document
    /// coordinates: the box never leaves it.
    pub limit: Option<(f64, f64, f64, f64)>,
    /// The [`crate::snapshot::render_key`] of its containing block's element:
    /// the sticky boxes holding that element move the limit with them.
    pub cb: Option<u64>,
}

/// The whole document's boxes as the external engine laid it out, keyed
/// by [`crate::snapshot::render_key`] (the words: [`GeometrySource::text_words`]).
#[derive(Clone, Debug, Default)]
pub struct ExternalGeometry {
    /// Element boxes in tree order.
    pub boxes: Vec<(u64, ExternalBox)>,
    pub sticky: Vec<(u64, ExternalSticky)>,
    /// Scroll size (at least the viewport).
    pub document_width: f64,
    pub document_height: f64,
}

/// Generated box identified by the renderer for an already selected DOM owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeneratedHit { Before, After, Marker, BeforeMarker, AfterMarker, InterestButton, ScrollButton(u8), ScrollMarker, ScrollMarkerGroup, Backdrop, PickerSelect, ViewTransition(String) }

impl GeneratedHit {
    /// The common pseudo ancestor for a press and release on the same DOM owner.
    pub fn common(self, other: Self) -> Option<Self> {
        use GeneratedHit::*;
        match (self, other) {
            (a, b) if a == b => Some(a),
            (Before, BeforeMarker) | (BeforeMarker, Before) => Some(Before),
            (After, AfterMarker) | (AfterMarker, After) => Some(After),
            (ViewTransition(_), ViewTransition(_)) => Some(ViewTransition("::view-transition".into())),
            _ => None,
        }
    }

    pub fn selectors(&self) -> (&str, bool) {
        use GeneratedHit::*;
        match self {
            Before => ("::before", false), BeforeMarker => ("::before", true),
            After => ("::after", false), AfterMarker => ("::after", true), Marker => ("::marker", false),
            InterestButton => ("::interest-button", false),
            ScrollButton(0) => ("::scroll-button(block-start)", false),
            ScrollButton(1) => ("::scroll-button(inline-start)", false),
            ScrollButton(2) => ("::scroll-button(inline-end)", false),
            ScrollButton(_) => ("::scroll-button(block-end)", false),
            ScrollMarker => ("::scroll-marker", false),
            ScrollMarkerGroup => ("::scroll-marker-group", false),
            Backdrop => ("::backdrop", false),
            PickerSelect => ("::picker(select)", false),
            ViewTransition(sel) => (sel.as_str(), false),
        }
    }
}

/// A viewport point to hit-test ([`GeometrySource::hit_candidates`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitProbe {
    pub x: f64,
    pub y: f64,
    /// Only `y` counts (WebDriver's vertical hit test).
    pub ignore_x: bool,
    /// The window scroll offset: a box outside every `position: fixed` box
    /// lies at the point plus it in document coordinates.
    pub window_scroll: (f64, f64),
}

/// One element [`GeometrySource::hit_candidates`] reports: a candidate
/// (`hit`: its box may hold the point) or an ancestor of one, with its box
/// and its place in tree order among the reported elements.
#[derive(Clone, Debug, PartialEq)]
pub struct HitVisit {
    pub key: u64,
    pub order: u32,
    pub bounds: ExternalBox,
    pub hit: bool,
}

/// An element's CSS boxes as quads (CDP `DOM.getBoxModel` and
/// `getContentQuads`), document CSS px (viewport ones inside a fixed box).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalQuads {
    /// The border box as four points (x, y), clockwise from its top-left
    /// corner, after the transforms of the element and its containing
    /// blocks.
    pub border: [f64; 8],
    /// Whether a transform other than a translation applies (else `border`
    /// is the element's axis-aligned box).
    pub transformed: bool,
    /// Border, padding and margin widths ([`TOP`], [`RIGHT`], [`BOTTOM`],
    /// [`LEFT`]), in the element's own (untransformed) space.
    pub border_widths: [f64; 4],
    pub padding: [f64; 4],
    pub margin: [f64; 4],
    /// The untransformed border box size (`offsetWidth`/`offsetHeight`).
    pub width: f64,
    pub height: f64,
    /// One border-box quad per line fragment of an inline box laid out over
    /// several lines (empty for other boxes).
    pub fragments: Vec<[f64; 8]>,
    pub fixed: bool,
}

/// pyro: a hit test point against a box under a transform ([`GeometrySource::hit_plane`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitPlane {
    /// The point maps back into the border box through the inverse of the box's transforms, in
    /// front of the viewer, and the box is not hidden by a 3D transform.
    pub inside: bool,
    /// A plane of a 3D rendering context: the key of the context's root and the plane's depth at
    /// the point (greater: nearer the viewer). Planes of one root are ordered by it, not by paint
    /// order.
    pub depth: Option<(u64, f64)>,
}

/// pyro: which shape of an element a hit test asks about ([`GeometrySource::hit_shape`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitShapeKind {
    /// The region its `clip-path` leaves (it clips the element and its descendants).
    ClipPath,
    /// The element's own box as painted: a `border-shape`'s outer edge, or the rounded and
    /// shaped (`corner-shape`) corners of its `border-radius`.
    Own,
    /// What its `border-shape` leaves of the content its `overflow` clips (its descendants).
    Overflow,
}

/// What a sub-resource a geometry source loads is for (the request's
/// destination: its `Accept`, `Sec-Fetch-Dest` and CDP resource type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubresourceKind {
    Image,
    /// An image fetched in CORS mode with credentials only to the same origin ("anonymous", a
    /// `shape-outside` image): a cross-origin response the CORS check does not pass fails.
    CorsImage,
    Font,
    /// An `@import`ed sheet.
    Style,
    /// An external SVG `<use>` resource document (HTML or XML).
    Document,
}

/// pyro: what a sub-resource request of a geometry source carries beyond its URL, as a CSS
/// `url()`'s request URL modifiers ask (CSS Values 5 § 4.5.4); the defaults are a sub-resource's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SubresourceOptions {
    /// `anonymous` or `use-credentials`: the request's mode is "cors", with those credentials.
    pub crossorigin: Option<String>,
    /// Integrity metadata: a response whose body matches none of it fails.
    pub integrity: Option<String>,
    /// The request's referrer (the style sheet a `url()` was written in); `None`: the document.
    pub referrer: Option<String>,
    /// The request's referrer policy keyword; `None`: the document's.
    pub referrer_policy: Option<String>,
}

/// pyro: the one key of a layout body ([`SubresourceBodies`]): the requesting DOCUMENT (its
/// client: frame id and loader id, so per document, which subsumes its origin, cookie state and
/// sandboxing) and the whole request (URL, mode and credentials, integrity metadata, referrer,
/// referrer policy). Nothing is stored or looked up by a bare URL; documents share nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LayoutBodyKey {
    document: String,
    url: String,
    options: SubresourceOptions,
    /// What the response is used as (an image's CORS mode is in `options`).
    destination: SubresourceKind,
}

impl LayoutBodyKey {
    /// The ONE constructor: `url` fetched with `options` as `destination` for the document
    /// `document` (its client), as the request was (or is) sent.
    pub fn new(document: &str, url: &str, options: &SubresourceOptions, destination: SubresourceKind) -> Self {
        let destination = match destination {
            SubresourceKind::CorsImage => SubresourceKind::Image,
            other => other,
        };
        let mut options = options.clone();
        // pyro: a font is one body per document and URL, whichever style sheet's `@font-face`
        // asked for it: its request carries that sheet as referrer under its policy, which the
        // request makes and the key leaves out; its crossorigin and integrity stay (they are
        // other requests with other outcomes), and the page's font lookups, `font_load` and
        // `font_bytes`, name them.
        if destination == SubresourceKind::Font {
            options.referrer = None;
            options.referrer_policy = None;
        }
        LayoutBodyKey { document: document.to_owned(), url: url.to_owned(), options, destination }
    }
    pub fn document(&self) -> &str {
        &self.document
    }
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn options(&self) -> &SubresourceOptions {
        &self.options
    }
}

/// pyro: a layout body: the response's bytes, its URL after redirects, its tainting and its
/// status, written together once its checks (status, CORS, integrity) passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutBody {
    pub image_lease: Option<std::sync::Arc<pyro_raster::SourceLease>>,
    pub bytes: std::sync::Arc<Vec<u8>>,
    pub final_url: String,
    /// The response's tainting is "opaque" (a no-cors response of another origin, or one whose
    /// redirect chain went through one).
    pub opaque: bool,
    pub status: u16,
    /// pyro: the `Referrer-Policy` it was served with (a style sheet's requests follow it).
    pub referrer_policy: Option<String>,
    /// pyro: the `Content-DPR` header value as `f32::to_bits()`, if present.
    pub content_dpr_bits: Option<u32>,
}

impl LayoutBody {
    /// A body of a response that is not the network's (a `data:` URL, a local file) at `url`.
    pub fn local(url: &str, bytes: Vec<u8>) -> Self {
        LayoutBody {
            image_lease: None,
            bytes: std::sync::Arc::new(bytes),
            final_url: url.to_owned(),
            opaque: false,
            status: 200,
            referrer_policy: None,
            content_dpr_bits: None,
        }
    }

    pub fn content_dpr(&self) -> Option<f32> {
        self.content_dpr_bits.map(f32::from_bits)
    }
}

/// How a document's geometry source reaches the network for what it lays the
/// document out with (images, fonts, imported sheets): the embedder's loader
/// for that document ([`crate::layout::Layout::set_subresource_loader`]), which
/// sends each request as the document's own sub-resource requests go, through
/// its browser context (proxy, user agent, cookies, extra headers, offline
/// state, interception). A geometry source without one loads nothing from the
/// network.
pub trait SubresourceLoader: Send + Sync {
    /// Starts loading `url` as `options` say (a CSS `url()`'s request URL modifiers) for what
    /// `kind` says it is used as. `done` gets the response (bytes, final URL, tainting, status)
    /// once it passed its checks (a 2xx status, CORS, integrity), or why there is none, on any
    /// thread. A loader that can no longer send the request (its document is gone) drops `done`
    /// without calling it.
    /// pyro: `document` is the client the request is for (this document's, or a frame document's
    /// of the same page that this geometry renders): the loader sends it as that document's
    /// request, or not at all when that is no live document of the page.
    fn load(
        &self,
        document: &str,
        url: String,
        kind: SubresourceKind,
        options: &SubresourceOptions,
        done: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>,
    );
    /// The store this document's bodies are kept in ([`SubresourceBodies`]).
    fn bodies(&self) -> &std::sync::Arc<SubresourceBodies>;
    /// pyro: this document (its client), which every key of its bodies names ([`LayoutBodyKey`]).
    fn document(&self) -> String;
    /// pyro: this document's layout asked for the font of `key`.
    fn font_asked(&self, _key: &LayoutBodyKey) {}
    /// pyro: the fonts this document's layout asked for ([`Self::font_asked`]), `None` when the
    /// loader does not keep track (then every font in flight for the document counts).
    fn asked_fonts(&self) -> Option<Vec<LayoutBodyKey>> {
        None
    }
    /// pyro: this document's layout asked for the CSS image of `key`.
    fn image_asked(&self, _key: &LayoutBodyKey) {}
    /// pyro: the CSS images this document's layout asked for ([`Self::image_asked`]), `None` when
    /// the loader does not keep track.
    fn asked_images(&self) -> Option<Vec<LayoutBodyKey>> {
        None
    }
}

/// pyro: what a document's layout did with a font request (one request key: the document, the
/// font's URL, its options): [`SubresourceBodies::font_load`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontLoad {
    /// Its layout never asked for it.
    NotAsked,
    /// Asked for and not answered yet (sent or about to be).
    Loading,
    Loaded,
    Failed,
}

/// pyro: a slot of the store: a load in flight, its body, or its failure (the document's layout
/// did fetch it: a capture waits for it as for one with a body, and it is not asked again).
#[derive(Clone)]
enum Slot {
    Pending(u64),
    Ready(std::sync::Arc<LayoutBody>),
    Failed { blocked: bool },
}

#[derive(Default)]
struct BodySlots {
    budgets: std::collections::HashMap<String, pyro_raster::PageRasters>,
    images: indexmap::IndexMap<LayoutBodyKey, ImageSlot>,
    bytes: usize,
    other: std::collections::HashMap<LayoutBodyKey, Slot>,
}

struct ImageSlot {
    state: Slot,
    dispatched: Option<(Option<String>, String)>,
}

impl ImageSlot {
    fn cost(&self, key: &LayoutBodyKey) -> usize {
        BodySlots::cost(key, &self.state) + self.dispatched.as_ref().map_or(0, |(source, policy)| {
            source.as_ref().map_or(0, String::capacity) + policy.capacity()
        })
    }
}

impl BodySlots {
    const IMAGE_BYTES: usize = 16 << 20;
    const IMAGE_ENTRIES: usize = 256;

    fn cost(key: &LayoutBodyKey, slot: &Slot) -> usize {
        let options = &key.options;
        key.document.capacity() + key.url.capacity() + [&options.crossorigin, &options.integrity, &options.referrer, &options.referrer_policy]
            .into_iter().flatten().map(String::capacity).sum::<usize>() + match slot {
                Slot::Ready(body) => body.bytes.capacity() + body.final_url.capacity() + body.referrer_policy.as_ref().map_or(0, String::capacity),
                _ => 0,
            }
    }

    fn get(&self, key: &LayoutBodyKey) -> Option<&Slot> {
        if key.destination == SubresourceKind::Image { self.images.get(key).map(|image| &image.state) } else { self.other.get(key) }
    }

    fn remove(&mut self, key: &LayoutBodyKey) -> Option<Slot> {
        if key.destination != SubresourceKind::Image { return self.other.remove(key); }
        let (key, slot) = self.images.shift_remove_entry(key)?;
        self.bytes -= slot.cost(&key);
        Some(slot.state)
    }

    fn insert(&mut self, key: LayoutBodyKey, mut slot: Slot) {
        if key.destination != SubresourceKind::Image { self.other.insert(key, slot); return; }
        if let (Slot::Ready(body), Some(page)) = (&mut slot, self.budgets.get(&key.document)) {
            match page.retain_source(body.bytes.clone()) {
                Ok(lease) => std::sync::Arc::make_mut(body).image_lease = Some(lease),
                Err(_) => slot = Slot::Failed { blocked: false },
            }
        }
        let dispatched = self.images.shift_remove_entry(&key).and_then(|(old, slot)| {
            self.bytes -= slot.cost(&old);
            slot.dispatched
        });
        self.insert_image(key, ImageSlot { state: slot, dispatched });
    }

    /// Keeps `key`'s image, within its document's share: at most `IMAGE_ENTRIES` images and
    /// `IMAGE_BYTES` per document, its oldest going first. A store serves every context with the
    /// same network identity (`Browser::layout_bodies_for`), so a bound over all of them would let
    /// one document's images evict another's (a page's ready body gone before its screenshot).
    fn insert_image(&mut self, key: LayoutBodyKey, mut slot: ImageSlot) {
        if slot.cost(&key) > Self::IMAGE_BYTES { slot.state = Slot::Failed { blocked: false }; }
        let cost = slot.cost(&key);
        if cost > Self::IMAGE_BYTES { return; }
        let (mut count, mut bytes) = self.images.iter().filter(|(k, _)| k.document == key.document)
            .fold((0usize, 0usize), |(count, bytes), (k, slot)| (count + 1, bytes + slot.cost(k)));
        while count >= Self::IMAGE_ENTRIES || bytes > Self::IMAGE_BYTES - cost {
            let Some(index) = self.images.iter().position(|(k, _)| k.document == key.document) else { break };
            let (old, slot) = self.images.shift_remove_index(index).unwrap();
            let freed = slot.cost(&old);
            self.bytes -= freed;
            (count, bytes) = (count - 1, bytes - freed);
        }
        self.images.insert(key, slot);
        self.bytes += cost;
    }
}

/// Sub-resource bodies loaded for documents' layouts (and the screenshots of them), each the
/// requesting document's alone ([`LayoutBodyKey`]). The only API: [`Self::get`],
/// [`Self::start`], [`Self::finish`], [`Self::fail`], [`Self::pending`].
#[derive(Default)]
pub struct SubresourceBodies {
    defaults: std::sync::Mutex<std::collections::HashMap<String, (String, &'static str)>>,
    policy_revision: std::sync::atomic::AtomicU64,
    next_request: std::sync::atomic::AtomicU64,
    slots: std::sync::Mutex<BodySlots>,
    arrivals: std::sync::atomic::AtomicU64,
    /// pyro: when each body arrived and when its document first needed it: one timeline for a
    /// document's layout and its screenshots ([`Self::late`], `font-display: optional`).
    came: std::sync::Mutex<std::collections::HashMap<LayoutBodyKey, std::time::Instant>>,
    needed: std::sync::Mutex<std::collections::HashMap<LayoutBodyKey, std::time::Instant>>,
}

fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl SubresourceBodies {
    pub(crate) fn bind_raster_budget(&self, client: &str, page: pyro_raster::PageRasters) {
        locked(&self.slots).budgets.insert(client.to_owned(), page);
    }
    pub(crate) fn set_image_defaults(&self, document: &str, source: &str, policy: &'static str) {
        let mut defaults = locked(&self.defaults);
        if defaults.get(document).is_some_and(|(old, token)| old == source && *token == policy) { return; }
        if defaults.insert(document.to_owned(), (source.to_owned(), policy)).is_some() {
            self.retain_images(document, |_| false);
            self.policy_revision.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.arrived();
        }
    }

    pub fn policy_revision(&self) -> u64 { self.policy_revision.load(std::sync::atomic::Ordering::Relaxed) }

    pub fn effective_key(&self, mut key: LayoutBodyKey) -> LayoutBodyKey {
        if key.destination == SubresourceKind::Image {
            if let Some((source, policy)) = locked(&self.defaults).get(&key.document) {
                key.options.referrer.get_or_insert_with(|| source.clone());
                key.options.referrer_policy.get_or_insert_with(|| (*policy).to_owned());
            }
        }
        key
    }
    pub fn image_dispatched(&self, key: &LayoutBodyKey, source: Option<String>, policy: String) {
        let mut slots = locked(&self.slots);
        if let Some((key, mut slot)) = slots.images.shift_remove_entry(key) {
            slots.bytes -= slot.cost(&key);
            slot.dispatched = Some((source, policy));
            slots.insert_image(key, slot);
        }
    }

    pub fn dispatched_images(&self, document: &str, url: &str) -> Vec<(LayoutBodyKey, Option<String>, String)> {
        locked(&self.slots).images.iter().filter(|(key, _)| key.document == document && key.url == url)
            .filter_map(|(key, slot)| slot.dispatched.as_ref().map(|(source, policy)| (key.clone(), source.clone(), policy.clone())))
            .collect()
    }
    pub fn has_images(&self) -> bool {
        !locked(&self.slots).images.is_empty()
    }

    pub fn retain_images(&self, document: &str, keep: impl Fn(&LayoutBodyKey) -> bool) {
        let mut slots = locked(&self.slots);
        let BodySlots { bytes, images, .. } = &mut *slots;
        images.retain(|key, slot| {
            if key.document != document || keep(key) { return true; }
            *bytes -= slot.cost(key);
            false
        });
    }

    pub fn pending_images(&self, document: &str) -> Vec<LayoutBodyKey> {
        locked(&self.slots).images.iter().filter(|(key, slot)| key.document == document && matches!(slot.state, Slot::Pending(_))).map(|(key, _)| key.clone()).collect()
    }
    pub fn invalidate_image(&self, key: &LayoutBodyKey) {
        if key.destination == SubresourceKind::Image && locked(&self.slots).remove(key).is_some() {
            self.arrived();
        }
    }

    pub fn refresh_image(&self, key: &LayoutBodyKey, body: Option<LayoutBody>) -> bool {
        if key.destination != SubresourceKind::Image || key.options.integrity.is_some() {
            return false;
        }
        let mut slots = locked(&self.slots);
        let Some(slot) = slots.get(key) else { return false };
        match body {
            Some(body) => slots.insert(key.clone(), Slot::Ready(std::sync::Arc::new(body))),
            None if matches!(slot, Slot::Pending(_)) => return false,
            None => { slots.remove(key); }
        }
        drop(slots);
        self.arrived();
        true
    }

    /// The body of `key`, once loaded.
    pub fn get(&self, key: &LayoutBodyKey) -> Option<std::sync::Arc<LayoutBody>> {
        match locked(&self.slots).get(key) {
            Some(Slot::Ready(body)) => Some(body.clone()),
            _ => None,
        }
    }

    /// Whether a load of `key` is in flight.
    pub fn pending(&self, key: &LayoutBodyKey) -> bool {
        matches!(locked(&self.slots).get(key), Some(Slot::Pending(_)))
    }

    /// Whether `key` has a body, a load in flight or a failed load (its document fetched it).
    pub fn known(&self, key: &LayoutBodyKey) -> bool {
        locked(&self.slots).get(key).is_some()
    }

    /// Marks a load of `key` in flight: `false` when one is, or its body or failure is here,
    /// already.
    pub fn start(&self, key: &LayoutBodyKey) -> bool {
        self.start_request(key).is_some()
    }

    pub fn start_request(&self, key: &LayoutBodyKey) -> Option<u64> {
        let mut slots = locked(&self.slots);
        if slots.get(key).is_some() {
            return None;
        }
        let generation = self.next_request.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        slots.insert(key.clone(), Slot::Pending(generation));
        slots.get(key).map(|_| generation)
    }

    /// `key`'s response arrived and passed its checks: its body, final URL, tainting and status,
    /// written together. The document's layout lays out again.
    pub fn finish(&self, key: LayoutBodyKey, body: LayoutBody) {
        self.finish_request(key, body, None);
    }

    pub fn finish_request(&self, key: LayoutBodyKey, body: LayoutBody, generation: Option<u64>) {
        if body.bytes.is_empty() {
            return self.fail_request(&key, generation);
        }
        // pyro: only into the slot of a load in flight (`start`): a document forgotten since, or a
        // load nobody started, writes nothing.
        {
            let mut slots = locked(&self.slots);
            if !matches!(slots.get(&key), Some(Slot::Pending(id)) if generation.is_none_or(|expected| expected == *id)) {
                return;
            }
            slots.insert(key.clone(), Slot::Ready(std::sync::Arc::new(body)));
        }
        if key.destination == SubresourceKind::Font {
            locked(&self.came).entry(key).or_insert_with(std::time::Instant::now);
        }
        self.arrived();
    }

    /// `key`'s load failed: recorded as such (not asked again; a capture waits for it); a body
    /// stays.
    pub fn fail(&self, key: &LayoutBodyKey) {
        self.fail_request(key, None);
    }

    pub fn fail_request(&self, key: &LayoutBodyKey, generation: Option<u64>) {
        self.fail_request_with(key, generation, false);
    }

    pub fn fail_blocked_request(&self, key: &LayoutBodyKey, generation: Option<u64>) {
        self.fail_request_with(key, generation, true);
    }

    fn fail_request_with(&self, key: &LayoutBodyKey, generation: Option<u64>, blocked: bool) {
        let transitioned = {
            let mut slots = locked(&self.slots);
            if matches!(slots.get(key), Some(Slot::Pending(id)) if generation.is_none_or(|expected| expected == *id)) {
                slots.insert(key.clone(), Slot::Failed { blocked });
                true
            } else {
                false
            }
        };
        if transitioned {
            self.arrived();
        }
    }

    /// `key`'s load got no answer (its document went first): no longer in flight, nothing kept.
    pub fn abandon(&self, key: &LayoutBodyKey) {
        self.abandon_request(key, None);
    }

    pub fn abandon_request(&self, key: &LayoutBodyKey, generation: Option<u64>) {
        let mut slots = locked(&self.slots);
        if matches!(slots.get(key), Some(Slot::Pending(id)) if generation.is_none_or(|expected| expected == *id)) {
            slots.remove(key);
        }
    }

    /// pyro: the state of the font request `key` of a document whose layout asked for the fonts
    /// `asked` ([`SubresourceLoader::asked_fonts`]): its slot's; with none, asked but not sent yet
    /// (still loading, never confused with a failure), else not asked at all.
    pub fn font_load(&self, key: &LayoutBodyKey, asked: Option<&[LayoutBodyKey]>) -> FontLoad {
        match locked(&self.slots).get(key) {
            Some(Slot::Pending(_)) => FontLoad::Loading,
            Some(Slot::Ready(_)) => FontLoad::Loaded,
            Some(Slot::Failed { .. }) => FontLoad::Failed,
            None if asked.is_some_and(|asked| asked.contains(key)) => FontLoad::Loading,
            None => FontLoad::NotAsked,
        }
    }

    /// pyro: whether `key`'s load failed ([`Self::fail`]).
    pub fn has_failed(&self, key: &LayoutBodyKey) -> bool {
        matches!(locked(&self.slots).get(key), Some(Slot::Failed { .. }))
    }

    /// pyro: whether `key`'s load was blocked by CSP.
    pub fn has_blocked(&self, key: &LayoutBodyKey) -> bool {
        matches!(locked(&self.slots).get(key), Some(Slot::Failed { blocked: true }))
    }

    /// pyro: whether any load in flight for `document` is one `matches` picks.
    pub fn any_pending(&self, document: &str, matches: impl Fn(&LayoutBodyKey) -> bool) -> bool {
        let slots = locked(&self.slots);
        slots.other.iter().chain(slots.images.iter().map(|(k, slot)| (k, &slot.state))).any(|(k, slot)| matches!(slot, Slot::Pending(_)) && k.document == document && matches(k))
    }

    /// pyro: drops what `document` loaded (it is gone: navigated away from, closed); a load still
    /// in flight for it is no longer waited for, and nothing of it serves another document.
    pub fn forget_document(&self, document: &str) {
        locked(&self.defaults).remove(document);
        let mut slots = locked(&self.slots);
        slots.budgets.remove(document);
        slots.other.retain(|k, _| k.document != document);
        slots.images.retain(|k, _| k.document != document);
        slots.bytes = slots.images.iter().map(|(key, slot)| slot.cost(key)).sum();
        locked(&self.came).retain(|k, _| k.document != document);
        locked(&self.needed).retain(|k, _| k.document != document);
    }

    /// A body arrived: the documents laid out without it lay out again.
    pub fn arrived(&self) {
        self.arrivals.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many bodies arrived ([`Self::arrived`]).
    pub fn arrivals(&self) -> u64 {
        self.arrivals.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// pyro: `key`'s document needs its body (now, unless it did before).
    pub fn needed(&self, key: &LayoutBodyKey) {
        if key.destination == SubresourceKind::Font {
            locked(&self.needed).entry(key.clone()).or_insert_with(std::time::Instant::now);
        }
    }

    /// pyro: whether `key`'s body came more than `period` after its document first needed it
    /// (or has not come and that long has passed): a `font-display: optional` font it does not
    /// swap in. `None` when the document never asked for it.
    pub fn late(&self, key: &LayoutBodyKey, period: std::time::Duration) -> Option<bool> {
        let needed = *locked(&self.needed).get(key)?;
        let came = locked(&self.came).get(key).copied();
        Some(came.unwrap_or_else(std::time::Instant::now).saturating_duration_since(needed) > period)
    }
}

#[derive(Clone, Debug)]
pub struct TransitionBox {
    pub name: String,
    pub key: u64,
    pub size: (f64, f64),
    pub transform: [f64; 6],
    pub transform_3d: Option<[f64; 16]>,
    pub ink: [f64; 4],
    pub rgba: Option<std::sync::Arc<Vec<u8>>>,
    pub raster_size: (u32, u32),
    pub group_styles: String,
    pub group_classes: Vec<String>,
    pub containing_group: Option<String>,
    pub children_border: String,
    pub children_border_insets: [f64; 2],
}

#[derive(Clone, Debug)]
pub struct TransitionAllowance {
    pub pixels: u64,
    pub work: u64,
}

pub trait TransitionLease: std::fmt::Debug + Send + Sync {
    fn debit_failure(&self, spent: u64);
}

impl TransitionLease for () {
    fn debit_failure(&self, _: u64) {}
}

#[derive(Debug)]
pub struct TransitionJob {
    pub remaining: std::sync::Mutex<TransitionAllowance>,
    pub lease: std::sync::Arc<dyn TransitionLease>,
}

#[derive(Clone, Debug)]
pub struct TransitionFrame {
    pub document: String,
    pub root: u64,
    pub old: std::sync::Arc<[TransitionBox]>,
    pub new: std::sync::Arc<[TransitionBox]>,
    pub paused: Option<std::sync::Arc<TransitionBox>>,
    pub samples: std::sync::Arc<[(usize, usize, f64)]>,
    pub scripted: std::sync::Arc<[(String, String)]>,
    pub reservation: std::sync::Arc<dyn std::fmt::Debug + Send + Sync>,
    pub job: Option<std::sync::Arc<TransitionJob>>,
}

/// Retained vector scene of a captured drawable element, re-rasterizable at higher scales.
pub trait ElementScene: Send + Sync {
    /// Rasterize the element at `scale` device pixels per CSS px, returning
    /// `(pixel_width, pixel_height, premultiplied_rgba, offset_x_css, offset_y_css)`.
    fn rasterize(&self, scale: f64) -> Option<(u32, u32, Vec<u8>, f64, f64)>;
}

/// HTML-in-Canvas `drawElementImage`: an element painted alone ([`GeometrySource::element_image`]).
#[derive(Clone)]
pub struct ElementImage {
    /// Its border box in CSS px, as laid out (no transform).
    pub width: f64,
    pub height: f64,
    /// Raster origin in CSS px relative to the element's border-box top-left (may be negative when
    /// ink or transforms extend above/left of the border box).
    pub offset_x: f64,
    pub offset_y: f64,
    /// Straight-alpha RGBA pixels.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rgba: Vec<u8>,
    /// The paint may hold content a page must not read back (an image of unknown origin, a
    /// nested document).
    pub taints: bool,
    /// Optional retained vector scene (when painted at `1.0x` with no backdrop) so an
    /// `ElementImage` snapshot can be re-rasterized cleanly when scaled up.
    pub scene: Option<std::sync::Arc<dyn ElementScene>>,
}

impl std::fmt::Debug for ElementImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElementImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("offset_x", &self.offset_x)
            .field("offset_y", &self.offset_y)
            .field("pixel_width", &self.pixel_width)
            .field("pixel_height", &self.pixel_height)
            .field("rgba_len", &self.rgba.len())
            .field("taints", &self.taints)
            .field("has_scene", &self.scene.is_some())
            .finish()
    }
}

/// pyro: which CSS image slot a `paint()` invocation belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaintWorkletSlot {
    Background(usize),
    BorderImage,
    Mask(usize),
}

/// pyro: a computed property value passed to a CSS Paint API `StylePropertyMapReadOnly`.
#[derive(Clone, Debug)]
pub enum PaintWorkletPropValue {
    /// Standard CSS property value serialized as CSS text.
    Standard(String),
    /// Registered custom property components (`(kind, css_text)`), as `registered_value_components` produces.
    Registered(Vec<(&'static str, String)>),
    /// Unregistered custom property value (empty string when unset).
    Custom(String),
}

/// pyro: one `paint(name, args...)` invocation collected from the laid-out document.
#[derive(Clone, Debug)]
pub struct PaintWorkletRequest {
    pub key: u64,
    pub slot: PaintWorkletSlot,
    pub name: String,
    pub arguments: Vec<String>,
    /// Concrete object size in CSS px.
    pub width: f64,
    pub height: f64,
    /// Device pixel ratio.
    pub dpr: f64,
    /// Computed values for the painter's `inputProperties`.
    pub properties: Vec<(String, PaintWorkletPropValue)>,
}

/// pyro: one rendered `paint()` raster bitmap to attach to a `Snapshot`.
#[derive(Clone, Debug)]
pub struct PaintWorkletImage {
    pub key: u64,
    pub slot: PaintWorkletSlot,
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<Vec<u8>>,
}

/// Placed in-flow `grid-lanes` item with track starts and unfragmented local border-box geometry.
#[derive(Clone, Copy, Debug)]
pub struct GridLanesItem {
    pub key: u64,
    pub row_start: u16,
    pub column_start: u16,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The engine laying the document out (Blitz in `render` builds).
pub trait GeometrySource {
    fn set_transition_samples(&self, _root: u64, _values: &[(usize,usize,f64)]) -> bool { true }
    fn set_transition_scripted(&self, _root: u64, _values: &[(String, String)]) -> bool { true }
    fn transition_animation_styles(&self, _root: u64) -> Option<Vec<(usize,String, style::servo_arc::Arc<style::properties::ComputedValues>)>> { Some(Vec::new()) }
    fn set_transition_boxes(&self, _root: u64, _old: &[TransitionBox], _new: &[TransitionBox]) -> bool { true }
    /// The document's resolved `@view-transition` rule (css-view-transitions-2 "resolve the
    /// view transition rule": the last one of the cascade, layers and media applied) as
    /// `(navigation is auto, types)`; `None`: no rule.
    fn view_transition_rule(&self) -> Option<(bool, Vec<String>)> { None }
    fn clear_transition_boxes(&self, _root: u64) {}
    /// Whether the painted subtree can participate in a named view transition.
    fn view_transition_names_valid(&self, _root: u64) -> bool { true }
    /// Whether element `key` can take layout containment (css-contain-2 § 3.2), as the scope of
    /// an element-scoped view transition must.
    fn layout_containment_eligible(&self, _key: u64) -> bool { true }
    fn capture_transition(&self, _root: u64, _old: bool, _pixels: u64, _work: &mut u64) -> Option<Vec<TransitionBox>> { Some(Vec::new()) }
    fn capture_transition_with_frames(
        &self,
        root: u64,
        old: bool,
        pixels: u64,
        work: &mut u64,
        _child_transitions: &[TransitionFrame],
    ) -> Option<Vec<TransitionBox>> {
        self.capture_transition(root, old, pixels, work)
    }
    /// Captures a frozen whole-subtree snapshot of an element transition scope for rendering pause
    /// during its update callback. `Some(None)` when `scope` is the document root or absent.
    fn capture_paused_transition_scope(
        &self,
        _scope: u64,
        _pixels: u64,
        _work: &mut u64,
    ) -> Option<Option<TransitionBox>> {
        Some(None)
    }
    fn update_transition_new_boxes(&self, _root: u64, _old: &[TransitionBox], _new: &[TransitionBox]) -> bool {
        true
    }
    /// Brings the engine's layout up to the document; the other queries
    /// answer from it.
    fn sync(&self, dom: &Dom, layout: &Layout);
    /// Brings the engine's styles up to the document, leaving layout to
    /// the next [`GeometrySource::sync`] ([`GeometrySource::element_style`]
    /// answers from it).
    fn sync_styles(&self, _dom: &Dom, _style: &crate::style::StyleEngine) {}
    /// Cumulative `(style_nanos, layout_nanos)` measured by the geometry engine on this thread.
    fn style_and_layout_nanos(&self) -> (u64, u64) { (0, 0) }
    /// The page scrolled: its scrolled elements' offsets (by key) and the viewport's, which
    /// scroll-driven animations follow.
    fn set_scroll(&self, _elements: Vec<(u64, (f64, f64))>, _viewport: (f64, f64)) {}
    /// The direction of each scroll container's last scroll on each axis (-1 towards the start, 1
    /// towards the end) by key (`u64::MAX`: the viewport), which `scroll-state(scrolled)` follows.
    fn set_scroll_directions(&self, _directions: Vec<(u64, (i8, i8))>) {}
    /// The pointer's client position (`None`: it left the page), which `:hover` on the boxes of
    /// scroll pseudo-elements follows (they are no element for the DOM's hover to name).
    fn set_pointer(&self, _point: Option<(f64, f64)>) {}
    /// The elements that are a scroll container's snap target now, by key, with the axes (x, y)
    /// they are snapped on, which `scroll-state(snapped)` follows.
    fn set_snapped(&self, _snapped: Vec<(u64, (bool, bool))>) {}
    /// The scroll targets now (CSS Overflow 5 § 2.1: the element each scroll container was last
    /// scrolled to, the viewport's under `u64::MAX`), by key, which scroll marker selection follows.
    fn set_scroll_targets(&self, _targets: Vec<(u64, u64)>) {}
    /// The sticky boxes held at an edge by their insets now, by key, with the edges (bit 0 top, 1
    /// right, 2 bottom, 3 left), which `scroll-state(stuck)` follows.
    fn set_stuck(&self, _stuck: Vec<(u64, u8)>) {}
    /// Whether a container was queried for `scroll-state()` as of the last sync (no state of
    /// theirs to tell otherwise).
    fn uses_scroll_state(&self) -> bool {
        false
    }
    /// One element's box as of the last sync (`None`: not rendered).
    fn element_box(&self, key: u64) -> Option<ExternalBox>;
    /// HTML-in-Canvas `drawElementImage`: the element `key` painted alone (its subtree only, its
    /// own transform cancelled, its border box's top left at the origin) as of the last sync, at
    /// `scale` device pixels per CSS px. `None` (the default): no renderer, or no such element
    /// with an area to paint.
    fn element_image(&self, _key: u64, _scale: f64) -> Option<ElementImage> {
        None
    }
    /// HTML-in-Canvas `drawElementImage` with an optional canvas backdrop `(width, height, rgba, dx, dy)`
    /// for elements whose `backdrop-filter` filters the canvas pixels behind them.
    fn element_image_with_backdrop(
        &self,
        key: u64,
        scale: f64,
        _backdrop: Option<(u32, u32, &[u8], f64, f64)>,
    ) -> Option<ElementImage> {
        self.element_image(key, scale)
    }
    /// HTML-in-Canvas: syncs current `<canvas>` bitmaps into the renderer's live mirror before
    /// `element_image` paints a subtree containing a nested `<canvas>`.
    fn set_canvases(&self, _canvases: &[(u64, u32, u32, std::sync::Arc<Vec<u8>>)]) {}
    /// HTML-in-Canvas: syncs the document's image animation clock (ms) into the renderer's live
    /// mirror before `element_image` paints a subtree containing animated images.
    fn set_image_time_ms(&self, _ms: f64) {}
    /// HTML-in-Canvas: syncs document selection and custom highlights into the renderer's live
    /// mirror before `element_image` paints a subtree.
    fn set_selection_and_highlights(
        &self,
        _selection: Option<((u64, u32), (u64, u32))>,
        _highlights: &[(Option<String>, Vec<((u64, u32), (u64, u32))>)],
    ) {}
    fn overflowing_text_hits(&self, _key: u64, _border: [f64; 4]) -> Vec<[f64; 4]> { Vec::new() }
    fn anchor_scroll_shift(&self, _key: u64, _scroll: &dyn Fn(Option<u64>) -> (f64, f64), _sticky: &dyn Fn(u64) -> (f64, f64)) -> (f64, f64) { (0.0, 0.0) }
    /// The engine's resolved value of one element's `property` as of the last sync (`None`: the engine
    /// has none, and the document's own cascade answers). Asked for what only layout knows: a subgrid's
    /// `grid-template-columns`/`-rows` (`subgrid` with each line's names).
    fn resolved_style_value(&self, _key: u64, _property: &str) -> Option<String> {
        None
    }
    /// Resolves a transform using the element's layout box and a possibly
    /// sampled style, without modifying the renderer's stored style.
    fn resolved_transform_value(&self, _key: u64, _property: &str, _style: &style::properties::ComputedValues) -> Option<String> {
        None
    }
    /// Authored text declarations that an editor can carry to another block.
    fn authored_editing_style(&self, _key: u64, _properties: &[&str], _white_space: &str) -> Vec<(&'static str, String)> {
        Vec::new()
    }
    /// Computed CSS geometry declarations on an SVG shape, excluding the
    /// default values that must leave XML presentation attributes in effect.
    fn svg_geometry_properties(&self, _key: u64) -> Vec<(&'static str, String)> {
        Vec::new()
    }
    fn sampled_calc_size(&self, _key: u64, _width: bool, _style: &style::properties::ComputedValues) -> Option<f32> {
        None
    }
    /// One element's boxes as quads as of the last sync (`None`: not
    /// rendered, or the engine does not report them).
    fn element_quads(&self, _key: u64) -> Option<ExternalQuads> {
        None
    }
    /// One view-transition pseudo-element's boxes as quads as of the last sync.
    fn transition_pseudo_quads(&self, _key: u64, _pseudo: &style::selector_parser::PseudoElement) -> Option<ExternalQuads> {
        None
    }
    /// pyro: how a box under a transform answers a hit test at the point `(x, y)` (document CSS
    /// px, where [`Self::element_box`] places the box): see [`HitPlane`]. `None` (the default): no
    /// transform other than a translation applies to the box (or the engine does not report it):
    /// the caller tests its rect.
    fn hit_plane(&self, _key: u64, _x: f64, _y: f64) -> Option<HitPlane> {
        None
    }
    /// pyro: whether the point `(x, y)` (document CSS px, where [`Self::element_box`] places the
    /// box) is inside the shape `kind` of the element, built as it is painted (zoom, reference
    /// boxes, `border-shape`, `corner-shape`, SVG `<clipPath>`), through the inverse of the box's
    /// transforms. `true` (the default) when the element has none, or the engine cannot tell.
    fn hit_shape(&self, _key: u64, _kind: HitShapeKind, _x: f64, _y: f64) -> bool {
        true
    }
    /// Hit regions (document x, y, width, height) when fragmentation restricts the element's
    /// bounds. `None` uses the whole box; an empty list admits no hits.
    fn element_fragments(&self, _key: u64) -> Option<Vec<[f64; 4]>> {
        None
    }
    /// Whether any box may be split into fragments (as of the last sync).
    fn has_fragmented_boxes(&self) -> bool {
        false
    }
    /// Whether a `@container` condition prelude matches for the element keyed `key`.
    fn container_matches(&self, _key: u64, _condition: &str) -> Option<bool> {
        None
    }
    /// The whole document's boxes as of the last sync.
    fn geometry(&self) -> Option<ExternalGeometry>;
    /// Every word of every text node as of the last sync, in layout order
    /// (`None`: the engine reports none).
    fn text_words(&self) -> Option<Vec<(u64, ExternalWord)>> {
        None
    }
    /// [`GeometrySource::text_words`] for the text nodes below the element
    /// `key` (more words may come; the caller filters), as of the last sync,
    /// in the same order (`None`: the engine reads no part of the document
    /// alone, or `key` is not one of its nodes).
    fn subtree_words(&self, _key: u64) -> Option<Vec<(u64, ExternalWord)>> {
        None
    }
    /// Zero-alloc visitor variant of [`Self::geometry`].
    fn visit_geometry(
        &self,
        on_box: &mut dyn FnMut(u64, ExternalBox),
        on_sticky: &mut dyn FnMut(u64, ExternalSticky),
    ) -> Option<(f64, f64)> {
        let g = self.geometry()?;
        for (k, b) in g.boxes {
            on_box(k, b);
        }
        for (k, s) in g.sticky {
            on_sticky(k, s);
        }
        Some((g.document_width, g.document_height))
    }
    /// Zero-alloc visitor variant of [`Self::text_words`] / [`Self::subtree_words`].
    fn visit_words(
        &self,
        within: Option<u64>,
        on_word: &mut dyn FnMut(u64, ExternalWord),
    ) -> Option<()> {
        let words = match within {
            Some(key) => self.subtree_words(key)?,
            None => self.text_words()?,
        };
        for (k, w) in words {
            on_word(k, w);
        }
        Some(())
    }
    /// The `position: sticky` elements as of the last sync, with their
    /// inputs: [`ExternalGeometry::sticky`] without the boxes.
    fn sticky_elements(&self) -> Vec<(u64, ExternalSticky)> {
        self.geometry().map(|g| g.sticky).unwrap_or_default()
    }
    /// The entry of [`Self::sticky_elements`] for one element, if it has one.
    fn sticky_element(&self, key: u64) -> Option<ExternalSticky> {
        self.sticky_elements().into_iter().find(|(k, _)| *k == key).map(|(_, s)| s)
    }
    /// The elements whose box may hold `probe` and their ancestors, in
    /// tree order, from a descent of the engine's tree that skips the
    /// subtrees that cannot hold it (`None`: the engine has no such
    /// descent, and the whole document's boxes are tested). `shifted`: the
    /// keys of the elements this document moves from where the engine laid
    /// them out (scrolled containers, sticky boxes); `offset`: how far any
    /// element's box is moved (document px added to the point), consulted
    /// when `shifted` is not empty. The candidates are a superset: the
    /// caller tests each box itself.
    fn hit_candidates(
        &self,
        _probe: &HitProbe,
        _offset: &dyn Fn(u64) -> (f64, f64),
        _shifted: &[u64],
    ) -> Option<Vec<HitVisit>> {
        None
    }
    /// The document's scroll size as of the last sync.
    fn document_size(&self) -> Option<(f64, f64)>;
    /// pyro: the size of the document's content as of the last sync: its root element's border box
    /// and the overflow it scrolls to, not widened to the viewport (what a responsively embedded
    /// document's iframe takes; css-sizing-4). `None`: the engine does not know it.
    fn document_content_size(&self) -> Option<(f64, f64)> {
        None
    }
    /// pyro: the space the viewport's shown classic scrollbars take (the vertical one's width,
    /// the horizontal one's height) as of the last sync; zero with overlay scrollbars.
    fn viewport_scrollbar_sizes(&self) -> (f64, f64) {
        (0.0, 0.0)
    }
    /// pyro: the viewport's classic scrollbar gutters (left, top, right, bottom; CSS px) as of the
    /// last sync, `None` when it has none: a point in them hits the root element.
    fn viewport_gutters(&self) -> Option<[f64; 4]> {
        None
    }
    /// Whether any element is `position: sticky` (as of the last sync).
    fn has_sticky(&self) -> bool;
    /// The document's URL (relative sub-resources resolve against it).
    fn set_base_url(&self, _url: &str) {}
    /// The document's network, for the sub-resources it is laid out with
    /// (see [`SubresourceLoader`]).
    fn set_subresource_loader(&self, _loader: std::sync::Arc<dyn SubresourceLoader>) {}
    /// The source itself (its owner reaches its engine's document).
    fn as_any(&self) -> &dyn std::any::Any;
    /// Whether the source answers now (else nothing is laid out).
    fn active(&self) -> bool {
        true
    }
    /// Whether a style rule of the engine's sheets depends on `:active`
    /// (as of the last sync); true when the engine cannot tell.
    fn styles_depend_on_active(&self) -> bool {
        true
    }
    /// Whether the engine must sync again although the document did not
    /// change (a sub-resource it laid out without arrived since).
    fn stale(&self) -> bool {
        false
    }
    /// pyro: whether a geometry query must sync although the document did not change: `stale`, or
    /// state that only a full sync (layout) settles, which a style-only sync leaves (told scroll
    /// offsets a layout has not seen).
    fn layout_stale(&self) -> bool {
        self.stale()
    }
    /// pyro: whether the document's screen layout itself is out of date with its own state
    /// (arrived sub-resources or scroll offsets), excluding lazy post-PDF viewport restores that
    /// do not alter screen geometry.
    fn screen_layout_stale(&self) -> bool {
        self.layout_stale()
    }
    /// Monotonic counter bumped only when laid-out box geometry changed (0 if unsupported).
    fn geometry_generation(&self) -> u64 {
        0
    }
    /// pyro: whether a web font the engine asked its network for has not arrived yet
    /// (`document.fonts`: `status`, `ready`).
    fn fonts_pending(&self) -> bool {
        false
    }
    /// pyro: whether a CSS image (a background, mask, border, list or shape image) the engine's
    /// layout asked its network for has not arrived yet: the document's `load` waits for it, as
    /// Chrome's style resolution starts those fetches and they delay `load`.
    fn images_pending(&self) -> bool {
        false
    }
    /// pyro: what the engine's layout did with this document's request for the font at `url`
    /// (by its request key, never by URL alone), `None` when the engine loads no fonts.
    /// pyro: `crossorigin` and `integrity` are the face's `url()` modifiers: the request is theirs.
    fn font_load(&self, _url: &str, _crossorigin: Option<&str>, _integrity: Option<&str>) -> Option<FontLoad> {
        None
    }
    /// pyro: the bytes of this document's font at `url` once its layout loaded them (the same
    /// request as [`Self::font_load`]'s), `None` before, on failure, for an opaque response, or
    /// when the engine loads no fonts. Canvas text draws with the document's web fonts.
    fn font_bytes(&self, _url: &str, _crossorigin: Option<&str>, _integrity: Option<&str>) -> Option<std::sync::Arc<Vec<u8>>> {
        None
    }
    /// One element's computed style as of the last sync (`None`: the engine
    /// has none for it, and the document's own cascade answers).
    fn element_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// One element's computed style with forced colors suppressed (for CSS Typed OM).
    fn element_unforced_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// Whether SVG `<filter>` `key` or any descendant has a `:visited` `flood-color`
    /// or `lighting-color` that differs from its unvisited value.
    fn svg_filter_visited_differs(&self, _key: u64) -> Option<bool> {
        None
    }
    fn generated_hit(&self, _owner: u64, _x: f64, _y: f64) -> Option<GeneratedHit> { None }

    fn flex_reading_positions(&self, _owner: u64) -> Vec<(u64, usize, usize)> { Vec::new() }

    fn grid_item_starts(&self, _owner: u64) -> Vec<(u64, u16, u16)> { Vec::new() }

    fn grid_lanes_items(&self, _owner: u64) -> Vec<GridLanesItem> { Vec::new() }

    fn fieldset_legend_extra(&self, _owner: u64) -> f64 { 0.0 }

    fn css_animation_frames(&self, _key: u64, _name: &str) -> Option<Vec<crate::animation::CssKeyframeStep>> { None }

    /// The keyframes of `name` on the view-transition pseudo-element `pseudo` (as script spells it) of the transition rooted at `root`.
    fn transition_animation_frames(&self, _root: u64, _pseudo: &str, _name: &str) -> Option<Vec<crate::animation::CssKeyframeStep>> { None }

    /// Recompute same-element properties with sampled font-size or line-height values.
    fn sampled_font_style(
        &self, _key: u64, _pseudo: Option<&style::selector_parser::PseudoElement>,
        _size: Option<&style::properties::ComputedValues>, _line_height: Option<&style::properties::ComputedValues>,
        _root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<crate::timing::StyleSnapshot> { None }

    /// Recompute `key` (or `pseudo`) with a top-down ancestor chain of transitioning custom properties
    /// and font-relative values.
    fn sampled_transition_style(
        &self, _key: u64, _pseudo: Option<&style::selector_parser::PseudoElement>,
        _custom_chain: &[(u64, Option<style::selector_parser::PseudoElement>, Vec<(String, String, bool)>)],
        _size: Option<&style::properties::ComputedValues>, _line_height: Option<&style::properties::ComputedValues>,
        _root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<crate::timing::StyleSnapshot> { None }

    /// Cascade transition effects on top of `base` at the transitions origin.
    fn cascade_transition_effects(
        &self,
        _key: u64,
        _pseudo: Option<&style::selector_parser::PseudoElement>,
        _base: &style::properties::ComputedValues,
        _effects: &[crate::animation::Effect],
    ) -> Option<crate::timing::StyleSnapshot> { None }

    /// Authored timing values whose computation needs the element or its pseudo-element.
    fn element_timing_style(
        &self, _key: u64, _pseudo: Option<&style::selector_parser::PseudoElement>,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> { None }

    /// One element's starting style (`@starting-style`), as of the last sync (`None`: none applies).
    fn element_starting_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// The starting style of one element's `::before` (`pseudo` 1) or `::after` (2).
    fn element_pseudo_starting_style(
        &self, _key: u64, _pseudo: u8,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// Whether the element is outside every `display: none` subtree of the
    /// rendered tree, from the styles the engine keeps as of the last style
    /// sync (`None`: the engine cannot tell, and the derived
    /// [`crate::style::ComputedStyle`] answers).
    fn element_displayed(&self, _key: u64) -> Option<bool> {
        None
    }
    /// pyro: the column boxes of the multi-column container `key` (border box coordinates: x, y,
    /// width, height); empty for any other element.
    fn column_boxes(&self, _key: u64) -> Vec<[f64; 4]> {
        Vec::new()
    }
    /// pyro: the keys of the scroll containers that snap mandatorily (CSS Scroll Snap 1 § 6.3:
    /// their initial scroll position snaps).
    fn mandatory_snap_containers(&self) -> Vec<u64> {
        Vec::new()
    }
    /// pyro: the keys of the elements styled `scroll-initial-target: nearest`, in tree order (CSS
    /// Scroll Snap 2 § 3: their nearest scroll container starts scrolled to them); empty when no
    /// element was ever styled so, as of the last sync.
    fn initial_scroll_targets(&self) -> Vec<u64> {
        Vec::new()
    }
    /// pyro: the target of the scroll marker at the document point (`x`, `y`): its element's key,
    /// or its multi-column container's and the column's index.
    fn scroll_marker_at(&self, _x: f64, _y: f64) -> Option<(u64, Option<u32>)> {
        None
    }
    /// pyro: the key of the scroll container whose `::scroll-marker-group` holds the marker at the
    /// document point (`x`, `y`).
    fn scroll_marker_group_at(&self, _x: f64, _y: f64) -> Option<u64> {
        None
    }
    /// pyro: the targets (an element's key, and the column's index of a multi-column container) of
    /// the markers of the scroll container `owner`'s group in order, and the index of the active one.
    fn scroll_marker_group_targets(&self, _owner: u64) -> Option<(Vec<Option<(u64, Option<u32>)>>, Option<usize>)> {
        None
    }
    /// pyro: the `::scroll-marker` boxes of `owner`'s group that have `scroll-snap-align` set:
    /// `(target_key, [x, y, width, height], fixed, align, always)`.
    fn scroll_marker_snap_areas(&self, _owner: u64) -> Vec<(u64, [f64; 4], bool, String, bool)> {
        Vec::new()
    }
    /// pyro: the `::scroll-button()` of the element `owner` that the painted hit test finds at the
    /// client point (`x`, `y`), as [`Self::generated_hit`]: the physical direction it scrolls
    /// (`(dx, dy)`, each -1, 0 or 1) and whether it is enabled (`owner` can still scroll that way).
    fn scroll_button_hit(&self, _owner: u64, _x: f64, _y: f64) -> Option<((i8, i8), bool)> {
        None
    }
    /// pyro: the key of the originating element of the `::scroll-button()` that the painted hit
    /// test finds on top at the document point (`x`, `y`): a hit test there answers that element
    /// (CSS Overflow 5 § 2.2). Its box is no element's, so the element-box hit test misses it
    /// where it covers the element's content or another element.
    fn scroll_button_owner_at(&self, _x: f64, _y: f64) -> Option<u64> {
        None
    }
    /// pyro: the key of the nearest DOM element owning an outside `::marker` at document point
    /// `(x, y)`.
    fn list_marker_owner_at(&self, _x: f64, _y: f64) -> Option<u64> {
        None
    }
    /// pyro: the key of the originating element of an `::interest-button` at document point
    /// `(x, y)`.
    fn interest_button_owner_at(&self, _x: f64, _y: f64) -> Option<u64> {
        None
    }
    /// pyro: whether an element was ever styled with a `scroll-snap-type`, as of the last sync
    /// (no snapping to look for otherwise).
    fn uses_scroll_snap(&self) -> bool {
        false
    }
    /// pyro: whether an element was ever styled `scroll-initial-target: nearest`, as of the last
    /// sync (no initial scroll target to look for otherwise).
    fn uses_scroll_initial_target(&self) -> bool {
        false
    }
    /// pyro: the keys of the elements whose `::scroll-marker-group` scrolled to keep its active
    /// marker in view since the last call.
    fn take_scroll_group_moves(&self) -> Vec<u64> {
        Vec::new()
    }
    /// pyro: the elements whose used `anchor()`/`anchor-size()` values changed since the last
    /// call, by key, with their px then and now, by slot: `left`, `right`, `top`, `bottom`,
    /// `width`, `height`, `min-width`, `min-height`, `max-width`, `max-height` (`None`: not an
    /// anchor value, or not resolved). CSS transitions of those values start from them, as
    /// Chrome computes `anchor()` to px before it transitions.
    fn take_anchor_evals(&self) -> Vec<(u64, [Option<f32>; 10], [Option<f32>; 10])> {
        Vec::new()
    }
    /// pyro: the used px of the `anchor()`/`anchor-size()` values of the element keyed `key` as
    /// of the last sync, by slot ([`Self::take_anchor_evals`]).
    fn anchor_used(&self, _key: u64) -> Option<[Option<f32>; 10]> {
        None
    }
    /// pyro: the `position-try-fallbacks` style the latest layout chose for `key`, if any.
    fn rendered_try_style(&self, _key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// pyro: the keys of elements that currently have an active `position-try-fallbacks` option.
    fn position_try_keys(&self) -> Vec<u64> {
        Vec::new()
    }
    /// The elements whose style was replaced since the last call, by key,
    /// with the style before and after (and 1 or 2 for a change of its `::before` or `::after`, 0
    /// of its own); recorded while the engine's
    /// [`crate::style::StyleEngine::track_style_changes`] is on.
    fn take_style_changes(
        &self,
    ) -> Vec<(u64, u8, style::servo_arc::Arc<style::properties::ComputedValues>, style::servo_arc::Arc<style::properties::ComputedValues>)>
    {
        Vec::new()
    }
    /// The computed style of one element's pseudo-element `pseudo`
    /// (`getComputedStyle(el, pseudo)`) as of the last sync; with
    /// `generated_only`, only a stored style of a pseudo-element its rules
    /// generate.
    /// A script scroll or view progress timeline's state as of the last sync
    /// (`pyro_render::Renderer::timeline_state`): scroll offset, start, end, scroll container key.
    /// `pseudo`: the subject's pseudo-element (2 `::before`, 3 `::after`; 0 the element).
    /// pyro: whether the viewport's horizontal scroll origin is on its right (the principal
    /// writing mode's), as the layout engine's document scrolls; `None`: not known.
    fn viewport_scrolls_leftward(&self) -> Option<bool> {
        None
    }
    /// pyro: renders the contents `content-visibility: auto` skips around the element keyed
    /// `key`, for a query that needs its layout (`scrollIntoView`; CSS Contain 2 § 4.1). Whether
    /// any were skipped (laid out again then).
    fn force_content_visibility(&self, _key: u64) -> bool {
        false
    }
    /// pyro: lays out the contents the `content-visibility: hidden` ancestors of the element keyed
    /// `key` skip, for a geometry query that needs its box (CSS Contain 2 § 4.1, as Chromium
    /// forces a locked subtree's layout); until the next frame, unpainted and unhit. Whether any
    /// were skipped (laid out again then).
    fn force_hidden_contents(&self, _key: u64) -> bool {
        false
    }
    /// pyro: [`Self::force_hidden_contents`] with the element's own `hidden` contents too, for a
    /// query of its scrolling area (`scrollWidth`, `scrollLeft`).
    fn force_own_hidden_contents(&self, _key: u64) -> bool {
        false
    }
    /// pyro: a rendering frame starts: `content-visibility: auto` relevance is determined anew
    /// (what queries forced to render since the last frame no longer is).
    fn content_visibility_frame(&self) {}
    /// pyro: the `content-visibility: auto` elements as of the last sync, by key: whether they
    /// skip their contents, and their last remembered size (logical: inline, block; per axis),
    /// then the other elements a size is remembered for (for the renderer that paints).
    fn content_visibility_state(&self) -> Vec<(u64, bool, [Option<f32>; 2])> {
        Vec::new()
    }
    /// pyro: the `content-visibility: auto` elements whose relevance was determined, as of the
    /// last sync, by key, and whether they skip their contents (`contentvisibilityautostatechange`).
    fn content_visibility_auto_states(&self) -> Vec<(u64, bool)> {
        Vec::new()
    }
    /// pyro: whether the document has a `content-visibility: auto` element (O(1)): without one no
    /// element is in contents `auto` skips, and walks up the ancestors to find out are saved.
    fn has_content_visibility_auto(&self) -> bool {
        false
    }
    /// pyro: whether the document has anchor positioning in use (a named anchor or a popover
    /// anchor), as of the last sync: an anchor's moving transform then moves what is placed by it.
    fn has_anchor_sources(&self) -> bool {
        false
    }
    /// pyro: whether the element keyed `key` skips its contents as of the last sync, because it
    /// is a `content-visibility: auto` element not relevant to the user (`ancestors`: or an
    /// ancestor skips them, `auto` or `hidden`). One lookup, not a scan of the document.
    fn content_visibility_skipped(&self, _key: u64, _ancestors: bool) -> bool {
        false
    }
    /// pyro: whether, as of the last sync, some element may remember a size
    /// (`contain-intrinsic-size: auto`, CSS Sizing 4 § 5.1).
    fn has_remembered_size_candidates(&self) -> bool {
        false
    }
    /// pyro: the rendering update's ResizeObserver step: the elements with
    /// `contain-intrinsic-size: auto` remember their sizes, on the current layout when `synced`
    /// (it is the page's), else at the end of the next one (none is made for them).
    fn record_remembered_sizes(&self, _synced: bool) {}
    fn timeline_state(
        &self,
        _source: Option<u64>,
        _subject: Option<u64>,
        _pseudo: u8,
        _axis: u8,
        _inset: [(u8, f64); 2],
    ) -> Option<(f64, f64, f64, Option<u64>, (f64, f64), f64, f64)> {
        None
    }
    fn named_timeline(
        &self,
        _target: u64,
        _pseudo: u8,
        _name: &str,
    ) -> Option<(u64, u8, bool, String, String)> {
        None
    }
    fn element_pseudo_style(
        &self,
        _key: u64,
        _pseudo: &style::selector_parser::PseudoElement,
        _generated_only: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        None
    }
    /// Byte length of `key`'s first laid-out inline line, if it has inline layout.
    fn first_line_text_len(&self, _key: u64) -> Option<usize> {
        None
    }
    /// The alternative text (after the `/` of `content`) of `key`'s `::before`
    /// (`before`) or `::after` when it reads a counter, which the style's
    /// strings cannot hold: `None` when there is none.
    fn generated_alt_text(&self, _key: u64, _before: bool) -> Option<String> {
        None
    }
    /// The resolved text of `key`'s `::marker`, as of the last sync.
    fn generated_marker_text(&self, _key: u64) -> Option<String> {
        None
    }
    /// `false` when [`Self::element_pseudo_style`] with `generated_only`
    /// answers `None` for `::before` / `::after` of every element as of the
    /// last sync (no element is styled with a generated one).
    fn may_have_generated_before_after(&self) -> bool {
        true
    }
    /// Generation bumped on geometry changes and non-geometric paint/hit-test
    /// changes (`pointer-events`, `visibility`), but not on no-op or text-only syncs.
    fn hit_generation(&self) -> u64 {
        self.geometry_generation()
    }
    /// Whether the element keyed `key` currently has generated `::before` or
    /// `::after` pseudo-element styles.
    fn element_has_generated_before_after(&self, _key: u64) -> bool {
        true
    }
    /// The element a hit at document point (`x`, `y`) lands on through the pseudo-elements of a
    /// running view transition (their originating element), `None` when it is over none of them.
    fn transition_pseudo_owner_at(&self, _x: f64, _y: f64) -> Option<u64> {
        None
    }
    /// pyro: collect CSS Painting API (`paint()`) invocation requests from the laid-out document.
    fn paint_worklet_requests(
        &self,
        _dom: &Dom,
        _input_properties: &rustc_hash::FxHashMap<String, Vec<String>>,
    ) -> Vec<PaintWorkletRequest> {
        Vec::new()
    }
    /// pyro: layout renderer page id for collecting CSS Layout API snapshots.
    fn page_id(&self) -> Option<u64> {
        None
    }
    /// pyro: render keys of elements in this document using CSS Layout API (`display: layout(...)`).
    fn layout_worklet_keys(&self) -> Vec<u64> {
        Vec::new()
    }
    /// The elements running view transitions paint as pseudo-elements instead of themselves.
    fn transition_hidden_elements(&self) -> Vec<u64> {
        Vec::new()
    }
    /// The used `width` / `height` of the box of a view-transition pseudo-element of the transition
    /// rooted at element `key` (`None`: not one, or no such box; the computed value answers).
    fn transition_pseudo_used_size(
        &self,
        _key: u64,
        _pseudo: &style::selector_parser::PseudoElement,
        _property: &str,
    ) -> Option<String> {
        None
    }
    /// The used `width` / `height` of an outside `::marker` pseudo-element of the list item keyed
    /// `key` (`None`: no list-item marker box, so the computed value answers).
    fn marker_used_size(&self, _key: u64, _property: &str) -> Option<String> {
        None
    }
}

/// An element's boxes (document coordinates; viewport ones inside a fixed
/// box) and its place in tree order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutBox {
    pub rect: Rect,
    pub fixed: bool,
    pub client_width: f64,
    pub client_height: f64,
    pub scroll_width: f64,
    pub scroll_height: f64,
    /// See [`ExternalBox::scroll_reversed`].
    pub scroll_reversed: [bool; 2],
    pub border: [f64; 4],
    pub padding: [f64; 4],
    pub position: BoxPosition,
    /// Tree order (1-based), for paint order among equals.
    pub order: u32,
    /// It or an ancestor is positioned: painted in the positioned layer.
    pub in_positioned: bool,
    /// See [`ExternalBox::hidden`].
    pub hidden: bool,
    /// See [`ExternalBox::layout_origin`].
    pub layout_origin: Option<[f64; 2]>,
    /// See [`ExternalBox::items_in_phases`].
    pub items_in_phases: bool,
}

impl LayoutBox {
    pub fn from_external(b: &ExternalBox, order: u32) -> LayoutBox {
        LayoutBox {
            rect: Rect { x: b.x, y: b.y, width: b.width, height: b.height },
            fixed: b.fixed,
            client_width: b.client_width,
            client_height: b.client_height,
            scroll_width: b.scroll_width,
            scroll_height: b.scroll_height,
            scroll_reversed: b.scroll_reversed,
            border: b.border,
            padding: b.padding,
            position: b.position,
            order,
            in_positioned: b.position != BoxPosition::Static,
            hidden: b.hidden,
            layout_origin: b.layout_origin,
            items_in_phases: b.items_in_phases,
        }
    }

    /// Positioned (relative/absolute/fixed/sticky), or inside such a box:
    /// painted above in-flow boxes.
    pub fn positioned(&self) -> bool {
        self.in_positioned
    }
}

/// One word of a text node on a line.
#[derive(Clone, Debug)]
pub struct TextRun {
    pub node: NodeId,
    /// UTF-16 offsets of the word in the node's data.
    pub start: u32,
    pub end: u32,
    pub rect: Rect,
    pub fixed: bool,
    pub vertical_edges: bool,
    /// Caret positions (offset, physical inline coordinate) from `start` to `end`.
    edges: Rc<[(u32, f64)]>,
}

impl TextRun {
    /// UTF-16 offsets paired with document x (horizontal) or y (vertical).
    pub fn edges(&self) -> &[(u32, f64)] {
        &self.edges
    }

    pub fn offset_at(&self, distance: f64) -> u32 {
        let coord = distance + if self.vertical_edges { self.rect.y } else { self.rect.x };
        self.edges.iter().min_by(|a, b| (a.1 - coord).abs().total_cmp(&(b.1 - coord).abs())).map_or(self.start, |e| e.0)
    }
}

/// The whole document's boxes (or, for one hit test, the boxes of the
/// elements it may hit and of their ancestors: see
/// [`crate::layout::Layout::element_from_point`]).
#[derive(Clone, Debug, Default)]
pub struct LayoutResult {
    pub boxes: SlotNodeMap<LayoutBox>,
    /// Elements in insertion (`order`) sequence, avoiding O(N log N) re-sort in hit-index builds.
    pub(crate) order: Vec<NodeId>,
    /// True while `order` is strictly ascending by `LayoutBox::order`.
    pub(crate) order_sorted: bool,
    /// Last inserted `LayoutBox::order` (for maintaining `order_sorted`).
    pub(crate) last_order: u32,
    /// True once any inserted box has `in_positioned == true`; while false, static boxes skip
    /// ancestor lookups in `insert_box`.
    pub(crate) any_positioned: bool,
    /// Document scroll size (at least the viewport).
    pub document_width: f64,
    pub document_height: f64,
    pub sticky: SlotNodeMap<ExternalSticky>,
    /// Hit testing's derived data, filled per box on first use: it depends
    /// only on the tree, the styles and the boxes, which this result is
    /// valid for (a new result is read after any of them change).
    pub(crate) hit: RefCell<HitTestData>,
}

/// The whole document's words, for text ranges, carets and selection.
#[derive(Clone, Debug, Default)]
pub struct TextResult {
    /// Text nodes: the union of their words, and whether inside a fixed box.
    pub texts: SlotNodeMap<(Rect, bool)>,
    /// Every word, in layout order.
    pub text_runs: Vec<TextRun>,
    /// Indices into `text_runs` grouped by `NodeId` for O(1) per-node lookup.
    pub text_runs_by_node: SlotNodeMap<Vec<usize>>,
}

impl TextResult {
    pub fn runs_for(&self, node: NodeId) -> impl Iterator<Item = &TextRun> {
        self.text_runs_by_node
            .get(&node)
            .into_iter()
            .flat_map(|idxs| idxs.iter().map(|&i| &self.text_runs[i]))
    }

    pub fn from_words(dom: &Dom, words: Vec<(u64, ExternalWord)>) -> TextResult {
        let mut out = TextResult::default();
        let mut seen = FxHashSet::default();
        for (key, w) in words {
            let Some(node) = node_of(dom, key) else { continue };
            let (Some(first), Some(last)) = (w.edges.first(), w.edges.last()) else { continue };
            let rect = Rect { x: w.x, y: w.y, width: w.width, height: w.height };
            let (start, end) = (first.0.min(last.0), first.0.max(last.0));
            let union = out.texts.entry(node).or_insert((rect, w.fixed));
            if seen.insert(node) {
                *union = (rect, w.fixed);
            } else {
                let r = union.0;
                let (x0, y0) = (r.x.min(rect.x), r.y.min(rect.y));
                let (x1, y1) = ((r.x + r.width).max(rect.x + rect.width), (r.y + r.height).max(rect.y + rect.height));
                union.0 = Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
            }
            let idx = out.text_runs.len();
            out.text_runs.push(TextRun { node, start, end, rect, fixed: w.fixed, vertical_edges: w.vertical_edges, edges: w.edges.into() });
            out.text_runs_by_node.entry(node).or_default().push(idx);
        }
        out
    }

    pub fn from_source(dom: &Dom, source: &dyn GeometrySource, within: Option<u64>) -> Option<TextResult> {
        let mut out = TextResult::default();
        let mut seen = FxHashSet::default();
        source.visit_words(within, &mut |key, w| {
            let Some(node) = node_of(dom, key) else { return };
            let (Some(first), Some(last)) = (w.edges.first(), w.edges.last()) else { return };
            let rect = Rect { x: w.x, y: w.y, width: w.width, height: w.height };
            let (start, end) = (first.0.min(last.0), first.0.max(last.0));
            let union = out.texts.entry(node).or_insert((rect, w.fixed));
            if seen.insert(node) {
                *union = (rect, w.fixed);
            } else {
                let r = union.0;
                let (x0, y0) = (r.x.min(rect.x), r.y.min(rect.y));
                let (x1, y1) = ((r.x + r.width).max(rect.x + rect.width), (r.y + r.height).max(rect.y + rect.height));
                union.0 = Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
            }
            let idx = out.text_runs.len();
            out.text_runs.push(TextRun { node, start, end, rect, fixed: w.fixed, vertical_edges: w.vertical_edges, edges: w.edges.into() });
            out.text_runs_by_node.entry(node).or_default().push(idx);
        })?;
        Some(out)
    }
}

/// One stacking level of a paint key: (layer, z-index, box order).
pub(crate) type PaintEntry = (u8, i32, u32);

/// The paint-order state after an element's ancestor chain (itself
/// included), from which its own and its descendants' paint keys follow.
#[derive(Clone, Debug, Default)]
pub(crate) struct PaintChain {
    /// The stacking contexts entered, outermost first.
    pub(crate) contexts: PaintKey,
    /// The z-auto positioned box whose layer the content belongs to.
    pub(crate) positioned_layer: Option<PaintEntry>,
    /// The non-positioned float whose pseudo-stacking-context the content belongs to (CSS 2.1 §E.2 Step 5).
    pub(crate) float_layer: Option<PaintEntry>,
    /// The last box of the chain makes its own layer.
    pub(crate) own_layer: bool,
    /// pyro: the normal-flow phase the chain's in-flow boxes paint in within their layer: 0 with
    /// the block backgrounds, 1 with the inline content (the items of a container whose items
    /// paint so, the engine's `items_in_phases`, and their in-flow descendants).
    pub(crate) flow_phase: i32,
}

/// Per-box hit-testing data of one [`LayoutResult`].
#[derive(Clone, Debug, Default)]
pub(crate) struct HitTestData {
    pub(crate) chains: SlotNodeMap<PaintChain>,
    pub(crate) keys: SlotNodeMap<PaintKey>,
    /// The overflow clips that apply to an element: (ancestor, its clipped
    /// axes), nearest first.
    pub(crate) clips: SlotNodeMap<Rc<[(NodeId, crate::style::ScrollAxes)]>>,
    /// Cached `(has_first_line_bg, non_whitespace_text_children, inline_in_flow_children)`
    /// for `inline_text_paint_key`; `None` when an element has neither non-whitespace text
    /// children nor a `::first-line` background.
    pub(crate) inline_text: SlotNodeMap<Option<(bool, Rc<[NodeId]>, Rc<[NodeId]>)>>,
}

/// The node `key` names, when it is still in `dom`.
pub fn node_of(dom: &Dom, key: u64) -> Option<NodeId> {
    let id = NodeId { idx: key as u32, gen: (key >> 32) as u32 };
    dom.check(id).ok().map(|_| id)
}

impl LayoutResult {
    pub fn get(&self, el: NodeId) -> Option<&LayoutBox> {
        self.boxes.get(&el)
    }

    pub fn from_external(dom: &Dom, g: ExternalGeometry) -> LayoutResult {
        let mut out = LayoutResult {
            document_width: g.document_width,
            document_height: g.document_height,
            ..LayoutResult::default()
        };
        let slot_cap = dom.walk_slice().len();
        out.boxes.reserve_slots(slot_cap);
        out.boxes.reserve(g.boxes.len());
        out.order.reserve(g.boxes.len());
        out.order_sorted = true;
        out.sticky.reserve(g.sticky.len());
        // Tree order: an element's ancestors are in before it.
        for (i, (key, b)) in g.boxes.iter().enumerate() {
            if let Some(el) = node_of(dom, *key) {
                out.insert_box(dom, el, LayoutBox::from_external(b, i as u32 + 1));
            }
        }
        for (key, s) in g.sticky {
            if let Some(el) = node_of(dom, key) {
                out.sticky.insert(el, s);
            }
        }
        out
    }

    pub fn from_source(dom: &Dom, source: &dyn GeometrySource) -> Option<LayoutResult> {
        let mut out = LayoutResult { order_sorted: true, ..LayoutResult::default() };
        let slot_cap = dom.walk_slice().len();
        out.boxes.reserve_slots(slot_cap);
        let mut sticky = SlotNodeMap::default();
        let mut i = 0u32;
        let (document_width, document_height) = source.visit_geometry(
            &mut |key, b| {
                if let Some(el) = node_of(dom, key) {
                    i += 1;
                    out.insert_box(dom, el, LayoutBox::from_external(&b, i));
                }
            },
            &mut |key, s| {
                if let Some(el) = node_of(dom, key) {
                    sticky.insert(el, s);
                }
            },
        )?;
        out.sticky = sticky;
        out.document_width = document_width;
        out.document_height = document_height;
        Some(out)
    }

    /// Adds `el`'s box, inheriting the positioned layer from the nearest
    /// ancestor with a box (the ancestors are added before their
    /// descendants).
    pub(crate) fn insert_box(&mut self, dom: &Dom, el: NodeId, mut b: LayoutBox) {
        if !b.in_positioned && self.any_positioned {
            let mut cur = dom.w(el.idx).parent;
            while cur != crate::node::NIL {
                if dom.n(cur).is_element() {
                    let p = dom.id_of(cur);
                    if let Some(pb) = self.boxes.get(&p) {
                        b.in_positioned |= pb.in_positioned;
                        break;
                    }
                }
                cur = dom.w(cur).parent;
            }
        }
        if b.in_positioned {
            self.any_positioned = true;
        }
        let ord = b.order;
        if self.boxes.insert(el, b).is_none() {
            if self.order.is_empty() {
                self.order_sorted = true;
            } else if ord < self.last_order {
                self.order_sorted = false;
            }
            self.last_order = ord;
            self.order.push(el);
        } else {
            self.order_sorted = false;
        }
    }
}

#[cfg(test)]
mod font_load_tests {
    use super::*;

    #[test]
    fn image_body_stays_charged_after_document_eviction() {
        let bodies = SubresourceBodies::default();
        let page = pyro_raster::PageRasters::default();
        bodies.bind_raster_budget("doc", page.clone());
        let key = LayoutBodyKey::new("doc", "http://site.test/image", &Default::default(), SubresourceKind::Image);
        assert!(bodies.start(&key));
        bodies.finish(key.clone(), LayoutBody::local(key.url(), vec![0; 4096]));
        let retained = bodies.get(&key).unwrap();
        let charge = page.used();
        assert!(charge >= 4096);
        bodies.forget_document("doc");
        assert_eq!(page.used(), charge);
        drop(retained);
        assert_eq!(page.used(), 0);
    }

    #[test]
    fn layout_image_churn_bounds_encoded_bodies_and_metadata() {
        let bodies = SubresourceBodies::default();
        for index in 0..10_000 {
            let url = format!("https://example.test/{index}");
            let key = LayoutBodyKey::new("doc", &url, &Default::default(), SubresourceKind::Image);
            bodies.needed(&key);
            assert!(bodies.start(&key));
            bodies.image_dispatched(&key, Some(url.clone()), "origin".into());
            bodies.finish(key, LayoutBody::local(&url, vec![0; 2048]));
        }
        let slots = locked(&bodies.slots);
        let bytes: usize = slots.images.values().map(|slot| match &slot.state {
            Slot::Ready(body) => body.bytes.capacity(), _ => 0,
        }).sum();
        assert!(slots.images.len() <= 256 && bytes <= 16 << 20, "{} entries, {bytes} bytes", slots.images.len());
        assert_eq!(slots.bytes, slots.images.iter().map(|(key, slot)| slot.cost(key)).sum::<usize>());
        drop(slots);
        bodies.retain_images("doc", |_| false);
        assert_eq!(locked(&bodies.slots).bytes, 0);
        assert!(!bodies.has_images());
        assert!(locked(&bodies.came).is_empty() && locked(&bodies.needed).is_empty());
    }

    #[test]
    fn one_documents_images_do_not_evict_anothers() {
        let bodies = SubresourceBodies::default();
        let kept = LayoutBodyKey::new("page", "https://example.test/kept", &Default::default(), SubresourceKind::Image);
        assert!(bodies.start(&kept));
        bodies.finish(kept.clone(), LayoutBody::local("https://example.test/kept", vec![0; 2048]));
        for index in 0..1_000 {
            let url = format!("https://example.test/{index}");
            let key = LayoutBodyKey::new("other", &url, &Default::default(), SubresourceKind::Image);
            assert!(bodies.start(&key));
            bodies.finish(key, LayoutBody::local(&url, vec![0; 64 << 10]));
        }
        assert!(bodies.get(&kept).is_some(), "another document's images evicted this one's");
        let slots = locked(&bodies.slots);
        let other = slots.images.keys().filter(|key| key.document == "other").count();
        assert!(other <= BodySlots::IMAGE_ENTRIES, "{other}");
        assert_eq!(slots.bytes, slots.images.iter().map(|(key, slot)| slot.cost(key)).sum::<usize>());
    }

    #[test]
    fn image_refresh_only_updates_requested_slots() {
        let bodies = SubresourceBodies::default();
        let key = LayoutBodyKey::new("doc", "http://site.test/image", &Default::default(), SubresourceKind::Image);
        let body = |value| LayoutBody::local(key.url(), vec![value]);
        assert!(!bodies.refresh_image(&key, Some(body(1))));
        let older = bodies.start_request(&key).unwrap();
        assert!(bodies.refresh_image(&key, Some(body(2))));
        bodies.finish(key.clone(), body(1));
        bodies.abandon(&key);
        assert_eq!(bodies.get(&key).unwrap().bytes.as_slice(), [2]);
        assert!(bodies.refresh_image(&key, Some(body(3))));
        assert_eq!(bodies.get(&key).unwrap().bytes.as_slice(), [3]);
        assert!(bodies.refresh_image(&key, None));
        let current = bodies.start_request(&key).unwrap();
        bodies.finish_request(key.clone(), body(1), Some(older));
        bodies.abandon_request(&key, Some(older));
        assert!(bodies.pending(&key));
        bodies.fail_request(&key, Some(current));
        assert!(bodies.refresh_image(&key, Some(body(4))));
        assert_eq!(bodies.get(&key).unwrap().bytes.as_slice(), [4]);
    }

    /// A font request its layout asked for is loading until answered, whether or not it went out
    /// yet; a failed one is failed, never "not asked"; the state is the request's (document,
    /// URL, options), never another request's of the same URL (security review cycle 5, 6).
    #[test]
    fn a_font_request_is_loading_from_the_ask_and_known_by_its_key() {
        let bodies = SubresourceBodies::default();
        let key = |doc: &str, url: &str| LayoutBodyKey::new(doc, url, &SubresourceOptions::default(), SubresourceKind::Font);
        let face = key("d1", "http://t/f.woff2");
        assert_eq!(bodies.font_load(&face, Some(&[])), FontLoad::NotAsked);
        // Asked, request not out yet.
        assert_eq!(bodies.font_load(&face, Some(&[face.clone()])), FontLoad::Loading);
        assert!(bodies.start(&face));
        assert_eq!(bodies.font_load(&face, Some(&[face.clone()])), FontLoad::Loading);
        // Another document's, or a CORS request of the same URL, is not this one.
        let cors = LayoutBodyKey::new(
            "d1",
            "http://t/f.woff2",
            &SubresourceOptions { crossorigin: Some("anonymous".into()), ..Default::default() },
            SubresourceKind::Font,
        );
        assert_eq!(bodies.font_load(&cors, Some(&[])), FontLoad::NotAsked);
        assert_eq!(bodies.font_load(&key("d2", "http://t/f.woff2"), Some(&[])), FontLoad::NotAsked);
        bodies.fail(&face);
        assert_eq!(bodies.font_load(&face, Some(&[face.clone()])), FontLoad::Failed);
    }
}
