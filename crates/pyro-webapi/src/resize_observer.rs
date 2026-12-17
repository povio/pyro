//! ResizeObserver over the faux layout, porting upstream semantics
//! (lightpanda-io/browser @ 2ad38773, src/browser/webapi/ResizeObserver.zig):
//! an observation's size is the element's faux-layout axis (`getElementAxis`)
//! while connected and rendered, else 0x0; an entry is delivered when the
//! size differs from the last reported one (none at first, so observing any
//! target delivers an initial entry, 0x0 for one without a box). Under the
//! flow layout the entry has Chromium's boxes (content, border and
//! device-pixel content box, `contentRect` at the padding offset) in the
//! target's own `zoom` and writing mode, and the observed `box` decides what
//! counts as a resize; a disconnected target is 0x0, as in Chromium.
//!
//! Scheduling mirrors IntersectionObserver: `PageDom.after_task` re-measures
//! only when the DOM/style/viewport/scroll stamp changed or a target was
//! (un)observed, and queues callbacks as a separate `PageHooks.post_task`
//! (no polling, no inline fallback). An animation frame runs the same steps at
//! its "update the rendering" point (`rendering_step`). Delivery follows RO
//! § 3.4: a round of callbacks is followed by a gather at depths below the
//! shallowest target it delivered, until none is left; observations of shallower
//! targets that stay active report the loop `error` event and wait for the next
//! frame. Active observers pin their wrapper until targets and pending records
//! drain; realm/page disposal releases them.
//! Gaps: device pixels are the content box scaled and rounded (not snapped to
//! the pixel grid), cross-PageDom targets are NotSupported, SVG sizes ignore
//! the `transform` of the target (`getBBox()` is in its own user space).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use pyro_dom::layout::Rect;
use pyro_dom::NodeId;
use pyro_js::{
    ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Persistent, RealmId, Scope, Value, WeakRealm,
};
use std::hash::{Hash, Hasher};
use rustc_hash::{FxHashMap, FxHasher};

use crate::collections::NodeHold;
use crate::target::page_of;
use crate::util::DomResultExt;
use crate::PageDom;

const CALLBACK: &str = "__lpResizeCallback";
type Stamp = (NodeId, ((u64, u64, u32, u32), u64), Option<u64>);

/// What the observed sizes depend on: the document, its DOM, styles and scroll positions, and
/// the animated values that can change a box's size (not those only painted: a toast's progress
/// bar scaling for seconds changes no size, and gathering on each of its frames kept every
/// settle waiting for it).
fn observation_stamp_with(page: &PageDom, dom: &pyro_dom::Dom) -> Stamp {
    let layout = page.layout().observation_stamp(dom);
    (page.document(), layout, page.resize_animation_stamp())
}

fn observation_stamp(page: &PageDom) -> Stamp {
    observation_stamp_with(page, &page.dom.borrow())
}

fn combined_stamp(page: &PageDom, own_dom: Option<&pyro_dom::Dom>) -> Option<u64> {
    let mut h = FxHasher::default();
    let own = match own_dom {
        Some(dom) => observation_stamp_with(page, dom),
        None => observation_stamp(page),
    };
    own.hash(&mut h);
    let observers: Vec<_> = page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).collect();
    let mut seen_pages = Vec::new();
    for obs in observers {
        for t in obs.targets.borrow().iter().flatten() {
            let Some(tp) = t.node.page.upgrade() else { continue };
            let tid = tp.id();
            if tid == page.id() || seen_pages.contains(&tid) {
                continue;
            }
            seen_pages.push(tid);
            tid.hash(&mut h);
            if let Ok(dom) = tp.dom.try_borrow() {
                observation_stamp_with(&tp, &dom).hash(&mut h);
            } else {
                return None;
            };
        }
    }
    Some(h.finish())
}

/// Why a gather wake is queued.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wake {
    /// A gather is owed to a layout that changed.
    Owed,
    /// Nothing is owed: the wake samples a page whose animations of values
    /// that can change a box's size keep moving (painted-only motion, a fade
    /// or a transform, changes no observed size and is not sampled).
    /// `ending`: one of them ends within the settle limit (a panel growing
    /// open), not only ones that repeat forever or run longer.
    Pacing { ending: bool },
}

impl Default for Wake {
    /// A wake of unknown cause is work.
    fn default() -> Self {
        Wake::Owed
    }
}

/// Queues the delayed wake that runs the next gather. A wake already queued
/// takes on what the later one adds: an owed gather rides on a pacing wake
/// (then owed), as does an ending animation on a pacing one.
fn schedule_gather(owner: &Rc<PageDom>, delay: Duration, wake: Wake) {
    if owner.resizes.wake_queued.borrow().is_some() {
        let merged = match (owner.resizes.wake_kind.get(), wake) {
            (Wake::Owed, _) | (_, Wake::Owed) => Wake::Owed,
            (Wake::Pacing { ending: a }, Wake::Pacing { ending: b }) => Wake::Pacing { ending: a || b },
        };
        owner.resizes.wake_kind.set(merged);
        return;
    }
    if let Some(hooks) = owner.hooks() {
        let token = Rc::new(());
        *owner.resizes.wake_queued.borrow_mut() = Some(token.clone());
        owner.resizes.wake_kind.set(wake);
        let weak = Rc::downgrade(owner);
        hooks.post_delayed_task(delay, Box::new(move || {
            if let Some(page) = weak.upgrade() {
                if page.resizes.take_wake(&token) { after_task(&page); }
            }
        }));
    }
}

#[derive(Default)]
pub(crate) struct BindingState {
    owner: RefCell<Weak<PageDom>>,
    observers: RefCell<Vec<Weak<Observer>>>,
    /// Owner pages that have a `ResizeObserver` observing targets inside this document.
    linked_owners: RefCell<Vec<Weak<PageDom>>>,
    visiting: Cell<bool>,
    pub(crate) pins: RefCell<FxHashMap<u64, Persistent>>,
    stamp: Cell<Option<u64>>,
    queued: Cell<bool>,
    /// An immediate `post_task` has already been queued to deliver `queued`
    /// ResizeObserver notifications (avoids duplicate tasks if
    /// `request_update` is called repeatedly before the task runs).
    immediate_delivery_queued: Cell<bool>,
    /// Flow layout pacing: when the next gather may run, and the identity
    /// of the delayed wake that may perform it.
    next_gather: Cell<Option<Instant>>,
    wake_queued: RefCell<Option<Rc<()>>>,
    /// Why the queued wake is queued (meaningless without one).
    wake_kind: Cell<Wake>,
    /// Rounds of callbacks delivered so far (input readiness waits for one
    /// round, not for observers that resize again in every round).
    deliveries: Cell<u64>,
    /// A delivery loop ended with active observations of targets too shallow
    /// to deliver (the `error` event reported it): the next rendering update
    /// gathers them, whatever changed since.
    deferred: Cell<bool>,
    /// Loops in a row that ended so: a page whose callbacks never settle stops asking for frames
    /// (its observations go on at the checkpoints' pacing).
    deferred_streak: Cell<u32>,
    /// When a rendering update may gather again: twice the last gather's cost on, so a frame does
    /// not lay a heavy document out again and again (a task's checkpoint keeps its 16 ms floor).
    frame_gather_after: Cell<Option<Instant>>,
    /// DOM/focus/hover/scroll/animation-generation signature at the last `after_task`
    /// so non-animation changes reset `unchanged_pacing_samples`, while animation
    /// restyle ticks do not.
    pacing_baseline: Cell<Option<((u64, u32, u32), u64, u64)>>,
    /// Consecutive animation-tick `gather` samples that observed zero size
    /// changes across all targets.
    unchanged_pacing_samples: Cell<u8>,
}
impl BindingState {
    pub(crate) fn deliveries(&self) -> u64 {
        self.deliveries.get()
    }
    pub(crate) fn has_observers(&self) -> bool {
        !self.observers.borrow().is_empty()
    }
    /// Whether `after_task` would do nothing for this document right now:
    /// either no observers exist, or their observation stamp is current and
    /// no records or resizing-animation pacing wakes are pending.
    pub(crate) fn is_quiet(&self, page: &PageDom, dom: &pyro_dom::Dom) -> bool {
        if !self.has_observers() {
            return true;
        }
        let Some(seen) = self.stamp.get() else { return false };
        let Some(now_stamp) = combined_stamp(page, Some(dom)) else { return false };
        if seen != now_stamp {
            return false;
        }
        let has_anim_source = page.try_layout().is_some_and(|l| l.style().animation_stamp().is_some());
        if !self.queued.get()
            && self.observers.borrow().iter().filter_map(Weak::upgrade).any(|o| !o.records.borrow().is_empty())
        {
            return false;
        }
        if has_anim_source
            && !self.pins.borrow().is_empty()
            && self.wake_queued.borrow().is_none()
            && page.resizing_animation_pacing().is_some()
        {
            return false;
        }
        true
    }
    /// Work a page settling waits for: callbacks queued, a gather owed, or
    /// the sampling of an animation that can resize a box and ends within the
    /// settle limit (its last sizes are still to be delivered). Not one that
    /// repeats forever or runs longer, nor one that is only painted (a
    /// spinner, a toast's progress bar, even in its last second): each action
    /// would wait it out for nothing.
    pub(crate) fn pending_work(&self) -> bool {
        self.has_observers()
            && (self.queued.get()
                || (self.wake_queued.borrow().is_some() && self.wake_kind.get() != Wake::Pacing { ending: false }))
    }
    /// Callbacks queued, or a gather owed to a changed layout: what input
    /// waits for and a settle brings forward. A pacing wake is not: it is
    /// queued again after every sample for as long as an animation moves (an
    /// infinite spinner: always), and with no size changing no round is ever
    /// delivered, so a press would wait until its deadline.
    pub(crate) fn owed_work(&self) -> bool {
        self.has_observers() && (self.queued.get() || self.owed_wake())
    }
    fn owed_wake(&self) -> bool {
        self.wake_queued.borrow().is_some() && self.wake_kind.get() == Wake::Owed
    }
    pub(crate) fn pending_work_state(&self) -> (bool, bool, bool, Option<Duration>) {
        (
            self.has_observers(),
            self.queued.get(),
            self.owed_wake(),
            self.next_gather.get().map(|next| next.saturating_duration_since(Instant::now())),
        )
    }

    fn take_wake(&self, token: &Rc<()>) -> bool {
        let mut pending = self.wake_queued.borrow_mut();
        if pending.as_ref().is_some_and(|current| Rc::ptr_eq(current, token)) {
            pending.take();
            true
        } else {
            false
        }
    }
}

/// Native node reference that does not keep the PageDom alive.
struct NodeLease {
    page: Weak<PageDom>,
    id: NodeId,
}
impl NodeLease {
    fn new(page: &Rc<PageDom>, id: NodeId) -> JsResult<Self> {
        page.dom.borrow_mut().add_ref(id).js()?;
        Ok(Self { page: Rc::downgrade(page), id })
    }
}
impl Drop for NodeLease {
    fn drop(&mut self) {
        if let Some(page) = self.page.upgrade() {
            page.release_node(self.id);
        }
    }
}

/// The `ResizeObserverBoxOptions` an observation watches.
#[derive(Copy, Clone, PartialEq, Eq)]
enum ObservedBox {
    Content,
    Border,
    DevicePixelContent,
}

struct Observation {
    node: NodeLease,
    observed: ObservedBox,
    /// The size last reported (logical, inline then block); none before the
    /// first report, so a target is reported once even at 0x0 (a `display:
    /// `None` before the first report, or when skipped (`display: none` or inline one: WPT `notify` test11, `observe-017`).
    last: Option<(f64, f64)>,
    last_fragments: Vec<(f64, f64)>,
}

/// A target's boxes as an entry reports them: width and height as laid out
/// (in CSS px of the target's own `zoom`, but for the device pixel box).
#[derive(Clone, Default, PartialEq)]
struct Sizes {
    /// `contentRect`'s origin: the padding's left and top.
    origin: (f64, f64),
    content: (f64, f64),
    border: (f64, f64),
    device_pixel_content: (f64, f64),
    /// Per-fragment `(content, border, device_pixel_content)` when the box is fragmented.
    fragments: Vec<((f64, f64), (f64, f64), (f64, f64))>,
    /// The target's `writing-mode` is vertical: its inline size is its height.
    vertical: bool,
}

impl Sizes {
    /// A box's `ResizeObserverSize`: inline then block size (CSS Writing Modes:
    /// the physical width and height swapped in a vertical writing mode).
    fn logical(&self, (width, height): (f64, f64)) -> (f64, f64) {
        if self.vertical { (height, width) } else { (width, height) }
    }
    /// What an observation of `observed` compares: a writing mode change that
    /// keeps the logical size reports nothing (WPT `observe-013`).
    fn of(&self, observed: ObservedBox) -> (f64, f64) {
        self.logical(match observed {
            ObservedBox::Content => self.content,
            ObservedBox::Border => self.border,
            ObservedBox::DevicePixelContent => self.device_pixel_content,
        })
    }
    fn fragments_of(&self, observed: ObservedBox) -> Vec<(f64, f64)> {
        self.fragments
            .iter()
            .map(|&(c, b, d)| {
                self.logical(match observed {
                    ObservedBox::Content => c,
                    ObservedBox::Border => b,
                    ObservedBox::DevicePixelContent => d,
                })
            })
            .collect()
    }
}

struct Pending {
    target: NodeLease,
    sizes: Sizes,
}

pub struct Observer {
    page: Weak<PageDom>,
    realm: WeakRealm,
    realm_id: RealmId,
    identity: IdentityKey,
    id: u64,
    live: Cell<bool>,
    targets: RefCell<Vec<Option<Observation>>>,
    target_index: RefCell<FxHashMap<(u64, NodeId), usize>>,
    records: RefCell<Vec<Pending>>,
}

impl Observer {
    fn page(&self) -> JsResult<Rc<PageDom>> {
        self.page.upgrade().filter(|p| !p.is_disposed() && self.live.get()).ok_or(JsError::ContextDestroyed)
    }
    fn reconcile(&self, page: &PageDom) -> JsResult<()> {
        if self.target_index.borrow().is_empty() && self.records.borrow().is_empty() {
            let old = page.resizes.pins.borrow_mut().remove(&self.id);
            drop(old);
        } else if !page.resizes.pins.borrow().contains_key(&self.id) {
            let realm = self.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
            let s = realm.scope()?;
            let wrapper = s.lookup_identity(self.identity).ok_or(JsError::ContextDestroyed)?;
            page.resizes.pins.borrow_mut().insert(self.id, Persistent::new(&s, wrapper.value()));
        }
        Ok(())
    }
    fn element(&self, s: &Scope<'_>, value: Value<'_>) -> JsResult<(Rc<PageDom>, NodeId)> {
        let _ = self.page()?;
        let node = s
            .unwrap::<crate::node::Element>(value)
            .ok_or_else(|| JsError::Type("ResizeObserver target must be an Element".into()))?;
        Ok((node.page().clone(), node.id))
    }
}

/// Upstream `deliverEntries` size: faux axis when connected and visible.
/// Under the flow layout, Chromium's boxes: the content box (the padding box,
/// clientWidth/Height, less padding), the border box and the content box in
/// device pixels. @povio/ui sizes its select popovers from contentRect, so the
/// faux axis (5 px) clipped every option.
/// A target that is not connected, not rendered or has no box (a non-replaced
/// inline element) is 0x0 (RO § 2.1 "calculate box size"): a removed target is
/// reported once as 0x0 and again when it is back (WPT `notify` test2; Chrome
/// does so, which retires Gap 47's "no entry for a removed target").
fn measure(page: &PageDom, id: NodeId) -> Sizes {
    if is_svg_without_css_box(&page.dom.borrow(), id) {
        return measure_svg(page, id);
    }
    let dom = page.dom.borrow();
    let layout = page.layout();
    if !dom.is_connected(id).unwrap_or(false) || !layout.is_visible(&dom, id) || is_inline_without_box(&layout, &dom, id) {
        return Sizes::default();
    }
    // Layout px carry the target's `zoom`; the sizes script reads do not (CSSOM View: "remove the
    // zoom"), but the device pixel box is the real one (WPT `zoom`, `observe-020`).
    let zoom = layout.effective_zoom(&dom, id);
    // Padding as laid out (a percentage resolved against the containing block, WPT `observe-018`).
    let [top, right, bottom, left] = layout.padding_widths(&dom, id);
    let width = (layout.client_width(&dom, id) - left - right).max(0.0);
    let height = (layout.client_height(&dom, id) - top - bottom).max(0.0);
    let dpr = layout.device_pixel_ratio();
    let (ox, oy) = layout.content_box_origin(&dom, id);
    let snap = |start: f64, len: f64| (((start + len) * dpr).round() - (start * dpr).round()).max(0.0);
    let rects = layout.client_rects(&dom, id);
    let fragments = if rects.len() > 1 {
        let [b_top, b_right, b_bottom, b_left] = layout.border_widths(&dom, id);
        let top_bp = (b_top + top) / zoom;
        let bot_bp = (b_bottom + bottom) / zoom;
        let horiz_bp = (b_left + left + b_right + right) / zoom;
        let n = rects.len();
        rects
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let bw = r.width;
                let bh = r.height;
                let cw = (bw - horiz_bp).max(0.0);
                let ch = (bh - if i == 0 { top_bp } else { 0.0 } - if i + 1 == n { bot_bp } else { 0.0 }).max(0.0);
                let dpc = (snap(ox, cw * zoom), snap(oy, ch * zoom));
                ((cw, ch), (bw, bh), dpc)
            })
            .collect()
    } else {
        Vec::new()
    };
    let sizes = Sizes {
        origin: (left / zoom, top / zoom),
        content: (width / zoom, height / zoom),
        border: (layout.offset_width(&dom, id) / zoom, layout.offset_height(&dom, id) / zoom),
        device_pixel_content: (snap(ox, width), snap(oy, height)),
        fragments,
        vertical: false,
    };
    Sizes { vertical: has_vertical_writing_mode(&layout, &dom, id), ..sizes }
}

/// CSS Writing Modes: the block axis is horizontal.
fn has_vertical_writing_mode(layout: &pyro_dom::layout::Layout, dom: &pyro_dom::Dom, id: NodeId) -> bool {
    layout
        .style()
        .computed_value(dom, id, "writing-mode")
        .is_some_and(|mode| mode.starts_with("vertical") || mode.starts_with("sideways"))
}

/// A non-replaced `display: inline` element has no CSS box: 0x0 whatever its text measures
/// (RO § 1 intro, WPT `observe-017`; Chromium's `LayoutInline` is not a `LayoutBox`).
fn is_inline_without_box(layout: &pyro_dom::layout::Layout, dom: &pyro_dom::Dom, id: NodeId) -> bool {
    if layout.style().computed_value(dom, id, "display").as_deref() != Some("inline") {
        return false;
    }
    let replaced = dom.element(id).is_ok_and(|e| {
        matches!(
            &*e.name.local,
            "img" | "video" | "canvas" | "iframe" | "embed" | "object" | "audio" | "input" | "textarea" | "select" | "svg" | "math"
        )
    });
    !replaced
}

/// An SVG element other than the outermost `svg`: it has no CSS layout box, its size is its
/// bounding box (RO § 2.1: an `SVGGraphicsElement` without a CSS layout box).
fn is_svg_without_css_box(dom: &pyro_dom::Dom, id: NodeId) -> bool {
    let svg = markup5ever::ns!(svg);
    let Ok(element) = dom.element(id) else { return false };
    if element.name.ns != svg {
        return false;
    }
    // (An `svg` in a `foreignObject` starts a CSS box of its own again.)
    let outermost = &*element.name.local == "svg"
        && dom
            .parent_element(id)
            .ok()
            .flatten()
            .and_then(|p| dom.element(p).ok())
            .is_none_or(|p| p.name.ns != svg || &*p.name.local == "foreignObject");
    !outermost
}

/// An SVG element's boxes: its `getBBox()` size for all three, `contentRect` at the origin
/// (a text element's from its glyph cells, as `getBBox()` reads them).
fn measure_svg(page: &PageDom, id: NodeId) -> Sizes {
    // (What SMIL animation changes, sampled before the layout is borrowed.)
    let animated = crate::collections::SmilGeometry::new(page);
    let dom = page.dom.borrow();
    let layout = page.layout();
    if !dom.is_connected(id).unwrap_or(false) || !layout.is_visible(&dom, id) {
        return Sizes::default();
    }
    let is_text = dom.element(id).is_ok_and(|e| matches!(&*e.name.local, "text" | "tspan"));
    let text = is_text
        .then(|| {
            let text = crate::svg_text::layout_of(page, &dom, &layout, id);
            let (from, to) = text.range(id);
            text.bbox(from, to)
        })
        .flatten();
    let bbox = text.unwrap_or_else(|| pyro_dom::svg_geometry::bbox_animated(&dom, layout.style(), id, &animated));
    let size = (bbox.width.max(0.0), bbox.height.max(0.0));
    let zoom = layout.effective_zoom(&dom, id);
    let dpr = layout.device_pixel_ratio();
    Sizes {
        origin: (0.0, 0.0),
        content: size,
        border: size,
        device_pixel_content: ((size.0 * zoom * dpr).round(), (size.1 * zoom * dpr).round()),
        vertical: false,
        fragments: Vec::new(),
    }
}

/// The number of nodes above `id` in the shadow-including tree (RO § 3.4 "calculate depth").
fn depth_of(dom: &pyro_dom::Dom, id: NodeId) -> usize {
    let mut depth = 0;
    let mut node = id;
    while let Some(up) = dom.parent(node).ok().flatten().or_else(|| dom.fragment_host(node).ok().flatten()) {
        depth += 1;
        node = up;
    }
    depth
}

pub struct ResizeObserver;
impl JsClass for ResizeObserver {
    const NAME: &'static str = "ResizeObserver";
    type Data = Rc<Observer>;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, args| {
            args.require(1, "ResizeObserver")?;
            let callback = args
                .get(0)
                .as_object()
                .filter(|o| o.is_function())
                .ok_or_else(|| JsError::Type("ResizeObserver callback must be a function".into()))?;
            let page = page_of(s)?;
            if page.is_disposed() {
                return Err(JsError::ContextDestroyed);
            }
            *page.resizes.owner.borrow_mut() = Rc::downgrade(&page);
            let id = page.next_event_id();
            let identity = page.event_identity(id);
            let observer = Rc::new(Observer {
                page: Rc::downgrade(&page),
                realm: s.realm().downgrade(),
                realm_id: s.realm_id(),
                identity,
                id,
                live: Cell::new(true),
                targets: RefCell::new(Vec::new()),
                target_index: RefCell::new(FxHashMap::default()),
                records: RefCell::new(Vec::new()),
            });
            let wrapper = s.wrap_new::<Self>(observer.clone(), nt, Some(identity))?;
            s.set_hidden(wrapper, CALLBACK, callback.value())?;
            page.resizes.observers.borrow_mut().push(Rc::downgrade(&observer));
            Ok(wrapper)
        });
        def.method("observe", 1, |s, o, args| {
            args.require(1, "ResizeObserver.observe")?;
            let (target_page, id) = o.element(s, args.get(0))?;
            let mut observed = ObservedBox::Content;
            if let Some(opts) = args.get(1).as_object() {
                let b = opts.get_atom("box")?;
                if !b.is_undefined() {
                    let b = crate::util::dom_string(b)?;
                    observed = match b.as_str() {
                        "content-box" => ObservedBox::Content,
                        "border-box" => ObservedBox::Border,
                        "device-pixel-content-box" => ObservedBox::DevicePixelContent,
                        _ => {
                            return Err(JsError::Type(format!(
                                "The provided value '{b}' is not a valid ResizeObserverBoxOptions"
                            ).into()))
                        }
                    };
                }
            }
            let page = o.page()?;
            let key = (target_page.id(), id);
            let existing = o.target_index.borrow().get(&key).copied();
            // Observing again with another box starts a new observation.
            let changed = match existing {
                Some(slot) => {
                    let mut targets = o.targets.borrow_mut();
                    let matches_box = targets[slot].as_ref().is_some_and(|t| t.observed == observed);
                    if matches_box {
                        false
                    } else {
                        let node = NodeLease::new(&target_page, id)?;
                        targets[slot] = Some(Observation { node, observed, last: None, last_fragments: Vec::new() });
                        true
                    }
                }
                None => {
                    let node = NodeLease::new(&target_page, id)?;
                    let mut targets = o.targets.borrow_mut();
                    let slot = targets.len();
                    targets.push(Some(Observation { node, observed, last: None, last_fragments: Vec::new() }));
                    drop(targets);
                    o.target_index.borrow_mut().insert(key, slot);
                    true
                }
            };
            if changed {
                if target_page.id() != page.id() {
                    let mut linked = target_page.resizes.linked_owners.borrow_mut();
                    linked.retain(|w| w.strong_count() > 0);
                    if !linked.iter().any(|w| w.upgrade().is_some_and(|p| p.id() == page.id())) {
                        linked.push(Rc::downgrade(&page));
                    }
                }
                page.resizes.stamp.set(None);
                page.resizes.unchanged_pacing_samples.set(0);
                o.reconcile(&page)?;
            }
            Ok(s.undefined())
        });
        def.method("unobserve", 1, |s, o, args| {
            args.require(1, "ResizeObserver.unobserve")?;
            let (target_page, id) = o.element(s, args.get(0))?;
            let page = o.page()?;
            let key = (target_page.id(), id);
            let removed = o.target_index.borrow_mut().remove(&key);
            if let Some(slot) = removed {
                let mut targets = o.targets.borrow_mut();
                targets[slot] = None;
                let live_len = o.target_index.borrow().len();
                if targets.len() > 64 && live_len.saturating_mul(2) <= targets.len() {
                    let mut compacted = Vec::with_capacity(live_len);
                    let mut index = o.target_index.borrow_mut();
                    index.clear();
                    for obs in targets.drain(..).flatten() {
                        if let Some(tp) = obs.node.page.upgrade() {
                            index.insert((tp.id(), obs.node.id), compacted.len());
                        }
                        compacted.push(Some(obs));
                    }
                    *targets = compacted;
                }
                page.resizes.unchanged_pacing_samples.set(0);
            }
            o.reconcile(&page)?;
            Ok(s.undefined())
        });
        def.method("disconnect", 0, |s, o, _| {
            let page = o.page()?;
            o.targets.borrow_mut().clear();
            o.target_index.borrow_mut().clear();
            o.records.borrow_mut().clear();
            page.resizes.unchanged_pacing_samples.set(0);
            o.reconcile(&page)?;
            Ok(s.undefined())
        });
    }
}

pub struct EntryData {
    target: NodeHold,
    sizes: Sizes,
}

pub struct ResizeObserverEntry;
impl JsClass for ResizeObserverEntry {
    const NAME: &'static str = "ResizeObserverEntry";
    type Data = EntryData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("target", |s, d| Ok(crate::node::wrap_node(s, &d.target.page, d.target.id)?.value()));
        def.getter("contentRect", |s, d| {
            // The rect is physical, as the sizes are logical (inline, block) below.
            let (x, y) = d.sizes.origin;
            let (width, height) = d.sizes.content;
            crate::canvas::rect_value(s, &d.target.page, true, Rect { x, y, width, height })
        });
        def.getter("borderBoxSize", |s, d| sizes_list(s, &d.sizes, ObservedBox::Border));
        def.getter("contentBoxSize", |s, d| sizes_list(s, &d.sizes, ObservedBox::Content));
        def.getter("devicePixelContentBoxSize", |s, d| sizes_list(s, &d.sizes, ObservedBox::DevicePixelContent));
    }
}

pub struct ResizeObserverSize;
impl JsClass for ResizeObserverSize {
    const NAME: &'static str = "ResizeObserverSize";
    type Data = (f64, f64);
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("inlineSize", |s, d| Ok(s.number(d.0)));
        def.getter("blockSize", |s, d| Ok(s.number(d.1)));
    }
}

fn sizes_list<'s>(s: &Scope<'s>, sz: &Sizes, observed: ObservedBox) -> JsResult<Value<'s>> {
    let list = if sz.fragments.is_empty() {
        let item = s.wrap::<ResizeObserverSize>(sz.of(observed), None)?;
        s.array(&[item.value()])?
    } else {
        let mut items = Vec::with_capacity(sz.fragments.len());
        for frag in sz.fragments_of(observed) {
            items.push(s.wrap::<ResizeObserverSize>(frag, None)?.value());
        }
        s.array(&items)?
    };
    let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
    freeze.as_object().expect("Object.freeze").call(None, &[list.value()])
}

fn entries<'s>(s: &Scope<'s>, _page: &Rc<PageDom>, records: Vec<Pending>) -> JsResult<Value<'s>> {
    let mut values = pyro_js::RootedVec::new();
    for record in records {
        let Some(target_page) = record.target.page.upgrade() else { continue };
        let target = NodeHold::new(&target_page, record.target.id)?;
        let entry = s.wrap::<ResizeObserverEntry>(EntryData { target, sizes: record.sizes }, None)?;
        values.push(s, entry.value());
    }
    Ok(s.array(&values.iter(s).collect::<Vec<_>>())?.value())
}

/// Input needs the current rendering update before pressing, and a page
/// that is otherwise quiet has no reason to wait out the pacing interval.
/// Expedite a dirty gather, and schedule any queued callback delivery as an
/// immediate browser task rather than waiting for the 5ms/50ms fallback timer.
pub(crate) fn request_update(page: &PageDom) {
    if page.resizes.visiting.replace(true) {
        return;
    }
    request_update_inner(page, false);
    schedule_immediate_delivery(page);
    page.resizes.visiting.set(false);
}

fn schedule_immediate_delivery(page: &PageDom) {
    if !page.resizes.queued.get() || page.resizes.immediate_delivery_queued.get() {
        return;
    }
    let Some(owner) = page.resizes.owner.borrow().upgrade() else {
        return;
    };
    let Some(hooks) = owner.hooks().or_else(|| page.hooks()) else {
        return;
    };
    page.resizes.immediate_delivery_queued.set(true);
    let weak = Rc::downgrade(&owner);
    hooks.post_task(Box::new(move || {
        if let Some(page) = weak.upgrade() {
            page.resizes.immediate_delivery_queued.set(false);
            if page.resizes.queued.get() {
                notify(&page);
                crate::html_in_canvas::run_paint_step(&page);
            }
        }
    }));
}

fn request_update_inner(page: &PageDom, queue_delivery: bool) {
    if page.is_disposed() || !page.resizes.has_observers() {
        return;
    }
    let stamp = combined_stamp(page, None);
    if stamp.is_some() && page.resizes.stamp.get() == stamp && page.resizes.wake_queued.borrow().is_none() {
        return;
    }
    // A stale delayed closure still exists, but cannot consume a later wake.
    page.resizes.wake_queued.borrow_mut().take();
    page.resizes.next_gather.set(None);
    after_task_inner_with(page, queue_delivery);
}

/// pyro: the ResizeObserver step of a rendering update (an animation frame; HTML "update the
/// rendering": after the animation frame callbacks and the style update, before the
/// IntersectionObserver step and the HTML-in-Canvas `paint` events): what changed since the last
/// gather is gathered now, without the pacing a task checkpoint keeps, and delivered at once (the
/// callbacks run before the caller's next step) instead of from a task of its own. No work for a
/// document without observers, or whose layout did not change.
pub fn rendering_step(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    if page.resizes.visiting.replace(true) {
        return;
    }
    if page.resizes.has_observers() {
        // A loop that left shallow targets active owes them to this update, whatever else changed
        // (their observations differ from their last report: the stamp says nothing about them).
        let owed = page.resizes.deferred.replace(false);
        if owed {
            page.resizes.stamp.set(None);
        }
        // A heavy document is not laid out again by every frame: its checkpoint pacing gathers it.
        let too_soon = page.resizes.frame_gather_after.get().is_some_and(|after| after > Instant::now());
        if too_soon && !owed && !page.resizes.queued.get() {
            after_task_inner(page);
        } else {
            request_update_inner(page, false);
            if page.resizes.queued.get() {
                notify(page);
            }
        }
    }
    let linked: Vec<_> = page
        .resizes
        .linked_owners
        .borrow()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|p| !p.is_disposed() && p.id() != page.id())
        .collect();
    for owner in linked {
        rendering_step(&owner);
    }
    page.resizes.visiting.set(false);
}

/// Checkpoint from `PageDom::after_task`.
pub(crate) fn after_task(page: &PageDom) {
    if page.is_disposed() {
        return;
    }
    if page.resizes.visiting.replace(true) {
        return;
    }
    after_task_inner(page);
    page.resizes.visiting.set(false);
}

fn after_task_inner(page: &PageDom) {
    after_task_inner_with(page, true);
}

fn after_task_inner_with(page: &PageDom, queue_delivery: bool) {
    if page.is_disposed() {
        return;
    }
    let linked: Vec<_> = page
        .resizes
        .linked_owners
        .borrow()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|p| !p.is_disposed() && p.id() != page.id())
        .collect();
    for owner in linked {
        after_task(&owner);
    }
    let Some(owner) = page.resizes.owner.borrow().upgrade() else {
        return;
    };
    if !page.resizes.has_observers() {
        return;
    }
    let baseline = {
        let ((dom_ver, _, focused, hovered), scroll_gen) = page.layout().observation_stamp(&page.dom.borrow());
        ((dom_ver, focused, hovered), scroll_gen, page.animation_events.generation.get())
    };
    let same_baseline = page.resizes.pacing_baseline.replace(Some(baseline)) == Some(baseline);
    if !same_baseline {
        page.resizes.unchanged_pacing_samples.set(0);
    }
    let stamp = combined_stamp(page, None);
    if page.resizes.stamp.get() != stamp && !page.resizes.observers.borrow().is_empty() {
        // Each gather lays out the whole document under the flow layout.
        // Chromium gathers once per rendering update, not per task: gather
        // at most every max(16 ms, twice the last gather's cost), and wake
        // once more so the final size is still delivered.
        let now = Instant::now();
        if let Some(next) = page.resizes.next_gather.get().filter(|&n| n > now) {
            let owed_queued = page.resizes.wake_queued.borrow().is_some() && page.resizes.wake_kind.get() == Wake::Owed;
            let wake = if same_baseline && !owed_queued {
                match resizing_animation_pacing_scoped(page) {
                    Some((_, ending)) => Wake::Pacing {
                        ending: ending && page.resizes.unchanged_pacing_samples.get() < 2,
                    },
                    None => Wake::Owed,
                }
            } else {
                Wake::Owed
            };
            schedule_gather(&owner, next - now, wake);
            return;
        }
    }
    let started = Instant::now();
    if stamp.is_none() || page.resizes.stamp.replace(stamp) != stamp {
        page.resizes.deferred.set(false);
        let (_, changed) = gather_with_changes(page, &owner, None);
        if changed {
            page.resizes.unchanged_pacing_samples.set(0);
        } else if same_baseline {
            page.resizes
                .unchanged_pacing_samples
                .set(page.resizes.unchanged_pacing_samples.get().saturating_add(1));
        }
        let cost = started.elapsed();
        page.resizes.next_gather.set(Some(Instant::now() + (cost * 2).max(Duration::from_millis(16))));
        // (Only a heavy gather holds the frames' off: a light one is cheaper than the wait.)
        page.resizes.frame_gather_after.set((cost * 2 > Duration::from_millis(50)).then(|| Instant::now() + cost * 2));
    }
    let pending =
        page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).any(|o| !o.records.borrow().is_empty());
    if !page.resizes.pins.borrow().is_empty() && page.resizes.wake_queued.borrow().is_none() {
        if let Some((interval, ending)) = resizing_animation_pacing_scoped(page) {
            let ending = ending && page.resizes.unchanged_pacing_samples.get() < 2;
            let remaining = page.resizes.next_gather.get().map_or(Duration::ZERO, |next| next.saturating_duration_since(Instant::now()));
            schedule_gather(&owner, interval.max(remaining), Wake::Pacing { ending });
        }
    }
    if pending && !page.resizes.queued.get() {
        if let Some(hooks) = page.hooks() {
            page.resizes.queued.set(true);
            if queue_delivery {
                let weak = Rc::downgrade(&owner);
                let deliver: Box<dyn FnOnce()> = Box::new(move || {
                    // (A rendering update that delivered these records already ran `notify`: nothing is queued
                    // then, and a second round is not owed to this task.)
                    if let Some(page) = weak.upgrade().filter(|p| p.resizes.queued.get()) {
                        notify(&page);
                        crate::html_in_canvas::run_paint_step(&page);
                    }
                });
                // Animation frame callbacks run before the observers' step of the update (HTML "update
                // the rendering"): ask for a rendering update when none is waiting so ResizeObserver
                // callbacks run inside the rendering step (`styleAndLayoutStart..paintTime`), with the
                // delayed task only as fallback for headless/non-window hosts that tick no frames (WPT
                // css-sizing contain-intrinsic-size/auto-008, long-animation-frame).
                if !hooks.animation_frame_pending() {
                    hooks.request_rendering_frame();
                }
                hooks.post_delayed_task(Duration::from_millis(50), deliver);
            }
        }
    }
}

fn is_ancestor_in_tree(dom: &pyro_dom::Dom, ancestor: NodeId, node: NodeId) -> bool {
    let mut cur = node;
    while let Some(up) = dom.parent(cur).ok().flatten().or_else(|| dom.fragment_host(cur).ok().flatten()) {
        if up == ancestor {
            return true;
        }
        cur = up;
    }
    false
}

fn is_layout_coupled_container(layout: &pyro_dom::layout::Layout, dom: &pyro_dom::Dom, id: NodeId) -> bool {
    matches!(
        layout.style().computed_value(dom, id, "display").as_deref(),
        Some(
            "flex"
                | "inline-flex"
                | "grid"
                | "inline-grid"
                | "table"
                | "inline-table"
                | "table-row"
                | "table-row-group"
                | "table-header-group"
                | "table-footer-group"
                | "inline"
                | "inline-block"
        )
    )
}

fn animation_affects_any_target(
    dom: &pyro_dom::Dom,
    layout: Option<&pyro_dom::layout::Layout>,
    anim_el: NodeId,
    targets: &[NodeId],
) -> bool {
    let out_of_flow = layout.is_some_and(|l| {
        matches!(l.style().computed_value(dom, anim_el, "position").as_deref(), Some("fixed" | "absolute"))
    });
    targets.iter().copied().any(|obs| {
        if anim_el == obs || is_ancestor_in_tree(dom, anim_el, obs) {
            return true;
        }
        if out_of_flow {
            return false;
        }
        if is_ancestor_in_tree(dom, obs, anim_el) {
            return true;
        }
        let Some(layout) = layout else { return false };
        let mut cur = obs;
        while let Some(up) = dom.parent(cur).ok().flatten().or_else(|| dom.fragment_host(cur).ok().flatten()) {
            if is_layout_coupled_container(layout, dom, up) && is_ancestor_in_tree(dom, up, anim_el) {
                return true;
            }
            cur = up;
        }
        false
    })
}

fn resizing_animation_pacing_scoped(page: &PageDom) -> Option<(Duration, bool)> {
    let mut targets: Vec<NodeId> = Vec::new();
    let mut cross_page = false;
    for obs in page.resizes.observers.borrow().iter().filter_map(Weak::upgrade) {
        if !obs.live.get() {
            continue;
        }
        for t in obs.targets.borrow().iter().flatten() {
            let Some(tp) = t.node.page.upgrade() else { continue };
            if tp.id() != page.id() {
                cross_page = true;
                break;
            }
            targets.push(t.node.id);
        }
        if cross_page {
            break;
        }
    }
    if cross_page {
        return page.resizing_animation_pacing();
    }
    if targets.is_empty() {
        return page.resizing_animation_pacing_for(|_| false);
    }
    if page.try_layout().is_some_and(|l| l.style().has_anchor_sources()) {
        return page.resizing_animation_pacing();
    }
    let Ok(dom) = page.dom.try_borrow() else {
        return page.resizing_animation_pacing();
    };
    let layout = page.try_layout();
    page.resizing_animation_pacing_for(|anim_el| {
        animation_affects_any_target(&dom, layout.as_deref(), anim_el, &targets)
    })
}

fn target_depth(tpage: &PageDom, id: NodeId) -> usize {
    if tpage.is_disposed() {
        return 0;
    }
    depth_of(&tpage.dom.borrow(), id)
}

/// RO § 3.4 "gather active resize observations at depth": every observation whose observed box
/// differs from the one last reported becomes a record of its observer, unless its target is not
/// deeper than `limit` (the shallowest target the loop delivered last): then the observation is
/// skipped and stays active. Returns whether one was skipped.
fn gather(page: &PageDom, owner: &Rc<PageDom>, limit: Option<usize>) -> bool {
    gather_with_changes(page, owner, limit).0
}

fn gather_with_changes(page: &PageDom, _owner: &Rc<PageDom>, limit: Option<usize>) -> (bool, bool) {
    // HTML "update the rendering" (whatwg/html#11613): update post-layout scroll-state snapshots
    // (`scroll-state(stuck)`) inside the ResizeObserver loop before gathering observations.
    if let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) {
        if layout.push_scroll() {
            layout.set_scroll_pushed_at(crate::event::page_now_ms(page));
        }
        layout.push_stuck(&dom);
    }
    let mut skipped = false;
    let mut changed = false;
    let observers: Vec<_> = page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).collect();
    for observer in observers {
        if !observer.live.get() {
            continue;
        }
        let mut pushed: Vec<Pending> = Vec::new();
        for target in observer.targets.borrow_mut().iter_mut().flatten() {
            let Some(tpage) = target.node.page.upgrade() else { continue };
            let sizes = if tpage.is_disposed() {
                Sizes::default()
            } else {
                // Contents `content-visibility` skips are not rendered, so their targets are not
                // observed until they are again: what they had last stays the size to compare (CSS
                // Contain 2 § 4.1; WPT css-contain `content-visibility-031`).
                if tpage.layout().style().in_ancestors_skipped_contents(&tpage.dom.borrow(), target.node.id) {
                    continue;
                }
                measure(&tpage, target.node.id)
            };
            let size = sizes.of(target.observed);
            let frags = sizes.fragments_of(target.observed);
            if target.last == Some(size) && target.last_fragments == frags {
                continue;
            }
            if let Some(limit) = limit {
                let depth = target_depth(&tpage, target.node.id);
                if depth <= limit {
                    skipped = true;
                    continue;
                }
            }
            target.last = Some(size);
            target.last_fragments = frags;
            if let Ok(node) = NodeLease::new(&tpage, target.node.id) {
                pushed.push(Pending { target: node, sizes });
            }
        }
        if !pushed.is_empty() {
            changed = true;
            // Only the latest size per target is reported, preserving last-push delivery order.
            let mut seen = rustc_hash::FxHashSet::with_capacity_and_hasher(pushed.len(), Default::default());
            let mut deduped = Vec::with_capacity(pushed.len());
            for r in pushed.into_iter().rev() {
                if seen.insert((r.target.id, r.target.page.as_ptr() as usize)) {
                    deduped.push(r);
                }
            }
            deduped.reverse();
            let mut records = observer.records.borrow_mut();
            if !records.is_empty() {
                records.retain(|r| !seen.contains(&(r.target.id, r.target.page.as_ptr() as usize)));
            }
            records.extend(deduped);
        }
    }
    page.resizes.observers.borrow_mut().retain(|o| o.strong_count() > 0);
    (skipped, changed)
}

/// HTML "update the rendering", the ResizeObserver steps: broadcast what was gathered, then gather
/// again at the depth below the shallowest target just delivered, until no observation is deeper
/// than that. A target a callback resized is delivered in the same loop only when it is deeper
/// than every target of the round, so a callback that resizes its own target cannot loop (WPT
/// `eventloop`). What is left active is skipped: the `error` event reports it and the next
/// rendering update delivers it (`change-layout-in-error`).
pub(crate) fn deliver_if_queued(page: &Rc<PageDom>) {
    if page.resizes.queued.get() {
        notify(page);
    }
}

fn notify(page: &Rc<PageDom>) {
    page.resizes.queued.set(false);
    page.resizes.immediate_delivery_queued.set(false);
    if page.is_disposed() {
        return;
    }
    page.resizes.deliveries.set(page.resizes.deliveries.get() + 1);
    // Last remembered sizes are recorded immediately before ResizeObserver callbacks run (CSS
    // Sizing 4 § 5.1; WPT css-sizing `contain-intrinsic-size/auto-008`, `auto-001`).
    crate::layout_api::record_remembered_sizes(page);
    // RO § 3.4 gathers and broadcasts in one rendering update. Here the records of the delivery
    // task come from the checkpoint of an earlier task, and a task between the two may have laid
    // the document out again (an iframe appended at DOMContentLoaded after the script that
    // observed it): broadcasting those sizes and then finding the target changed at once is a
    // loop the page did not make, whose `error` event fails the page (WPT css-sizing
    // `responsive-iframe/responsive-iframe-navigation?origin=same`). Gather what changed since
    // first, so the delivery reports the layout it is delivered at.
    let stamp = combined_stamp(page, None);
    if stamp.is_none() || page.resizes.stamp.replace(stamp) != stamp {
        page.resizes.deferred.set(false);
        gather(page, page, None);
    }
    let (mut skipped, mut gathered) = (false, false);
    while let Some(depth) = broadcast(page) {
        if page.is_disposed() {
            return;
        }
        skipped = gather(page, page, Some(depth));
        gathered = true;
    }
    if skipped {
        // Pacing keeps the checkpoints' gathers behind the frame that was asked for.
        page.resizes.deferred.set(true);
        page.resizes.next_gather.set(Some(Instant::now() + Duration::from_millis(32)));
        let streak = page.resizes.deferred_streak.get().saturating_add(1);
        page.resizes.deferred_streak.set(streak);
        if streak <= LOOP_FRAMES {
            if let Some(hooks) = page.hooks() {
                hooks.request_rendering_frame();
            }
        }
        report_loop_error(page);
    } else if gathered && !page.is_disposed() {
        page.resizes.deferred_streak.set(0);
        // The callbacks' own changes are gathered: the checkpoint need not gather them again.
        page.resizes.stamp.set(combined_stamp(page, None));
    }
}

/// Frames a loop that never settles may ask for in a row (one per round, through the normal frame
/// request, at the cadence `requestAnimationFrame` gets); then it goes on at the checkpoints' pacing.
const LOOP_FRAMES: u32 = 16;

/// "Deliver resize loop error notification": an `error` event at the window, as Chromium's message
/// (no console report: the loop is not an exception of a script).
fn report_loop_error(page: &Rc<PageDom>) {
    let Some(target) = page.window_target() else { return };
    let event = crate::event::EventCore::trusted(page, crate::event::EventInterface::ErrorEvent, "error", false, true);
    event.fields.borrow_mut().message = "ResizeObserver loop completed with undelivered notifications.".to_owned();
    crate::target::fire(page, target, &event);
}

/// RO § 3.4 "broadcast active resize observations": runs the callback of every observer that has
/// records. Returns the depth of the shallowest target delivered, none when nothing was.
fn broadcast(page: &Rc<PageDom>) -> Option<usize> {
    let mut shallowest = None;
    let observers: Vec<_> = page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).collect();
    for observer in observers {
        if !observer.live.get() {
            continue;
        }
        let records = observer.records.take();
        if records.is_empty() {
            continue;
        }
        for record in &records {
            if let Some(tpage) = record.target.page.upgrade().filter(|p| !p.is_disposed()) {
                let depth = depth_of(&tpage.dom.borrow(), record.target.id);
                shallowest = Some(shallowest.map_or(depth, |d: usize| d.min(depth)));
            }
        }
        let Some(realm) = observer.realm.upgrade() else { continue };
        let Ok(s) = realm.scope() else { continue };
        // Web IDL "invoke a callback function": an exception is reported to the global of the
        // callback's own realm, which differs from the observer's for a function of another window.
        let mut callback_realm = None;
        let result = (|| {
            let wrapper = s.lookup_identity(observer.identity).ok_or(JsError::ContextDestroyed)?;
            let _root = Persistent::new(&s, wrapper.value());
            observer.reconcile(page)?;
            let callback =
                s.get_hidden(wrapper, CALLBACK)?.and_then(|v| v.as_object()).ok_or(JsError::ContextDestroyed)?;
            let list = entries(&s, page, records)?;
            callback_realm = s.object_realm(callback).filter(|r| r.id() != s.realm_id());
            let _span = crate::perf::script::ScriptSpan::begin(
                page,
                &s,
                crate::perf::script::ScriptKind::UserCallback,
                crate::perf::script::Invoker::Fixed("ResizeObserverCallback"),
                Some(callback),
            );
            callback.call(Some(wrapper), &[list, wrapper.value()])?;
            Ok(())
        })();
        if let Err(error) = result {
            match callback_realm.as_ref().and_then(|r| r.scope().ok()) {
                Some(owner) => owner.report_exception(&error),
                None => s.report_exception(&error),
            }
        }
    }
    shallowest
}

pub(crate) fn cancel_realm(page: &PageDom, realm: RealmId) {
    let observers: Vec<_> =
        page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).filter(|o| o.realm_id == realm).collect();
    for observer in observers {
        observer.live.set(false);
        observer.targets.borrow_mut().clear();
        observer.target_index.borrow_mut().clear();
        observer.records.borrow_mut().clear();
        let old = page.resizes.pins.borrow_mut().remove(&observer.id);
        drop(old);
    }
}

pub(crate) fn dispose(page: &PageDom) {
    let observers: Vec<_> = page.resizes.observers.borrow().iter().filter_map(Weak::upgrade).collect();
    for observer in observers {
        observer.live.set(false);
        observer.targets.borrow_mut().clear();
        observer.target_index.borrow_mut().clear();
        observer.records.borrow_mut().clear();
    }
    let pins = std::mem::take(&mut *page.resizes.pins.borrow_mut());
    drop(pins);
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<ResizeObserver>();
    engine.register::<ResizeObserverEntry>();
    engine.register::<ResizeObserverSize>();
}

#[cfg(test)]
mod input_priority_wake_tests {
    use super::BindingState;
    use std::rc::Rc;

    #[test]
    fn stale_paced_wake_cannot_consume_a_reentrant_replacement() {
        let state = BindingState::default();
        let old = Rc::new(());
        *state.wake_queued.borrow_mut() = Some(old.clone());
        // Input expedites this gather; its delayed closure still exists.
        state.wake_queued.borrow_mut().take();
        let replacement = Rc::new(());
        *state.wake_queued.borrow_mut() = Some(replacement.clone());
        assert!(!state.take_wake(&old));
        assert!(state.wake_queued.borrow().as_ref().is_some_and(|token| Rc::ptr_eq(token, &replacement)));
        assert!(state.take_wake(&replacement));
        // Completing a wake can reenter gathering and queue another one.
        let reentrant = Rc::new(());
        *state.wake_queued.borrow_mut() = Some(reentrant.clone());
        assert!(!state.take_wake(&old));
        assert!(!state.take_wake(&replacement));
        assert!(state.take_wake(&reentrant));
        assert!(state.wake_queued.borrow().is_none());
    }
}
