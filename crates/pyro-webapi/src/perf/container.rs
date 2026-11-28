//! Container Timing (WICG container-timing): `PerformanceContainerTiming` entries for the
//! elements that carry a `containertiming` attribute ("container roots"), made from the paints the
//! shared scan ([`scan::painted_candidates`]) finds in a root's subtree.
//!
//! # What is reported
//!
//! In every rendering update, the candidates first painted in that frame (images, `<video poster>`,
//! CSS background images and the text of a block container: what Element Timing reports too) are
//! attributed to the roots that contain them. Walking up from the painted element (inclusive):
//! - an element with `containertiming` is a root the paint belongs to;
//! - an element with `containertimingignore` stops the walk after itself: its subtree's paints do not
//!   reach the roots above it, but still reach a root that is the element itself (the attribute on a
//!   root only blocks propagation upward, never its own paints).
//! A root that received paint covering new area gets one entry in that frame: `identifier` the
//! attribute's value, `size` the area (px) of the union of everything painted in the root so far,
//! `intersectionRect` the bounding box of that union (the visible parts, in client coordinates when
//! painted), `lastPaintedElement` the element, among this frame's paints that covered new area, with the largest
//! area of its own (not of its new part), and
//! `startTime`/`paintTime`/`presentationTime` the frame's (the reading `element` and `lcp` use, with
//! the same coarsening for an image without Timing-Allow-Origin); `firstRenderTime` is the
//! `startTime` of the root's first entry. A paint of a nested root reaches the roots around it
//! too, unless an ignore intervenes (see above). Entries are buffered like Element Timing's
//! (`observe({type: "container", buffered: true})`, 150).
//!
//! `::before`/`::after` paints below a root (a background image once loaded, text content) are
//! found by [`pseudo_paints`] and attributed to the roots of their originating element.
//!
//! Not done: `content: url()` of a pseudo-element (the natural size of a CSS image is not kept), a paint of a text node
//! below an inline `containertimingignore` element (the text candidate is its block container, so
//! only that block's ancestors are looked at), shadow trees and subframes (each frame's document has
//! its own roots and timeline: nothing crosses a frame boundary), SVG and canvas content (the
//! detectors Chrome's container timing hooks into do not report them either).
//!
//! # Cost
//!
//! Idle: nothing runs unless the document has an element with a `containertiming` attribute
//! ([`element::has_container_root`], one cached walk per DOM version that Element Timing shares:
//! a document with neither attribute pays it once per change and never scans for this module).
//! An observer is not required: entries made before one registers are what `buffered` reads. With
//! a root, a frame is asked for only while the shared scan is stale ([`scan::stale`], no layout),
//! and the frame's work is the scan (shared with LCP and Element Timing), one pass over its
//! candidates to find the newly painted ones, and for each of those a walk up its ancestors (two
//! attribute reads per level). On a 60,000-element document whose scan is unchanged that is the
//! cached `marks` answer plus `scan::stale`: O(1). The painted area of a root is kept as at most
//! [`MAX_PIECES`] disjoint rectangles: past that, a new rectangle is cut against those kept but not
//! kept itself (its overlap with later ones is counted twice: an upper bound), so a root with
//! thousands of paints costs O(candidates × MAX_PIECES) and not O(candidates²).

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use pyro_dom::layout::Rect;
use pyro_dom::{Dom, NodeId};
use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, Persistent, Scope, Value};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::page::PageDom;
use crate::performance::{PerformanceEntry, PerformanceEntryData};

use super::element::{has_container_root, render_times, NodeRef};
use super::scan::{self, first_url, visible_rect_from, Candidate, Kind};
use super::timeline::{queue_entry, request_rendering, TimelineEntry};
use super::FrameInfo;

/// Entry types this module makes real.
pub const ENTRY_TYPES: &[&str] = &["container"];
/// Flip to true when the module really works: only then is its type in
/// `supportedEntryTypes`, its class registered and its hooks called.
pub const ENABLED: bool = true;

/// The most disjoint rectangles kept per root (see the module docs, "Cost").
const MAX_PIECES: usize = 256;

/// The most elements below the roots whose `::before`/`::after` are looked at in one pass.
const MAX_PSEUDO_ELEMENTS: usize = scan::SUBTREE_NODE_CAP;

/// The most frames asked for to wait for a pseudo-element's background image (as the scan's walks).
const MAX_PSEUDO_WAITS: u32 = 120;

/// Registers the module's classes (`JsClass`es); called once per engine when ENABLED.
pub fn register(engine: &pyro_js::Engine) {
    engine.register::<PerformanceContainerTiming>();
}

/// Whether a document change since the last scan may have painted something this module reports
/// (`Browser::note_first_paint` asks, and requests the frame): only a document with a root.
pub fn wants_frame(page: &PageDom) -> bool {
    ENABLED && !page.is_hidden() && has_container_root(page) && scan::stale(page)
}

/// The union of the rectangles painted in a root: disjoint pieces, their total area and bounding box.
#[derive(Default)]
struct Region {
    pieces: Vec<Rect>,
    area: f64,
    bbox: Option<Rect>,
}

impl Region {
    /// Adds `r`; returns the area it covers that the region did not.
    fn add(&mut self, r: Rect) -> f64 {
        if !(r.width > 0.0 && r.height > 0.0) {
            return 0.0;
        }
        self.bbox = Some(self.bbox.map_or(r, |b| union(b, r)));
        let mut fresh = vec![r];
        for piece in &self.pieces {
            if fresh.is_empty() {
                break;
            }
            let mut next = Vec::with_capacity(fresh.len() + 3);
            for f in fresh {
                subtract(f, *piece, &mut next);
            }
            fresh = next;
        }
        let added: f64 = fresh.iter().map(|f| f.width * f.height).sum();
        if self.pieces.len() + fresh.len() <= MAX_PIECES {
            self.pieces.extend(fresh);
        }
        self.area += added;
        added
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (left, top) = (a.left().min(b.left()), a.top().min(b.top()));
    let (right, bottom) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    Rect { x: left, y: top, width: right - left, height: bottom - top }
}

/// `f` less `p`, as up to four rectangles pushed on `out`.
fn subtract(f: Rect, p: Rect, out: &mut Vec<Rect>) {
    let (fl, ft, fr, fb) = (f.left(), f.top(), f.right(), f.bottom());
    let (pl, pt, pr, pb) = (p.left(), p.top(), p.right(), p.bottom());
    if pr <= fl || pl >= fr || pb <= ft || pt >= fb {
        out.push(f);
        return;
    }
    let mut push = |l: f64, t: f64, r: f64, b: f64| {
        if r > l && b > t {
            out.push(Rect { x: l, y: t, width: r - l, height: b - t });
        }
    };
    let (mid_top, mid_bottom) = (pt.max(ft), pb.min(fb));
    push(fl, ft, fr, mid_top);
    push(fl, mid_bottom, fr, fb);
    push(fl, mid_top, pl.max(fl), mid_bottom);
    push(pr.min(fr), mid_top, fr, mid_bottom);
}

/// What the document remembers of one root.
struct Root {
    /// A reference to the root in the DOM, so the slot is not reused while its state is kept.
    _hold: NodeRef,
    /// `startTime` of the root's first entry.
    first_render: Option<f64>,
    painted: Region,
}

/// Per-document Container Timing state (`TimelineBuffers::container`).
#[derive(Default)]
pub(crate) struct ContainerState {
    roots: FxHashMap<NodeId, Root>,
    /// The scan whose paints were attributed last: the same scan again is the same frame's paints.
    last_scan: Option<Rc<scan::FrameScan>>,
    /// The pseudo-element paints already reported: `(originating element, 1 ::before / 2 ::after, text)`.
    pseudo_seen: FxHashSet<(NodeId, u8, bool)>,
    /// Frames asked for while a pseudo-element's background image was still loading (bounded by
    /// [`MAX_PSEUDO_WAITS`]; starts again with every new scan).
    pseudo_waits: u32,
}

impl ContainerState {
    /// The roots go (the document is disposed): their references to DOM nodes are released.
    pub(super) fn take_roots(&mut self) -> Box<dyn std::any::Any> {
        Box::new(std::mem::take(&mut self.roots))
    }
}

/// Calls `found(root, identifier)` for every container root `el` paints to: `el` itself and its
/// ancestors, up to and including the first `containertimingignore` element (see the module docs).
fn roots_of(dom: &Dom, mut el: NodeId, mut found: impl FnMut(NodeId, &str)) {
    loop {
        if let Ok(Some(identifier)) = dom.get_attribute(el, "containertiming") {
            found(el, identifier);
        }
        if dom.has_attribute(el, "containertimingignore").unwrap_or(false) {
            return;
        }
        match dom.parent_element(el).ok().flatten() {
            Some(parent) => el = parent,
            None => return,
        }
    }
}

/// What an entry holds, shared by the wrappers of every realm.
pub struct ContainerEntry {
    last_painted: NodeRef,
    identifier: String,
    size: f64,
    rect: Rect,
    first_render_time: f64,
    paint_time: f64,
    presentation_time: Option<f64>,
}

impl ContainerEntry {
    /// `startTime`: the presentation time, the paint time when there is none (Paint Timing's mixin).
    fn start(&self) -> f64 {
        self.presentation_time.unwrap_or(self.paint_time)
    }
}

/// The data of one wrapper: `base` is what `PerformanceEntry`'s getters read, `rect` the
/// `intersectionRect` object (one per entry object, so `toJSON()` holds the same one).
pub struct ContainerData {
    entry: Rc<ContainerEntry>,
    base: PerformanceEntryData,
    rect: RefCell<Option<Persistent>>,
}

pub struct PerformanceContainerTiming;

impl JsClass for PerformanceContainerTiming {
    const NAME: &'static str = "PerformanceContainerTiming";
    type Data = ContainerData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ContainerData| &d.base);
        def.getter("firstRenderTime", |s, d| Ok(s.number(d.entry.first_render_time)));
        def.getter("identifier", |s, d| Ok(s.string(&d.entry.identifier)));
        def.getter("size", |s, d| Ok(s.number(d.entry.size)));
        def.getter("intersectionRect", intersection_rect);
        def.getter("lastPaintedElement", |s, d| d.entry.last_painted.element(s));
        // PaintTimingMixin.
        def.getter("paintTime", |s, d| Ok(s.number(d.entry.paint_time)));
        def.getter("presentationTime", |s, d| Ok(d.entry.presentation_time.map_or(s.null(), |t| s.number(t))));
        def.method("toJSON", 0, |s, d, _a| to_json(s, d));
    }
}

fn intersection_rect<'s>(s: &Scope<'s>, d: &ContainerData) -> JsResult<Value<'s>> {
    if let Some(cached) = &*d.rect.borrow() {
        return Ok(cached.get(s));
    }
    let Some(page) = d.entry.last_painted.page() else { return Ok(s.null()) };
    let rect = crate::canvas::rect_value(s, &page, true, d.entry.rect)?;
    *d.rect.borrow_mut() = Some(Persistent::new(s, rect));
    Ok(rect)
}

/// The default `toJSON()`: every attribute of the interface and its parent but `lastPaintedElement`.
fn to_json<'s>(s: &Scope<'s>, d: &ContainerData) -> JsResult<Value<'s>> {
    let e = &d.entry;
    let o = s.object();
    o.set("name", s.string(""))?;
    o.set("entryType", s.string("container"))?;
    o.set("startTime", s.number(e.start()))?;
    o.set("duration", s.number(0.0))?;
    o.set("firstRenderTime", s.number(e.first_render_time))?;
    o.set("identifier", s.string(&e.identifier))?;
    o.set("size", s.number(e.size))?;
    o.set("intersectionRect", intersection_rect(s, d)?)?;
    o.set("paintTime", s.number(e.paint_time))?;
    o.set("presentationTime", e.presentation_time.map_or(s.null(), |t| s.number(t)))?;
    Ok(o.value())
}

/// The entry as the timeline queues it.
struct ContainerTimingEntry(Rc<ContainerEntry>);

impl TimelineEntry for ContainerTimingEntry {
    fn entry_type(&self) -> &'static str {
        "container"
    }
    fn start_time(&self) -> f64 {
        self.0.start()
    }
    fn wrap<'s>(&self, s: &Scope<'s>, key: IdentityKey) -> JsResult<Value<'s>> {
        let data = ContainerData {
            entry: self.0.clone(),
            base: PerformanceEntryData::new("", "container", self.0.start(), 0.0),
            rect: RefCell::new(None),
        };
        Ok(s.wrap::<PerformanceContainerTiming>(data, Some(key))?.value())
    }
}

/// The end of a rendering update of `page`'s document; called when ENABLED.
pub fn on_frame(page: &Rc<PageDom>, frame: &FrameInfo) {
    if page.is_hidden() || !has_container_root(page) {
        return;
    }
    forget_detached_roots(page);
    let scan = scan::painted_candidates(page, frame);
    let (repeated, pseudo_pending) = {
        let mut state = page.timeline().container.borrow_mut();
        let repeated = state.last_scan.as_ref().is_some_and(|last| Rc::ptr_eq(last, &scan));
        if !repeated {
            state.pseudo_waits = 0;
        }
        state.last_scan = Some(scan.clone());
        (repeated, state.pseudo_waits > 0)
    };
    // The same scan again (nothing changed since): its paints were attributed already, and the
    // pseudo-elements are looked at again only while one waits for its image.
    if repeated && !pseudo_pending {
        if scan.waiting && scan::stale(page) {
            request_rendering(page);
        }
        return;
    }
    let (pseudo, pseudo_waiting) = pseudo_paints(page, frame, scan.viewport);
    // The roots each newly painted candidate belongs to (no layout here), grouped by root in the
    // order the roots are first met.
    let mut groups: Vec<(NodeId, String, Vec<&Candidate>)> = Vec::new();
    {
        let dom = page.dom.borrow();
        let mut slot: FxHashMap<NodeId, usize> = FxHashMap::default();
        let scanned = if repeated { None } else { Some(scan.newly_painted(frame)) };
        let kinds = |c: &&Candidate| matches!(c.kind, Kind::Text | Kind::Image | Kind::VideoPoster | Kind::BackgroundImage);
        for c in scanned.into_iter().flatten().filter(kinds).chain(pseudo.iter()) {
            roots_of(&dom, c.node, |root, identifier| match slot.get(&root) {
                Some(&i) => groups[i].2.push(c),
                None => {
                    slot.insert(root, groups.len());
                    groups.push((root, identifier.to_owned(), vec![c]));
                }
            });
        }
    }
    for (root, identifier, candidates) in groups {
        report_root(page, frame, root, identifier, &candidates);
    }
    // A pseudo-element's image is on its way and nothing in the document will say so (a bounded
    // number of frames: an image that never finishes does not keep asking).
    let pseudo_ask = {
        let mut state = page.timeline().container.borrow_mut();
        if pseudo_waiting && state.pseudo_waits < MAX_PSEUDO_WAITS {
            state.pseudo_waits += 1;
            true
        } else {
            if !pseudo_waiting {
                state.pseudo_waits = 0;
            }
            false
        }
    };
    // A CSS image or poster is on its way and nothing in the document will say so.
    if pseudo_ask || (scan.waiting && scan::stale(page)) {
        request_rendering(page);
    }
}

/// The `::before` / `::after` paints below the roots that were not reported yet, as candidates of
/// their originating element: a background image that finished loading (`::before { background:
/// url() }`) and text content (`content: "text"`), each at the pseudo-element's box clipped like an
/// element's. The scan does not see them (it reads elements' own styles and text nodes), so they
/// are found here, for the elements below the roots only, and only while the document has a
/// generated pseudo-element at all. The second answer: a background image is still loading.
/// Not done: `content: url()` (the image's natural size is not kept for CSS images).
fn pseudo_paints(page: &Rc<PageDom>, frame: &FrameInfo, viewport: (f64, f64)) -> (Vec<Candidate>, bool) {
    let mut paints: Vec<Candidate> = Vec::new();
    let mut waiting = false;
    // (No borrow of the DOM is held while Resource Timing is brought up to date.)
    let generated = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        layout.style().may_have_generated_before_after(&dom)
    };
    if !generated {
        return (paints, false);
    }
    page.add_finished_fetches();
    let finished: FxHashMap<String, f64> = page
        .resource_timings()
        .entries()
        .iter()
        .filter(|e| e.response_status < 400 && e.response_end > 0.0)
        .map(|e| (e.name.clone(), e.response_end))
        .collect();
    let dom = page.dom.borrow();
    let layout = page.layout();
    let Some(source) = layout.synced_geometry_source(&dom).cloned() else { return (paints, false) };
    let view = Rect { x: 0.0, y: 0.0, width: viewport.0, height: viewport.1 };
    let shown = pyro_dom::style::CheckVisibilityOptions { check_visibility: true, check_opacity: true };
    let (scroll_x, scroll_y) = (f64::from(layout.scroll_x()), f64::from(layout.scroll_y()));
    let mut state = page.timeline().container.borrow_mut();
    state.pseudo_seen.retain(|(node, _, _)| dom.is_alive(*node));
    // The elements at and below the roots, each once.
    let mut roots: Vec<NodeId> = Vec::new();
    if let Ok(nodes) = dom.descendants(page.document()) {
        roots.extend(nodes.filter(|&n| dom.element(n).is_ok() && dom.has_attribute(n, "containertiming").unwrap_or(false)));
    }
    let mut visited: FxHashSet<NodeId> = FxHashSet::default();
    let mut budget = MAX_PSEUDO_ELEMENTS;
    'roots: for root in roots {
        let Ok(nodes) = dom.descendants(root) else { continue };
        for el in nodes {
            if dom.element(el).is_err() || !visited.insert(el) {
                continue;
            }
            if budget == 0 {
                break 'roots;
            }
            budget -= 1;
            for (n, pseudo, which) in [
                (1u8, pyro_dom::stylo::PseudoElement::Before, pyro_dom::style::PseudoElement::Before),
                (2u8, pyro_dom::stylo::PseudoElement::After, pyro_dom::style::PseudoElement::After),
            ] {
                if layout.style().stylo_pseudo_style(&dom, el, &pseudo, true).is_none() {
                    continue;
                }
                let image = first_url(&layout.computed_pseudo_style_value(&dom, el, &pseudo, "background-image"));
                let text = layout.style().css_content(&dom, el, Some(which)).is_some_and(|t| !t.trim().is_empty());
                if image.is_none() && !text {
                    continue;
                }
                let Some(b) = source.element_box(pyro_dom::snapshot::pseudo_render_key(el, n)) else { continue };
                if !(b.width > 0.0 && b.height > 0.0) || b.hidden || !layout.check_visibility(&dom, el, shown) {
                    continue;
                }
                if layout.computed_pseudo_style_value(&dom, el, &pseudo, "visibility") != "visible" {
                    continue;
                }
                let (dx, dy) = if b.fixed { (0.0, 0.0) } else { (scroll_x, scroll_y) };
                let border_box = Rect { x: b.x - dx, y: b.y - dy, width: b.width, height: b.height };
                let Some(visible) = visible_rect_from(&dom, &layout, Some(el), border_box, view) else { continue };
                // (The same pseudo-element's text and image are two paints.)
                let mut found: Vec<(bool, Option<String>, Option<f64>)> = Vec::new();
                if let Some(url) = image {
                    let url = crate::html::resolve_url(&dom, el, &url);
                    match finished.get(&url).copied().or_else(|| url.starts_with("data:").then_some(0.0)) {
                        Some(load_time) => found.push((false, Some(url), Some(load_time))),
                        None => waiting = true,
                    }
                }
                if text {
                    found.push((true, None, None));
                }
                for (is_text, url, load_time) in found {
                    if !state.pseudo_seen.insert((el, n, is_text)) {
                        continue;
                    }
                    paints.push(Candidate {
                        node: el,
                        kind: if is_text { Kind::Text } else { Kind::BackgroundImage },
                        url,
                        natural: None,
                        border_box,
                        visible,
                        area: visible.width * visible.height,
                        load_time,
                        first_painted: frame.presented,
                    });
                }
            }
        }
    }
    (paints, waiting)
}

/// Makes `root`'s entry for the paints `candidates` made in `frame`, when they cover new area.
fn report_root(page: &Rc<PageDom>, frame: &FrameInfo, root: NodeId, identifier: String, candidates: &[&Candidate]) {
    let known = page.timeline().container.borrow().roots.contains_key(&root);
    // (A reference is taken with no borrow of the DOM held.)
    let hold = if known {
        None
    } else {
        match NodeRef::new(page, root) {
            Some(hold) => Some(hold),
            None => return,
        }
    };
    // The paints that cover area the root did not show yet.
    let mut contributing: Vec<&Candidate> = Vec::new();
    let (size, rect, first_render) = {
        let mut state = page.timeline().container.borrow_mut();
        let state = match state.roots.entry(root) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(v) => match hold {
                Some(hold) => v.insert(Root { _hold: hold, first_render: None, painted: Region::default() }),
                None => return,
            },
        };
        for &c in candidates {
            if state.painted.add(c.visible) > 0.0 {
                contributing.push(c);
            }
        }
        if contributing.is_empty() {
            // Everything it paints was painted already: nothing new to report.
            return;
        }
        (state.painted.area, state.painted.bbox.unwrap_or_default(), state.first_render)
    };
    // The element with the largest area of its own (ties: the later in document order).
    let Some(last) = contributing.iter().copied().fold(None::<&Candidate>, |best, c| if best.is_none_or(|b| c.area >= b.area) { Some(c) } else { best }) else {
        return;
    };
    let image = last.kind != Kind::Text;
    let source = if image { last.url.as_deref() } else { None };
    let (_render_time, paint_time, presentation_time) = render_times(page, frame, source, last.load_time);
    let start = presentation_time.unwrap_or(paint_time);
    let first_render_time = first_render.unwrap_or(start);
    if let Some(state) = page.timeline().container.borrow_mut().roots.get_mut(&root) {
        state.first_render.get_or_insert(start);
    }
    let Some(last_painted) = NodeRef::new(page, last.node) else { return };
    let entry = ContainerEntry {
        last_painted,
        identifier,
        size: size.round(),
        rect,
        first_render_time,
        paint_time,
        presentation_time,
    };
    queue_entry(page, Rc::new(ContainerTimingEntry(Rc::new(entry))));
}

/// Drops the state of the roots that left the document (their references to the nodes go with it).
fn forget_detached_roots(page: &PageDom) {
    if page.timeline().container.borrow().roots.is_empty() {
        return;
    }
    let gone: Vec<Root> = {
        let dom = page.dom.borrow();
        let mut state = page.timeline().container.borrow_mut();
        let ids: Vec<NodeId> = state.roots.keys().copied().filter(|&id| !dom.in_document_tree(id)).collect();
        let removed: Vec<Root> = ids.into_iter().filter_map(|id| state.roots.remove(&id)).collect();
        removed
    };
    // (Released with no borrow of the DOM held.)
    drop(gone);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn region_counts_the_union_of_what_was_painted() {
        let mut region = Region::default();
        assert_eq!(region.add(rect(0.0, 0.0, 100.0, 100.0)), 10000.0);
        // Two 100x100 squares offset by 50: 17500 in all (WPT containertiming-two-overlapping-imgs).
        assert_eq!(region.add(rect(50.0, 50.0, 100.0, 100.0)), 7500.0);
        assert_eq!(region.area, 17500.0);
        // Inside what is painted already: nothing new.
        assert_eq!(region.add(rect(10.0, 10.0, 20.0, 20.0)), 0.0);
        let b = region.bbox.unwrap();
        assert_eq!((b.left(), b.top(), b.right(), b.bottom()), (0.0, 0.0, 150.0, 150.0));
    }

    #[test]
    fn region_stays_bounded_with_many_paints() {
        let mut region = Region::default();
        for i in 0..5000 {
            region.add(rect(f64::from(i) * 3.0, 0.0, 10.0, 10.0));
        }
        assert!(region.pieces.len() <= MAX_PIECES);
        assert!(region.area >= 10.0 * 10.0 * 5000.0 / 4.0);
    }
}
