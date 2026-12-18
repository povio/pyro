//! Layout Instability: `layout-shift` entries from comparing the document's real layout between
//! rendering updates.
//!
//! # What is compared
//!
//! Each tracked frame the module reads, from layout, the border box (client coordinates) of
//! every element that paints something of its own (a replaced element, or a background colour
//! or image, or a visible border) and the line boxes of every text node, skipping what Layout
//! Instability ignores: `display: none`, `visibility: hidden` and `opacity: 0`. A box is kept in
//! scroll-independent "layout space" (client rect plus the window's and the scroll containers'
//! offsets), so scrolling alone moves nothing; one under a CSS translation is kept where it is
//! laid out, translation taken out (a changed translation is no shift, a box that moved inside
//! one is: [`Layout::untransformed_border_rect`]). The previous rect of a node is its old
//! layout place as the viewport shows it now. Boxes under other transforms are not tracked.
//! `position: fixed` boxes sit in the viewport (the scroll does not move them) and `sticky` ones
//! (and what they hold) are not compared across a scroll offset change; a box that became or
//! stopped being either is not compared.
//!
//! A node shifted when its start edges (left and top, or right and top for `direction: rtl`)
//! moved by [`MOVEMENT_THRESHOLD`] or more on an axis in layout space AND in the viewport (layout
//! moved it while a scroll carried it back: no shift), except a move along the inline axis only
//! from or to a place wholly outside the viewport. For each shift the visible old and new
//! rectangles (clipped by the ancestors' overflow clips, `contain: paint` and the viewport) join
//! the frame's impact region; the score is
//! `impact area / viewport area * min(1, max distance / viewport's larger side)` with the
//! viewport the root's `clientWidth` x `clientHeight` (the window less classic scrollbars), one
//! `layout-shift` entry per frame (the sum of what moved, not more than one per frame), with
//! `sources` the five nodes of largest impact (unclipped previous and current rects in CSS px),
//! less one a larger source holds in both its rects. `hadRecentInput` is a trusted input within
//! the 500 ms before the frame's start (`timeline().recent_input`), `lastInputTime` the last
//! such input or 0.
//!
//! # When it runs
//!
//! A frame is requested ([`wants_frame`]) after a task only if layout's `observation_stamp`
//! changed since the last tracked frame, and only while an observer watches the type or the
//! document is within its first [`UNOBSERVED_FRAMES`] tracked frames (entries for late
//! `buffered` readers); after that the previous rectangles are dropped and no frame is
//! asked for until an observer appears (its first tracked frame is the new baseline: a shift
//! in that very frame is not seen). The first tracked frame, and a frame after the viewport was
//! resized, only set the baseline.
//!
//! Not done: Chrome also counts boxes that paint nothing, with the visual overflow of their
//! contents (measured: an empty wrapper moves as a source of its own size), pseudo-elements,
//! fragmented (multicol) boxes, vertical writing modes' edges, `content-visibility` details,
//! scroll anchoring's adjustment of an in-scroller shift, boxes under non-translation transforms.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use pyro_dom::layout::{Layout, Rect};
use pyro_dom::style::{CheckVisibilityOptions, Position};
use pyro_dom::{Dom, NodeId, NodeType};
use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, NoParent, Persistent, Scope, Value};
use rustc_hash::FxHashMap;

use crate::page::PageDom;
use crate::performance::{PerformanceEntry, PerformanceEntryData};

use super::element::NodeRef;
use super::lcp::transparent;
use super::timeline::{queue_entry, TimelineEntry};
use super::FrameInfo;

/// Entry types this module makes real.
pub const ENTRY_TYPES: &[&str] = &["layout-shift"];
/// Flip to true when the module really works: only then are its types in
/// `supportedEntryTypes`, its classes registered and its hooks called.
pub const ENABLED: bool = true;

/// Tracked frames an unobserved document gets before the module stops comparing.
pub const UNOBSERVED_FRAMES: u32 = 60;
/// A document of more nodes than this (as the last walk counted them) gets only
/// [`LARGE_UNOBSERVED_FRAMES`] such frames: every tracked frame walks all its nodes, and nobody
/// watching is no reason to keep doing that for a second of animation frames.
const LARGE_DOCUMENT: usize = 10_000;
const LARGE_UNOBSERVED_FRAMES: u32 = 5;

/// Children of one parent whose boxes [`visual_rect`] looks at.
const MAX_PAINT_CHILDREN: usize = 64;
/// Largest number of sources an entry names.
const MAX_SOURCES: usize = 5;
/// Rectangles over this many are not all joined into the impact region (the largest are).
const MAX_REGION_RECTS: usize = 400;
/// A start edge that moved less than this (CSS px) on both axes did not shift (Chrome's
/// `kMovementThreshold`: measured in headless Chrome, 2px moves report nothing, 3px moves do).
const MOVEMENT_THRESHOLD: f64 = 3.0;

/// Registers the module's classes (`JsClass`es); called once per engine when ENABLED.
pub fn register(engine: &pyro_js::Engine) {
    engine.register::<LayoutShift>();
    engine.register::<LayoutShiftAttribution>();
}

type Stamp = ((u64, u64, u32, u32), u64);
/// Key for tracked items: `(node, 0)` for elements and text nodes, `(node, 1)` for `::before`,
/// `(node, 2)` for `::after`.
type ItemKey = (NodeId, u8);

/// What is tracked of a node: it is an element that paints, a pseudo-element, or a text node.
#[derive(Clone)]
struct Item {
    node: NodeId,
    /// `0` for elements/text nodes, `1` for `::before`, `2` for `::after`.
    pseudo: u8,
    /// Border box (a text node's line box union) in client coordinates now.
    client: Rect,
    /// `client` plus the scroll offsets in effect: where it is in layout space (under a CSS
    /// translation: where its box is laid out, with the translation taken out).
    pos: Rect,
    /// The scroll offsets `pos` adds to `client` now.
    adjust: (f64, f64),
    /// The clip rectangle of its ancestors and the viewport (`None`: clipped away entirely).
    clip: Option<Rect>,
    rtl: bool,
    /// What it paints, in client coordinates now: `client`, and the boxes of its in-flow children
    /// that stick out of it (`visual_rect`): a parent that moves takes them along as one region.
    paint: Rect,
    /// The element whose style and layout box this item stands for (a text node's parent).
    owner: NodeId,
    /// In or under a `position: fixed` / `sticky` box: such a box's place follows the scroll, so
    /// it is only compared with itself in the same kind of place (see [`diff`]).
    fixed: bool,
    sticky: bool,
}

struct State {
    page: Weak<PageDom>,
    stamp: Option<Stamp>,
    prev: FxHashMap<ItemKey, Item>,
    viewport: (f64, f64),
    /// Tracked frames so far.
    frames: u32,
    /// Nodes the last walk went through.
    nodes: usize,
    /// Walks of the document made so far, and the nodes whose style they read (counters: tests
    /// assert work, never time; see [`work`]).
    walks: u64,
    style_reads: u64,
}

thread_local! {
    /// Per document (`PageDom::id`); entries of dropped documents are pruned on access.
    static STATES: RefCell<FxHashMap<u64, State>> = RefCell::new(FxHashMap::default());
}

/// This module's part of [`crate::thread_state::reset_thread`]: the states of dropped documents go;
/// one still held names the static.
pub(super) fn thread_leftover() -> Option<&'static str> {
    STATES
        .with(|states| {
            let mut states = states.borrow_mut();
            states.retain(|_, s| s.page.upgrade().is_some_and(|p| !p.is_disposed()));
            !states.is_empty()
        })
        .then_some("shift::STATES")
}

fn with_state<R>(page: &Rc<PageDom>, f: impl FnOnce(&mut State) -> R) -> R {
    STATES.with(|states| {
        let mut states = states.borrow_mut();
        states.retain(|_, s| s.page.upgrade().is_some_and(|p| !p.is_disposed()));
        let state = states.entry(page.id()).or_insert_with(|| State {
            page: Rc::downgrade(page),
            stamp: None,
            prev: FxHashMap::default(),
            viewport: (0.0, 0.0),
            frames: 0,
            nodes: 0,
            walks: 0,
            style_reads: 0,
        });
        f(state)
    })
}

/// `(walks of the document, nodes whose computed style they read)` the module made for `page` so
/// far: what tests assert instead of time (a static document with nothing observed reads none).
pub fn work(page: &Rc<PageDom>) -> (u64, u64) {
    with_state(page, |s| (s.walks, s.style_reads))
}

fn tracking(page: &Rc<PageDom>, frames: u32, nodes: usize) -> bool {
    let grace = if nodes > LARGE_DOCUMENT { LARGE_UNOBSERVED_FRAMES } else { UNOBSERVED_FRAMES };
    frames < grace || page.timeline().is_observed(ENTRY_TYPES[0])
}

/// Whether the document should get a frame after the change a task made: layout changed since
/// the last tracked frame and the module is tracking.
pub fn wants_frame(page: &Rc<PageDom>) -> bool {
    if !ENABLED || page.is_hidden() {
        return false;
    }
    let (frames, stamp, nodes) = with_state(page, |s| (s.frames, s.stamp, s.nodes));
    if !tracking(page, frames, nodes) {
        return false;
    }
    let (Ok(layout), Ok(dom)) = (page.layout.try_borrow(), page.dom.try_borrow()) else { return true };
    stamp != Some(layout.observation_stamp(&dom))
}

// ----- geometry ------------------------------------------------------------

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top) = (a.left().max(b.left()), a.top().max(b.top()));
    let (right, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (right > left && bottom > top).then_some(Rect { x: left, y: top, width: right - left, height: bottom - top })
}

fn visible(rect: Rect, clip: Option<Rect>) -> Option<Rect> {
    intersect(rect, clip?)
}

/// Area of the union of `rects` (coordinate compression: exact, quadratic in their number).
fn union_area(rects: &[Rect]) -> f64 {
    let mut rects: Vec<Rect> = rects.iter().copied().filter(|r| r.width > 0.0 && r.height > 0.0).collect();
    if rects.len() > MAX_REGION_RECTS {
        rects.sort_by(|a, b| (b.width * b.height).total_cmp(&(a.width * a.height)));
        rects.truncate(MAX_REGION_RECTS);
    }
    let mut xs: Vec<f64> = rects.iter().flat_map(|r| [r.left(), r.right()]).collect();
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    let mut total = 0.0;
    for slab in xs.windows(2) {
        let (x0, x1) = (slab[0], slab[1]);
        let mut spans: Vec<(f64, f64)> =
            rects.iter().filter(|r| r.left() <= x0 && r.right() >= x1).map(|r| (r.top(), r.bottom())).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut covered, mut end) = (0.0, f64::MIN);
        for (top, bottom) in spans {
            let top = top.max(end);
            if bottom > top {
                covered += bottom - top;
            }
            end = end.max(bottom);
        }
        total += covered * (x1 - x0);
    }
    total
}

// ----- collecting the document's items ----------------------------------------

/// What an element's ancestors make of its place: it is in a `position: fixed` or `sticky` box, or
/// under a CSS `transform` (the individual `translate`/`scale`/`rotate` properties are found by
/// the layout box instead).
#[derive(Clone, Copy, Default)]
struct Env {
    fixed: bool,
    sticky: bool,
    transformed: bool,
}

/// The ancestors' state of one pass: [`Env`] and the clip rectangle, each computed once per
/// element.
struct Walk<'a> {
    dom: &'a Dom,
    layout: &'a Layout,
    view: Rect,
    envs: FxHashMap<NodeId, Env>,
    clips: FxHashMap<NodeId, Option<Rect>>,
    /// Nodes whose computed style the pass read (a box with an area: nothing else is looked at).
    reads: u64,
}

impl Walk<'_> {
    fn env(&mut self, el: NodeId) -> Env {
        if let Some(&known) = self.envs.get(&el) {
            return known;
        }
        let style = self.layout.style().computed(self.dom, el).unwrap_or_default();
        let outer = match self.dom.parent_element(el).ok().flatten() {
            Some(parent) => self.env(parent),
            None => Env::default(),
        };
        let env = Env {
            fixed: outer.fixed || style.position == Position::Fixed,
            sticky: outer.sticky || style.position == Position::Sticky,
            transformed: outer.transformed || style.transformed,
        };
        self.envs.insert(el, env);
        env
    }

    /// The clip `el`'s own box is seen through: its ancestors' (the viewport narrowed by their
    /// overflow clips), not its own: an element's border box is not clipped by its own overflow.
    fn clip_outside(&mut self, el: NodeId) -> Option<Rect> {
        match self.dom.parent_element(el).ok().flatten() {
            Some(parent) => self.clip_inside(parent),
            None => Some(self.view),
        }
    }

    /// Whether `el` has paint containment (`contain: paint | strict | content`): its contents are
    /// clipped to its padding box as by `overflow: clip` (CSS Contain 2 § 3.2).
    fn paint_contained(&self, el: NodeId) -> bool {
        // (Paint containment makes the box a containing block for fixed descendants: the string is
        // only read where that holds.)
        self.layout.style().computed(self.dom, el).is_some_and(|style| style.contains_fixed)
            && self.layout.computed_style_value(self.dom, el, "contain").split_whitespace().any(|w| matches!(w, "paint" | "strict" | "content"))
    }

    /// The clip `el`'s descendants see: the viewport, narrowed by `el`'s own overflow clip and
    /// its ancestors' (padding boxes, client coordinates).
    fn clip_inside(&mut self, el: NodeId) -> Option<Rect> {
        if let Some(&known) = self.clips.get(&el) {
            return known;
        }
        let outer = match self.dom.parent_element(el).ok().flatten() {
            Some(parent) => self.clip_inside(parent),
            None => Some(self.view),
        };
        let mut clip = outer;
        if !self.layout.is_root_container(self.dom, el) {
            let mut axes = self.layout.style().overflow_clip_axes(self.dom, el);
            if !(axes.x && axes.y) && self.paint_contained(el) {
                axes.x = true;
                axes.y = true;
            }
            if let (true, Some(current)) = (axes.x || axes.y, clip) {
                // (What is laid out: asking a box inside skipped `content-visibility: auto` contents
                // renders them; nothing in it paints.)
                let mut b = self.layout.laid_out_client_rect(self.dom, el);
                if !(b.width > 0.0 || b.height > 0.0) {
                    self.clips.insert(el, None);
                    return None;
                }
                let (width, height) = (self.layout.client_width(self.dom, el), self.layout.client_height(self.dom, el));
                if width > 0.0 && height > 0.0 {
                    b = Rect { x: b.x + self.layout.client_left(self.dom, el), y: b.y + self.layout.client_top(self.dom, el), width, height };
                }
                let own = Rect {
                    x: if axes.x { b.x } else { f64::MIN / 4.0 },
                    y: if axes.y { b.y } else { f64::MIN / 4.0 },
                    width: if axes.x { b.width } else { f64::MAX / 2.0 },
                    height: if axes.y { b.height } else { f64::MAX / 2.0 },
                };
                clip = intersect(current, own);
            }
        }
        self.clips.insert(el, clip);
        clip
    }
}

/// The visual rect of the element `el` whose border box is `rect`: the box and what its in-flow
/// (unpositioned) children's boxes cover outside it, those clipped by its overflow only to its
/// padding box. Chrome counts a parent's visual overflow, so a parent and a child that moves with
/// it make one region (`child-shift-with-parent`); a positioned child is a layer of its own and a
/// source of its own (`absolute-child-shift-with-parent-overflow`).
fn visual_rect(walk: &mut Walk, el: NodeId, rect: Rect) -> Rect {
    let (dom, layout) = (walk.dom, walk.layout);
    if layout.is_root_container(dom, el) {
        return rect;
    }
    let Ok(children) = dom.children(el) else { return rect };
    let axes = layout.style().overflow_clip_axes(dom, el);
    let (cw, ch) = (layout.client_width(dom, el), layout.client_height(dom, el));
    let padding = if cw > 0.0 && ch > 0.0 {
        Rect { x: rect.x + layout.client_left(dom, el), y: rect.y + layout.client_top(dom, el), width: cw, height: ch }
    } else {
        rect
    };
    let mut paint = rect;
    // (A parent of thousands of boxes looks at the first few: the cost stays a few lookups per item.)
    for child in children.take(MAX_PAINT_CHILDREN) {
        if !matches!(dom.node_type(child), Ok(NodeType::Element))
            || !layout.style().computed(dom, child).is_some_and(|style| style.position == Position::Static)
        {
            continue;
        }
        walk.reads += 1;
        let mut r = layout.laid_out_client_rect(dom, child);
        if !(r.width > 0.0 && r.height > 0.0) {
            continue;
        }
        if axes.x {
            let (left, right) = (r.left().max(padding.left()), r.right().min(padding.right()));
            r = Rect { x: left, width: right - left, ..r };
        }
        if axes.y {
            let (top, bottom) = (r.top().max(padding.top()), r.bottom().min(padding.bottom()));
            r = Rect { y: top, height: bottom - top, ..r };
        }
        if !(r.width > 0.0 && r.height > 0.0) {
            continue;
        }
        let (left, top) = (paint.left().min(r.left()), paint.top().min(r.top()));
        let (right, bottom) = (paint.right().max(r.right()), paint.bottom().max(r.bottom()));
        paint = Rect { x: left, y: top, width: right - left, height: bottom - top };
    }
    paint
}

fn is_replaced(name: &str) -> bool {
    matches!(
        name,
        "img" | "video" | "canvas" | "svg" | "iframe" | "object" | "embed" | "input" | "button" | "select" | "textarea" | "meter" | "progress"
    )
}

/// Whether the element's own box paints: a background colour or image, a visible border.
fn paints_own_box(layout: &Layout, dom: &Dom, el: NodeId) -> bool {
    if let Some(paints) = layout.style().paints_own_box(dom, el) {
        return paints;
    }
    let style = |name: &str| layout.computed_style_value(dom, el, name);
    if !transparent(&style("background-color")) {
        return true;
    }
    let image = style("background-image");
    if !image.is_empty() && image != "none" {
        return true;
    }
    ["top", "right", "bottom", "left"].iter().any(|side| {
        let border_style = style(&format!("border-{side}-style"));
        if border_style.is_empty() || border_style == "none" || border_style == "hidden" {
            return false;
        }
        let zero = style(&format!("border-{side}-width")).trim().trim_end_matches("px").parse::<f64>().is_ok_and(|w| w <= 0.0);
        !zero && !transparent(&style(&format!("border-{side}-color")))
    })
}

fn is_rtl(layout: &Layout, dom: &Dom, el: NodeId) -> bool {
    if let Some(rtl) = layout.style().is_rtl(dom, el) {
        return rtl;
    }
    layout.computed_style_value(dom, el, "direction") == "rtl"
}

/// Every tracked item of the document now, the window's size (what a resize shows), the viewport
/// the score is measured against (the window less its classic scrollbars: the root's
/// `clientWidth`/`clientHeight`, as Chrome's score uses) and the number of nodes whose style was
/// read. A node's box is asked first: an element without an area (an empty inline, a hidden box)
/// and a text without line boxes are skipped before any style is read, so a document of tens of
/// thousands of boxes that paint nothing costs rectangle lookups, not a computed style each.
fn collect(page: &Rc<PageDom>) -> (FxHashMap<ItemKey, Item>, (f64, f64), (f64, f64), u64, usize) {
    let dom = page.dom.borrow();
    let layout = page.layout();
    let window = (f64::from(layout.inner_width()), f64::from(layout.inner_height()));
    let (gutter_x, gutter_y) = layout.viewport_gutter_totals();
    let viewport = ((window.0 - gutter_x).max(0.0), (window.1 - gutter_y).max(0.0));
    let view = Rect { x: 0.0, y: 0.0, width: viewport.0, height: viewport.1 };
    let scroll = (f64::from(layout.scroll_x()), f64::from(layout.scroll_y()));
    let shown = CheckVisibilityOptions { check_visibility: true, check_opacity: true };
    let mut walk = Walk { dom: &dom, layout: &layout, view, envs: FxHashMap::default(), clips: FxHashMap::default(), reads: 0 };
    let mut items: FxHashMap<ItemKey, Item> = FxHashMap::default();
    let may_have_pseudo = layout.style().may_have_generated_before_after(&dom);
    let Ok(nodes) = dom.descendants(page.document()) else { return (items, window, viewport, 0, 0) };
    let mut seen = 0usize;
    for id in nodes {
        seen += 1;
        let (owner, rect, env, text, replaced) = match dom.node_type(id) {
            Ok(NodeType::Element) => {
                let Ok(el) = dom.element(id) else { continue };
                if &*el.name.ns != "http://www.w3.org/1999/xhtml" && &*el.name.local != "svg" && &*el.name.local != "image" {
                    // (SVG shapes paint through their `svg` root's box.)
                    continue;
                }
                if may_have_pseudo {
                    for which in [1u8, 2u8] {
                        if let Some(prect) = layout.pseudo_client_rect(&dom, id, which) {
                            walk.reads += 1;
                            let env = walk.env(id);
                            if !env.transformed && layout.check_visibility(&dom, id, shown) {
                                let (ax, ay) = if env.fixed { (0.0, 0.0) } else { layout.ancestor_scroll_offset(&dom, id) };
                                let adjust = if env.fixed { (0.0, 0.0) } else { (scroll.0 + ax, scroll.1 + ay) };
                                let pos = Rect { x: prect.x + adjust.0, y: prect.y + adjust.1, ..prect };
                                let clip = walk.clip_inside(id);
                                let rtl = is_rtl(&layout, &dom, id);
                                items.insert(
                                    (id, which),
                                    Item {
                                        node: id,
                                        pseudo: which,
                                        client: prect,
                                        pos,
                                        adjust,
                                        clip,
                                        rtl,
                                        paint: prect,
                                        owner: id,
                                        fixed: env.fixed,
                                        sticky: env.sticky,
                                    },
                                );
                            }
                        }
                    }
                }
                let rect = layout.laid_out_client_rect(&dom, id);
                if !(rect.width > 0.0 && rect.height > 0.0) {
                    continue;
                }
                let replaced = is_replaced(&el.name.local);
                if !replaced && !paints_own_box(&layout, &dom, id) {
                    continue;
                }
                if replaced && intersect(rect, view).is_none() {
                    continue;
                }
                walk.reads += 1;
                let env = walk.env(id);
                if !layout.check_visibility(&dom, id, shown) {
                    continue;
                }
                (id, rect, env, false, replaced)
            }
            Ok(NodeType::Text) => {
                if !dom.char_data(id).is_ok_and(|d| !d.trim().is_empty()) {
                    continue;
                }
                let Some(parent) = dom.parent_element(id).ok().flatten() else { continue };
                let Some(rect) = layout.text_rect(&dom, id) else { continue };
                if !(rect.width > 0.0 && rect.height > 0.0) || intersect(rect, view).is_none() {
                    continue;
                }
                walk.reads += 1;
                let env = walk.env(parent);
                if !layout.check_visibility(&dom, parent, shown) {
                    continue;
                }
                (parent, rect, env, true, true)
            }
            _ => continue,
        };
        if !(rect.width > 0.0 && rect.height > 0.0) {
            continue;
        }
        // A fixed box sits in the viewport: neither scrolling moves it.
        let (ax, ay) = if env.fixed { (0.0, 0.0) } else { layout.ancestor_scroll_offset(&dom, id) };
        let adjust = if env.fixed { (0.0, 0.0) } else { (scroll.0 + ax, scroll.1 + ay) };
        let mut pos = Rect { x: rect.x + adjust.0, y: rect.y + adjust.1, ..rect };
        match layout.untransformed_border_rect(&dom, owner) {
            // Under CSS translations a box is compared where it is laid out: a change of the
            // translation is no shift, a move of the box inside it is (Layout Instability keeps the
            // old rect in the transform's own space and sees it through the transform of now: that
            // is `before` in [`diff`]). Another transform has no such place here: its boxes stay
            // untracked, as do texts under one and anything whose scrolled or fixed place the layout
            // origin (document coordinates, scroll not applied) does not give.
            Some((laid, translation_only)) => {
                if text || !translation_only || env.fixed || ax != 0.0 || ay != 0.0 {
                    continue;
                }
                pos = Rect { x: laid.x, y: laid.y, ..rect };
            }
            None if env.transformed => continue,
            None => {}
        }
        // (An element's border box is not clipped by its own overflow; a text is inside its parent.)
        let clip = if text { walk.clip_inside(owner) } else { walk.clip_outside(owner) };
        let rtl = is_rtl(&layout, &dom, owner);
        // (A replaced element holds no children that paint; a text is its line boxes.)
        let paint = if replaced { rect } else { visual_rect(&mut walk, owner, rect) };
        items.insert((id, 0), Item { node: id, pseudo: 0, client: rect, pos, adjust, clip, rtl, paint, owner, fixed: env.fixed, sticky: env.sticky });
    }
    (items, window, viewport, walk.reads, seen)
}

// ----- entries ----------------------------------------------------------------

/// One attributed node of a shift (`node` is `None` for pseudo-elements).
pub struct Source {
    page: Weak<PageDom>,
    node: Option<NodeRef>,
    previous: Rect,
    current: Rect,
}

pub struct ShiftEntry {
    value: f64,
    had_recent_input: bool,
    last_input_time: f64,
    start: f64,
    sources: Vec<Rc<Source>>,
}

pub struct ShiftData {
    entry: Rc<ShiftEntry>,
    base: PerformanceEntryData,
    sources: RefCell<Option<Persistent>>,
}

pub struct LayoutShift;

impl JsClass for LayoutShift {
    const NAME: &'static str = "LayoutShift";
    type Data = ShiftData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ShiftData| &d.base);
        def.getter("value", |s, d| Ok(s.number(d.entry.value)));
        def.getter("hadRecentInput", |s, d| Ok(s.boolean(d.entry.had_recent_input)));
        def.getter("lastInputTime", |s, d| Ok(s.number(d.entry.last_input_time)));
        def.getter("sources", |s, d| {
            if let Some(cached) = &*d.sources.borrow() {
                return Ok(cached.get(s));
            }
            let mut values = Vec::new();
            for source in &d.entry.sources {
                let data = AttributionData { source: source.clone(), previous: RefCell::new(None), current: RefCell::new(None) };
                values.push(s.wrap::<LayoutShiftAttribution>(data, None)?.value());
            }
            let list = s.frozen_array(&values)?;
            *d.sources.borrow_mut() = Some(Persistent::new(s, list));
            Ok(list)
        });
        def.method("toJSON", 0, |s, d, _a| {
            let e = &d.entry;
            let o = s.object();
            o.set("name", s.string(""))?;
            o.set("entryType", s.string("layout-shift"))?;
            o.set("startTime", s.number(e.start))?;
            o.set("duration", s.number(0.0))?;
            o.set("value", s.number(e.value))?;
            o.set("hadRecentInput", s.boolean(e.had_recent_input))?;
            o.set("lastInputTime", s.number(e.last_input_time))?;
            Ok(o.value())
        });
    }
}

pub struct AttributionData {
    source: Rc<Source>,
    previous: RefCell<Option<Persistent>>,
    current: RefCell<Option<Persistent>>,
}

pub struct LayoutShiftAttribution;

fn rect_of<'s>(s: &Scope<'s>, d: &AttributionData, cell: &RefCell<Option<Persistent>>, rect: Rect) -> JsResult<Value<'s>> {
    if let Some(cached) = &*cell.borrow() {
        return Ok(cached.get(s));
    }
    let Some(page) = d.source.page.upgrade() else { return Ok(s.null()) };
    let value = crate::canvas::rect_value(s, &page, true, rect)?;
    *cell.borrow_mut() = Some(Persistent::new(s, value));
    Ok(value)
}

impl JsClass for LayoutShiftAttribution {
    const NAME: &'static str = "LayoutShiftAttribution";
    type Data = AttributionData;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("node", |s, d| match &d.source.node {
            Some(node) => node.element(s),
            None => Ok(s.null()),
        });
        def.getter("previousRect", |s, d| rect_of(s, d, &d.previous, d.source.previous));
        def.getter("currentRect", |s, d| rect_of(s, d, &d.current, d.source.current));
    }
}

struct ShiftTimingEntry(Rc<ShiftEntry>);

impl TimelineEntry for ShiftTimingEntry {
    fn entry_type(&self) -> &'static str {
        "layout-shift"
    }
    fn start_time(&self) -> f64 {
        self.0.start
    }
    fn wrap<'s>(&self, s: &Scope<'s>, key: IdentityKey) -> JsResult<Value<'s>> {
        let data = ShiftData {
            entry: self.0.clone(),
            base: PerformanceEntryData::new("", "layout-shift", self.0.start, 0.0),
            sources: RefCell::new(None),
        };
        Ok(s.wrap::<LayoutShift>(data, Some(key))?.value())
    }
}

// ----- the frame ----------------------------------------------------------------

/// A node that moved between two tracked frames.
struct Moved {
    node: NodeId,
    pseudo: u8,
    previous: Rect,
    current: Rect,
    old_visible: Option<Rect>,
    new_visible: Option<Rect>,
    distance: f64,
}

/// Captures an initial layout baseline when a `layout-shift` observer starts before the first
/// tracked rendering frame so mutations made immediately after `observe()` still report a shift.
pub(super) fn ensure_baseline(page: &Rc<PageDom>) {
    if !ENABLED || page.is_hidden() {
        return;
    }
    let has_prev = with_state(page, |s| !s.prev.is_empty());
    if has_prev {
        return;
    }
    let now_stamp = match (page.layout.try_borrow(), page.dom.try_borrow()) {
        (Ok(layout), Ok(dom)) => layout.observation_stamp(&dom),
        _ => return,
    };
    let (items, window, _viewport, reads, seen) = collect(page);
    if items.is_empty() {
        return;
    }
    with_state(page, |s| {
        if s.prev.is_empty() {
            s.walks += 1;
            s.style_reads += reads;
            s.nodes = seen;
            s.stamp = Some(now_stamp);
            s.viewport = window;
            s.prev = items;
        }
    });
}

/// The end of a rendering update of `page`'s document; called when ENABLED.
pub fn on_frame(page: &Rc<PageDom>, frame: &FrameInfo) {
    if page.is_hidden() {
        return;
    }
    let (frames, stamp, nodes) = with_state(page, |s| (s.frames, s.stamp, s.nodes));
    if !tracking(page, frames, nodes) {
        with_state(page, |s| {
            s.prev = FxHashMap::default();
            s.stamp = None;
        });
        return;
    }
    let now_stamp = match (page.layout.try_borrow(), page.dom.try_borrow()) {
        (Ok(layout), Ok(dom)) => layout.observation_stamp(&dom),
        _ => return,
    };
    if stamp == Some(now_stamp) {
        return;
    }
    let (items, window, viewport, reads, seen) = collect(page);
    let (previous, old_window) = with_state(page, |s| {
        s.walks += 1;
        s.style_reads += reads;
        s.nodes = seen;
        s.stamp = Some(now_stamp);
        s.frames = s.frames.saturating_add(1);
        let old = s.viewport;
        s.viewport = window;
        (std::mem::take(&mut s.prev), old)
    });
    // The first tracked frame and one after a resize only set the baseline.
    let entry = if previous.is_empty() || old_window != window { None } else { diff(page, frame, &previous, &items, viewport) };
    with_state(page, |s| s.prev = items);
    if let Some(entry) = entry {
        queue_entry(page, Rc::new(ShiftTimingEntry(Rc::new(entry))));
    }
}

/// Whether `before` (where the old box is now) or `current` lies entirely outside the viewport
/// on the horizontal axis (`horizontal`) or the vertical one.
fn outside_on_axis(before: Rect, current: Rect, viewport: (f64, f64), horizontal: bool) -> bool {
    let extent = if horizontal { viewport.0 } else { viewport.1 };
    [before, current].iter().any(|r| {
        let (low, high) = if horizontal { (r.left(), r.right()) } else { (r.top(), r.bottom()) };
        high <= 0.0 || low >= extent
    })
}

/// Whether `outer` holds `inner` (layout rounding aside).
fn encloses(outer: Rect, inner: Rect) -> bool {
    const SLACK: f64 = 0.01;
    outer.left() <= inner.left() + SLACK
        && outer.top() <= inner.top() + SLACK
        && outer.right() + SLACK >= inner.right()
        && outer.bottom() + SLACK >= inner.bottom()
}

/// Whether `owner`'s writing mode runs its lines vertically (its inline axis is the vertical one).
fn vertical_inline_axis(page: &Rc<PageDom>, owner: NodeId) -> bool {
    let layout = page.layout();
    let Ok(dom) = page.dom.try_borrow() else { return false };
    let mode = layout.computed_style_value(&dom, owner, "writing-mode");
    mode.starts_with("vertical") || mode.starts_with("sideways")
}

/// The shift between two tracked frames, if any (see the module docs). `viewport` is the size the
/// score is measured against.
fn diff(page: &Rc<PageDom>, frame: &FrameInfo, previous: &FxHashMap<ItemKey, Item>, items: &FxHashMap<ItemKey, Item>, viewport: (f64, f64)) -> Option<ShiftEntry> {
    let mut moved: Vec<Moved> = Vec::new();
    for (id, new) in items {
        let Some(old) = previous.get(id) else { continue };
        // A box that became or stopped being fixed or sticky has no old place to compare with, and a
        // sticky box (or what it holds) moves with the scroll offsets without any layout change.
        if old.fixed != new.fixed || old.sticky != new.sticky || (new.sticky && old.adjust != new.adjust) {
            continue;
        }
        // Where the old box is in the viewport now: its old layout place seen through the scroll
        // offsets and translations in effect now.
        let before = Rect { x: old.pos.x + new.client.x - new.pos.x, y: old.pos.y + new.client.y - new.pos.y, ..old.pos };
        let start = |r: &Rect| if new.rtl { r.right() } else { r.left() };
        // How far the start edges moved in layout space ...
        let (dx, dy) = (start(&new.client) - start(&before), new.client.top() - before.top());
        // ... and where the viewport shows them: a box that layout moved while scrolling carried it
        // back to where it was (counter-scroll) did not shift.
        let (vx, vy) = (start(&new.client) - start(&old.client), new.client.top() - old.client.top());
        let moved_by = |x: f64, y: f64| x.abs() >= MOVEMENT_THRESHOLD || y.abs() >= MOVEMENT_THRESHOLD;
        if !moved_by(dx, dy) || !moved_by(vx, vy) {
            continue;
        }
        // A move along the inline axis only, from or to a place outside the viewport, is not seen
        // (Chrome ignores it: nothing visible shifted).
        let vertical = || vertical_inline_axis(page, new.owner);
        if (dy.abs() < MOVEMENT_THRESHOLD && outside_on_axis(before, new.client, viewport, true) && !vertical())
            || (dx.abs() < MOVEMENT_THRESHOLD && outside_on_axis(before, new.client, viewport, false) && vertical())
        {
            continue;
        }
        // (The old rect is seen through the new clip: a parent and its child clipped by it moved
        // together, and the parent's own region holds what the old clip would have cut.)
        let old_paint = Rect { x: before.x + (old.paint.x - old.client.x), y: before.y + (old.paint.y - old.client.y), ..old.paint };
        let (old_visible, new_visible) = (visible(old_paint, new.clip), visible(new.paint, new.clip));
        if old_visible.is_none() && new_visible.is_none() {
            continue;
        }
        moved.push(Moved { node: new.node, pseudo: new.pseudo, previous: before, current: new.client, old_visible, new_visible, distance: dx.abs().max(dy.abs()) });
    }
    let view_area = viewport.0 * viewport.1;
    if moved.is_empty() || view_area <= 0.0 {
        return None;
    }
    let mut region: Vec<Rect> = Vec::new();
    for m in &moved {
        region.extend(m.old_visible);
        region.extend(m.new_visible);
    }
    let impact = union_area(&region) / view_area;
    let distance = moved.iter().map(|m| m.distance).fold(0.0, f64::max);
    let value = impact * (distance / viewport.0.max(viewport.1)).min(1.0);
    if value.is_nan() || value <= 0.0 {
        return None;
    }
    // Sources: the nodes of largest impact, less those a larger mover holds (its old rect holds the
    // old rect and its new rect the new one): the larger one says it all.
    let mut ranked: Vec<(f64, &Moved)> =
        moved.iter().map(|m| (union_area(&[m.old_visible, m.new_visible].into_iter().flatten().collect::<Vec<_>>()), m)).collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    // (Each candidate is compared with the sources already kept, at most MAX_SOURCES: not with every mover.)
    let mut kept: Vec<&Moved> = Vec::new();
    let mut sources: Vec<Rc<Source>> = Vec::new();
    for (area, m) in ranked {
        if sources.len() >= MAX_SOURCES {
            break;
        }
        if area <= 0.0 || kept.iter().any(|k| encloses(k.previous, m.previous) && encloses(k.current, m.current)) {
            continue;
        }
        let node = if m.pseudo == 0 {
            let Some(n) = NodeRef::new(page, m.node) else { continue };
            Some(n)
        } else {
            None
        };
        kept.push(m);
        sources.push(Rc::new(Source { page: Rc::downgrade(page), node, previous: m.previous, current: m.current }));
    }
    let timeline = page.timeline();
    Some(ShiftEntry {
        value,
        had_recent_input: timeline.recent_input(frame.start, 500.0),
        last_input_time: timeline.last_input_time().unwrap_or(0.0),
        // The shift is seen when layout is final, after the frame's animation callbacks ran: a page
        // that reads `performance.now()` in a callback and then moves something (`buffered-flag`,
        // `buffer-layout-shift`) must find the entry no earlier than that reading, which the
        // rAF timestamp `frame.start` precedes.
        start: frame.paint_time,
        sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn a_source_a_larger_one_holds_in_both_rects_is_redundant() {
        assert!(encloses(rect(0.0, 0.0, 300.0, 200.0), rect(100.0, 0.0, 100.0, 100.0)));
        assert!(!encloses(rect(0.0, 0.0, 100.0, 100.0), rect(0.0, 0.0, 300.0, 200.0)));
        assert!(encloses(rect(0.0, 0.0, 100.0, 100.0), rect(0.0, 0.0, 100.0, 100.0)));
    }

    #[test]
    fn a_horizontal_move_from_or_to_outside_the_viewport_is_told_by_the_axis() {
        let viewport = (800.0, 600.0);
        // From left of the viewport into it, and out of it to the left.
        assert!(outside_on_axis(rect(-200.0, 0.0, 200.0, 50.0), rect(100.0, 0.0, 200.0, 50.0), viewport, true));
        assert!(outside_on_axis(rect(100.0, 0.0, 200.0, 50.0), rect(-300.0, 0.0, 200.0, 50.0), viewport, true));
        // Partly outside before and after: seen.
        assert!(!outside_on_axis(rect(-100.0, 0.0, 200.0, 50.0), rect(50.0, 0.0, 200.0, 50.0), viewport, true));
        // The vertical axis of a horizontal move is inside.
        assert!(!outside_on_axis(rect(-200.0, 0.0, 200.0, 50.0), rect(100.0, 0.0, 200.0, 50.0), viewport, false));
    }
}
