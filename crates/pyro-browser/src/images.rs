//! `<img>` resources: fetched through the page's resource loader (Image
//! destination, so CDP sees an Image request) to learn the natural size
//! from the file header. Pixels are not decoded here: when the document may
//! draw images on a canvas, the bytes are kept for it to decode on use
//! (`PageDom::set_image_bytes`).
//!
//! - An `<img src>` starts a load when its resolved URL (against the
//!   document base URL, so `<base href>` counts) changes, connected or not:
//!   `new Image()` and an `<img>` built before insertion load as in Chromium,
//!   when their document has a browsing context. The element is pinned while
//!   its request is in flight and released when it completes. An unchanged
//!   `src` does not re-request.
//! - `decode()` (`pyro_webapi::image_decode`) fulfills once the current
//!   request completed with a recognized image, and rejects with
//!   `EncodingError` for a broken one, a source changed before completion,
//!   no source, or an inactive document.
//! - `blob:` URLs read the page's blob store; `data:` URLs go through the
//!   network client.
//! - While loading, `complete` is false. Images that start before the
//!   window `load` event delay it, as in Chromium.
//! - Completion records the natural size (`pyro_dom::image`) and fires
//!   `load`. Network failure, a non-2xx status or a body that is neither a
//!   recognized image nor `image/*` fires `error`. An `image/*` body whose
//!   format has no header parser (for example AVIF) loads with an unknown
//!   size. SVG takes its size from numeric `width`/`height` on the root.
//! - An empty `src` fires `error`; removing `src` clears the image. The
//!   `<img>`'s own `srcset` (with `sizes`) selects the candidate for the
//!   device pixel ratio (`pyro_dom::picture`). Not modelled: re-resolving a
//!   loaded `src` when a `<base>` is inserted later.
//! - `loading="lazy"` (scripting enabled): the source is selected, the fetch
//!   deferred until the image intersects the viewport (or a scroll
//!   container) expanded by the lazy load margin
//!   (`pyro_webapi::intersection_observer::lazy_load_intersects`), checked
//!   from the first layout. A lazy image never delays `load`; switching to
//!   eager fetches at once, still without delaying it.
//! - An `<img>` child of a `<picture>` loads the first preceding `<source>`
//!   whose `media` matches and whose `type` is an image type
//!   (`pyro_dom::picture`). Moving, inserting or removing a `<source>` or the
//!   `<img>` selects again and reloads when the URL changed.
use crate::frames::FrameKey;
use crate::loader::ResourceNode;
use crate::{Browser, FetchRequest, LoaderId, Resource, ResourceCancellation, ResourceKind};
use pyro_dom::NodeId;
use pyro_runtime::TaskSource;
use pyro_webapi::PageDom;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use crate::speculate::Shape;
use crate::{FetchDone, ResourceLoader};
use std::rc::Rc;

/// A document's layout observation stamp (`pyro_dom::Layout::observation_stamp`).
type LazyStamp = ((u64, u64, u32, u32), u64);

/// Bytes kept from an image response for header parsing.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

fn resolve_image_url(dom: &pyro_dom::Dom, node: NodeId, base: &str, raw: &str) -> Option<url::Url> {
    if crate::loader::node_base_url(dom, node).is_some() {
        return url::Url::parse(&pyro_webapi::html::resolve_url(dom, node, raw)).ok();
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        if let Ok(u) = url::Url::parse(raw) {
            return Some(u);
        }
    }
    url::Url::parse(base).ok().and_then(|b| b.join(raw).ok()).or_else(|| url::Url::parse(raw).ok())
}

struct Image {
    /// Pins the element while its request is in flight (a `new Image()`
    /// nobody references still fires `load`); released when it completes.
    _node: Option<Rc<ResourceNode>>,
    url: String,
    /// The `src` attribute value this load is for.
    src: String,
    /// The pixel density of the selected `srcset` candidate (1 without one).
    density: f64,
    generation: u64,
    pending: bool,
    blocks_load: bool,
    lazy: bool,
    cancel: Option<ResourceCancellation>,
    /// The request's CORS settings and referrer policy states: a change restarts it.
    request_state: (u8, Option<pyro_net::ReferrerPolicy>, Option<url::Url>),
    /// Whether the finished request gave an image (`load`) or not (`error`): what a restart of
    /// the same request fires again without fetching (HTML's list of available images).
    outcome: Option<bool>,
    /// Started by "react to environment changes" (HTML §4.8.4.3.5): a broken response aborts
    /// without firing an `error` event.
    env_change: bool,
}

/// pyro: the lazy images and iframes a capture started ([`Browser::approve_lazy_content`]).
#[derive(Default)]
pub struct LazyStarted {
    images: Vec<(FrameKey, NodeId)>,
    frames: Vec<FrameKey>,
}

impl LazyStarted {
    /// Nothing started.
    pub fn is_empty(&self) -> bool {
        self.images.is_empty() && self.frames.is_empty()
    }
}

impl Images {
    /// pyro: the URLs the document's elements requested as images themselves (`<img>`, SVG
    /// `<image>`, `<object>`), loaded or failed or in flight, for the document's life.
    pub(crate) fn urls(&self) -> Vec<String> {
        self.requested.iter().cloned().collect()
    }

    /// Tracks `node`'s request (`image.url`), replacing its previous one.
    fn track(&mut self, node: NodeId, image: Image) {
        if !self.offers.is_empty() {
            self.offers.retain(|(_, owner, ..)| *owner != node);
        }
        if !self.failures.is_empty() {
            self.failures.retain(|(_, owner, _)| *owner != node);
        }
        if (!image.pending || !image.lazy) && self.requested.len() < 4096 {
            self.requested.insert(image.url.clone());
        }
        self.insert_entry(node, image);
    }

    fn insert_entry(&mut self, node: NodeId, image: Image) {
        let new_blocking = image.pending && image.blocks_load;
        let new_url = image.url.clone();
        if let Some(old) = self.entries.insert(node, image) {
            if old.pending && old.blocks_load {
                self.blocking_count = self.blocking_count.saturating_sub(1);
            }
            if old.url != new_url {
                self.remove_url_index(&old.url, node);
                self.url_index.entry(new_url).or_default().push(node);
            }
        } else {
            self.url_index.entry(new_url).or_default().push(node);
        }
        if new_blocking {
            self.blocking_count += 1;
        }
    }

    fn remove_entry(&mut self, node: NodeId) -> Option<Image> {
        let old = self.entries.remove(&node)?;
        if old.pending && old.blocks_load {
            self.blocking_count = self.blocking_count.saturating_sub(1);
        }
        self.remove_url_index(&old.url, node);
        Some(old)
    }

    fn remove_url_index(&mut self, url: &str, node: NodeId) {
        if let Some(nodes) = self.url_index.get_mut(url) {
            if let Some(pos) = nodes.iter().position(|&n| n == node) {
                nodes.swap_remove(pos);
            }
            if nodes.is_empty() {
                self.url_index.remove(url);
            }
        }
    }

    fn retain_live_entries(&mut self, dom: &pyro_dom::Dom) {
        let url_index = &mut self.url_index;
        let blocking_count = &mut self.blocking_count;
        self.entries.retain(|&id, i| {
            let keep = i.pending || dom.is_alive(id);
            if !keep {
                if i.pending && i.blocks_load {
                    *blocking_count = blocking_count.saturating_sub(1);
                }
                if let Some(nodes) = url_index.get_mut(&i.url) {
                    if let Some(pos) = nodes.iter().position(|&n| n == id) {
                        nodes.swap_remove(pos);
                    }
                    if nodes.is_empty() {
                        url_index.remove(&i.url);
                    }
                }
            }
            keep
        });
    }

    fn mark_entry_not_pending(entry: &mut Image, blocking_count: &mut usize) {
        if entry.pending && entry.blocks_load {
            *blocking_count = blocking_count.saturating_sub(1);
        }
        entry.pending = false;
    }

    #[inline]
    pub(crate) fn has_offers_or_deferred(&self) -> bool {
        !self.offers.is_empty() || !self.deferred.is_empty()
    }

    #[inline]
    pub(crate) fn has_responsive(&self) -> bool {
        !self.responsive.is_empty()
    }

    /// Whether this document has any offers, deferred lazy images, or responsive images that
    /// require per-checkpoint attention.
    #[inline]
    pub(crate) fn has_checkpoint_work(&self) -> bool {
        self.has_offers_or_deferred() || self.has_responsive()
    }
}

/// An `<img>`'s CORS settings attribute state (0 no CORS, 1 anonymous, 2 use-credentials).
fn image_cors(dom: &pyro_dom::Dom, node: NodeId) -> u8 {
    match dom.get_attribute(node, "crossorigin").ok().flatten() {
        None => 0,
        Some(v) if v.eq_ignore_ascii_case("use-credentials") => 2,
        Some(_) => 1,
    }
}

/// Concrete laid-out width of a rendered lazy `<img>` for `sizes="auto"`, accounting for
/// `object-fit: cover` aspect ratios.
fn lazy_auto_size(bindings: &PageDom, dom: &pyro_dom::Dom, node: NodeId) -> Option<(f64, Option<f64>)> {
    let (w, h) = bindings.layout().rendered_content_size(dom, node)?;
    let cover = bindings.layout().style().computed_value(dom, node, "object-fit").is_some_and(|v| v == "cover");
    Some((w, cover.then_some(h)))
}

#[derive(Default)]
pub(crate) struct Images {
    /// (By URL, and a `data:` URL of a photo is 100 KB: hashed with Fx, several times SipHash's
    /// speed on a long key; as `requested`.)
    flights: Rc<RefCell<HashMap<Shape, Rc<RefCell<ImageFlight>>, rustc_hash::FxBuildHasher>>>,
    offers: VecDeque<(Shape, NodeId, Resource, std::sync::Arc<pyro_raster::SourceLease>)>,
    offers_tree_version: Option<u64>,
    /// The failures of connected `<img>` requests in a document a service worker controls (a CORS
    /// check that failed, a status or body that is no image), by request: the layout engine asks
    /// for the image of an element that failed too, and that second request would be a second
    /// `fetch` event of the worker; it is answered with the element's failure instead.
    failures: VecDeque<(Shape, NodeId, String)>,
    entries: HashMap<NodeId, Image>,
    /// O(1) secondary index from image URL to entry `NodeId`s (eliminates O(N²) scans on image-heavy pages).
    url_index: HashMap<String, smallvec::SmallVec<[NodeId; 2]>, rustc_hash::FxBuildHasher>,
    /// Version-cached `<video poster>` and `<input type="image" src>` candidates in the document,
    /// avoiding O(N) full-DOM traversals on every CSS background-image request in `dispatch_image`.
    layout_img_candidates: RefCell<Option<(u64, Vec<NodeId>, Vec<NodeId>)>>,
    /// Maintained count of entries with `pending && blocks_load` for O(1) `blocking_load()`.
    blocking_count: usize,
    /// Shared per-document `<svg><use href="...">` fetches keyed by fragment-stripped URL so
    /// thousands of `<use href="sprite.svg#...">` icons trigger one network request.
    svg_use_urls: HashMap<String, SvgUseFetch, rustc_hash::FxBuildHasher>,
    svg_use_seq: u64,
    /// pyro: every URL the document's elements requested as images (`<img>`, SVG `<image>`,
    /// `<object>`), kept after the request ends (a loaded `<img>`'s entry goes): a capture
    /// waits for those, the document fetched them (`Images::urls`).
    requested: HashSet<String, rustc_hash::FxBuildHasher>,
    /// Lazy images whose source was selected while they were not being rendered (detached, or
    /// `display: none`): their fetch waits (HTML: they never intersect the viewport) until they
    /// are rendered, or until `loading` stops being lazy, which fetches the source selected then.
    deferred: HashMap<NodeId, (Option<pyro_dom::picture::Candidate>, String)>,
    /// Each lazy image's last `sizes="auto"` width while it was rendered: what `auto` stays when
    /// it stops being rendered.
    auto_widths: HashMap<NodeId, f64>,
    /// The document's observation stamp at the last `sizes="auto"` width check.
    auto_stamp: Option<LazyStamp>,
    /// Deferred lazy images the lazy load check found intersecting: their next steps fetch.
    approved: HashSet<NodeId>,
    /// The observation stamps (DOM, style, viewport, scroll) of the document and of each
    /// document it is shown in ([`Browser::lazy_stamp`]), and the window `load` state, at the
    /// last lazy load check.
    lazy_checked: Option<(Vec<LazyStamp>, bool)>,
    /// The `<img>`s whose source selection reads the environment (a `srcset`, or a `<picture>`
    /// parent), each with the viewport its last selection saw: HTML "reacting to environment
    /// changes" selects again for those whose viewport is not the current one. Ordered by node id
    /// (creation order), so the updates and their `load` events fire in a fixed order.
    responsive: BTreeMap<NodeId, pyro_dom::media::Viewport>,
    generation: u64,
    /// Entry count at which those of collected elements are dropped (a
    /// finished request no longer pins its element, and `new Image()`
    /// beacons would otherwise accumulate): amortized O(1) per load.
    sweep_at: usize,
}

impl Images {
    /// Pending images that started before the window `load` event.
    #[inline]
    pub(crate) fn blocking_load(&self) -> usize {
        self.blocking_count
    }

    /// Cancels all in-flight and deferred image fetches (HTML "abort a document" / `document.open()`).
    pub(crate) fn abort_pending(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.deferred.clear();
        self.approved.clear();
        self.svg_use_urls.clear();
        self.blocking_count = 0;
        for image in self.entries.values_mut() {
            if image.pending {
                image.pending = false;
                image.blocks_load = false;
                image.generation = image.generation.wrapping_add(1);
                drop(image.cancel.take());
                image._node.take();
            }
        }
        let mut flights = self.flights.borrow_mut();
        for (_, flight) in flights.drain() {
            drop(flight.borrow_mut().cancel.take());
        }
    }
}

#[derive(Default)]
struct ImageFlight {
    waiters: BTreeMap<u64, (bool, FetchDone)>,
    next: u64,
    cancel: Option<ResourceCancellation>,
}

enum SvgUseFetch {
    Pending {
        waiters: Vec<(NodeId, u64)>,
        cancel: Option<ResourceCancellation>,
    },
    Done(bool),
}

impl Images {
    fn offer(&mut self, shape: Shape, node: NodeId, resource: &Resource, bindings: &pyro_webapi::PageDom) {
        self.offers.retain(|(old, owner, ..)| old != &shape && *owner != node);
        const BUDGET: usize = 16 * 1024 * 1024;
        // A local resource never changes; one a service worker controls is not asked for twice either: the
        // layout engine's later request for the same image would be a second `fetch` event of the worker
        // (Chrome has one request, the element's).
        if !(resource.immutable_local || bindings.is_service_worker_controlled()) || resource.body.capacity() > BUDGET { return; }
        let mut bytes = resource.body.capacity() + self.offers.iter().map(|(_, _, entry, _)| entry.body.capacity()).sum::<usize>();
        while bytes > BUDGET || self.offers.len() >= 64 {
            bytes -= self.offers.pop_front().unwrap().2.body.capacity();
        }
        if let Some(lease) = bindings.retain_image_source(resource.body.clone()) { self.offers.push_back((shape, node, resource.clone(), lease)); }
    }
}

impl Browser {
    pub(crate) fn dispatch_image(&mut self, frame: FrameKey, loader: &Rc<dyn ResourceLoader>, mut request: FetchRequest, done: FetchDone, layout: bool) -> Option<ResourceCancellation> {
        // An `<img>` whose request CSP blocked and reported (`PageDom::note_blocked_image`) is
        // asked for again by layout: the same blocked request, a network error without a second
        // violation report. Only while that element is still connected and still has this
        // request; a note of a removed or retargeted `<img>` never covers another request.
        let noted = layout && self.doc(frame).is_some_and(|state| {
            let Some(page) = state.main_frame.page_dom.clone() else { return false };
            let dom = page.dom.borrow();
            let taken = page.take_blocked_image(&request.url, &|node, url| dom.is_alive(node) && dom.is_connected(node) == Ok(true) && state.images.entries.get(&node).is_some_and(|i| i.url == url));
            taken
        });
        if noted {
            let error = format!("{} {}", pyro_webapi::csp::BLOCKED_BY_CSP, request.url);
            self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
            return None;
        }
        if layout && request.kind == ResourceKind::Image {
            let embed_or_object = self.doc(frame).and_then(|state| {
                let nodes = state.images.url_index.get(&request.url)?;
                let page = state.main_frame.page_dom.clone()?;
                if page.is_image_document_url(&request.url) { return None; }
                let dom = page.dom.borrow();
                let mut kind = None;
                for &node in nodes {
                    if !dom.is_alive(node) || dom.is_connected(node) != Ok(true) {
                        continue;
                    }
                    let Ok(el) = dom.element(node) else { continue };
                    match &*el.name.local {
                        "embed" => kind = Some(ResourceKind::Embed),
                        "object" => kind = Some(ResourceKind::Object),
                        _ => return None,
                    }
                }
                kind
            });
            if let Some(kind) = embed_or_object {
                request.kind = kind;
            }
        }
        // The layout engine's request for the image of a connected `<img>` makes no Resource Timing
        // entry of its own (it asks as a CSS `url()` does, initiator "css"): the element's own load has
        // it, and a second one made the document's resource entries count the image twice (WPT
        // srcset/avoid-reload-on-resize).
        if layout && matches!(request.initiator, Some(pyro_webapi::resource_timing::Initiator::Css)) {
            let of_element = self.doc(frame).is_some_and(|state| {
                let Some(nodes) = state.images.url_index.get(&request.url) else { return false };
                let Some(page) = state.main_frame.page_dom.clone() else { return false };
                let dom = page.dom.borrow();
                nodes.iter().any(|&node| dom.is_alive(node) && dom.is_connected(node) == Ok(true))
            });
            if of_element {
                request.initiator = None;
            } else {
                // `<body background="...">`, `<video poster="...">`, and `<input type="image" src="...">`
                // are fetched through the layout engine's image path; block potentially dangling markup
                // and preserve Resource Timing initiatorType ("body" / "video").
                enum LayoutImageMatch {
                    Dangling,
                    Initiator(pyro_webapi::resource_timing::Initiator),
                }
                let matched = self.doc(frame).and_then(|state| {
                    let page = state.main_frame.page_dom.clone()?;
                    let dom = page.dom.borrow();
                    let matches_req = |n, raw: &str| -> Option<bool> {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            return None;
                        }
                        let u = resolve_image_url(&dom, n, &state.main_frame.base_url, trimmed)?;
                        (u.as_str() == request.url).then(|| pyro_net::is_potentially_dangling_markup(raw, &u))
                    };
                    if let Ok(Some(body)) = dom.body(page.document()) {
                        if let Some(dangling) = dom.get_attribute(body, "background").ok().flatten().and_then(|bg| matches_req(body, bg)) {
                            return Some(if dangling {
                                LayoutImageMatch::Dangling
                            } else {
                                LayoutImageMatch::Initiator(pyro_webapi::resource_timing::Initiator::Body)
                            });
                        }
                    }
                    let ver = dom.version_raw();
                    let mut cache = state.images.layout_img_candidates.borrow_mut();
                    let refresh = cache.as_ref().is_none_or(|(v, _, _)| *v != ver);
                    if refresh {
                        let mut videos = Vec::new();
                        let mut inputs = Vec::new();
                        if let Ok(nodes) = dom.descendants(page.document()) {
                            for n in nodes {
                                let Ok(el) = dom.element(n) else { continue };
                                if &*el.name.local == "video" {
                                    if dom.get_attribute(n, "poster").ok().flatten().is_some() {
                                        videos.push(n);
                                    }
                                } else if &*el.name.local == "input"
                                    && dom.get_attribute(n, "type").ok().flatten().is_some_and(|t| t.eq_ignore_ascii_case("image"))
                                    && dom.get_attribute(n, "src").ok().flatten().is_some()
                                {
                                    inputs.push(n);
                                }
                            }
                        }
                        *cache = Some((ver, videos, inputs));
                    }
                    if let Some((_, videos, inputs)) = cache.as_ref() {
                        for &n in videos {
                            if let Some(dangling) = dom.get_attribute(n, "poster").ok().flatten().and_then(|p| matches_req(n, p)) {
                                return Some(if dangling {
                                    LayoutImageMatch::Dangling
                                } else {
                                    LayoutImageMatch::Initiator(pyro_webapi::resource_timing::Initiator::Video)
                                });
                            }
                        }
                        for &n in inputs {
                            if dom.get_attribute(n, "src").ok().flatten().and_then(|s| matches_req(n, s)) == Some(true) {
                                return Some(LayoutImageMatch::Dangling);
                            }
                        }
                    }
                    None
                });
                match matched {
                    Some(LayoutImageMatch::Dangling) => {
                        let error = format!("Blocked dangling markup {}", request.url);
                        self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                        return None;
                    }
                    Some(LayoutImageMatch::Initiator(init)) => {
                        request.initiator = Some(init);
                        request.initiator_url = self
                            .doc(frame)
                            .and_then(|d| d.main_frame.page_dom.as_ref().map(|p| p.document_url()));
                    }
                    None => {}
                }
            }
        }
        // The layout engine's request for the image of an `<img>` that already went through its
        // pre-request check (`bind_image`, reported then, at the document) must not report that
        // violation again: with a report-only `img-src` (nothing blocked, so no note above) every
        // image was reported twice (CSP reporting/report-multiple-violations). The request keeps a
        // guard, so a redirect is still checked, but nobody reports its findings a second time.
        if layout && request.csp.is_none() {
            let guard = self.doc(frame).and_then(|state| {
                let nodes = state.images.url_index.get(&request.url)?;
                let page = state.main_frame.page_dom.clone()?;
                if page.is_image_document_url(&request.url) { return None; }
                let dom = page.dom.borrow();
                let is_imageset = nodes.iter().find_map(|&node| {
                    (dom.is_alive(node) && dom.is_connected(node) == Ok(true)).then(|| {
                        pyro_webapi::resource_timing::element_initiator(&dom, node, pyro_webapi::resource_timing::Initiator::Img)
                            == pyro_webapi::resource_timing::Initiator::Imageset
                    })
                });
                drop(dom);
                let Some(is_imageset) = is_imageset else { return None };
                let list = pyro_webapi::csp::policy_list(&page)?;
                let mut check = pyro_net::csp::CspRequest::new(url::Url::parse(&request.url).ok()?, pyro_net::csp::RequestDest::Image);
                check.is_imageset = is_imageset;
                // The element's own check ran with ITS destination: an `<embed src>`'s request here
                // (the layout engine draws its `src` as an image) is one the element's Connection-
                // Allowlist check refused, which must not be sent by this one (the allowlist does
                // not depend on the destination; the CSP directives do, and stay the element's).
                if list.allowlist_refuses(&check) {
                    return Some(pyro_net::csp::RequestCsp::blocked(list, check));
                }
                Some(pyro_net::csp::RequestCsp::new(list, check))
            });
            request.csp = guard;
        }
        let shape = Shape::of(self, &request).expect("whole image");
        let flights = {
            let mut doc = self.doc_mut(frame)?;
            if layout && !doc.images.flights.borrow().contains_key(&shape) {
                if let Some(index) = doc.images.offers.iter().position(|(key, ..)| key == &shape) {
                    let (_, owner, resource, lease) = doc.images.offers.remove(index).unwrap();
                    if doc.main_frame.page_dom.as_ref().is_some_and(|page| page.dom.borrow().is_connected(owner) == Ok(true)) {
                        drop(doc);
                        self.scheduler().post(TaskSource::Networking, move |browser| { let _lease = lease; done(browser, Ok(resource)); });
                        return None;
                    }
                }
            }
            // The same for an element whose request failed: not asked for again (see `Images::failures`).
            if layout && !doc.images.flights.borrow().contains_key(&shape) {
                let failure = doc.images.failures.iter().find(|(key, owner, _)| key == &shape && doc.main_frame.page_dom.as_ref().is_some_and(|page| page.dom.borrow().is_connected(*owner) == Ok(true))).map(|(_, _, error)| error.clone());
                if let Some(error) = failure {
                    drop(doc);
                    self.scheduler().post(TaskSource::Networking, move |browser| done(browser, Err(error)));
                    return None;
                }
            }
            doc.images.flights.clone()
        };
        let flight = flights.borrow_mut().entry(shape.clone()).or_default().clone();
        let id = {
            let mut flight = flight.borrow_mut();
            let id = flight.next;
            flight.next += 1;
            flight.waiters.insert(id, (layout, done));
            id
        };
        let weak = Rc::downgrade(&flights);
        let pending = Rc::downgrade(&flight);
        if id == 0 {
            let (registry, current, key) = (weak.clone(), pending.clone(), shape.clone());
            let cancel = self.fetch_document_resource(frame, loader, request, Box::new(move |browser, result| {
                let (Some(registry), Some(current)) = (registry.upgrade(), current.upgrade()) else { return };
                registry.borrow_mut().remove(&key);
                let waiters = std::mem::take(&mut current.borrow_mut().waiters);
                if let Some(cancel) = current.borrow_mut().cancel.take() { cancel.disarm(); }
                let (layout, elements): (Vec<_>, Vec<_>) = waiters.into_values().partition(|(layout, _)| *layout);
                for (_, waiter) in elements { waiter(browser, result.clone()); }
                if !layout.is_empty() {
                    if let Some(mut state) = browser.doc_mut(frame) {
                        state.images.offers.retain(|(shape, ..)| shape != &key);
                    }
                }
                for (_, waiter) in layout { waiter(browser, result.clone()); }
            }));
            flight.borrow_mut().cancel = cancel;
        }
        Some(ResourceCancellation::new(move || {
            let (Some(registry), Some(current)) = (weak.upgrade(), pending.upgrade()) else { return };
            let mut flight = current.borrow_mut();
            if flight.waiters.remove(&id).is_some() && flight.waiters.is_empty() {
                registry.borrow_mut().remove(&shape);
                drop(flight.cancel.take());
            }
        }))
    }
}

enum Source {
    None,
    Invalid,
    Url(String),
}

/// SVG natural size from numeric (px or unitless) root width/height.
/// An SVG image's natural dimensions as `naturalWidth`/`naturalHeight` report them (CSS Images 3
/// "natural dimensions", with HTML's density correction of the image's own dimensions): a missing
/// Parse an SVG image's intrinsic `(width, height, viewBox aspect ratio)` parts.
fn svg_intrinsic_parts(body: &[u8]) -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
    let text = std::str::from_utf8(body.get(..body.len().min(4096))?).ok()?;
    let start = text.find("<svg")?;
    let tag = &text[start..start + text[start..].find('>')?];
    let raw = |name: &str| {
        let i = tag.find(&format!(" {name}="))? + name.len() + 2;
        let quote = tag[i..].chars().next()?;
        let rest = &tag[i + 1..];
        Some(rest[..rest.find(quote)?].trim().to_owned())
    };
    let length = |name: &str| raw(name)?.trim_end_matches("px").parse::<f64>().ok().filter(|v| *v >= 0.0);
    let vb_ratio = raw("viewBox").and_then(|v| {
        let n: Vec<f64> = v.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
        (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0).then(|| n[2] / n[3])
    });
    let (width, height) = (length("width"), length("height"));
    let ratio = match (width, height, vb_ratio) {
        (Some(w), Some(h), _) if w > 0.0 && h > 0.0 => Some(w / h),
        _ => vb_ratio,
    };
    Some((width, height, ratio))
}

/// Reported natural size (CSS Images 3) of an SVG image: its own width and height when specified;
/// one comes from the other through the `viewBox` ratio, or is the default object size's (300 x
/// 150); without either, the ratio fitted into the default object size, or that size.
fn svg_reported_size(body: &[u8], density: f64) -> Option<((f64, f64), bool)> {
    let (width, height, vb_ratio) = svg_intrinsic_parts(body)?;
    let ratio = vb_ratio;
    let d = if density > 0.0 { density } else { 1.0 };
    let intrinsic = width.is_some() || height.is_some();
    Some((match (width, height, ratio) {
        (Some(w), Some(h), Some(r)) if h == 0.0 => (w / d, w / r / d),
        (Some(w), Some(h), _) => (w / d, h / d),
        (Some(w), None, Some(r)) => (w / d, w / r / d),
        (Some(w), None, None) => (w / d, 150.0),
        (None, Some(h), Some(r)) => (h * r / d, h / d),
        (None, Some(h), None) => (300.0, h / d),
        (None, None, Some(r)) if r > 2.0 => (300.0, 300.0 / r),
        (None, None, Some(r)) => (150.0 * r, 150.0),
        (None, None, None) => (300.0, 150.0),
    }, intrinsic))
}

pub(crate) fn svg_size(body: &[u8]) -> Option<(f64, f64)> {
    let dims = svg_intrinsic_dims(body)?;
    Some((dims.width.filter(|&w| w > 0.0)?, dims.height.filter(|&h| h > 0.0)?))
}

/// CSS Images 3 intrinsic dimensions `(width, height, ratio)` extracted from a standalone SVG document.
pub(crate) fn svg_intrinsic_dims(body: &[u8]) -> Option<pyro_dom::IntrinsicDims> {
    let text = std::str::from_utf8(body.get(..body.len().min(4096))?).ok()?;
    let start = text.find("<svg")?;
    let tag = &text[start..start + text[start..].find('>')?];
    let raw_attr = |name: &str| -> Option<&str> {
        let mut rest = tag;
        loop {
            let idx = rest.find(name)?;
            let before_ok = idx > 0 && rest.as_bytes()[idx - 1].is_ascii_whitespace();
            let after = &rest[idx + name.len()..];
            if before_ok && after.starts_with('=') {
                let mut val = &after[1..];
                let quote = val.chars().next()?;
                if quote != '\'' && quote != '"' {
                    return None;
                }
                val = &val[1..];
                return Some(val[..val.find(quote)?].trim());
            }
            rest = &rest[idx + name.len()..];
        }
    };
    let dim = |name: &str| -> Option<f64> {
        let v = raw_attr(name)?;
        if v.ends_with('%') {
            return None;
        }
        v.trim_end_matches("px").trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
    };
    let width = dim("width");
    let height = dim("height");
    let vb_ratio = raw_attr("viewBox").and_then(|v| {
        let n: Vec<f64> = v
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0).then(|| n[2] / n[3])
    });
    let ratio = width
        .zip(height)
        .and_then(|(w, h)| (w > 0.0 && h > 0.0).then_some(w / h))
        .or(vb_ratio);
    Some(pyro_dom::IntrinsicDims { width, height, ratio })
}

/// CSP `object-src` for the rendered `<object>`/`<embed>` `node` that has a `type` and no URL
/// (`dest`: its element), which fetches nothing: Chrome checks its plugin request anyway, the
/// empty URL completed against the element's base URL (`'none'` and an empty source list block
/// it, `'self'` allows it), violations at the element. Blocked or not, nothing loads: it shows
/// its fallback content as before.
fn object_without_url_csp(bindings: &Rc<PageDom>, node: NodeId, base: &str, dest: pyro_net::csp::RequestDest) {
    let base = {
        let dom = bindings.dom.borrow();
        if !dom.get_attribute(node, "type").ok().flatten().is_some_and(|t| !t.trim().is_empty()) {
            return;
        }
        crate::loader::node_base_url(&dom, node).unwrap_or_else(|| base.to_owned())
    };
    let Ok(url) = url::Url::parse(&base) else { return };
    let _ = pyro_webapi::csp::check_request(bindings, pyro_net::csp::CspRequest::new(url, dest), Some(node));
}

/// Whether `node` is being rendered as of the last completed layout, never running layout: the
/// full answer when that layout is current (a query then syncs nothing), else the engine's last
/// answer; `None` when that layout has not seen `node` (inserted since) or cannot tell.
fn rendered_as_laid_out(layout: &pyro_dom::layout::Layout, dom: &pyro_dom::Dom, node: NodeId) -> Option<bool> {
    if layout.style().engine_current(dom) {
        return Some(layout.check_visibility(dom, node, Default::default()));
    }
    layout.style().displayed_as_synced(dom, node)
}

impl Browser {
    /// An `<img>`'s insertion alone (no other mutation queued it): insertion is no relevant
    /// mutation, so an image that already has a request for its `src` keeps it, even when the
    /// document's base URL changed since (it is not resolved again; WPT
    /// html/semantics/embedded-content/the-img-element/image-base-url.html). `srcset`,
    /// `<picture>` and lazy images select again as before.
    pub(crate) fn image_inserted(&mut self, page: FrameKey, node: NodeId) {
        let (keeps, reject_decodes) = self.doc(page).map_or((false, false), |state| {
            let Some(bindings) = state.main_frame.page_dom.clone() else { return (false, false) };
            let entry = state.images.entries.get(&node);
            let dom = bindings.dom.borrow();
            let attr = |name: &str| dom.get_attribute(node, name).ok().flatten().map(str::to_owned);
            let in_picture = dom
                .parent(node)
                .ok()
                .flatten()
                .is_some_and(|p| dom.element(p).is_ok_and(|e| &*e.name.local == "picture"));
            let keeps = entry.is_some_and(|entry| {
                attr("src").is_some_and(|src| src == entry.src)
                    && attr("srcset").is_none()
                    && attr("loading").is_none_or(|l| !l.eq_ignore_ascii_case("lazy"))
                    && !in_picture
            });
            // HTML "update the image data": inserting an `<img>` into a `<picture>` is a relevant
            // mutation that restarts image selection and rejects pending `decode()` promises unless
            // the image was already completely available in the available-images cache.
            let reject_decodes = if in_picture && bindings.has_pending_decode(node) && entry.is_none_or(|e| e.pending) {
                let base = state.main_frame.base_url.clone();
                let srcset = attr("srcset").is_some_and(|s| !s.trim().is_empty());
                let cached = !srcset
                    && attr("src")
                        .filter(|v| !v.trim().is_empty())
                        .and_then(|v| resolve_image_url(&dom, node, &base, v.trim()))
                        .is_some_and(|u| {
                            let policy = crate::loader::element_referrer_policy(&dom, node)
                                .unwrap_or_else(|| bindings.referrer_policy());
                            let cors = image_cors(&dom, node);
                            bindings.available_html_image(u.as_str(), cors, policy, url::Url::parse(&base).ok()).is_some()
                                || state.images.url_index.get(u.as_str()).is_some_and(|nodes| {
                                    nodes.iter().any(|&id| {
                                        id != node && state.images.entries.get(&id).is_some_and(|e| e.outcome != Some(false))
                                    })
                                })
                        });
                !cached
            } else {
                false
            };
            (keeps, reject_decodes)
        });
        if reject_decodes {
            if let Some(bindings) = self.doc(page).and_then(|s| s.main_frame.page_dom.clone()) {
                bindings.reject_image_decodes(node);
            }
        }
        if !keeps {
            self.image_event_with(page, node, false);
        }
    }

    /// [`Browser::image_event`]; `restart`: a relevant mutation, which starts a new request (and
    /// fires `load` again) even when the URL is the one already loaded.
    pub(crate) fn image_event_with(&mut self, page: FrameKey, node: NodeId, restart: bool) {
        self.image_event_inner(page, node, restart, false);
    }

    fn image_event_inner(&mut self, page: FrameKey, node: NodeId, restart: bool, env_change: bool) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let base = state.main_frame.base_url.clone();
        let loaded = state.main_frame.loaded;
        // Inspect the final state: several src writes in one task start one load.
        let raw_src = bindings.dom.borrow().get_attribute(node, "src").ok().flatten().map(str::to_owned);
        // A `<picture>` parent's matching `<source>` provides the image
        // instead of `src` (a `<source>` or the `<img>` moving in or out of
        // the picture is a relevant mutation: the DOM queues this event).
        // A lazy image's concrete width, for `sizes="auto"` (laid out, else its `width`
        // attribute, else the default object size's 300 px).
        // HTML "update the image data": if the `<img>` moved into a `<picture>` after `decode()`
        // was called (even in the same turn as `src`/`srcset` assignment), reject those pending
        // `decode()` promises unless the image was already in the available-images cache.
        if bindings.has_pending_decode(node) {
            let (in_picture, cached) = {
                let dom = bindings.dom.borrow();
                let in_picture = dom
                    .parent(node)
                    .ok()
                    .flatten()
                    .is_some_and(|p| dom.element(p).is_ok_and(|e| &*e.name.local == "picture"));
                let srcset = dom.get_attribute(node, "srcset").ok().flatten().is_some_and(|s| !s.trim().is_empty());
                let cached = !srcset
                    && raw_src
                        .as_deref()
                        .filter(|v| !v.trim().is_empty())
                        .and_then(|v| resolve_image_url(&dom, node, &base, v.trim()))
                        .is_some_and(|u| {
                            let policy = crate::loader::element_referrer_policy(&dom, node)
                                .unwrap_or_else(|| bindings.referrer_policy());
                            let cors = image_cors(&dom, node);
                            bindings.available_html_image(u.as_str(), cors, policy, url::Url::parse(&base).ok()).is_some()
                                || state.images.url_index.get(u.as_str()).is_some_and(|nodes| {
                                    nodes.iter().any(|&id| {
                                        id != node && state.images.entries.get(&id).is_some_and(|e| e.outcome != Some(false))
                                    })
                                })
                        });
                (in_picture, cached)
            };
            if in_picture && !cached {
                bindings.reject_picture_transition_decodes(node, in_picture);
            }
        }
        drop(state);
        let (lazy, hidden, rendered_width, attr_width, auto_css_width) = {
            let dom = bindings.dom.borrow();
            // HTML "will lazy load element steps": only with scripting enabled.
            let lazy = !bindings.scripting_disabled()
                && dom.get_attribute(node, "loading").ok().flatten().is_some_and(|l| l.eq_ignore_ascii_case("lazy"));
            let connected = dom.is_connected(node).unwrap_or(false);
            // "Being rendered" from the last completed layout, never running layout here (this
            // runs per inserted image); its size only when that layout is current (free then).
            let laid_out = if connected && lazy { rendered_as_laid_out(&bindings.layout(), &dom, node) } else { None };
            let hidden = lazy && (!connected || laid_out == Some(false));
            let rendered = if laid_out == Some(true) && bindings.layout().style().engine_current(&dom) {
                lazy_auto_size(&bindings, &dom, node)
            } else {
                None
            };
            let attr = dom.get_attribute(node, "width").ok().flatten().and_then(|w| w.trim().parse::<f64>().ok());
            // Lazy images only: the style read flushes style, which an eager image's insertion
            // must not do (it started the layout engine's fetches during parsing).
            let auto_css = lazy
                && rendered.is_some()
                && attr.is_none()
                && bindings.layout().style().computed_value(&dom, node, "width").is_none_or(|w| w == "auto")
                && bindings.layout().style().computed_value(&dom, node, "aspect-ratio").is_none_or(|a| a == "auto")
                && dom.natural_size(node).is_none();
            (lazy, hidden, rendered, attr, auto_css)
        };
        // HTML "reacting to environment changes": an image whose selection reads the viewport
        // (`srcset`, a `<picture>` parent) is selected again when it changes
        // ([`Browser::reselect_responsive_images`]).
        {
            let responsive = {
                let dom = bindings.dom.borrow();
                dom.get_attribute(node, "srcset").ok().flatten().is_some()
                    || dom.parent(node).ok().flatten().is_some_and(|p| dom.element(p).is_ok_and(|e| e.is_html() && &*e.name.local == "picture"))
            };
            let viewport = responsive.then(|| bindings.viewport());
            if let Some(viewport) = viewport {
                if let Some(mut p) = self.doc_mut(page) {
                    // Removed images leave the set as it doubles (and when the viewport changes).
                    if p.images.responsive.len().is_power_of_two() {
                        let dom = bindings.dom.borrow();
                        p.images.responsive.retain(|n, _| *n == node || dom.is_alive(*n));
                    }
                    p.images.responsive.insert(node, viewport);
                }
            } else if self.doc(page).is_some_and(|p| p.images.responsive.contains_key(&node)) {
                if let Some(mut p) = self.doc_mut(page) {
                    p.images.responsive.remove(&node);
                }
            }
        }
        // A lazy image's concrete width, for `sizes="auto"`: laid out (the default object size's
        // 300 px while its width is `auto` and no image gave a natural width). Not rendered: its
        // last width while rendered when still connected, else none (the `auto` entry is skipped).
        let _ = attr_width;
        let auto_size = if !lazy {
            None
        } else if let Some((w, cover_h)) = rendered_width {
            let w = if auto_css_width { 300.0 } else { w };
            if let Some(mut p) = self.doc_mut(page) {
                p.images.auto_widths.insert(node, w);
            }
            Some((w, cover_h))
        } else if bindings.dom.borrow().is_connected(node).unwrap_or(false) {
            // Connected but not rendered (display: none): the last width; a disconnected image
            // has none.
            self.doc(page).and_then(|p| p.images.auto_widths.get(&node).copied()).map(|w| (w, None))
        } else {
            None
        };
        let auto_width = auto_size.map(|(w, _)| w);
        // A lazy image waits for the lazy load check (`fetch_rendered_images`), which lets its
        // next steps fetch once it intersects.
        let approved = self.doc_mut(page).is_some_and(|mut p| p.images.approved.remove(&node));
        let deferred_now = lazy && (hidden || !approved);
        let stored = self.doc_mut(page).and_then(|mut p| if deferred_now { None } else { p.images.deferred.remove(&node) });
        // A lazy image, or one let go from deferral (`loading` became eager), never delays `load`.
        let from_deferral = stored.is_some();
        let (stored_candidate, stored_base) = match stored {
            Some((selected, b)) => (Some(selected), Some(b)),
            None => (None, None),
        };
        let candidate = match stored_candidate {
            // `loading` stopped being lazy: the source selected while deferred is fetched.
            Some(selected) if !lazy && !restart => selected,
            _ => bindings.dom.borrow().picture_candidate_auto_2d(node, &bindings.viewport(), auto_size),
        };
        // HTML "update the image data" step 6: an image in the list of available images is
        // taken at once, before any lazy loading (WPT
        // the-img-element/image-loading-lazy-use-list-of-available-images.html).
        // When `sizes="auto"` is active on a connected image whose layout has not yet been
        // measured (`rendered_width.is_none()`), keep it deferred so `fetch_rendered_images`
        // syncs layout and selects with the real concrete width instead of a fallback that
        // may match an already-cached candidate.
        let unmeasured_auto = deferred_now
            && !hidden
            && rendered_width.is_none()
            && bindings
                .dom
                .borrow()
                .get_attribute(node, "sizes")
                .ok()
                .flatten()
                .is_some_and(|s| s.split(',').next().is_some_and(|first| first.trim().eq_ignore_ascii_case("auto")));
        let deferred_now = deferred_now && (unmeasured_auto || {
            let url = {
                let dom = bindings.dom.borrow();
                let selected = candidate.as_ref().map(|c| c.url.clone());
                selected
                    .or_else(|| dom.get_attribute(node, "src").ok().flatten().map(str::to_owned))
                    .filter(|v| !v.trim().is_empty())
                    .and_then(|v| resolve_image_url(&dom, node, &base, v.trim()))
                    .map(String::from)
            };
            let one_x = candidate.as_ref().is_none_or(|c| c.density == 1.0);
            let available = url.filter(|_| one_x).is_some_and(|url| {
                let policy = crate::loader::element_referrer_policy(&bindings.dom.borrow(), node)
                    .unwrap_or_else(|| bindings.referrer_policy());
                let cors = image_cors(&bindings.dom.borrow(), node);
                bindings.available_html_image(&url, cors, policy, url::Url::parse(&base).ok()).is_some()
            });
            if available {
                // Taken now: a source selected while it was deferred is no longer waiting.
                if let Some(mut p) = self.doc_mut(page) {
                    p.images.deferred.remove(&node);
                }
            }
            !available
        });
        if deferred_now {
            // Not rendered and lazy: select now, fetch once rendered (or eager).
            {
                // The renderer gets no `src` meanwhile: it would fetch the image at its first layout.
                let mut dom = bindings.dom.borrow_mut();
                dom.set_image_source(node, candidate.as_ref().map(|c| c.url.as_str()));
                dom.set_image_deferred(node, true);
                dom.set_image_lazy(node, true);
            }
            let deferred_base = if !restart {
                self.doc(page).and_then(|p| p.images.deferred.get(&node).map(|(_, b)| b.clone()))
            } else {
                None
            }
            .unwrap_or_else(|| {
                let dom = bindings.dom.borrow();
                pyro_webapi::html::resolve_url(&dom, node, "")
            });
            if let Some(mut p) = self.doc_mut(page) {
                p.images.deferred.insert(node, (candidate, deferred_base));
                p.images.lazy_checked = None;
            }
            return;
        }
        let Some(state) = self.doc(page) else { return };
        let density = candidate.as_ref().map_or(1.0, |c| c.density);
        let picture_source = candidate.map(|c| c.url);
        // The renderer draws the selected source (its snapshot's `src`).
        {
            let mut dom = bindings.dom.borrow_mut();
            dom.set_image_deferred(node, false);
            // A lazy image, or one let go from deferral, never delays `load`: not the renderer's request either.
            dom.set_image_lazy(node, lazy || from_deferral);
            dom.set_image_source(node, picture_source.as_deref());
        }
        let top_credentials = self.page(page.page).and_then(|p| p.top_credentials.clone());
        let mut blocked_credentials_url = None;
        let source = {
            let dom = bindings.dom.borrow();
            match picture_source.as_deref().or(dom.get_attribute(node, "src").ok().flatten()) {
                None => Source::None,
                Some(v) if v.trim().is_empty() => Source::Invalid,
                // `<base href>` aware (captured at deferral time if deferred); the referrer stays the frame's URL.
                Some(v) => stored_base
                    .as_deref()
                    .filter(|_| !restart)
                    .map_or_else(
                        || resolve_image_url(&dom, node, &base, v.trim()),
                        |b| url::Url::parse(b).ok().and_then(|u| u.join(v.trim()).ok()).or_else(|| url::Url::parse(v.trim()).ok()),
                    )
                    .filter(|u| {
                        // Fetch "potentially dangling markup" (as Chrome): an HTTP(S) URL written with a
                        // newline or tab (which the URL parser strips) and a `<` is blocked.
                        if pyro_net::is_potentially_dangling_markup(v, u) {
                            return false;
                        }
                        if u.username().is_empty() && u.password().is_none() {
                            return true;
                        }
                        let allowed = top_credentials.as_ref().is_some_and(|(orig, user, pass)| {
                            u.origin() == *orig && u.username() == user && u.password() == pass.as_deref()
                        });
                        if !allowed {
                            blocked_credentials_url = Some(u.clone());
                        }
                        allowed
                    })
                    .map_or(Source::Invalid, |u| Source::Url(u.to_string())),
            }
        };
        let policy = crate::loader::element_referrer_policy(&bindings.dom.borrow(), node).unwrap_or_else(|| bindings.referrer_policy());
        let request_state = (image_cors(&bindings.dom.borrow(), node), Some(policy), url::Url::parse(&base).ok());
        let available = match &source {
            Source::Url(url) if density == 1.0 => bindings.available_html_image(url, request_state.0, policy, request_state.2.clone()),
            _ => None,
        };
        let current =
            state.images.entries.get(&node).map(|i| (i.url.clone(), i.pending, i.request_state == request_state, i.outcome));
        if let Some(old) = state.images.entries.get(&node).filter(|old| {
            old.request_state != request_state || !matches!(&source, Source::Url(url) if *url == old.url)
        }) {
            if let Some(bodies) = self.layout_bodies(page.page) {
                let (cors, policy, source) = &old.request_state;
                let options = pyro_dom::layout::SubresourceOptions {
                    crossorigin: match cors { 0 => None, 2 => Some("use-credentials".into()), _ => Some("anonymous".into()) },
                    referrer: source.as_ref().map(ToString::to_string),
                    referrer_policy: policy.map(|policy| policy.as_str().to_owned()),
                    ..Default::default()
                };
                bodies.invalidate_image(&pyro_dom::layout::LayoutBodyKey::new(&crate::document_client(&state.main_frame), &old.url, &options, pyro_dom::layout::SubresourceKind::Image));
            }
        }
        drop(state);
        let url = match source {
            Source::Url(url) if current.as_ref().is_some_and(|(u, pending, same, _)| *u == url && *same && (!restart || *pending)) => {
                // Same request: a `decode()` made since waits for nothing.
                if current.is_some_and(|(_, pending, _, _)| !pending) {
                    bindings.settle_image_decodes(node);
                }
                return;
            }
            // A restarted request for the image already loaded: HTML's list of available
            // images gives it again without fetching, and `load` (or `error`) fires again.
            Source::Url(url) if current.as_ref().is_some_and(|(u, pending, same, outcome)| *u == url && *same && !pending && outcome.is_some()) => {
                let ok = current.and_then(|(_, _, _, outcome)| outcome).unwrap_or(false);
                if bindings.dom.borrow_mut().add_ref(node).is_ok() {
                    let hold = ResourceNode { dom: bindings.dom.clone(), node };
                    bindings.keep_loading_image(node, true);
                    let weak = Rc::downgrade(&bindings);
                    self.scheduler().post(TaskSource::DomManipulation, move |_b| {
                        let _pin = &hold;
                        if let Some(bindings) = weak.upgrade() {
                            bindings.settle_image_decodes(hold.node);
                            pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, ok);
                            bindings.keep_loading_image(hold.node, false);
                        }
                    });
                }
                let _ = url;
                return;
            }
            // pyro: an image in the list of available images (HTML "update the image data" step
            // 7): completely available without a fetch; `load` fires in a task.
            // Still check CSP `img-src` (including report-only policies, WPT post-redirect-stacktrace).
            Source::Url(url) if available.is_some() => {
                if let Ok(parsed) = url::Url::parse(&url) {
                    let mut check = pyro_net::csp::CspRequest::new(parsed, pyro_net::csp::RequestDest::Image);
                    check.is_imageset = pyro_webapi::resource_timing::element_initiator(
                        &bindings.dom.borrow(),
                        node,
                        pyro_webapi::resource_timing::Initiator::Img,
                    ) == pyro_webapi::resource_timing::Initiator::Imageset;
                    let img_loc = bindings.take_image_source_location(node);
                    let csp_snap = bindings.take_image_csp(node);
                    if !bindings.is_image_document_url(&url) && pyro_webapi::csp::check_image_request_located(&bindings, check, None, img_loc.as_ref(), csp_snap).is_err() {
                        bindings.note_blocked_image(node, &url);
                        bindings.set_image_state(node, Some(raw_src.as_deref().unwrap_or("")), false);
                        self.image_error_task(page, loader, &bindings, node);
                        return;
                    }
                }
                let image = available.expect("available");
                let generation = {
                    let mut guard = self.doc_mut(page).expect("page");
                    let images = &mut guard.images;
                    images.generation += 1;
                    let generation = images.generation;
                    images.track(
                        node,
                        Image {
                            _node: None,
                            url: url.clone(),
                            src: raw_src.clone().unwrap_or_default(),
                            density,
                            generation,
                            pending: false,
                            blocks_load: false,
                            lazy: false,
                            cancel: None,
                            request_state: request_state.clone(),
                            outcome: Some(true),
                            env_change,
                        },
                    );
                    generation
                };
                let _ = generation;
                bindings.set_image_state(node, Some(raw_src.as_deref().unwrap_or("")), false);
                {
                    let mut dom = bindings.dom.borrow_mut();
                    dom.set_natural_size(node, image.natural);
                    dom.set_reported_natural_size(node, image.reported);
                    dom.set_animated_image(node, image.animated);
                }
                if let Some((bytes, clean)) = image.bytes {
                    if request_state.0 != 0 || bindings.wants_image_bytes() {
                        bindings.set_image_bytes(node, bytes.bytes().clone(), clean);
                        bindings.set_image_fragment(node, image.fragment.clone());
                    }
                }
                bindings.image_loaded(node, raw_src.as_deref().unwrap_or(""), true);
                if bindings.dom.borrow_mut().add_ref(node).is_ok() {
                    let hold = ResourceNode { dom: bindings.dom.clone(), node };
                    bindings.keep_loading_image(node, true);
                    let weak = Rc::downgrade(&bindings);
                    self.scheduler().post(TaskSource::DomManipulation, move |_b| {
                        let _pin = &hold;
                        if let Some(bindings) = weak.upgrade() {
                            bindings.settle_image_decodes(hold.node);
                            pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, true);
                            bindings.keep_loading_image(hold.node, false);
                        }
                    });
                }
                return;
            }
            Source::Url(url) => url,
            Source::None | Source::Invalid => {
                let invalid = matches!(source, Source::Invalid);
                if let Some(parsed) = blocked_credentials_url.take() {
                    if !bindings.is_image_document_url(parsed.as_str()) {
                        let mut check = pyro_net::csp::CspRequest::new(parsed, pyro_net::csp::RequestDest::Image);
                        check.is_imageset = pyro_webapi::resource_timing::element_initiator(
                            &bindings.dom.borrow(),
                            node,
                            pyro_webapi::resource_timing::Initiator::Img,
                        ) == pyro_webapi::resource_timing::Initiator::Imageset;
                        let img_loc = bindings.take_image_source_location(node);
                        let csp_snap = bindings.take_image_csp(node);
                        let _ = pyro_webapi::csp::check_image_request_located(&bindings, check, None, img_loc.as_ref(), csp_snap);
                    }
                }
                let mut state = self.doc_mut(page).expect("page");
                state.images.remove_entry(node);
                if !state.images.offers.is_empty() {
                    state.images.offers.retain(|(_, owner, ..)| *owner != node);
                }
                if !state.images.failures.is_empty() {
                    state.images.failures.retain(|(_, owner, _)| *owner != node);
                }
                drop(state);
                // A source that does not parse is a broken current request: `complete` (it stays
                // false until these steps ran, as HTML's await a stable state).
                bindings.set_image_state(node, invalid.then(|| raw_src.as_deref().unwrap_or("")), false);
                // Pending decode() calls settle (reject) now: the error task's resource_loaded
                // settles none.
                if invalid {
                    bindings.settle_image_decodes(node);
                }
                { let mut dom = bindings.dom.borrow_mut(); dom.set_natural_size(node, None); dom.set_reported_natural_size(node, None); dom.set_animated_image(node, false); }
                if invalid {
                    self.image_error_task(page, loader, &bindings, node);
                } else {
                    bindings.keep_loading_image(node, false);
                }
                return;
            }
        };
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = Rc::new(ResourceNode { dom: bindings.dom.clone(), node });
        let generation = {
            let mut guard = self.doc_mut(page).expect("page");
            let images = &mut guard.images;
            images.generation += 1;
            let generation = images.generation;
            if images.entries.len() >= images.sweep_at {
                let dom = bindings.dom.borrow();
                images.retain_live_entries(&dom);
                images.sweep_at = (images.entries.len() * 2).max(64);
            }
            // Replacing an entry drops its cancellation, stopping the old request.
            images.track(
                node,
                Image {
                    _node: Some(hold),
                    url: url.clone(),
                    src: raw_src.clone().unwrap_or_default(),
                    density,
                    generation,
                    pending: true,
                    blocks_load: !loaded && !lazy && !from_deferral,
                    lazy: lazy || from_deferral,
                    cancel: None,
                    request_state,
                    outcome: None,
                    env_change,
                },
            );
            generation
        };
        // A `srcset`/`<picture>` source without `src` is a request too
        // (`None` would clear the image and reject pending `decode()`s).
        bindings.set_image_state(node, Some(raw_src.as_deref().unwrap_or("")), true);
        bindings.keep_loading_image(node, true);
        { let mut dom = bindings.dom.borrow_mut(); dom.set_natural_size(node, None); dom.set_reported_natural_size(node, None); dom.set_animated_image(node, false); }
        let weak = Rc::downgrade(&bindings);
        let finish = move |b: &mut Browser, result, key| {
            let Some(bindings) = weak.upgrade() else { return };
            b.finish_image(page, &loader, &bindings, node, generation, result, key);
        };
        // CSP `img-src`; blocked, a network error. Its violations are at the document, as
        // Chrome (WPT img-src-targeting). The guard checks the redirects, reported when the
        // fetch ends.
        let csp = if bindings.is_image_document_url(&url) {
            None
        } else {
            match url::Url::parse(&url) {
                Ok(parsed) => {
                    let mut check = pyro_net::csp::CspRequest::new(parsed, pyro_net::csp::RequestDest::Image);
                    check.is_imageset = pyro_webapi::resource_timing::element_initiator(
                        &bindings.dom.borrow(),
                        node,
                        pyro_webapi::resource_timing::Initiator::Img,
                    ) == pyro_webapi::resource_timing::Initiator::Imageset;
                    let img_loc = bindings.take_image_source_location(node);
                    let csp_snap = bindings.take_image_csp(node);
                    match pyro_webapi::csp::check_image_request_located(&bindings, check, None, img_loc.as_ref(), csp_snap) {
                        Ok(guard) => guard,
                        Err(_) => {
                            // Reported once: the layout engine asks for this image again when it
                            // draws the element (`dispatch_image`), which must not report again.
                            bindings.note_blocked_image(node, &url);
                            let error = format!("{} {url}", pyro_webapi::csp::BLOCKED_BY_CSP);
                            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err(error), None));
                            return;
                        }
                    }
                }
                Err(_) => None,
            }
        };
        let finish = {
            let (bindings, guard) = (Rc::downgrade(&bindings), csp.clone());
            move |b: &mut Browser, result, key| {
                if let Some(bindings) = bindings.upgrade() {
                    pyro_webapi::csp::report_guard(&bindings, guard.as_ref(), None);
                }
                finish(b, result, key)
            }
        };
        let preloaded_blob = url.starts_with("blob:")
            && bindings.blob_url(&url).is_none()
            && self.doc(page).is_some_and(|d| d.preloads.has_fetched_url(&url));
        if url.starts_with("blob:") && !preloaded_blob {
            let result = bindings
                .blob_url(&url)
                .map(|(bytes, mime)| Resource {
                    url: url.clone(),
                    status: 200,
                    mime: mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase(),
                    charset: None,
                    multipart_boundary: None,
                    body: bytes.to_vec().into(),
                    immutable_local: false,
                    content_disposition: None,
                    header_csp: None,
                    allow_csp_from: None,
                    refresh: None,
                    content_language: None, content_dpr: None,
                    last_modified: None,
                    reporting_endpoints: None, permissions_policy: None,
                    connection_allowlist: None,
                    link_fetches: Vec::new(),
                    integrity_headers: None, integrity_policy: None,
                    x_frame_options: None,
                    allow_connection_allowlist_from: None,
                    dictionary_links: Vec::new(),
                    speculation_rules: Vec::new(),
                    no_vary_search: None,
                    credentialed_prerender: false,
                    prerender_cross_origin_frames: false,
                    cache_control_no_store: false,
                    activation_beacon: None,
                    accept_ch: None,
                    referrer_policy: None,
                    origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
                    embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                    embedder_reporting: Default::default(),
                    coop: Vec::new(),
                    sent_referrer: None,
                    timing: None,
                    partial: None,
                nosniff: false, opaque: false, cors_same_origin: false,
                })
                .ok_or_else(|| "revoked or unknown blob URL".to_owned());
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, result, None));
            return;
        }
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into()), None));
            return;
        };
        let frame = self.doc(page).expect("page").main_frame.clone();
        let ch_width = {
            let vp = bindings.viewport();
            bindings
                .dom
                .borrow()
                .image_source_size(node, &vp, auto_width)
                .map(|w| (w * vp.device_scale_factor).ceil().max(0.0) as u32)
        };
        let request = FetchRequest {
            csp,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url,
            kind: ResourceKind::Image,
            page: page.page,
            referrer: Some(base),
            referrer_policy: crate::loader::element_referrer_policy(&bindings.dom.borrow(), node),
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin: bindings.dom.borrow().get_attribute(node, "crossorigin").ok().flatten().map(str::to_owned),
            initiator: Some(pyro_webapi::resource_timing::element_initiator(
                &bindings.dom.borrow(),
                node,
                pyro_webapi::resource_timing::Initiator::Img,
            )),
            initiator_url: bindings.dom.borrow().resource_initiator(node).map(str::to_owned),
            module: None,
            part: None,
            accept_signature: None,
            ch_width,
            integrity: None,
        };
        let key = Shape::of(self, &request);
        let cancel = self.dispatch_image(page, &resource_loader, request, Box::new(move |browser, result| finish(browser, result, key)), false);
        if let Some(mut image) = self.doc_mut(page).and_then(|p| p.filter_map(|p| p.images.entries.get_mut(&node))) {
            image.cancel = cancel;
        }
    }

    fn finish_image(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        bindings: &Rc<PageDom>,
        node: NodeId,
        generation: u64,
        result: Result<Resource, String>,
        key: Option<Shape>,
    ) {
        // A src change queued in this task supersedes this result.
        self.drain_dom_resources(page);
        let Some(mut state) = self.doc_mut(page).filter(|p| &p.main_frame.loader_id == loader) else { return };
        let (src, request_url, cors_state, density, cors, hold) = {
            let images = &mut state.images;
            let Some(image) = images.entries.get_mut(&node).filter(|i| i.generation == generation && i.pending) else {
                return;
            };
            if let Some(cancel) = image.cancel.take() {
                cancel.disarm();
            }
            Images::mark_entry_not_pending(image, &mut images.blocking_count);
            let src = image.src.clone();
            let request_url = image.url.clone();
            let cors_state = image.request_state.0;
            let density = result.as_ref().ok().and_then(|r| r.content_dpr).unwrap_or(image.density);
            let cors = image.request_state.0 != 0;
            // Nothing needs the element pinned once its request completed.
            let hold = image._node.take();
            (src, request_url, cors_state, density, cors, hold)
        };
        if state.images.requested.len() < 4096 {
            state.images.requested.insert(request_url.clone());
        }
        drop(state);
        // `decode()` resolves for a parsed header or a format without a
        // header parser; a PNG/GIF/JPEG/WebP whose header does not parse is
        // corrupt.
        let mut decodable = false;
        let mut raster = None;
        let mut reported = None;
        // As Chromium, a response whose body is an image is shown and fires `load` whatever its
        // status (a 404 page that is an image); otherwise only a 2xx `image/*` one loads.
        let error = result.as_ref().err().cloned();
        let mut exif_density = (1.0f64, 1.0f64);
        let outcome = result.ok().filter(|r| !r.body.is_empty()).and_then(|mut r| {
            let ok_status = (200..300).contains(&r.status);
            if ok_status && r.mime == "multipart/x-mixed-replace" {
                let (part_mime, part_bytes) = pyro_dom::image::unwrap_multipart_x_mixed_replace(
                    r.multipart_boundary.as_deref(),
                    &r.body,
                )?;
                r.mime = part_mime;
                r.body = part_bytes.into();
            }
            let body = &r.body[..r.body.len().min(MAX_IMAGE_BYTES)];
            if let Some((w, h)) = pyro_dom::image::dimensions(body) {
                exif_density = pyro_raster::jpeg_exif_density_f64(body);
                decodable = true;
                raster = Some(r);
                return Some(Some((w as f64, h as f64)));
            }
            let allow_svg_sniff = !r.url.starts_with("http://") && !r.url.starts_with("https://");
            if r.mime == "image/svg+xml" || (allow_svg_sniff && ok_status && body.trim_ascii_start().starts_with(b"<svg")) {
                decodable = true;
                reported = svg_reported_size(body, density);
                let size = svg_size(body);
                // pyro: its bytes too, for a canvas that draws it (pyro-canvas rasterizes SVG).
                raster = Some(r);
                return Some(size);
            }
            // A PNG/GIF/JPEG/WebP whose header does not parse is corrupt: `error`, as Chromium
            // (and as `fetch_for_load_event` has it for `<object>` and SVG `<image>`). A format
            // without a header parser here (AVIF, ICO, ...) loads with no natural size.
            if !ok_status
                || matches!(r.mime.as_str(), "image/png" | "image/gif" | "image/jpeg" | "image/webp" | "image/jxl")
            {
                return None;
            }
            decodable = true;
            r.mime.starts_with("image/").then_some(None)
        });
        let decodable = decodable && outcome.is_some();
        // The density-corrected natural size (HTML): a `2x` candidate of 200 px is 100 px wide,
        // multiplied by EXIF resolution density when present.
        let (dx, dy) = if density > 0.0 && density != 1.0 {
            (density * exif_density.0, density * exif_density.1)
        } else {
            exif_density
        };
        let natural =
            outcome.flatten().map(|(w, h)| if dx != 1.0 || dy != 1.0 { (w / dx, h / dy) } else { (w, h) });
        // An SVG with one natural dimension is laid out at its completed, density-corrected
        // size; one with none keeps sizing from its ratio in layout.
        let natural = natural.or(reported.filter(|(_, intrinsic)| *intrinsic).map(|(size, _)| size));
        let reported = reported.map(|(size, _)| size);
        let animated = decodable && raster.as_ref().is_some_and(|r| pyro_raster::is_animated_image(&r.body));
        {
            let mut dom = bindings.dom.borrow_mut();
            dom.set_natural_size(node, natural);
            dom.set_reported_natural_size(node, reported);
            dom.set_animated_image(node, animated);
        }
        // pyro: a successful load goes into the list of available images (HTML "update the image
        // data"), its bytes with it for a canvas the script makes later.
        let raster = raster.filter(|r| r.body.len() <= MAX_IMAGE_BYTES);
        let request_referrer = key.as_ref().map(|key| (key.policy, key.referrer_source.clone(), key.referer.clone()));
        if let Some(key) = key {
            let mut used = false;
            if let (Some(state), Some(bodies)) = (self.doc(page), self.layout_bodies(page.page)) {
                for (slot, source, policy) in bodies.dispatched_images(&crate::document_client(&state.main_frame), &request_url) {
                    let options = slot.options();
                    let mut request = crate::subresource_request_with(&state.main_frame, page.page, request_url.clone(), crate::ResourceKind::Image, &crate::SubresourceOptions {
                        crossorigin: options.crossorigin.clone(), referrer: options.referrer.clone(),
                        referrer_policy: options.referrer_policy.as_deref().and_then(pyro_net::ReferrerPolicy::parse),
                        ..Default::default()
                    });
                    let current = Shape::of(self, &request);
                    request.referrer = source;
                    request.referrer_policy = pyro_net::ReferrerPolicy::parse(&policy);
                    if Shape::of(self, &request).as_ref() != Some(&key) {
                        if current.as_ref() == Some(&key) { bodies.invalidate_image(&slot); }
                        continue;
                    }
                    let body = raster.as_ref().filter(|resource| resource.immutable_local).map(|resource| pyro_dom::layout::LayoutBody {
                        image_lease: None,
                        bytes: resource.body.clone(), final_url: resource.url.clone(), status: resource.status,
                        opaque: crate::loader::is_opaque(resource, cors, &state.main_frame.origin),
                        referrer_policy: resource.referrer_policy.map(|policy| policy.as_str().to_owned()),
                        content_dpr_bits: resource.content_dpr.map(|d| (d as f32).to_bits()),
                    });
                    used |= bodies.refresh_image(&slot, body);
                }
            }
            if !used && bindings.dom.borrow().is_connected(node) == Ok(true) {
                if let (Some(mut state), Some(resource)) = (self.doc_mut(page), raster.as_ref()) {
                    state.images.offer(key.clone(), node, resource, &bindings);
                }
            }
            if outcome.is_none() && bindings.is_service_worker_controlled() && bindings.dom.borrow().is_connected(node) == Ok(true) {
                if let Some(mut state) = self.doc_mut(page) {
                    state.images.failures.retain(|(old, owner, _)| old != &key && *owner != node);
                    if state.images.failures.len() >= 64 { state.images.failures.pop_front(); }
                    state.images.failures.push_back((key, node, error.unwrap_or_else(|| format!("{request_url}: not an image"))));
                }
            }
        }
        // pyro: a no-cors response is clean only if its tainting is "basic": not one whose redirect
        // chain went to another origin, though it ended at the document's.
        let clean = raster.as_ref().is_some_and(|r| cors || r.cors_same_origin || (!r.opaque && self.image_origin_clean(page, &r.url)));
        if outcome.is_some() && density == 1.0 {
            let frag = raster.as_ref().and_then(|r| url::Url::parse(&r.url).ok()).and_then(|u| u.fragment().map(str::to_owned));
            bindings.remember_available_image(
                &request_url,
                cors_state,
                pyro_webapi::AvailableImage {
                    request_referrer,
                    natural,
                    reported,
                    bytes: raster.as_ref().and_then(|r| bindings.retain_image_source(r.body.clone())).map(|bytes| (bytes, clean)),
                    fragment: frag,
                    animated,
                },
            );
        }
        // Canvas drawing decodes the pixels from the bytes, when the
        // document may draw images (it has a canvas or used canvas APIs).
        if let Some(r) = raster.filter(|_| cors || bindings.wants_image_bytes()) {
            let frag = url::Url::parse(&r.url).ok().and_then(|u| u.fragment().map(str::to_owned));
            bindings.set_image_bytes(node, r.body, clean);
            bindings.set_image_fragment(node, frag);
        }
        bindings.image_loaded(node, &src, decodable);
        let mut suppress_error = false;
        if let Some(mut state) = self.doc_mut(page) {
            if let Some(image) = state.images.entries.get_mut(&node).filter(|i| i.generation == generation) {
                image.outcome = Some(outcome.is_some());
                suppress_error = image.env_change && outcome.is_none();
            }
        }
        // A later owner-thread task: no DOM/state borrow survives dispatch.
        if !suppress_error {
            pyro_webapi::lifecycle::resource_loaded(bindings, node, outcome.is_some());
        }
        bindings.keep_loading_image(node, false);
        drop(hold);

        self.maybe_fire_load(page);
    }

    /// HTML "origin-clean" for an image response at `url` (no CORS mode:
    /// images load without `crossorigin`): same-origin with the document,
    /// or a `data:`/`blob:` URL.
    pub(crate) fn image_origin_clean(&self, page: FrameKey, url: &str) -> bool {
        if url.starts_with("data:") || url.starts_with("blob:") {
            return true;
        }
        let Some(state) = self.doc(page) else { return false };
        // The document's origin: opaque in a sandboxed frame, inherited by
        // about:blank and about:srcdoc documents.
        let document = &state.main_frame.origin;
        document != "null" && *document == crate::loader::origin_of(url)
    }

    /// HTML `<object>` "obtain the resource": a connected, rendered `<object>` with a `data` URL fetches it;
    /// a failed fetch (network error, a non-2xx status) fires `error`, any other response `load`
    /// (what the content is drawn as is the renderer's). An object without `data` gets no
    /// event (it shows its fallback content). Pending fetches delay the window's `load`.
    pub(crate) fn object_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let base = state.main_frame.base_url.clone();
        let loaded = state.main_frame.loaded;
        let (connected, data) = {
            let dom = bindings.dom.borrow();
            (dom.is_connected(node).unwrap_or(false), dom.get_attribute(node, "data").ok().flatten().map(str::to_owned))
        };
        // "If the element is not being rendered": fallback, nothing is fetched (an `<object>`
        // in a `display: none` subtree neither loads nor delays the window's `load`).
        let rendered = connected && {
            let dom = bindings.dom.borrow();
            rendered_as_laid_out(&bindings.layout(), &dom, node)
                .unwrap_or_else(|| bindings.layout().check_visibility(&dom, node, Default::default()))
        };
        if connected && !rendered && data.is_some() {
            self.note_hidden_object(page, node);
        }
        let source = match data.filter(|_| rendered) {
            None => Source::None,
            Some(v) if v.trim().is_empty() => Source::None,
            Some(v) => {
                let dom = bindings.dom.borrow();
                resolve_image_url(&dom, node, &base, v.trim())
                    .map_or(Source::Invalid, |u| Source::Url(u.to_string()))
            }
        };
        drop(state);
        let source = if rendered && matches!(source, Source::None) {
            object_without_url_csp(&bindings, node, &base, pyro_net::csp::RequestDest::Object);
            // Fallback for a rendered `<object>` with no/empty `data`: fire `error` (Firefox behavior;
            // WPT editing/crashtests/inserthorizontalrule-in-textarea-in-editor-and-undo-on-error-events.html).
            Source::Invalid
        } else {
            source
        };
        self.fetch_for_load_event(page, node, &bindings, loader, base, loaded, source, false, 0, ResourceKind::Object);
    }

    /// HTML "reacting to environment changes": when the viewport (its size, device pixel ratio,
    /// media features) is not the one the responsive `<img>`s of `page`'s document last selected
    /// for, each runs "update the image data" again (a `srcset` with `w` descriptors and `sizes`,
    /// a `<picture>`'s `<source media>`); one whose selected URL changed requests it. Runs at the
    /// microtask checkpoint, only for documents that have such images.
    pub(crate) fn reselect_responsive_images(&mut self, page: FrameKey) {
        let Some(state) = self.doc(page) else { return };
        if state.images.responsive.is_empty() {
            return;
        }
        let loaded = state.main_frame.loaded;
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        drop(state);
        // A store borrowed elsewhere: at the next checkpoint.
        if bindings.dom.try_borrow().is_err() {
            return;
        }
        let viewport = bindings.viewport();
        let needs_reselect = self.doc(page).is_some_and(|state| {
            !(state.images.responsive.values().all(|seen| *seen == viewport) && state.images.auto_widths.is_empty())
        });
        if !needs_reselect {
            return;
        }
        let mut nodes: Vec<NodeId> = {
            let Some(mut state) = self.doc_mut(page) else { return };
            let dom = bindings.dom.borrow();
            // (Removed nodes, and those adopted into another document, leave the set here.)
            state.images.responsive.retain(|node, _| dom.is_alive(*node) && dom.node_document(*node).ok() == Some(bindings.document()));
            state.images.auto_widths.retain(|node, _| dom.is_alive(*node) && dom.node_document(*node).ok() == Some(bindings.document()));
            // Each image's own selection viewport is compared: one selected after a change is current.
            let nodes: Vec<NodeId> = state.images.responsive.iter().filter(|(_, seen)| **seen != viewport).map(|(node, _)| *node).collect();
            for node in &nodes {
                state.images.responsive.insert(*node, viewport.clone());
            }
            nodes
        };
        // `sizes="auto"` lazy images also react when their laid-out concrete width changes.
        let has_auto = self.doc(page).is_some_and(|s| !s.images.auto_widths.is_empty());
        if has_auto && (loaded || bindings.layout().style().engine_current(&bindings.dom.borrow())) {
            let stamp = bindings.layout().observation_stamp(&bindings.dom.borrow());
            if self.doc(page).is_some_and(|s| s.images.auto_stamp.as_ref() != Some(&stamp)) {
                {
                    let dom = bindings.dom.borrow();
                    if !bindings.layout().style().engine_current(&dom) {
                        bindings.layout().synced_geometry_source(&dom);
                    }
                }
                if !bindings.owed_resize_observer_work() {
                    let stamp = bindings.layout().observation_stamp(&bindings.dom.borrow());
                    if let Some(mut state) = self.doc_mut(page) {
                        state.images.auto_stamp = Some(stamp);
                        let dom = bindings.dom.borrow();
                        let auto_nodes: Vec<NodeId> = state.images.auto_widths.keys().copied().collect();
                        for node in auto_nodes {
                            if nodes.contains(&node) || !state.images.responsive.contains_key(&node) {
                                continue;
                            }
                            let is_auto = dom.is_connected(node).unwrap_or(false)
                                && dom.get_attribute(node, "loading").ok().flatten().is_some_and(|l| l.eq_ignore_ascii_case("lazy"))
                                && dom.get_attribute(node, "sizes").ok().flatten().is_some_and(|s| {
                                    s.split(',').next().is_some_and(|first| first.trim().eq_ignore_ascii_case("auto"))
                                });
                            if !is_auto || rendered_as_laid_out(&bindings.layout(), &dom, node) != Some(true) {
                                continue;
                            }
                            if let Some((new_w, new_cover_h)) = lazy_auto_size(&bindings, &dom, node) {
                                let old_w = state.images.auto_widths.get(&node).copied().unwrap_or(0.0);
                                let candidate_changed = (new_w - old_w).abs() <= f64::EPSILON
                                    && dom
                                        .picture_candidate_auto_2d(node, &bindings.viewport(), Some((new_w, new_cover_h)))
                                        .is_some_and(|c| {
                                            let base = crate::loader::node_base_url(&dom, node).unwrap_or_default();
                                            let resolved = resolve_image_url(&dom, node, &base, &c.url)
                                                .map(|u| u.to_string())
                                                .unwrap_or(c.url);
                                            state.images.entries.get(&node).is_some_and(|e| e.url != resolved)
                                        });
                                if (new_w - old_w).abs() > f64::EPSILON || candidate_changed {
                                    if pyro_webapi::intersection_observer::lazy_load_intersects(&bindings, node) {
                                        state.images.approved.insert(node);
                                    }
                                    nodes.push(node);
                                }
                            }
                        }
                    }
                }
            }
        }
        for node in nodes {
            self.image_event_inner(page, node, false, true);
        }
    }

    /// The deferred lazy images of `page` that are rendered now run their steps again (select
    /// with their layout, then fetch).
    pub(crate) fn fetch_rendered_images(&mut self, page: FrameKey) {
        let Some((has_offers, has_deferred)) =
            self.doc(page).map(|s| (!s.images.offers.is_empty(), !s.images.deferred.is_empty()))
        else {
            return;
        };
        if !has_offers && !has_deferred {
            return;
        }
        let Some(mut state) = self.doc_mut(page) else { return };
        if let Some(bindings) = state.main_frame.page_dom.as_ref().filter(|_| !state.images.offers.is_empty()).cloned() {
            let dom = bindings.dom.borrow();
            if state.images.offers_tree_version != Some(dom.tree_version()) {
                state.images.offers.retain(|(_, owner, ..)| dom.is_connected(*owner) == Ok(true));
                state.images.offers_tree_version = Some(dom.tree_version());
            }
        }
        if state.images.deferred.is_empty() {
            return;
        }
        let nodes: Vec<NodeId> = state.images.deferred.keys().copied().collect();
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loaded = state.main_frame.loaded;
        drop(state);
        // As Chrome, from the first layout (a lazy image never delays `load`, see
        // `blocks_load`). Before `load` only from a layout that is already current: the check
        // must not run layout at each checkpoint of a parse.
        if !loaded {
            let layout = bindings.layout();
            let current = bindings.dom.try_borrow().is_ok_and(|dom| layout.style().engine_current(&dom));
            if !current {
                return;
            }
        }
        // Checked again only when the DOM, style, viewport or a scroll offset changed, this
        // document's or that of a frame it is shown in (this runs at every microtask
        // checkpoint).
        let stamp = (self.lazy_stamp(page), loaded);
        if self.doc(page).is_some_and(|p| p.images.lazy_checked.as_ref() == Some(&stamp)) {
            return;
        }
        for node in nodes {
            let connected = {
                let dom = bindings.dom.borrow();
                // Gone, or adopted into another document (which runs its own steps for it): no
                // longer this document's to load.
                if !dom.is_alive(node) || dom.node_document(node).ok() != Some(bindings.document()) {
                    drop(dom);
                    if let Some(mut p) = self.doc_mut(page) {
                        p.images.deferred.remove(&node);
                    }
                    continue;
                }
                dom.is_connected(node).unwrap_or(false)
            };
            if connected && pyro_webapi::intersection_observer::lazy_load_intersects(&bindings, node) {
                if let Some(mut p) = self.doc_mut(page) {
                    p.images.approved.insert(node);
                }
                self.image_event_with(page, node, false);
            }
        }
        // After the checks, which may have synced layout.
        let stamp = (self.lazy_stamp(page), loaded);
        if let Some(mut p) = self.doc_mut(page) {
            p.images.lazy_checked = Some(stamp);
        }
    }

    /// The observation stamps of `page`'s document and of the documents of the frames it is
    /// shown in, up to the top-level one: a lazy image of a child frame intersects the
    /// top-level viewport through each of them (`lazy_load_intersects`), so a scroll or
    /// layout change of any of them may bring it into view.
    fn lazy_stamp(&self, page: FrameKey) -> Vec<LazyStamp> {
        let host = self.page(page.page).map(|p| p.frames.clone());
        let mut stamps = Vec::new();
        let mut key = page;
        loop {
            if let Some(bindings) = self.doc(key).and_then(|d| d.main_frame.page_dom.clone()) {
                stamps.push(bindings.layout().observation_stamp(&bindings.dom.borrow()));
            }
            let Some(parent) = host.as_ref().filter(|_| key.child.is_some()).map(|h| h.parent_key(key)) else {
                return stamps;
            };
            if parent == key {
                return stamps;
            }
            key = parent;
        }
    }

    /// pyro: deferred lazy images and iframes of `page`'s documents start loading before a
    /// capture: every one for printing (Chrome loads lazy content to print), those near the
    /// viewport for a screenshot (one taken right at `load` precedes the lazy load check).
    /// What started, for [`Browser::lazy_loading`].
    pub fn approve_lazy_content(&mut self, page: crate::PageId, all: bool) -> LazyStarted {
        let mut started = LazyStarted::default();
        let Some(host) = self.page(page).map(|p| p.frames.clone()) else { return started };
        for key in host.keys() {
            let Some((bindings, nodes)) = self.doc(key).and_then(|d| {
                Some((d.main_frame.page_dom.clone()?, d.images.deferred.keys().copied().collect::<Vec<NodeId>>()))
            }) else {
                continue;
            };
            for node in nodes {
                let connected = bindings.dom.borrow().is_connected(node).unwrap_or(false);
                if !connected || !(all || pyro_webapi::intersection_observer::lazy_load_intersects(&bindings, node)) {
                    continue;
                }
                if let Some(mut p) = self.doc_mut(key) {
                    p.images.approved.insert(node);
                }
                self.image_event_with(key, node, false);
                if all {
                    started.images.push((key, node));
                }
            }
        }
        let frames: Vec<FrameKey> = host.lazy_frames.borrow().iter().map(|(k, _)| *k).collect();
        for key in frames {
            let Some(frame) = host.frame(key) else { continue };
            let Some(owner) = frame.owner else { continue };
            let parent = self.doc(host.parent_key(key)).and_then(|d| d.main_frame.page_dom.clone());
            if !(all || parent.is_some_and(|p| pyro_webapi::intersection_observer::lazy_load_intersects(&p, owner))) {
                continue;
            }
            host.approve_lazy_frame(key, frame.loader_id.clone());
            started.frames.push(key);
        }
        started
    }

    /// pyro: whether what [`Browser::approve_lazy_content`] started still loads: one of its
    /// images, or (`frames`) one of its iframes' attribute processing or navigation.
    pub fn lazy_loading(&self, started: &LazyStarted, frames: bool) -> bool {
        started.images.iter().any(|(key, node)| self.doc(*key).is_some_and(|d| d.images.entries.get(node).is_some_and(|i| i.pending)))
            || (frames
                && started.frames.iter().any(|key| {
                    self.doc(*key).is_some_and(|d| d.pending_loader.is_some() || d.pending_frame_attributes > 0)
                }))
    }

    /// pyro: whether a document of `page` still loads an image, or a frame's navigation or
    /// attribute processing is pending (what a print of lazy content waits for).
    pub fn content_loading(&self, page: crate::PageId) -> bool {
        let Some(host) = self.page(page).map(|p| p.frames.clone()) else { return false };
        host.keys().into_iter().any(|key| {
            self.doc(key).is_some_and(|d| {
                d.images.entries.values().any(|i| i.pending) || d.pending_loader.is_some() || d.pending_frame_attributes > 0
            })
        })
    }

    /// Remembers the `<object>`/`<embed>` `node`, not fetched while not being rendered.
    fn note_hidden_object(&self, page: FrameKey, node: NodeId) {
        if let Some(p) = self.page(page.page) {
            let mut hidden = p.frames.hidden_objects.borrow_mut();
            if !hidden.iter().any(|(_, n)| *n == node) {
                hidden.push((page, node));
            }
        }
    }

    /// HTML runs an `<object>`'s or `<embed>`'s steps again when its rendering changes: those not
    /// fetched while not being rendered that are rendered now are fetched (`object_event`,
    /// `embed_event`, which remember them again when they are still not rendered).
    pub(crate) fn fetch_rendered_objects(&mut self, host: &Rc<crate::frames::FrameHost>) {
        if host.hidden_objects.borrow().is_empty() {
            return;
        }
        // Decided once per completed layout, never syncing (this runs at every microtask
        // checkpoint): nothing changes until the engine syncs again.
        let synced = host.hidden_objects.borrow().first().and_then(|(page, _)| {
            let bindings = self.doc(*page).and_then(|p| p.main_frame.page_dom.clone())?;
            let stamp = bindings.layout().style().engine_sync_stamp();
            Some(stamp)
        });
        // An object connected since that layout is not in it: checked (and fetched) now.
        let unseen = host.hidden_objects.borrow().iter().any(|(page, node)| {
            self.doc(*page).and_then(|p| p.main_frame.page_dom.clone()).is_some_and(|b| {
                let dom = b.dom.borrow();
                dom.is_connected(*node).unwrap_or(false) && b.layout().style().displayed_as_synced(&dom, *node).is_none()
            })
        });
        if let Some(stamp) = synced {
            if stamp == host.hidden_checked_at.get() && !unseen {
                return;
            }
            host.hidden_checked_at.set(stamp);
        }
        let hidden = std::mem::take(&mut *host.hidden_objects.borrow_mut());
        for (page, node) in hidden {
            let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { continue };
            let (connected, embed, rendered) = {
                let dom = bindings.dom.borrow();
                let connected = dom.is_connected(node).unwrap_or(false);
                let embed = dom.element(node).is_ok_and(|e| &*e.name.local == "embed");
                (connected, embed, connected && rendered_as_laid_out(&bindings.layout(), &dom, node) != Some(false))
            };
            if !connected {
                continue;
            }
            if !rendered {
                host.hidden_objects.borrow_mut().push((page, node));
            } else {
                self.apply_same_document_url(page);
                if embed { self.embed_event(page, node); } else { self.object_event(page, node); }
            }
        }
    }

    /// `<embed src>` (HTML "the embed element"): a rendered one fetches its `src`; the response's
    /// Content-Type decides whether it shows a document (a child navigable, which fires its
    /// `load`), else `load` fires when the fetch is done. An `<embed>` whose `type` or URL already
    /// names a document is a frame container from the start (frames.rs).
    pub(crate) fn embed_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let base = state.main_frame.base_url.clone();
        let loaded = state.main_frame.loaded;
        let (connected, src) = {
            let dom = bindings.dom.borrow();
            (dom.is_connected(node).unwrap_or(false), dom.get_attribute(node, "src").ok().flatten().map(str::to_owned))
        };
        let rendered = connected && {
            let dom = bindings.dom.borrow();
            rendered_as_laid_out(&bindings.layout(), &dom, node)
                .unwrap_or_else(|| bindings.layout().check_visibility(&dom, node, Default::default()))
        };
        if connected && !rendered && src.is_some() {
            self.note_hidden_object(page, node);
        }
        let source = match src.filter(|_| rendered) {
            None => Source::None,
            Some(v) if v.trim().is_empty() => Source::None,
            Some(v) => {
                let dom = bindings.dom.borrow();
                resolve_image_url(&dom, node, &base, v.trim())
                    // A `javascript:` URL in `src` does nothing (no fetch, no `load`).
                    .filter(|u| u.scheme() != "javascript")
                    .map_or(Source::None, |u| Source::Url(u.to_string()))
            }
        };
        drop(state);
        if rendered && matches!(source, Source::None) {
            object_without_url_csp(&bindings, node, &base, pyro_net::csp::RequestDest::Embed);
        }
        self.fetch_for_load_event(page, node, &bindings, loader, base, loaded, source, false, 0, ResourceKind::Embed);
    }

    /// SVG `<image>` (SVG 2 §5.7): a connected one fetches its `href` (or
    /// `xlink:href`) for its `load` and `error` events, as `<object>` does
    /// (the renderer draws the image itself). No `href`, no event. Its fetch
    /// delays the window's `load`. Instances of `<use>` load theirs.
    pub(crate) fn svg_image_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let base = state.main_frame.base_url.clone();
        let loaded = state.main_frame.loaded;
        let href = {
            let dom = bindings.dom.borrow();
            // SVG `<image>` in the active document fetches even when detached (as Chrome does,
            // e.g. `document.createElementNS(svg, 'image')` with `xlink:href` before `drawImage`).
            let active = dom.node_document(node).ok() == Some(bindings.document());
            active
                .then(|| {
                    dom.get_attribute(node, "href")
                        .ok()
                        .flatten()
                        .or_else(|| dom.get_attribute_ns(node, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten())
                        .map(str::to_owned)
                })
                .flatten()
        };
        let source = match href.as_deref() {
            None => Source::None,
            Some(v) if v.trim().is_empty() => Source::None,
            Some(v) => {
                let dom = bindings.dom.borrow();
                match crate::loader::node_base_url(&dom, node) {
                    // HTML "encoding-parse a URL", as Chromium resolves SVG references: the query
                    // in the document's encoding.
                    Some(_) => url::Url::parse(&pyro_webapi::html::resolve_url(&dom, node, v.trim()))
                        .map_or(Source::Invalid, |u| Source::Url(u.to_string())),
                    None => url::Url::parse(&base)
                        .ok()
                        .and_then(|b| b.join(v.trim()).ok())
                        .map_or(Source::Invalid, |u| Source::Url(u.to_string())),
                }
            }
        };
        drop(state);
        // pyro: its `crossorigin` (a CORS settings attribute) is its request's mode, as an `<img>`'s.
        let cors = image_cors(&bindings.dom.borrow(), node);
        self.fetch_for_load_event(page, node, &bindings, loader, base, loaded, source, true, cors, ResourceKind::SvgImage);
        // pyro: the attribute value the request is for, which `decode()` settles against.
        if let Some(raw) = href {
            if let Some(mut image) = self.doc_mut(page).and_then(|p| p.filter_map(|p| p.images.entries.get_mut(&node)))
            {
                if image.pending {
                    image.src = raw;
                }
            }
        }
    }

    /// Fetches an external resource referenced by an SVG `<use href="...">` element (SVG 2 § 5.6),
    /// recording its Resource Timing entry with initiatorType `"other"`.
    pub(crate) fn svg_use_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let frame = state.main_frame.clone();
        let base = frame.base_url.clone();
        enum Target {
            Http(String),
            Error(String),
            Local,
        }
        let target = {
            let dom = bindings.dom.borrow();
            if !dom.is_connected(node).unwrap_or(false) {
                Target::Local
            } else if let Some(href) = dom
                .get_attribute(node, "href")
                .ok()
                .flatten()
                .or_else(|| dom.get_attribute_ns(node, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten())
            {
                let href = href.trim();
                if href.is_empty() || href.starts_with('#') {
                    Target::Local
                } else {
                    // HTML "encoding-parse a URL": the query in the document's encoding.
                    let href_resolved = pyro_webapi::html::resolve_url(&dom, node, href);
                    match url::Url::parse(&href_resolved).ok().filter(|_| !href_resolved.is_empty()) {
                        Some(mut resolved) => {
                            if !matches!(resolved.scheme(), "http" | "https") {
                                Target::Error(href.to_owned())
                            } else {
                                resolved.set_fragment(None);
                                let mut doc_url = url::Url::parse(&base).ok();
                                if let Some(u) = doc_url.as_mut() {
                                    u.set_fragment(None);
                                }
                                if doc_url.as_ref() == Some(&resolved) {
                                    Target::Local
                                } else {
                                    Target::Http(resolved.to_string())
                                }
                            }
                        }
                        None => Target::Error(href.to_owned()),
                    }
                }
            } else {
                Target::Local
            }
        };
        let (url, immediate_error) = match target {
            Target::Local => {
                drop(state);
                if let Some(mut doc) = self.doc_mut(page) {
                    doc.images.remove_entry(node);
                }
                return;
            }
            Target::Http(url) => (url, false),
            Target::Error(url) => (url, true),
        };
        if state.images.entries.get(&node).is_some_and(|i| i.url == url) {
            return;
        }
        drop(state);
        let Some(mut doc) = self.doc_mut(page) else { return };
        doc.images.svg_use_seq = doc.images.svg_use_seq.wrapping_add(1);
        let next_gen = doc.images.svg_use_seq;
        doc.images.insert_entry(
            node,
            Image {
                _node: None,
                url: url.clone(),
                src: url.clone(),
                density: 1.0,
                generation: next_gen,
                pending: false,
                blocks_load: false,
                lazy: false,
                cancel: None,
                request_state: (0, None, None),
                outcome: None,
                env_change: false,
            },
        );
        if immediate_error {
            drop(doc);
            if bindings.dom.borrow_mut().add_ref(node).is_err() {
                return;
            }
            let hold = ResourceNode { dom: bindings.dom.clone(), node };
            let weak = Rc::downgrade(&bindings);
            let loader = frame.loader_id.clone();
            let expected_url = url.clone();
            self.scheduler().post(TaskSource::Networking, move |b| {
                let _pin = &hold;
                if b.doc(page).is_some_and(|p| {
                    p.main_frame.loader_id == loader
                        && p.images.entries.get(&hold.node).is_some_and(|i| i.url == expected_url && i.generation == next_gen)
                }) {
                    if let Some(bindings) = weak.upgrade() {
                        pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, false);
                    }
                }
            });
            return;
        }
        match doc.images.svg_use_urls.get_mut(&url) {
            Some(SvgUseFetch::Done(ok)) => {
                let ok = *ok;
                drop(doc);
                if bindings.dom.borrow_mut().add_ref(node).is_err() {
                    return;
                }
                let hold = ResourceNode { dom: bindings.dom.clone(), node };
                let weak = Rc::downgrade(&bindings);
                let loader = frame.loader_id.clone();
                let expected_url = url;
                self.scheduler().post(TaskSource::Networking, move |b| {
                    let _pin = &hold;
                    if b.doc(page).is_some_and(|p| {
                        p.main_frame.loader_id == loader
                            && p.images.entries.get(&hold.node).is_some_and(|i| i.url == expected_url && i.generation == next_gen)
                    }) {
                        if let Some(bindings) = weak.upgrade() {
                            pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, ok);
                        }
                        b.maybe_fire_load(page);
                    }
                });
                return;
            }
            Some(SvgUseFetch::Pending { waiters, .. }) => {
                waiters.push((node, next_gen));
                return;
            }
            None => {}
        }
        drop(doc);
        let Some(resource_loader) = self.loader_for(page) else { return };
        if let Some(mut doc) = self.doc_mut(page) {
            doc.images.svg_use_urls.insert(
                url.clone(),
                SvgUseFetch::Pending { waiters: vec![(node, next_gen)], cancel: None },
            );
        } else {
            return;
        }
        let request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url: url.clone(),
            kind: ResourceKind::SvgImage,
            page: page.page,
            referrer: Some(base),
            referrer_policy: None,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin: Some("anonymous".to_owned()),
            initiator: Some(pyro_webapi::resource_timing::Initiator::Other),
            initiator_url: bindings.dom.borrow().resource_initiator(node).map(str::to_owned),
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
        };
        let bindings_cb = bindings.clone();
        let expected_url = url.clone();
        let loader_cb = frame.loader_id.clone();
        if let Some(cancel) = self.fetch_document_resource(
            page,
            &resource_loader,
            request,
            Box::new(move |browser, result| {
                let ok = result.is_ok_and(|r| (200..300).contains(&r.status) && pyro_dom::xml::is_well_formed_xml(&r.body));
                let waiters = {
                    let Some(mut doc) = browser.doc_mut(page) else { return };
                    if doc.main_frame.loader_id != loader_cb {
                        return;
                    }
                    match doc.images.svg_use_urls.insert(expected_url.clone(), SvgUseFetch::Done(ok)) {
                        Some(SvgUseFetch::Pending { waiters, .. }) => waiters,
                        _ => Vec::new(),
                    }
                };
                for (waiter_node, waiter_gen) in waiters {
                    let still_active = browser.doc(page).is_some_and(|d| {
                        d.images.entries.get(&waiter_node).is_some_and(|i| i.url == expected_url && i.generation == waiter_gen)
                    });
                    if still_active {
                        pyro_webapi::lifecycle::resource_loaded(&bindings_cb, waiter_node, ok);
                    }
                }
                browser.maybe_fire_load(page);
            }),
        ) {
            if let Some(mut doc) = self.doc_mut(page) {
                if let Some(SvgUseFetch::Pending { cancel: slot, .. }) = doc.images.svg_use_urls.get_mut(&url) {
                    *slot = Some(cancel);
                    return;
                }
            }
            cancel.disarm();
        }
    }

    /// Fetches `source` for `node`'s `load` / `error` events only (`<object>`,
    /// SVG `<image>`): a failed fetch or a non-2xx status is `error`, and with
    /// `image` so is a body no image decoder takes (an empty one, or a PNG,
    /// GIF, JPEG or WebP whose header does not parse).
    #[allow(clippy::too_many_arguments)]
    fn fetch_for_load_event(
        &mut self,
        page: FrameKey,
        node: NodeId,
        bindings: &Rc<PageDom>,
        loader: LoaderId,
        base: String,
        loaded: bool,
        source: Source,
        image: bool,
        // pyro: the CORS state of an SVG `<image>`'s request (0: none, 1: anonymous, 2:
        // use-credentials).
        cors: u8,
        // The request's kind: `Object`, `Embed` or `SvgImage` (its Fetch destination and CSP directive).
        kind: ResourceKind,
    ) {
        let bindings = bindings.clone();
        let Some(state) = self.doc(page) else { return };
        // pyro: the request it has: its URL and its CORS mode (a change of either is a new request,
        // with its own tainting, never the old image).
        let current = state.images.entries.get(&node).map(|i| (i.url.clone(), i.request_state.0));
        drop(state);
        let url = match source {
            Source::Url(url) if current.as_ref() == Some(&(url.clone(), cors)) => return,
            Source::Url(url) => url,
            Source::None => {
                self.doc_mut(page).expect("page").images.remove_entry(node);
                return;
            }
            Source::Invalid => {
                self.doc_mut(page).expect("page").images.remove_entry(node);
                self.image_error_task(page, loader, &bindings, node);
                return;
            }
        };
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = Rc::new(ResourceNode { dom: bindings.dom.clone(), node });
        let generation = {
            let mut guard = self.doc_mut(page).expect("page");
            let images = &mut guard.images;
            images.generation += 1;
            let generation = images.generation;
            images.track(
                node,
                Image {
                    _node: Some(hold),
                    url: url.clone(),
                    src: String::new(),
                    density: 1.0,
                    generation,
                    pending: true,
                    blocks_load: !loaded,
                    lazy: false,
                    cancel: None,
                    request_state: (cors, None, None),
                    outcome: None,
                    env_change: false,
                },
            );
            generation
        };
        let weak = Rc::downgrade(&bindings);
        // pyro: the layout body key of the request as sent (set below, once it is built).
        let key: Rc<std::cell::RefCell<Option<pyro_dom::layout::LayoutBodyKey>>> = Rc::default();
        let finish_key = key.clone();
        let finish = move |b: &mut Browser, result: Result<Resource, String>| {
            let Some(bindings) = weak.upgrade() else { return };
            let key = finish_key.borrow_mut().take();
            b.finish_object(page, &loader, &bindings, node, generation, result, image, key);
        };
        // An `<object>`'s about: URL (about:blank) is a document of its own, never fetched: it
        // loads, as in Chromium (an SVG `<image>`'s is no image and fails).
        let about = !image && url::Url::parse(&url).is_ok_and(|u| u.scheme() == "about");
        if url.starts_with("blob:") || about {
            let ok = about || bindings.blob_url(&url).is_some();
            self.scheduler().post(TaskSource::Networking, move |b| {
                finish(b, if ok { Ok(Resource { url: String::new(), status: 200, mime: String::new(), charset: None, multipart_boundary: None, body: Default::default(), immutable_local: false, content_disposition: None, header_csp: None, allow_csp_from: None, refresh: None, content_language: None, content_dpr: None, last_modified: None, reporting_endpoints: None, permissions_policy: None, dictionary_links: Vec::new(), speculation_rules: Vec::new(), no_vary_search: None, credentialed_prerender: false, prerender_cross_origin_frames: false, cache_control_no_store: false, activation_beacon: None, accept_ch: None, referrer_policy: None, sent_referrer: None, origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false, embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone, embedder_reporting: Default::default(), coop: Vec::new(), timing: None, partial: None, nosniff: false, opaque: false, cors_same_origin: false, connection_allowlist: None, link_fetches: Vec::new(), integrity_headers: None, integrity_policy: None, x_frame_options: None, allow_connection_allowlist_from: None }) } else { Err("revoked or unknown blob URL".into()) })
            });
            return;
        }
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        let frame = self.doc(page).expect("page").main_frame.clone();
        let request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url,
            kind,
            page: page.page,
            referrer: Some(base),
            referrer_policy: None,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin: match cors {
                0 => None,
                2 => Some("use-credentials".to_owned()),
                _ => Some("anonymous".to_owned()),
            },
            initiator: Some(pyro_webapi::resource_timing::element_initiator(
                &bindings.dom.borrow(),
                node,
                pyro_webapi::resource_timing::Initiator::Other,
            )),
            initiator_url: bindings.dom.borrow().resource_initiator(node).map(str::to_owned),
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
        };
        *key.borrow_mut() = Some(crate::layout_key_of(&frame, &request, None));
        let cancel = self.fetch_document_resource(page, &resource_loader, request, Box::new(finish));
        if let Some(mut image) = self.doc_mut(page).and_then(|p| p.filter_map(|p| p.images.entries.get_mut(&node))) {
            image.cancel = cancel;
        }
    }

    fn finish_object(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        bindings: &Rc<PageDom>,
        node: NodeId,
        generation: u64,
        result: Result<Resource, String>,
        image: bool,
        // pyro: the layout body key of the request as sent (`layout_key_of`).
        key: Option<pyro_dom::layout::LayoutBodyKey>,
    ) {
        self.drain_dom_resources(page);
        let Some(mut state) = self.doc_mut(page).filter(|p| &p.main_frame.loader_id == loader) else { return };
        let (hold, url, cors, raw_src) = {
            let images = &mut state.images;
            let Some(entry) = images.entries.get_mut(&node).filter(|i| i.generation == generation && i.pending) else {
                return;
            };
            if let Some(cancel) = entry.cancel.take() {
                cancel.disarm();
            }
            Images::mark_entry_not_pending(entry, &mut images.blocking_count);
            (entry._node.take(), entry.url.clone(), entry.request_state.0, entry.src.clone())
        };
        drop(state);
        // pyro: an SVG `<image>`'s raster goes into the list of available images (a canvas draws
        // it from there), clean only for a CORS response or a non-opaque one of the document's
        // origin, as an `<img>`'s.
        if image {
            // pyro: whether the request failed, so a canvas tells a broken `<image>` from one still
            // loading (`PageDom::set_svg_image_broken`). Only a network error or a non-2xx status
            // counts: `dimensions` knows no SVG (nor AVIF, ICO, ...), whose valid responses are
            // images (WPT 2d.pattern.svgimage.zeroheight/zerowidth return null, not throw).
            let decoded = result.as_ref().ok().is_some_and(|r| (200..300).contains(&r.status));
            bindings.set_svg_image_broken(node, (!decoded).then_some(url.as_str()));
            if let Some(r) = result.as_ref().ok().filter(|r| (200..300).contains(&r.status) && r.body.len() <= MAX_IMAGE_BYTES) {
                let raster_dims = pyro_dom::image::dimensions(&r.body).map(|(w, h)| (w as f64, h as f64));
                let is_svg = r.mime == "image/svg+xml" || r.body.trim_ascii_start().starts_with(b"<svg");
                let intrinsic = raster_dims
                    .map(|(w, h)| pyro_dom::IntrinsicDims {
                        width: Some(w),
                        height: Some(h),
                        ratio: (w > 0.0 && h > 0.0).then_some(w / h),
                    })
                    .or_else(|| is_svg.then(|| svg_intrinsic_dims(&r.body)).flatten());
                let natural = raster_dims.or_else(|| {
                    intrinsic.and_then(|d| d.width.filter(|&w| w > 0.0).zip(d.height.filter(|&h| h > 0.0)))
                });
                {
                    let mut dom = bindings.dom.borrow_mut();
                    dom.set_natural_size(node, natural);
                    dom.set_intrinsic_dims(node, intrinsic);
                    dom.set_animated_image(node, raster_dims.is_some() && pyro_raster::is_animated_image(&r.body));
                }
                if let Some((w, h)) = raster_dims {
                    let clean = cors != 0 || r.cors_same_origin || (!r.opaque && self.image_origin_clean(page, &r.url));
                    let frag = url::Url::parse(&r.url).ok().and_then(|u| u.fragment().map(str::to_owned));
                    bindings.remember_available_image(
                        &url,
                        cors,
                        pyro_webapi::AvailableImage {
                            request_referrer: None,
                            natural: Some((w, h)),
                            reported: None,
                            bytes: bindings.retain_image_source(r.body.clone()).map(|bytes| (bytes, clean)),
                            fragment: frag,
                            animated: pyro_raster::is_animated_image(&r.body),
                        },
                    );
                }
            } else {
                let mut dom = bindings.dom.borrow_mut();
                dom.set_natural_size(node, None);
                dom.set_intrinsic_dims(node, None);
                dom.set_animated_image(node, false);
            }
        }
        // The page's layout engine lays the element out from the same body
        // (an `<object>` image's size), which it would otherwise fetch on its
        // own and might not have when `load` fires and scripts measure.
        // pyro: the document's own no-cors response only, with its URL after redirects, tainting
        // and status (`provide_layout_body`); a CORS one (an SVG `<image crossorigin>`'s) is another
        // request, which layout makes itself.
        if let Some(r) = result
            .as_ref()
            .ok()
            .filter(|r| cors == 0 && (200..300).contains(&r.status) && r.body.len() <= MAX_IMAGE_BYTES)
        {
            if let Some(key) = key {
                self.provide_layout_body(page, key, pyro_dom::layout::LayoutBody {
                    image_lease: None,
                    bytes: r.body.clone(),
                    final_url: r.url.clone(),
                    opaque: r.opaque,
                    status: r.status,
                    referrer_policy: r.referrer_policy.map(|p| p.as_str().to_owned()),
                    content_dpr_bits: r.content_dpr.map(|d| (d as f32).to_bits()),
                });
            }
        }
        // HTML "the object element": the response's Content-Type decides what the object shows.
        // A document gets a child navigable (which loads it and fires the element's `load`), as
        // when `type` says so.
        if !image {
            if let Some(r) = result.as_ref().ok().filter(|r| (200..300).contains(&r.status)) {
                let essence = r.mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
                // Without a Content-Type, the element's `type` or URL says.
                let document = if url.eq_ignore_ascii_case("about:blank") {
                    true
                } else if essence.is_empty() {
                    bindings.dom.borrow().element(node).is_ok_and(pyro_dom::iframe::object_hosts_document)
                } else {
                    essence == "text/html" || pyro_dom::parse::is_xml_mime(&essence)
                };
                if document {
                    // A later fetch of the same URL (after a `type` change) runs again.
                    if let Some(mut state) = self.doc_mut(page) {
                        state.images.remove_entry(node);
                    }
                    bindings.dom.borrow_mut().set_object_document(node);
                    drop(hold);
                    self.drain_dom_resources(page);
                    self.maybe_fire_load(page);
                    return;
                }
                if r.body.len() <= MAX_IMAGE_BYTES {
                    let raster_dims = pyro_dom::image::dimensions(&r.body).map(|(w, h)| (w as f64, h as f64));
                    let is_svg = essence == "image/svg+xml" || r.body.trim_ascii_start().starts_with(b"<svg");
                    let natural = raster_dims.or_else(|| {
                        is_svg
                            .then(|| svg_intrinsic_dims(&r.body))
                            .flatten()
                            .and_then(|d| d.width.filter(|&w| w > 0.0).zip(d.height.filter(|&h| h > 0.0)))
                    });
                    if natural.is_some() {
                        bindings.dom.borrow_mut().set_natural_size(node, natural);
                    }
                }
            }
        }
        // An `<embed>` fires `load` once its fetch is done, whatever came back.
        let embed = !image && bindings.dom.borrow().element(node).is_ok_and(|e| &*e.name.local == "embed");
        let ok = embed || result.is_ok_and(|r| {
            let essence = r.mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
            let is_raster_image = matches!(
                essence.as_str(),
                "image/png" | "image/gif" | "image/jpeg" | "image/webp" | "image/jxl"
            );
            (200..300).contains(&r.status)
                && ((!image && !is_raster_image) || {
                    let body = &r.body[..r.body.len().min(MAX_IMAGE_BYTES)];
                    !body.is_empty()
                        && (pyro_dom::image::dimensions(body).is_some()
                            || essence == "image/svg+xml"
                            || body.trim_ascii_start().starts_with(b"<svg")
                            || !is_raster_image)
                })
        });
        // pyro: an SVG `<image>`'s request settles its `decode()` calls, as an `<img>`'s does.
        if image {
            bindings.image_loaded(node, &raw_src, ok);
        }
        pyro_webapi::lifecycle::resource_loaded(bindings, node, ok);
        drop(hold);
        self.maybe_fire_load(page);
    }

    fn image_error_task(&self, page: FrameKey, loader: LoaderId, bindings: &Rc<PageDom>, node: NodeId) {
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = ResourceNode { dom: bindings.dom.clone(), node };
        bindings.keep_loading_image(node, true);
        let weak = Rc::downgrade(bindings);
        self.scheduler().post(TaskSource::Networking, move |b| {
            let _pin = &hold;
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                if let Some(bindings) = weak.upgrade() {
                    pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, false);
                    bindings.keep_loading_image(hold.node, false);
                }
            }
        });
    }
}
