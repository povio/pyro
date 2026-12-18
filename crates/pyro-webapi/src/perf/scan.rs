//! The painted-candidate scan shared by `paint`, `lcp`, `element` and `softnav`: what
//! the document shows that those entry types are about (images, text blocks,
//! background images, SVG, canvases, video posters), with the part of it that is
//! visible in the viewport, computed once per frame from layout on demand.
//!
//! # Use
//!
//! ```ignore
//! // in <module>::on_frame(page, frame):
//! let scan = scan::painted_candidates(page, frame);      // Rc<FrameScan>, shared by every module of the frame
//! for c in scan.newly_painted(frame) { ... }             // candidates painted for the first time in this frame
//! for c in &scan.candidates { ... }                      // everything painted now (largest-so-far, re-checks)
//! ```
//!
//! The first caller of a frame pays for the scan, the others get the same `Rc`
//! (memoized by `frame.presented`). Call it only when you will use it: a document
//! nobody observes (`page.timeline().is_observed(..)`, or the first paint not yet
//! reported) must not scan. A scan walks the document; it is skipped (the last
//! result is returned) when layout's `observation_stamp` is unchanged, no image
//! finished loading, no `<canvas>` seen undrawn has since been drawn on (a canvas's
//! first drawing changes no document state; later drawings change no candidate: a
//! canvas alone never forces a rescan) and no poster or CSS image is awaited (a
//! fetch that failed is not awaited, any other for at most [`MAX_WAIT_WALKS`]
//! walks in a document that does not change). [`walks`] counts the walks, for
//! tests that assert work and not time.
//!
//! # What is a candidate
//!
//! A [`Candidate`] is an element (a text block: its block container) that paints
//! something of its own and whose visible rectangle has an area:
//!
//! - `Image`: `<img>` and SVG `<image>` (and `<input type=image>` once the embedder
//!   reports its request like an `<img>`'s) whose request finished and decodes, with its
//!   natural size; `url` is the resolved current source. `VideoPoster`: a
//!   `<video poster>` Resource Timing reports as fetched (no natural size; no frames
//!   are decoded: a poster is painted, a video frame never is).
//! - `BackgroundImage`: an element whose computed `background-image`, `border-image-source` (with a
//!   width) or `mask-image` has a `url()` (gradients are not candidates, as in the specs; a
//!   `background-size` of no area paints nothing). Pyro does not track the load
//!   of CSS images: it is loaded when Resource Timing has a finished entry for the
//!   URL (`load_time` its `responseEnd`); `data:` URLs count as loaded at once.
//! - `Text`: the non-whitespace text nodes of one block container (the nearest
//!   non-inline ancestor; MathML elements are blocks): `visible` is the union of their line
//!   boxes, each clipped. A text that is one letter under a `::first-letter` of `opacity: 0` shows
//!   nothing. The text a `::before`/`::after` generates (`content` strings, `attr()`, counters) joins
//!   its block container's candidate, with the pseudo-element's box (the element's when the engine
//!   gives an inline pseudo-element none); a `url()` in its `content` or `background-image` is an
//!   `Image` / `BackgroundImage` candidate of the originating element. A pseudo-element with its own
//!   `visibility: hidden` or `opacity: 0` shows nothing (`display: none` generates no box).
//! - `Svg`: an `<svg>` root with a painted shape or text below it (not one that only sits in
//!   `<defs>`, and not a hidden one). `Canvas`: a
//!   `<canvas>` something was drawn on (2D contexts; there is no WebGL).
//!
//! Not candidates: `display: none`, `visibility: hidden` (the element itself; a
//! child may opt back in), an ancestor with `opacity: 0`, a rectangle clipped away by
//! an ancestor's overflow clip or outside the viewport, zero-area boxes. `visible`
//! is the border box (client coordinates of the document) intersected with the
//! overflow clips of the boxes that clip it (at their padding boxes; those of the
//! containing block chain: an absolutely positioned box is not clipped by an
//! `overflow` ancestor between it and its containing block, a fixed one only by
//! an ancestor that contains fixed boxes) and the viewport; transforms are those layout
//! reports (a `scale(0)` box has no area, a translated-away one is outside).
//! Not done: content boxes of replaced elements (`object-fit`), `clip-path`/`mask`
//! clipping, backface visibility, shadow trees (the walk stays in the light tree),
//! `::first-letter`/`::first-line` backgrounds, SVG `<image>` (the document keeps no natural size
//! or box for it), decoded video frames (there are none), subframes (each frame's document scans itself: a frame's content does not count
//! for its embedder's candidates, as for FCP and LCP).
//!
//! # Identity and "first painted"
//!
//! Each candidate has an identity (`node`, kind and `url`): the scan remembers the
//! `presented` time of the first frame in which that identity was painted visible
//! ([`Candidate::first_painted`]). An element that is hidden and reappears keeps
//! its identity and its first-painted time (as in Chrome: a node's paint is
//! recorded once); one that is resized or whose text changes
//! keeps its identity (so modified text and resized images are not new, as LCP
//! says); an `<img>` whose `src` changes is a new identity.
//!
//! [`note_image_loaded`] (called from `PageDom::image_loaded`, only while some module
//! needs it) records `load_time`: the document-clock time the image request finished.
//!
//! # Owner
//!
//! `scan.rs` is core's. A lane that needs another fact from it (an LCP rule, an
//! element-timing attribute) adds a field to `Candidate` in a commit of its own and
//! says so in its hand-back; it does not write a second scan.

use std::rc::Rc;

use pyro_dom::layout::Rect;
use pyro_dom::stylo::PseudoElement;
use pyro_dom::style::CheckVisibilityOptions;
use pyro_dom::{Dom, NodeId, NodeType};
use rustc_hash::FxHashMap;

use crate::page::PageDom;

use super::FrameInfo;

/// Whether some ENABLED module reads scan results (a const: the load-time
/// bookkeeping of [`note_image_loaded`] costs nothing while none does).
pub(crate) const WANTED: bool = super::paint::ENABLED || super::lcp::ENABLED || super::element::ENABLED || super::softnav::ENABLED;

/// How many walks a poster or CSS image whose fetch Resource Timing has not reported may keep
/// forcing in a document that does not change (one per frame): a load that never finishes does
/// not rescan forever.
const MAX_WAIT_WALKS: u32 = 120;

/// The most nodes a subtree check ([`painted_candidates_in`]) looks at: the rest of a huge subtree is not judged.
pub const SUBTREE_NODE_CAP: usize = 20_000;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";

/// What a candidate paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Text,
    /// Text painted inside a UA shadow tree (e.g. `<textarea>`): exposed with `element: null`.
    UaShadowText,
    Image,
    VideoPoster,
    BackgroundImage,
    Svg,
    Canvas,
}

/// One painted thing of a frame. See the module docs.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The element (a text block's container).
    pub node: NodeId,
    pub kind: Kind,
    /// Resolved URL of an image, a poster or a background image.
    pub url: Option<String>,
    /// Natural size in CSS px of an image or poster.
    pub natural: Option<(f64, f64)>,
    /// The border box in client coordinates (text: the union of the line boxes), unclipped.
    pub border_box: Rect,
    /// The visible part of it: clipped by ancestors' overflow and the viewport.
    pub visible: Rect,
    /// `visible.width * visible.height`.
    pub area: f64,
    /// Document-clock time the image finished loading (`None`: unknown, text, svg, canvas).
    pub load_time: Option<f64>,
    /// `presented` of the first frame this identity was painted visible.
    pub first_painted: f64,
}

/// The candidates of one frame, in document order.
#[derive(Debug, Default)]
pub struct FrameScan {
    /// `FrameInfo::presented` of the frame whose scan this is (an unchanged document
    /// returns an earlier one: compare with the frame you are in, see
    /// [`FrameScan::newly_painted`]).
    pub presented: f64,
    /// Viewport size (CSS px) the visible rectangles were clipped to.
    pub viewport: (f64, f64),
    pub candidates: Vec<Candidate>,
    /// The walk skipped a poster or background image whose load Resource Timing has not
    /// reported yet: it can become a candidate in a later frame without the document changing,
    /// so a consumer that still wants candidates must ask for another frame.
    pub waiting: bool,
}

impl FrameScan {
    /// The candidates first painted in `frame`.
    pub fn newly_painted<'a>(&'a self, frame: &'a FrameInfo) -> impl Iterator<Item = &'a Candidate> + 'a {
        self.candidates.iter().filter(move |c| c.first_painted == frame.presented)
    }
}

type Stamp = ((u64, u64, u32, u32), u64);

#[derive(Default)]
pub(crate) struct ScanState {
    last: Option<Rc<FrameScan>>,
    stamp: Option<Stamp>,
    /// `Layout::sync_count` after the last walk: layout laid out again since (a load of its own
    /// finished: an SVG image's size) although the stamp did not move.
    synced: u64,
    /// The canvases the last walk saw with nothing drawn on them: rescan once one has.
    undrawn: Vec<NodeId>,
    /// The last walk skipped a poster or background image whose load Resource Timing
    /// has not reported yet (and has not failed): rescan next frame, for [`MAX_WAIT_WALKS`] walks.
    waiting: bool,
    /// Consecutive walks made while `waiting` in an unchanged document.
    wait_walks: u32,
    /// An image finished loading since the last walk.
    dirty: bool,
    /// `(img, resolved url)` -> time its request finished.
    loaded: FxHashMap<(NodeId, String), f64>,
    /// Identity -> `presented` of the frame it was first painted in.
    first: FxHashMap<(NodeId, Kind, Option<String>), f64>,
    walks: u64,
    /// Elements whose CSS image properties walks read as strings (a counter: tests assert on it, never on time).
    css_image_reads: u64,
    /// The scan `paint` last judged (first paint, first contentful paint): the same scan again is
    /// the same document, so it is not judged again ([`judge_paint`]).
    paint_judged: Option<Rc<FrameScan>>,
    /// How many scans `paint` judged (a counter, see [`paint_judgements`]).
    paint_judgements: u64,
}

/// An image request of `el` for `src` finished (`PageDom::image_loaded`).
pub(crate) fn note_image_loaded(page: &PageDom, el: NodeId, src: &str) {
    if !WANTED {
        return;
    }
    // Per LCP spec, an image that finishes loading while disconnected gets its
    // loadTime when inserted into the document, not before appendChild.
    if !page.dom.borrow().is_connected(el).unwrap_or(false) {
        return;
    }
    let time = crate::event::page_now_ms(page);
    let mut state = page.timeline().scan.borrow_mut();
    state.loaded.insert((el, src.to_owned()), time);
    state.first.retain(|(node, kind, _), _| *node != el || *kind != Kind::Image);
    state.dirty = true;
}

/// A fetch of the document finished and its Resource Timing entry was added
/// (`PageDom::add_finished_fetches`). While the last walk awaited a poster or CSS image, that may
/// be the one: the next walk is forced and its budget of waiting walks starts over (an image that
/// finishes after the budget ran out, many frames into a slow load, must not be missed).
pub(crate) fn mark_dirty(page: &PageDom) {
    if !WANTED {
        return;
    }
    if let Ok(mut state) = page.timeline().scan.try_borrow_mut() {
        state.dirty = true;
    }
}

pub(crate) fn note_fetch_finished(page: &PageDom) {
    if !WANTED {
        return;
    }
    if let Ok(mut state) = page.timeline().scan.try_borrow_mut() {
        if state.waiting {
            state.dirty = true;
        }
    }
}

/// How many times the document was walked (a counter: tests assert on it, never on time).
pub fn walks(page: &PageDom) -> u64 {
    page.timeline().scan.borrow().walks
}

/// How many elements' CSS image properties (`background-image`, `content`, ...) the walks read as
/// strings (a counter: tests assert on it, never on time): the elements whose style names an image,
/// not every element of a document whose sheets mention `url(`.
pub fn css_image_reads(page: &PageDom) -> u64 {
    page.timeline().scan.borrow().css_image_reads
}

/// How many scans `paint` judged: its own walks of the document (text controls, boxes that paint)
/// run once per scan, not once per frame (a counter: tests assert on it, never on time).
pub fn paint_judgements(page: &PageDom) -> u64 {
    page.timeline().scan.borrow().paint_judgements
}

/// Whether `paint` has to judge `scan`: false for the scan it judged last (the document did not
/// change since: no frame of an animation that moves nothing else re-walks a large document for
/// a paint that is not there).
pub(crate) fn judge_paint(page: &PageDom, scan: &Rc<FrameScan>) -> bool {
    let mut state = page.timeline().scan.borrow_mut();
    if state.paint_judged.as_ref().is_some_and(|last| Rc::ptr_eq(last, scan)) {
        return false;
    }
    state.paint_judged = Some(scan.clone());
    state.paint_judgements += 1;
    true
}

/// Whether a scan now could find something the last one did not: the document was never
/// scanned, changed since (layout's `observation_stamp`: DOM, style, viewport, scroll), an image
/// finished loading, a canvas was drawn on, or a poster or CSS image is still awaited. What the
/// modules that must see every paint (`element`, `lcp`) ask after a task, to request the
/// frame that scans (`Browser::note_first_paint`). Cheap: no layout, no walk.
pub fn stale(page: &PageDom) -> bool {
    let state = page.timeline().scan.borrow();
    if state.last.is_none() || state.dirty || (state.waiting && state.wait_walks < MAX_WAIT_WALKS) {
        return true;
    }
    if state.undrawn.iter().any(|&canvas| canvas_drawn(page, canvas)) {
        return true;
    }
    let (Ok(layout), Ok(dom)) = (page.layout.try_borrow(), page.dom.try_borrow()) else { return true };
    // Layout's own loads (an SVG `<img>`'s size) arrive without moving the stamp.
    if layout.geometry_stale() || layout.sync_count() != state.synced {
        return true;
    }
    state.stamp != Some(layout.observation_stamp(&dom))
}

/// Whether layout laid out again, or is out of date with what reached it, since the last walk.
fn layout_moved(page: &PageDom, state: &ScanState) -> bool {
    let layout = page.layout();
    layout.geometry_stale() || layout.sync_count() != state.synced
}

/// The painted candidates of `page`'s document in `frame`. See the module docs.
pub fn painted_candidates(page: &Rc<PageDom>, frame: &FrameInfo) -> Rc<FrameScan> {
    // Memo: another module already scanned this frame, or nothing changed since.
    let (stamp, force) = {
        let state = page.timeline().scan.borrow();
        if let Some(last) = &state.last {
            // (Unless something reached the document since that walk: two rendering updates may
            // share a `presented`, and the second must see what arrived between them.)
            if last.presented == frame.presented && !state.dirty && !layout_moved(page, &state) {
                return last.clone();
            }
        }
        let waiting = state.waiting && state.wait_walks < MAX_WAIT_WALKS;
        (state.stamp, state.dirty || waiting || layout_moved(page, &state) || state.undrawn.iter().any(|&canvas| canvas_drawn(page, canvas)))
    };
    let now_stamp = page.layout().observation_stamp(&page.dom.borrow());
    if !force && stamp == Some(now_stamp) {
        let last = page.timeline().scan.borrow().last.clone();
        if let Some(last) = last {
            return last;
        }
    }
    let scan = Rc::new(walk(page, frame, None));
    let mut state = page.timeline().scan.borrow_mut();
    let changed = stamp != Some(now_stamp) || state.dirty;
    state.wait_walks = if state.waiting && !changed { state.wait_walks + 1 } else { 0 };
    state.stamp = Some(now_stamp);
    state.synced = page.layout().sync_count();
    state.dirty = false;
    state.walks += 1;
    state.last = Some(scan.clone());
    scan
}

/// What the first pass of a walk found, before geometry.
enum Found {
    Image(NodeId, Kind),
    ObjectImage(NodeId),
    VideoFrame(NodeId),
    Background(NodeId),
    /// An element's generated `::before` (1) or `::after` (2) box.
    Pseudo(NodeId, u8),
    Svg(NodeId),
    Canvas(NodeId),
    Text(NodeId),
    /// Form control painting text (`(node, ua_shadow)`): `<input type=button|submit|reset>` or `<textarea>`.
    ControlText(NodeId, bool),
}

/// The painted candidates inside the subtrees of `roots` (connected nodes; others are skipped) as the
/// document shows them now, in no particular order and not memoized: Soft Navigations asks whether
/// what a user interaction modified was painted, and a walk of the whole document per frame for that
/// would cost O(document) where the answer lies in a few nodes. It does not move the scan's state (no
/// identity is recorded: every candidate reads `first_painted == frame.presented`), so it never changes
/// what [`painted_candidates`] reports. Cost: the nodes of the subtrees plus a style read for those
/// that can paint a background image; the caller bounds the roots.
pub fn painted_candidates_in(page: &Rc<PageDom>, frame: &FrameInfo, roots: &[NodeId]) -> FrameScan {
    walk(page, frame, Some(roots))
}

fn walk(page: &Rc<PageDom>, frame: &FrameInfo, roots: Option<&[NodeId]>) -> FrameScan {
    // Pass 1 (DOM only): which elements and text nodes could paint something.
    let mut found: Vec<Found> = Vec::new();
    {
        let dom = page.dom.borrow();
        let document = page.document();
        // A `background-image` url comes from a sheet, a `style` attribute or the `background` attribute;
        // without one in any sheet, only elements with the latter two need their style read.
        let layout = page.layout();
        let mut sheets_have_url = false;
        // (An `image-set("a.png" 1x)` names its image as a bare string: no `url(` in the sheet.)
        layout.style().for_each_author_sheet(&dom, &mut |text| sheets_have_url |= text.contains("url(") || text.contains("image-set("));
        // `::before` / `::after` boxes: one flag read says whether any rule of the document
        // generates one; only then is each element asked (a lookup in the engine, no serialization).
        let may_have_pseudo = layout.style().may_have_generated_before_after(&dom);
        let mut budget = if roots.is_some() { SUBTREE_NODE_CAP } else { usize::MAX };
        let mut visit = |id: NodeId| {
            if budget == 0 {
                return;
            }
            budget -= 1;
            match dom.node_type(id) {
                Ok(NodeType::Text) => {
                    if dom.char_data(id).is_ok_and(|d| !d.trim().is_empty()) {
                        found.push(Found::Text(id));
                    }
                }
                Ok(NodeType::Element) => {
                    let Ok(el) = dom.element(id) else { return };
                    let svg = &*el.name.ns == SVG_NS;
                    match (&*el.name.local, svg) {
                        ("img", false) => found.push(Found::Image(id, Kind::Image)),
                        ("image", true) => found.push(Found::Image(id, Kind::Image)),
                        ("input", false) if el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("image")) => {
                            found.push(Found::Image(id, Kind::Image))
                        }
                        ("input", false)
                            if roots.is_some()
                                && el.attr("type").is_some_and(|t| {
                                    t.eq_ignore_ascii_case("button")
                                        || t.eq_ignore_ascii_case("submit")
                                        || t.eq_ignore_ascii_case("reset")
                                })
                                && dom.value(id).is_ok_and(|v| !v.trim().is_empty()) =>
                        {
                            found.push(Found::ControlText(id, false))
                        }
                        ("textarea", false)
                            if roots.is_some() && dom.value(id).is_ok_and(|v| !v.trim().is_empty()) =>
                        {
                            found.push(Found::ControlText(id, true))
                        }
                        ("video", false) => {
                            if el.attr("poster").is_some_and(|p| !p.trim().is_empty()) {
                                found.push(Found::Image(id, Kind::VideoPoster));
                            } else {
                                found.push(Found::VideoFrame(id));
                            }
                        }
                        ("canvas", false) => found.push(Found::Canvas(id)),
                        ("object", false) if el.attr("data").is_some_and(|d| !d.trim().is_empty()) => {
                            found.push(Found::ObjectImage(id))
                        }
                        ("svg", true) if dom.parent_element(id).ok().flatten().is_none_or(|p| !is_svg(&dom, p)) => {
                            found.push(Found::Svg(id))
                        }
                        _ => {}
                    }
                    // (A sheet's `url(` only matters on an element whose own style names an image: a field
                    // test on its computed values, not two serialized properties per element.)
                    if (sheets_have_url && layout.style_names_image(&dom, id))
                        || el.attr("background").is_some()
                        || el.attr("style").is_some_and(|style| style.contains("url(") || style.contains("image-set("))
                    {
                        found.push(Found::Background(id));
                    }
                    if may_have_pseudo && !svg {
                        for (which, pseudo) in [(1u8, PseudoElement::Before), (2, PseudoElement::After)] {
                            if layout.style().stylo_pseudo_style(&dom, id, &pseudo, true).is_some() {
                                found.push(Found::Pseudo(id, which));
                            }
                        }
                    }
                }
                _ => {}
            }
        };
        match roots {
            None => {
                let Ok(nodes) = dom.descendants(document) else { return FrameScan { presented: frame.presented, ..Default::default() } };
                nodes.for_each(&mut visit);
            }
            Some(roots) => {
                for &root in roots {
                    if !dom.is_connected(root).unwrap_or(false) {
                        continue;
                    }
                    if let Ok(nodes) = dom.descendants(root) {
                        nodes.for_each(&mut visit);
                    }
                }
            }
        }
    }
    // Pass 2: the sources the loader chose for the images (they read the viewport, so no
    // borrow of ours is held).
    let mut images: FxHashMap<NodeId, ImageInfo> = FxHashMap::default();
    for f in &found {
        if let Found::Image(id, Kind::Image) = f {
            // `complete` first: it adopts an image the embedder never reported (an available one).
            let complete = page.image_complete(*id);
            let request = page.images.borrow().get(id).cloned();
            if let (true, Some((loading, false, true))) = (complete, request) {
                images.insert(*id, ImageInfo { loading, source: crate::image_decode::selected_source(page, *id) });
            }
        }
    }
    // Resource Timing's finished fetches: the load of CSS images and posters, which the
    // loader does not report to the document otherwise.
    page.add_finished_fetches();
    let finished: FxHashMap<String, f64> = page
        .resource_timings()
        .entries()
        .iter()
        .filter(|e| e.response_status < 400 && e.response_end > 0.0)
        .map(|e| (e.name.clone(), e.response_end))
        .collect();
    // ... and the ones that failed (not awaited).
    let failed: rustc_hash::FxHashSet<String> =
        page.resource_timings().entries().iter().filter(|e| e.response_status >= 400).map(|e| e.name.clone()).collect();
    // Pass 3: geometry.
    let dom = page.dom.borrow();
    let layout = page.layout();
    // Lay out now: what arrived for layout since the last walk is then seen by this one, and
    // `Layout::geometry_stale` is false until something else arrives.
    layout.synced_geometry_source(&dom);
    let viewport = dom
        .document_element(page.document())
        .ok()
        .flatten()
        .map(|root| {
            (
                layout.metric_css(&dom, root, pyro_dom::layout::Metric::ClientWidth),
                layout.metric_css(&dom, root, pyro_dom::layout::Metric::ClientHeight),
            )
        })
        .filter(|&(w, h)| w > 0.0 && h > 0.0)
        .unwrap_or_else(|| (f64::from(layout.inner_width()), f64::from(layout.inner_height())));
    let view = Rect { x: 0.0, y: 0.0, width: viewport.0, height: viewport.1 };
    let shown = CheckVisibilityOptions { check_visibility: true, check_opacity: true };
    let visible_el = |el: NodeId| layout.check_visibility(&dom, el, shown);
    let mut waiting = false;
    let mut image_reads = 0u64;
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut undrawn: Vec<NodeId> = Vec::new();
    let mut texts: Vec<(NodeId, Rect, Rect)> = Vec::new();
    let mut blocks: FxHashMap<NodeId, NodeId> = FxHashMap::default();
    let state = page.timeline().scan.borrow();
    for f in &found {
        match *f {
            Found::Image(el, Kind::VideoPoster) => {
                let Some(poster) = dom.get_attribute(el, "poster").ok().flatten() else { continue };
                let url = crate::html::resolve_url(&dom, el, poster);
                let natural = page.css_image_dimensions(&url).map(|(w, h)| (w as f64, h as f64));
                let load_time = if url.starts_with("data:") {
                    Some(0.0)
                } else if natural.is_none() {
                    None
                } else {
                    finished.get(&url).copied()
                };
                let Some(load_time) = load_time else {
                    waiting |= !failed.contains(&url);
                    continue;
                };
                if !visible_el(el) {
                    continue;
                }
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                candidates.push(Candidate { node: el, kind: Kind::VideoPoster, url: Some(url), natural, border_box, visible, area: visible.width * visible.height, load_time: Some(load_time), first_painted: 0.0 });
            }
            Found::ObjectImage(el) => {
                let Some(data) = dom.get_attribute(el, "data").ok().flatten() else { continue };
                let Some((nw, nh)) = dom.reported_natural_size(el) else { continue };
                let url = crate::html::resolve_url(&dom, el, data);
                let load_time = if url.starts_with("data:") {
                    Some(0.0)
                } else {
                    finished.get(&url).copied()
                };
                let Some(load_time) = load_time else { continue };
                if !visible_el(el) {
                    continue;
                }
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                candidates.push(Candidate {
                    node: el,
                    kind: Kind::Image,
                    url: Some(url),
                    natural: Some((nw, nh)),
                    border_box,
                    visible,
                    area: visible.width * visible.height,
                    load_time: Some(load_time),
                    first_painted: 0.0,
                });
            }
            Found::VideoFrame(el) => {
                let Some((vw, vh, url)) = crate::media::video_lcp_info(page, el) else {
                    waiting = true;
                    continue;
                };
                if !visible_el(el) {
                    continue;
                }
                let load_time = if url.starts_with("data:") {
                    0.0
                } else {
                    finished.get(&url).copied().unwrap_or(frame.start.max(0.1))
                };
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                candidates.push(Candidate {
                    node: el,
                    kind: Kind::Image,
                    url: Some(url),
                    natural: Some((vw as f64, vh as f64)),
                    border_box,
                    visible,
                    area: visible.width * visible.height,
                    load_time: Some(load_time),
                    first_painted: 0.0,
                });
            }
            Found::Image(el, kind) => {
                let Some(info) = images.get(&el) else { continue };
                if !visible_el(el) {
                    continue;
                }
                let Some((nw, nh)) = dom.reported_natural_size(el) else { continue };
                let url = info.source.as_ref().map(|s| crate::html::resolve_url(&dom, el, s));
                let load_time = state.loaded.get(&(el, info.loading.clone())).copied().or_else(|| Some(frame.start.max(0.1)));
                let border_box = layout.laid_out_client_rect(&dom, el);
                let obj_pos = layout.computed_style_value(&dom, el, "object-position");
                let paint_box = apply_object_position(border_box, &obj_pos);
                let Some(visible) = visible_rect(&dom, &layout, el, paint_box, view) else { continue };
                candidates.push(Candidate { node: el, kind, url, natural: Some((nw, nh)), border_box, visible, area: visible.width * visible.height, load_time, first_painted: 0.0 });
            }
            Found::Background(el) => {
                image_reads += 1;
                let value = layout.computed_style_value(&dom, el, "background-image");
                // An element whose `content` is an image is a replaced element showing it (an `img` with
                // `content: url()`): a contentful image of its own, whatever its background.
                let content = layout.computed_style_value(&dom, el, "content");
                // A background image painted into a tile of no area paints nothing (`background-size: 0 0`).
                let backgrounds = if zero_sized_tiles(&layout.computed_style_value(&dom, el, "background-size")) {
                    Vec::new()
                } else {
                    all_urls(&value)
                };
                // `border-image-source` and `mask-image` paint images too (a border image of width 0
                // paints nothing).
                let border = layout.computed_style_value(&dom, el, "border-image-source");
                let border = if border.contains("url(")
                    && !zero_widths(&layout.computed_style_value(&dom, el, "border-image-width"))
                    && ["top", "right", "bottom", "left"].iter().any(|side| !zero_widths(&layout.computed_style_value(&dom, el, &format!("border-{side}-width"))))
                {
                    first_url(&border)
                } else {
                    None
                };
                let mask = first_url(&layout.computed_style_value(&dom, el, "mask-image"));
                let mut styled_urls: Vec<(String, Kind, bool)> =
                    backgrounds.into_iter().map(|u| (u, Kind::BackgroundImage, false)).collect();
                if let Some(u) = first_url(&content) {
                    styled_urls.push((u, Kind::Image, false));
                }
                if let Some(u) = border {
                    styled_urls.push((u, Kind::BackgroundImage, false));
                }
                if let Some(u) = mask {
                    styled_urls.push((u, Kind::BackgroundImage, false));
                }
                if layout.computed_style_value(&dom, el, "display") == "list-item" {
                    if let Some(u) = first_url(&layout.computed_style_value(&dom, el, "list-style-image")) {
                        styled_urls.push((u, Kind::Image, true));
                    }
                }
                for (url, kind, is_list_image) in styled_urls {
                    if !visible_el(el) {
                        continue;
                    }
                    let url = crate::html::resolve_url(&dom, el, &url);
                    let load_time = if url.starts_with("data:") {
                        Some(frame.start.max(0.1))
                    } else if page.css_image_dimensions(&url).is_none() {
                        None
                    } else {
                        finished.get(&url).copied()
                    };
                    if load_time.is_none() {
                        waiting |= !failed.contains(&url);
                        continue;
                    }
                    // The root element's background (the body's when the root has none) is the canvas
                    // background: it paints the whole viewport, whatever size the element has.
                    let canvas_bg = kind == Kind::BackgroundImage && paints_canvas(&dom, &layout, el);
                    let mut border_box = if canvas_bg { view } else { layout.laid_out_client_rect(&dom, el) };
                    let natural = page.css_image_dimensions(&url).map(|(w, h)| (w as f64, h as f64));
                    if is_list_image {
                        if let Some((nw, nh)) = natural {
                            border_box.width = border_box.width.min(nw);
                            border_box.height = border_box.height.min(nh);
                        }
                    } else if kind == Kind::BackgroundImage && !canvas_bg {
                        let bg_size = layout.computed_style_value(&dom, el, "background-size");
                        let bg_repeat = layout.computed_style_value(&dom, el, "background-repeat");
                        if let Some((bw, bh)) = no_repeat_bg_size(&bg_size, &bg_repeat) {
                            border_box.width = border_box.width.min(bw);
                            border_box.height = border_box.height.min(bh);
                        }
                    }
                    let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                    candidates.push(Candidate { node: el, kind, url: Some(url), natural, border_box, visible, area: visible.width * visible.height, load_time, first_painted: 0.0 });
                }
            }
            Found::Pseudo(el, which) => {
                if !visible_el(el) {
                    continue;
                }
                let pseudo = if which == 1 { PseudoElement::Before } else { PseudoElement::After };
                let style = |name: &str| layout.computed_pseudo_style_value(&dom, el, &pseudo, name);
                // A generated box shows only if its own `visibility` and `opacity` do (`display: none`
                // generates none: pass 1 found no box).
                if style("visibility") != "visible" || style("opacity").trim().parse::<f64>().is_ok_and(|o| o <= 0.0) {
                    continue;
                }
                let content = style("content");
                let background = if zero_sized_tiles(&style("background-size")) { None } else { first_url(&style("background-image")) };
                let text = content_paints_text(&content);
                if !text && background.is_none() && first_url(&content).is_none() {
                    continue;
                }
                let block = *blocks.entry(el).or_insert_with(|| block_container(&dom, &layout, el));
                // Its own box; an inline one has none from the engine (its content is laid out inside
                // the element's): the element's box then, or its block container's.
                let (rect, clip_from) = match layout.pseudo_client_rect(&dom, el, which) {
                    Some(rect) => (rect, Some(el)),
                    None => {
                        let own = layout.laid_out_client_rect(&dom, el);
                        let rect = if own.width > 0.0 && own.height > 0.0 { own } else { layout.laid_out_client_rect(&dom, block) };
                        (rect, clipping_parent(&dom, &layout, el))
                    }
                };
                let Some(visible) = visible_rect_from(&dom, &layout, clip_from, rect, view) else { continue };
                if text {
                    texts.push((block, rect, visible));
                }
                for (url, kind) in [(first_url(&content), Kind::Image), (background, Kind::BackgroundImage)] {
                    let Some(url) = url else { continue };
                    let url = crate::html::resolve_url(&dom, el, &url);
                    let load_time = if url.starts_with("data:") {
                        Some(frame.start.max(0.1))
                    } else if page.css_image_dimensions(&url).is_none() {
                        None
                    } else {
                        finished.get(&url).copied()
                    };
                    if load_time.is_none() {
                        waiting |= !failed.contains(&url);
                        continue;
                    }
                    let natural = page.css_image_dimensions(&url);
                    let (border_box, visible) = if kind == Kind::Image {
                        if let Some((nw, nh)) = natural.filter(|&(w, h)| w > 0.0 && h > 0.0) {
                            let img_rect = Rect { x: rect.x, y: rect.y, width: nw, height: nh };
                            match visible_rect_from(&dom, &layout, clip_from, img_rect, view) {
                                Some(vis) => (img_rect, vis),
                                None => continue,
                            }
                        } else {
                            (rect, visible)
                        }
                    } else {
                        (rect, visible)
                    };
                    candidates.push(Candidate { node: el, kind, url: Some(url), natural, border_box, visible, area: visible.width * visible.height, load_time, first_painted: 0.0 });
                }
            }
            Found::Svg(el) => {
                if !visible_el(el) || !has_painted_shape(&dom, &layout, el) {
                    continue;
                }
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                candidates.push(Candidate { node: el, kind: Kind::Svg, url: None, natural: None, border_box, visible, area: visible.width * visible.height, load_time: None, first_painted: 0.0 });
            }
            Found::Canvas(el) => {
                if !canvas_drawn(page, el) {
                    undrawn.push(el);
                    continue;
                }
                if !visible_el(el) {
                    continue;
                }
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                candidates.push(Candidate { node: el, kind: Kind::Canvas, url: None, natural: None, border_box, visible, area: visible.width * visible.height, load_time: None, first_painted: 0.0 });
            }
            Found::Text(text) => {
                let Some(line_box) = layout.text_rect(&dom, text) else { continue };
                if !(line_box.width > 0.0 && line_box.height > 0.0)
                    || line_box.right() <= view.left()
                    || line_box.left() >= view.right()
                    || line_box.bottom() <= view.top()
                    || line_box.top() >= view.bottom()
                {
                    continue;
                }
                let Some(parent) = dom.parent_element(text).ok().flatten() else { continue };
                if !visible_el(parent) || first_letter_hidden(&dom, &layout, text, parent) {
                    continue;
                }
                let Some(visible) = visible_rect_from(&dom, &layout, Some(parent), line_box, view) else { continue };
                let block = *blocks.entry(parent).or_insert_with(|| block_container(&dom, &layout, parent));
                texts.push((block, line_box, visible));
            }
            Found::ControlText(el, ua_shadow) => {
                if !visible_el(el) {
                    continue;
                }
                let border_box = layout.laid_out_client_rect(&dom, el);
                let Some(visible) = visible_rect(&dom, &layout, el, border_box, view) else { continue };
                let kind = if ua_shadow { Kind::UaShadowText } else { Kind::Text };
                candidates.push(Candidate {
                    node: el,
                    kind,
                    url: None,
                    natural: None,
                    border_box,
                    visible,
                    area: visible.width * visible.height,
                    load_time: None,
                    first_painted: 0.0,
                });
            }
        }
    }
    // Text: one candidate per block container, the union of its text's visible boxes.
    let mut by_block: Vec<(NodeId, Rect, Rect)> = Vec::new();
    let mut slot: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (block, line_box, visible) in texts {
        match slot.get(&block) {
            Some(&i) => {
                by_block[i].1 = union(by_block[i].1, line_box);
                by_block[i].2 = union(by_block[i].2, visible);
            }
            None => {
                slot.insert(block, by_block.len());
                by_block.push((block, line_box, visible));
            }
        }
    }
    for (block, border_box, visible) in by_block {
        candidates.push(Candidate { node: block, kind: Kind::Text, url: None, natural: None, border_box, visible, area: visible.width * visible.height, load_time: None, first_painted: 0.0 });
    }
    // Document order of the elements (text blocks come where their container does).
    drop(state);
    drop(layout);
    if roots.is_some() {
        // A subtree check: the candidates of overlapping roots are one (an element is met once per
        // root that holds it), and nothing is remembered.
        candidates.dedup_by(|a, b| a.node == b.node && a.kind == b.kind && a.url == b.url);
        for c in &mut candidates {
            c.first_painted = frame.presented;
        }
        return FrameScan { presented: frame.presented, viewport, candidates, waiting };
    }
    // (Nothing to put in order below two candidates: a document that shows nothing, or one thing,
    // does not number every node.)
    if candidates.len() > 1 {
        let order: FxHashMap<NodeId, usize> = dom
            .descendants(page.document())
            .map(|nodes| nodes.enumerate().map(|(i, n)| (n, i)).collect::<FxHashMap<NodeId, usize>>())
            .unwrap_or_default();
        candidates.sort_by_key(|c| order.get(&c.node).copied().unwrap_or(usize::MAX));
    }
    drop(dom);
    // First painted: remember the frame an identity was first seen painted in.
    let mut state = page.timeline().scan.borrow_mut();
    state.undrawn = undrawn;
    state.waiting = waiting;
    state.css_image_reads += image_reads;
    state.first.retain(|(node, _, _), _| page.dom.borrow().is_alive(*node));
    state.loaded.retain(|(node, _), _| page.dom.borrow().is_alive(*node));
    for c in &candidates {
        if c.kind == Kind::Image {
            state.first.retain(|(node, kind, url), _| *node != c.node || *kind != Kind::Image || *url == c.url);
        }
    }
    for c in &mut candidates {
        let key = (c.node, c.kind, c.url.clone());
        c.first_painted = *state.first.entry(key).or_insert(frame.presented);
    }
    FrameScan { presented: frame.presented, viewport, candidates, waiting }
}

/// What pass 2 learned of a loaded `<img>`: its request's `src` and the source the loader chose.
struct ImageInfo {
    loading: String,
    source: Option<String>,
}

/// Whether something was drawn on the 2D or WebGL canvas `el`.
fn canvas_drawn(page: &PageDom, el: NodeId) -> bool {
    if page.webgl_drawn_canvases.borrow().contains(&el) {
        return true;
    }
    let list = page.canvas_surfaces.borrow();
    for (canvas, surface, _, _, _) in list.iter() {
        if *canvas != el {
            continue;
        }
        let Some(surface) = surface.upgrade() else { continue };
        let drawn = surface.try_borrow().is_ok_and(|s| s.is_allocated());
        if drawn {
            return true;
        }
    }
    false
}

fn is_svg(dom: &Dom, el: NodeId) -> bool {
    dom.element(el).is_ok_and(|e| &*e.name.ns == SVG_NS)
}

/// An `<svg>` with something below it that paints (shapes, text, images, `<use>`): not inside the
/// containers that only define (`<defs>`, `<symbol>`, clip paths, masks, markers, patterns, gradients),
/// and not hidden itself (`display: none`, `visibility: hidden`). The first few shapes are asked.
fn has_painted_shape(dom: &Dom, layout: &pyro_dom::layout::Layout, svg: NodeId) -> bool {
    const ASKED: usize = 64;
    let shown = CheckVisibilityOptions { check_visibility: true, check_opacity: true };
    let Ok(nodes) = dom.descendants(svg) else { return false };
    let mut asked = 0;
    for n in nodes.skip(1) {
        let Ok(e) = dom.element(n) else { continue };
        if &*e.name.ns != SVG_NS
            || !matches!(&*e.name.local, "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "text" | "image" | "use" | "foreignObject")
            || e.attr("fill").is_some_and(|f| f == "none")
        {
            continue;
        }
        let mut defining = false;
        let mut up = dom.parent_element(n).ok().flatten();
        while let Some(p) = up.filter(|&p| p != svg) {
            if dom.element(p).is_ok_and(|e| {
                &*e.name.ns == SVG_NS
                    && matches!(&*e.name.local, "defs" | "symbol" | "clipPath" | "mask" | "marker" | "pattern" | "linearGradient" | "radialGradient" | "filter")
            }) {
                defining = true;
                break;
            }
            up = dom.parent_element(p).ok().flatten();
        }
        if defining {
            continue;
        }
        if layout.check_visibility(dom, n, shown) {
            return true;
        }
        asked += 1;
        if asked >= ASKED {
            // (Too many hidden shapes to ask of all: the rest count.)
            return true;
        }
    }
    false
}

/// Whether `text` is the one letter of `parent`'s `::first-letter` and that pseudo-element is
/// invisible (`opacity: 0`): nothing of the text shows (Chrome). A cheap test of the text first, the
/// style lookup only for a one-letter text that starts its block.
fn first_letter_hidden(dom: &Dom, layout: &pyro_dom::layout::Layout, text: NodeId, parent: NodeId) -> bool {
    let Ok(data) = dom.char_data(text) else { return false };
    let mut chars = data.trim().chars();
    let (Some(letter), None) = (chars.next(), chars.next()) else { return false };
    if !letter.is_alphanumeric() || dom.first_child(parent).ok().flatten() != Some(text) {
        return false;
    }
    layout.computed_pseudo_style_value(dom, parent, &PseudoElement::FirstLetter, "opacity").trim().parse::<f64>().is_ok_and(|o| o <= 0.0)
}

/// Whether a computed `content` value puts text on the page: a non-empty string, `attr()`, a
/// counter or a quote (images, `url()`, are the caller's).
fn content_paints_text(content: &str) -> bool {
    // Without its `url(...)`s (their quoted strings are no text).
    let mut rest = content.trim();
    let mut without = String::new();
    while let Some(i) = rest.find("url(") {
        without.push_str(&rest[..i]);
        let mut quote = None;
        let mut end = rest.len();
        for (at, ch) in rest[i..].char_indices() {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (None, '"' | '\'') => quote = Some(ch),
                (None, ')') => {
                    end = i + at + 1;
                    break;
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    without.push_str(rest);
    if without.contains("attr(") || without.contains("counter(") || without.contains("counters(") || without.contains("quote") {
        return true;
    }
    let (mut quote, mut length) = (None, 0usize);
    for ch in without.chars() {
        match quote {
            Some(q) if ch == q => {
                if length > 0 {
                    return true;
                }
                quote = None;
            }
            Some(_) => length += 1,
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                length = 0;
            }
            None => {}
        }
    }
    false
}

/// A computed `background-size` of which every layer has a side of no length: no tile, nothing painted.
fn zero_sized_tiles(size: &str) -> bool {
    let zero = |token: &str| token.trim_end_matches("px").trim_end_matches('%').parse::<f64>().is_ok_and(|n| n == 0.0);
    !size.trim().is_empty() && size.split(',').all(|layer| layer.split_whitespace().any(zero))
}

/// A computed length list (`border-image-width`, a border width) of nothing but zeros.
fn zero_widths(widths: &str) -> bool {
    let zero = |token: &str| token.trim_end_matches("px").parse::<f64>().is_ok_and(|n| n == 0.0);
    widths.split_whitespace().all(zero)
}

/// Whether `el`'s background image is the canvas background (CSS Backgrounds § 2.11.2): `html`'s,
/// or `body`'s when `html` has no background image.
fn paints_canvas(dom: &Dom, layout: &pyro_dom::layout::Layout, el: NodeId) -> bool {
    if !layout.is_root_container(dom, el) {
        return false;
    }
    let is_html = dom.element(el).is_ok_and(|e| &*e.name.local == "html");
    if is_html {
        return true;
    }
    // The body: the canvas takes its background only when the root element has none.
    match dom.parent_element(el).ok().flatten() {
        Some(root) => layout.computed_style_value(dom, root, "background-image").trim() == "none",
        None => true,
    }
}

/// Clips an image's `border_box` by its `object-position` px offsets (LCP image intersection).
fn apply_object_position(border_box: Rect, obj_pos: &str) -> Rect {
    let mut parts = obj_pos.split_ascii_whitespace();
    let parse_px = |tok: Option<&str>| -> f64 {
        tok.and_then(|t| t.strip_suffix("px")).and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0)
    };
    let dx = parse_px(parts.next());
    let dy = parse_px(parts.next());
    if dx == 0.0 && dy == 0.0 {
        return border_box;
    }
    let shifted = Rect { x: border_box.x + dx, y: border_box.y + dy, width: border_box.width, height: border_box.height };
    let x0 = border_box.x.max(shifted.x);
    let y0 = border_box.y.max(shifted.y);
    let x1 = (border_box.x + border_box.width).min(shifted.x + shifted.width);
    let y1 = (border_box.y + border_box.height).min(shifted.y + shifted.height);
    Rect { x: x0, y: y0, width: (x1 - x0).max(0.0), height: (y1 - y0).max(0.0) }
}

/// If `background-repeat` is `no-repeat` and `background-size` specifies explicit px
/// dimensions, returns `(width, height)` for the single painted tile.
fn no_repeat_bg_size(bg_size: &str, bg_repeat: &str) -> Option<(f64, f64)> {
    let first_repeat = bg_repeat.split(',').next()?.trim();
    if !first_repeat.split_ascii_whitespace().all(|t| t == "no-repeat") {
        return None;
    }
    let first_size = bg_size.split(',').next()?.trim();
    let mut parts = first_size.split_ascii_whitespace();
    let w = parts.next()?.strip_suffix("px")?.parse::<f64>().ok()?;
    let h = parts.next().and_then(|t| t.strip_suffix("px")).and_then(|n| n.parse::<f64>().ok()).unwrap_or(w);
    (w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0).then_some((w, h))
}

/// All `url(...)` values of a computed `background-image` (gradients have none),
/// handling backslash escapes inside quoted CSS strings (e.g. `data:image/svg+xml` with `\"`).
pub(super) fn all_urls(value: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = value;
    while let Some(pos) = rest.find("url(") {
        let after = rest[pos + 4..].trim_start();
        let Some(first) = after.chars().next() else { break };
        if first == '"' || first == '\'' {
            let mut out = String::new();
            let mut chars = after[1..].char_indices();
            let mut closed = None;
            while let Some((idx, ch)) = chars.next() {
                if ch == '\\' {
                    if let Some((_, escaped)) = chars.next() {
                        out.push(escaped);
                    }
                } else if ch == first {
                    closed = Some(idx);
                    break;
                } else {
                    out.push(ch);
                }
            }
            let Some(end) = closed else { break };
            let trimmed = out.trim();
            if !trimmed.is_empty() {
                urls.push(trimmed.to_owned());
            }
            rest = &after[1 + end + 1..];
        } else {
            let Some(end) = after.find(')') else { break };
            let u = after[..end].trim();
            if !u.is_empty() {
                urls.push(u.to_owned());
            }
            rest = &after[end + 1..];
        }
    }
    urls
}

/// The first `url(...)` of a computed `background-image` (gradients have none).
pub(super) fn first_url(value: &str) -> Option<String> {
    all_urls(value).into_iter().next()
}

/// The nearest ancestor-or-self whose `display` is not inline-level flow (text's block container).
fn block_container(dom: &Dom, layout: &pyro_dom::layout::Layout, mut el: NodeId) -> NodeId {
    loop {
        let display = layout.computed_style_value(dom, el, "display");
        // (MathML elements are blocks of the math layout whatever their `display`: the text of an
        // `<mi>` belongs to the `<mi>`.)
        if !matches!(display.as_str(), "inline" | "contents") || dom.element(el).is_ok_and(|e| &*e.name.ns == MATHML_NS) {
            return el;
        }
        match dom.parent_element(el).ok().flatten() {
            Some(parent) => el = parent,
            None => return el,
        }
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (left, top) = (a.left().min(b.left()), a.top().min(b.top()));
    let (right, bottom) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    Rect { x: left, y: top, width: right - left, height: bottom - top }
}

/// The intersection with positive area.
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top) = (a.left().max(b.left()), a.top().max(b.top()));
    let (right, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (right > left && bottom > top).then_some(Rect { x: left, y: top, width: right - left, height: bottom - top })
}

/// `rect` of `el`'s box clipped by the overflow clips of the ancestors of `el` and the viewport.
fn visible_rect(dom: &Dom, layout: &pyro_dom::layout::Layout, el: NodeId, rect: Rect, view: Rect) -> Option<Rect> {
    visible_rect_from(dom, layout, clipping_parent(dom, layout, el), rect, view)
}

/// The box whose overflow clip applies next to `el`'s box: its containing block (CSS Overflow 3 § 3:
/// a clip applies to the descendants whose containing block chain passes through the clipping box).
/// `None`: the viewport (an absolute box with no positioned ancestor, a fixed one outside any
/// transform-like ancestor).
fn clipping_parent(dom: &Dom, layout: &pyro_dom::layout::Layout, el: NodeId) -> Option<NodeId> {
    use pyro_dom::style::Position;
    let style = layout.style().computed(dom, el).unwrap_or_default();
    let mut ancestor = dom.parent_element(el).ok().flatten();
    let wanted: fn(&pyro_dom::style::ComputedStyle) -> bool = match style.position {
        Position::Absolute => |s| s.contains_absolute,
        Position::Fixed => |s| s.contains_fixed,
        _ => return ancestor,
    };
    while let Some(node) = ancestor {
        if layout.style().computed(dom, node).is_some_and(|s| wanted(&s)) {
            return Some(node);
        }
        ancestor = dom.parent_element(node).ok().flatten();
    }
    None
}

/// [`visible_rect`] starting the clip chain at `start` (inclusive).
pub(super) fn visible_rect_from(dom: &Dom, layout: &pyro_dom::layout::Layout, start: Option<NodeId>, rect: Rect, view: Rect) -> Option<Rect> {
    if !(rect.width > 0.0 && rect.height > 0.0) {
        return None;
    }
    let mut rect = rect;
    let mut ancestor = start;
    while let Some(node) = ancestor {
        // The viewport takes the root containers' overflow.
        if !layout.is_root_container(dom, node) {
            let axes = layout.style().overflow_clip_axes(dom, node);
            if axes.x || axes.y {
                // (What is laid out: a clip container inside contents `content-visibility: auto` skips has
                // no box, and asking its rect would render them; nothing in it paints.)
                let mut b = layout.laid_out_client_rect(dom, node);
                if !(b.width > 0.0 || b.height > 0.0) {
                    return None;
                }
                // The clip is at the padding box: inside the borders (not under a transform, where the
                // client sizes are not the painted ones; there the border box stays).
                if !layout.style().computed(dom, node).is_some_and(|s| s.transformed) {
                    let (left, top) = (layout.client_left(dom, node), layout.client_top(dom, node));
                    let (width, height) = (layout.client_width(dom, node), layout.client_height(dom, node));
                    if width > 0.0 && height > 0.0 {
                        b = Rect { x: b.x + left, y: b.y + top, width, height };
                    }
                }
                let clip = Rect {
                    x: if axes.x { b.x } else { f64::MIN / 4.0 },
                    y: if axes.y { b.y } else { f64::MIN / 4.0 },
                    width: if axes.x { b.width } else { f64::MAX / 2.0 },
                    height: if axes.y { b.height } else { f64::MAX / 2.0 },
                };
                rect = intersect(rect, clip)?;
            }
        }
        ancestor = clipping_parent(dom, layout, node);
    }
    intersect(rect, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_content_is_text_unless_it_is_only_an_image_or_empty() {
        assert!(content_paints_text("\"TEXT\""));
        assert!(content_paints_text("attr(data-text)"));
        assert!(content_paints_text("url(\"a.png\") \"x\""));
        assert!(!content_paints_text("\"\""));
        assert!(!content_paints_text("url(\"a.png\")"));
        assert!(!content_paints_text("none"));
        assert!(!content_paints_text("normal"));
    }

    #[test]
    fn a_tile_with_a_zero_side_paints_nothing() {
        assert!(zero_sized_tiles("0px 0px"));
        assert!(zero_sized_tiles("0px auto, 0px 0px"));
        assert!(!zero_sized_tiles("100% 100%"));
        assert!(!zero_sized_tiles("0px 0px, cover"));
        assert!(!zero_sized_tiles("cover"));
        assert!(!zero_sized_tiles(""));
        assert!(zero_widths("0px"));
        assert!(zero_widths("0px 0px 0px 0px"));
        assert!(!zero_widths("30px"));
    }
}
