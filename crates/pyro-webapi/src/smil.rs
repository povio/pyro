//! SMIL `<animate>` and `<animateTransform>` (SVG animation elements).
//!
//! Two consumers read the animations. CSS properties are sampled with the
//! page's other animations ([`crate::animation_frame`]): each `<animate>` in
//! effect is a keyframe effect on its target, below the CSS animations of the
//! same element (Chrome cascades SMIL-animated properties under CSS
//! animations). Every other attribute is read through [`animated`]: the SVG
//! `animVal` getters (`collections.rs`) fold the animations of an
//! (element, attribute) over its base value at the document's SMIL time, as
//! the SMIL "sandwich" does (SMIL Animation 3.3 and 3.4).
//!
//! What is read: the target (`href`, `xlink:href`, else the parent),
//! `attributeName`, `values` or `from`, `to` and `by`, `keyTimes`, `calcMode`
//! (`discrete`, `linear`, `paced` and `spline`, `keySplines` giving each
//! interval's easing), `additive`, `accumulate`, `begin` and `end` (below),
//! `dur`, `repeatCount`, `repeatDur` and `fill="freeze"`. The
//! document's animation time starts at its load event, as Chrome starts the
//! SVG time containers of a document. `<set>` is an animation of its `to`
//! value, with an indefinite simple duration unless `dur` is given.
//!
//! `<animateMotion>` ([`Motion`]) is not an attribute animation: [`geometry`] gives `getBBox()`,
//! `getCTM()` and `getScreenCTM()` the supplemental transform each target has at the current time
//! (translation to the position on its `path`, `<mpath>`, `values` or `from`/`to`/`by`, turned by
//! `rotate`), applied after the target's `transform`.
//!
//! Timing (SMIL Animation 3.6, "Interval timing"): every animation element
//! (`<animateMotion>` too) has a [`Timed`] reading of `begin`, `end`, `dur`,
//! `repeatCount`, `repeatDur`, `min`, `max` and `restart`. Its `begin` and `end`
//! lists are instance times (offsets, syncbase values `id.begin+1s`, `indefinite`,
//! and the times at which `beginElement()` or an event-base event happened), from
//! which [`resolve_all`] builds the element's list of [`Interval`]s. The intervals
//! do not depend on the time asked about, so one resolution serves every sample
//! until the document or an instance time changes. `walk` and `animated` sample
//! the animation function in the latest interval that began.
//!
//! Events: [`pump`] compares the document's SMIL time with the time it last ran
//! at and dispatches `beginEvent`, `repeatEvent` and `endEvent` at the elements
//! whose intervals began, repeated or ended in between. A seek (`setCurrentTime`)
//! dispatches only for the changes of which interval is active: intervals it
//! skipped dispatch nothing, and neither does a repeat it jumped over.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use markup5ever::{local_name, ns};
use pyro_dom::animation::{Composite, Effect, Keyframes, TextKeyframe, TextKeyframes};
use pyro_dom::{Dom, NodeId};

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Animate,
    Transform,
    /// `<set>`: its `to` for the whole active duration (an indefinite simple duration without `dur`).
    Set,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalcMode {
    Linear,
    Discrete,
    Paced,
    Spline,
}

/// What the CSS-property path samples: the values as declarations.
struct Css {
    values: Vec<String>,
    /// Each value's time, a fraction of the simple duration.
    key_times: Vec<f64>,
    /// Each interval's easing (`calcMode="spline"`).
    key_splines: Option<Vec<String>>,
    discrete: bool,
    /// The values add to the value below (`by` alone).
    additive: bool,
    /// A color property's values as sRGB channels `[r, g, b, a]` (r, g, b in 0..=255): SMIL mixes
    /// colors by channel, not premultiplied as CSS does, and `by` adds the channels (Chrome:
    /// `from="transparent" by="red"` is `rgba(128, 0, 0, 0.5)` half way). `None` for a value that
    /// is not a plain sRGB color (`currentcolor`, `oklch()`): those take the CSS path.
    colors: Option<Vec<[f64; 4]>>,
}

/// One animation element as its attributes describe it.
pub(crate) struct Animate {
    target: NodeId,
    /// The animated attribute or property, as `attributeName` names it.
    property: String,
    kind: Kind,
    /// The CSS-property reading (`<animate>` only; `None` where it is invalid).
    css: Option<Css>,
    /// The element's timing, an index into [`Read::timed`] (and [`Read`]'s resolved intervals).
    timed: usize,
    dur_ms: f64,
    freeze: bool,
    calc: CalcMode,
    additive_sum: bool,
    accumulate_sum: bool,
    /// `values`, split at `;` (one trailing empty item dropped).
    values: Option<Vec<String>>,
    from: Option<String>,
    to: Option<String>,
    by: Option<String>,
    key_times: Option<Vec<f64>>,
    key_splines: Option<Vec<[f64; 4]>>,
    /// `<animateTransform type>`.
    transform_type: String,
    /// False when the attributes are invalid (the animation has no effect).
    valid: bool,
}

impl Animate {
    /// (simple-duration fraction, iteration index) at the end of an active duration of `length` ms.
    fn end_state(&self, length: f64) -> (f64, f64) {
        end_state(self.dur_ms, length)
    }

    /// (simple-duration fraction, iteration index, begin of the interval) at document time `time`
    /// (ms), while the animation is active or frozen: in the latest of its `intervals` that began.
    fn simple_state(&self, time: f64, intervals: &[Interval]) -> Option<(f64, f64, f64)> {
        simple_state(self.dur_ms, self.freeze, time, intervals)
    }
}

/// (simple-duration fraction, iteration index) at the end of an active duration of `length` ms of an
/// animation of simple duration `dur_ms`.
fn end_state(dur_ms: f64, length: f64) -> (f64, f64) {
    if !dur_ms.is_finite() || length <= 0.0 {
        return (0.0, 0.0);
    }
    let iterations = length / dur_ms;
    // An end that is a whole number of simple durations up to float noise (begin + dur - begin is
    // not dur: 1.0000000000000002 iterations) ends on the last iteration's last fraction.
    let whole = iterations.round();
    let fraction = if whole >= 1.0 && (iterations - whole).abs() <= 1e-9 * whole { 0.0 } else { iterations.fract() };
    if fraction == 0.0 {
        (1.0, whole - 1.0)
    } else {
        (fraction, iterations.floor())
    }
}

/// (simple-duration fraction, iteration index, begin of the interval) at document time `time` (ms),
/// while an animation of simple duration `dur_ms` is active or (`freeze`) frozen: in the latest of its
/// `intervals` that began.
fn simple_state(dur_ms: f64, freeze: bool, time: f64, intervals: &[Interval]) -> Option<(f64, f64, f64)> {
    let interval = intervals.iter().rev().find(|i| i.begin <= time)?;
    let active = time - interval.begin;
    if time < interval.end {
        Some(((active % dur_ms) / dur_ms, (active / dur_ms).floor(), interval.begin))
    } else if freeze {
        let (progress, iteration) = end_state(dur_ms, interval.end - interval.begin);
        Some((progress, iteration, interval.begin))
    } else {
        None
    }
}

/// One begin or end value of an animation element.
#[derive(Clone, Debug, PartialEq)]
enum Spec {
    /// A clock value: a time of the document's SMIL clock.
    Offset(f64),
    /// `indefinite`: no instance time until the element is begun or ended by script.
    Indefinite,
    /// `id.begin+1s`, `id.end`: a time of an interval of another animation element.
    Sync { id: String, end: bool, offset: f64 },
    /// `click`, `id.beginEvent+1s`, `id.repeat(2)`: the time an event happened at the event base
    /// (the element `id`, else the animation's target), plus the offset.
    Event { id: Option<String>, name: String, offset: f64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Restart {
    Always,
    WhenNotActive,
    Never,
}

/// One animation element's timing attributes (`<animateMotion>` and animations without a valid
/// target or `attributeName` too: they have intervals and dispatch events all the same).
struct Timed {
    node: NodeId,
    id: Option<String>,
    /// The element an event value without an id listens at (SMIL: the animation's target).
    target: Option<NodeId>,
    begins: Vec<Spec>,
    ends: Vec<Spec>,
    /// The simple duration (`INFINITY`: `indefinite`, `media` and what does not parse).
    dur_ms: f64,
    /// The active duration before `min` and `max`: `dur` times `repeatCount`, cut by `repeatDur`.
    active_ms: f64,
    min_ms: f64,
    max_ms: f64,
    restart: Restart,
    /// An ancestor fails conditional processing (`systemLanguage`): the element never begins.
    disabled: bool,
}

/// One interval of an animation element: `[begin, end)` of the document's SMIL clock.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Interval {
    begin: f64,
    /// `INFINITY` while nothing ends it (an `end` that waits for an event, a simple duration
    /// that is indefinite).
    end: f64,
}

/// What [`pump`] dispatched for an animation element: the interval whose `beginEvent` was the
/// latest (by its begin), whether its `endEvent` followed, and its repeats so far.
#[derive(Clone, Copy, Default)]
struct Fired {
    begin: Option<f64>,
    ended: bool,
    iteration: u32,
}

/// Instance times script and events added to an animation element, in document ms.
#[derive(Default)]
struct Dynamic {
    begins: Vec<f64>,
    ends: Vec<f64>,
}

/// The animation elements of a document as one reading of its tree.
#[derive(Default)]
pub(crate) struct Read {
    /// The DOM version it was read at.
    version: u64,
    animates: Vec<Animate>,
    /// The `<animateMotion>`s (their timing is `timed[motion.timed]` too).
    motions: Vec<Motion>,
    timed: Vec<Timed>,
    /// `id` of an animation element: its index in `timed` (the first of an id).
    ids: HashMap<String, usize>,
    /// Some value is a syncbase (the intervals then settle over rounds).
    has_sync: bool,
    /// Some value is an event (dispatch tells [`on_event`] what to match).
    has_events: bool,
}

/// The document's `<animate>` elements, read again when the DOM changed.
#[derive(Default)]
pub(crate) struct Cache {
    read: RefCell<Option<(u64, Rc<Read>)>>,
    /// `SVGSVGElement` time control (`setCurrentTime`, `pauseAnimations`), keyed
    /// by each outermost `<svg>` time container (SVG Animations § 3.2).
    seeks: RefCell<HashMap<NodeId, Seek>>,
    /// Bumped by any change to `seeks` or `dynamic` (a change of the frame).
    seek_generation: std::cell::Cell<u64>,
    /// The instance times script and events added, by animation element.
    dynamic: RefCell<HashMap<NodeId, Dynamic>>,
    /// Bumped by each change of `dynamic`.
    dynamic_generation: std::cell::Cell<u64>,
    /// The intervals of the animations of `read` (its version, the `dynamic_generation`).
    resolved: RefCell<Option<(u64, u64, Rc<Vec<Vec<Interval>>>)>>,
    /// What [`pump`] dispatched for each animation element so far.
    fired: RefCell<HashMap<NodeId, Fired>>,
    /// A seek happened since [`pump`] last ran.
    seeked: std::cell::Cell<bool>,
    /// The latest plan of a [`pump`]: an earlier one that finds it changed does nothing.
    plan: std::cell::Cell<u64>,
    /// The DOM version [`pump`] last ran at.
    pumped: std::cell::Cell<Option<u64>>,
}

#[derive(Clone, Copy, Default)]
struct Seek {
    /// Added to the time since the load event.
    offset_ms: f64,
    /// The time the clock stopped at (`pauseAnimations`).
    paused_ms: Option<f64>,
}

/// The outermost `<svg>` time container owning `node` (stopping at `<foreignObject>` or any
/// non-SVG ancestor).
fn outermost_svg(dom: &Dom, node: NodeId) -> Option<NodeId> {
    let mut found = None;
    let mut cur = Some(node);
    let mut hops = 0;
    while let Some(id) = cur {
        let Ok(el) = dom.element(id) else { break };
        if &*el.name.ns != "http://www.w3.org/2000/svg" || &*el.name.local == "foreignObject" {
            break;
        }
        if &*el.name.local == "svg" {
            found = Some(id);
        }
        hops += 1;
        if hops > 4096 {
            break;
        }
        cur = dom.parent_element(id).ok().flatten().or_else(|| {
            let p = dom.parent(id).ok()??;
            if dom.is_shadow_root(p).unwrap_or(false) {
                dom.fragment_host(p).ok().flatten()
            } else {
                None
            }
        });
    }
    found
}

fn seek_of(page: &PageDom, svg: Option<NodeId>) -> Seek {
    let Some(svg) = svg else { return Seek::default() };
    page.animation_events.smil.seeks.borrow().get(&svg).copied().unwrap_or_default()
}

/// The SMIL time of `svg` at page time `now` (ms): since the load event,
/// moved by `setCurrentTime`, held by `pauseAnimations`. `None` before the
/// load event (unless set while paused).
fn svg_time(page: &PageDom, svg: Option<NodeId>, now: f64) -> Option<f64> {
    let seek = seek_of(page, svg);
    if let Some(paused) = seek.paused_ms {
        return Some(paused);
    }
    page.timing().load_start.map(|load| now - load + seek.offset_ms)
}

/// `SVGSVGElement.getCurrentTime()` / `SVGAnimationElement.getCurrentTime()`, in seconds.
pub(crate) fn current_time(page: &PageDom, node: NodeId) -> f64 {
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, node));
    let now = page.timeline_now_ms();
    let seek = seek_of(page, svg);
    match svg_time(page, svg, now) {
        Some(t) => t / 1000.0,
        // Before the load event the clock is at its offset.
        None => seek.offset_ms / 1000.0,
    }
}

/// `SVGSVGElement.setCurrentTime(seconds)`.
pub(crate) fn set_current_time(page: &Rc<PageDom>, node: NodeId, seconds: f64) {
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, node)).unwrap_or(node);
    let target = seconds.max(0.0) * 1000.0;
    let now = page.timeline_now_ms();
    let cache = &page.animation_events.smil;
    {
        let mut seeks = cache.seeks.borrow_mut();
        let seek = seeks.entry(svg).or_default();
        match (seek.paused_ms, page.timing().load_start) {
            (Some(_), _) => seek.paused_ms = Some(target),
            (None, Some(load)) => seek.offset_ms = target - (now - load),
            (None, None) => seek.offset_ms = target,
        }
    }
    cache.seek_generation.set(cache.seek_generation.get().wrapping_add(1));
    // The events of the move are dispatched in a task: a seek is looked at as a seek.
    cache.seeked.set(true);
    sync_classes(page);
    schedule_pump(page, Duration::ZERO);
}

/// `pauseAnimations()` (`true`) and `unpauseAnimations()` (`false`).
pub(crate) fn set_paused(page: &Rc<PageDom>, node: NodeId, paused: bool) {
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, node)).unwrap_or(node);
    let now = page.timeline_now_ms();
    let current = svg_time(page, Some(svg), now);
    let cache = &page.animation_events.smil;
    let changed = {
        let mut seeks = cache.seeks.borrow_mut();
        let seek = seeks.entry(svg).or_default();
        match (paused, seek.paused_ms) {
            (true, None) => {
                seek.paused_ms = Some(current.unwrap_or(seek.offset_ms));
                true
            }
            (false, Some(at)) => {
                seek.paused_ms = None;
                seek.offset_ms = match page.timing().load_start {
                    Some(load) => at - (now - load),
                    None => at,
                };
                true
            }
            _ => false,
        }
    };
    if !changed {
        return;
    }
    cache.seek_generation.set(cache.seek_generation.get().wrapping_add(1));
    // (Running again: the next begin, end or repeat is waited for from here.)
    schedule_pump(page, Duration::ZERO);
}

/// `animationsPaused()`.
pub(crate) fn paused(page: &PageDom, node: NodeId) -> bool {
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, node));
    seek_of(page, svg).paused_ms.is_some()
}

impl Cache {
    pub(crate) fn clear(&self) {
        self.read.borrow_mut().take();
        self.resolved.borrow_mut().take();
        self.dynamic.borrow_mut().clear();
        self.fired.borrow_mut().clear();
        self.pumped.set(None);
    }

    /// The document's animations (none, and nothing read, until an SVG
    /// `<animate>` element was ever created: [`Dom::smil_seen`]).
    fn animations(&self, dom: &Dom, doc: NodeId) -> Option<Rc<Read>> {
        if !dom.smil_seen() {
            return None;
        }
        let version = dom.version();
        if let Some((at, read)) = &*self.read.borrow() {
            if *at == version {
                return Some(read.clone());
            }
        }
        let read = Rc::new(read_animations(dom, doc, version));
        *self.read.borrow_mut() = Some((version, read.clone()));
        Some(read)
    }

    /// The intervals of each of `read.timed`, resolved again when the document or an instance time changed.
    fn intervals(&self, read: &Read) -> Rc<Vec<Vec<Interval>>> {
        let generation = self.dynamic_generation.get();
        if let Some((version, at, found)) = &*self.resolved.borrow() {
            if *version == read.version && *at == generation {
                return found.clone();
            }
        }
        let found = Rc::new(resolve_all(read, &self.dynamic.borrow()));
        *self.resolved.borrow_mut() = Some((read.version, generation, found.clone()));
        found
    }

    /// Adds an instance time to the `begin` (or `end`) list of animation element `node`.
    fn add_instance(&self, node: NodeId, end: bool, at: f64) {
        let mut dynamic = self.dynamic.borrow_mut();
        let list = dynamic.entry(node).or_default();
        let times = if end { &mut list.ends } else { &mut list.begins };
        // (Script that begins an animation every frame does not grow the list without end.)
        if times.len() >= MAX_INSTANCES {
            times.remove(0);
        }
        times.push(at);
        drop(dynamic);

        self.dynamic_generation.set(self.dynamic_generation.get().wrapping_add(1));
        // A change of the frame (`version`).
        self.seek_generation.set(self.seek_generation.get().wrapping_add(1));
    }
}

/// Instance times of one list kept for an element.
const MAX_INSTANCES: usize = 1024;
/// Intervals of one element.
const MAX_INTERVALS: usize = 256;
/// Rounds the intervals of animations with syncbase values settle in.
const MAX_ROUNDS: usize = 64;

/// Whether `systemLanguage` (SVG conditional processing) of an element of the tree passes: the
/// user's language is English.
fn language_passes(list: &str) -> bool {
    list.split(',').map(str::trim).any(|tag| {
        let primary = tag.split('-').next().unwrap_or("");
        primary.eq_ignore_ascii_case("en")
    })
}

/// Whether `id` or an ancestor fails conditional processing.
fn fails_conditions(dom: &Dom, id: NodeId) -> bool {
    let mut at = Some(id);
    while let Some(node) = at {
        if dom.get_attribute(node, "systemLanguage").ok().flatten().is_some_and(|list| !language_passes(list)) {
            return true;
        }
        at = dom.parent(node).ok().flatten();
    }
    false
}

/// The element animation element `id` animates: `href`, `xlink:href`, else its parent.
fn target_of(dom: &Dom, doc: NodeId, id: NodeId) -> Option<NodeId> {
    let attr = |name: &str| dom.get_attribute_qualified(id, name).ok().flatten();
    match attr("href").or_else(|| attr("xlink:href")) {
        Some(href) => dom.get_element_by_id(doc, href.trim().strip_prefix('#')?).ok().flatten(),
        None => dom.parent(id).ok().flatten().filter(|p| dom.element(*p).is_ok()),
    }
}

fn read_animations(dom: &Dom, doc: NodeId, version: u64) -> Read {
    let mut read = Read { version, ..Read::default() };
    let mut tree_roots = vec![doc];
    let mut seen_roots = std::collections::HashSet::new();
    seen_roots.insert(doc);
    let mut nodes = Vec::new();
    while let Some(root) = tree_roots.pop() {
        let Ok(descendants) = dom.descendants(root) else { continue };
        for id in descendants {
            nodes.push(id);
            if dom.shadow_root_count() != 0 {
                if let Ok(e) = dom.element(id) {
                    if e.name.ns == ns!(svg) && &*e.name.local == "use" {
                        if let Ok(Some(sr)) = dom.shadow_root(id) {
                            if seen_roots.insert(sr) {
                                tree_roots.push(sr);
                            }
                        }
                    }
                }
            }
        }
    }
    for id in nodes {
        let Ok(e) = dom.element(id) else { continue };
        if e.name.ns != ns!(svg) {
            continue;
        }
        let kind = match &*e.name.local {
            "animate" => Some(Kind::Animate),
            "animateTransform" => Some(Kind::Transform),
            "set" => Some(Kind::Set),
            // (Timed like the others; its motion is read by `read_motion`.)
            "animateMotion" => None,
            _ => continue,
        };
        let index = read.timed.len();
        let timed = read_timed(dom, doc, id);
        read.has_sync |= timed.begins.iter().chain(&timed.ends).any(|s| matches!(s, Spec::Sync { .. }));
        read.has_events |= timed.begins.iter().chain(&timed.ends).any(|s| matches!(s, Spec::Event { .. }));
        if let Some(name) = &timed.id {
            read.ids.entry(name.clone()).or_insert(index);
        }
        read.timed.push(timed);
        if let Some(mut animate) = kind.and_then(|kind| read_animate(dom, doc, id, kind)) {
            animate.timed = index;
            read.animates.push(animate);
        }
        if kind.is_none() {
            if let Some(mut motion) = read_motion(dom, doc, id) {
                motion.timed = index;
                read.motions.push(motion);
            }
        }
    }
    read
}

/// The active duration of animation element `id` of simple duration `dur_ms`: the repeat duration
/// (`dur` times `repeatCount`), cut by `repeatDur` (SMIL 3.6.5). `None` for an invalid `repeatCount`;
/// one that is not finite (`1e+309`) is as good as none.
fn active_duration(dom: &Dom, id: NodeId, dur_ms: f64) -> Option<f64> {
    let attr = |name: &str| dom.get_attribute(id, name).ok().flatten();
    let repeat_count = match attr("repeatCount").map(str::trim) {
        Some("indefinite") => Some(f64::INFINITY),
        Some(count) => Some(count.parse::<f64>().ok().filter(|c| *c > 0.0)?).filter(|c| c.is_finite()),
        None => None,
    };
    let repeat_dur = match attr("repeatDur").map(str::trim) {
        Some("indefinite") => Some(f64::INFINITY),
        Some(text) => clock_ms(text).filter(|d| *d > 0.0),
        None => None,
    };
    Some(match (repeat_count, repeat_dur) {
        (None, None) => dur_ms,
        (Some(count), None) => dur_ms * count,
        (None, Some(duration)) => duration,
        (Some(count), Some(duration)) => (dur_ms * count).min(duration),
    })
}

/// The timing of animation element `id`.
fn read_timed(dom: &Dom, doc: NodeId, id: NodeId) -> Timed {
    let attr = |name: &str| dom.get_attribute(id, name).ok().flatten();
    // Without `begin` the element begins with its time container; a list of nothing valid never.
    let begins = match attr("begin") {
        Some(list) => parse_specs(list),
        None => vec![Spec::Offset(0.0)],
    };
    let ends = attr("end").map(parse_specs).unwrap_or_default();
    let dur_ms = match attr("dur").map(str::trim) {
        Some(text) => clock_ms(text).filter(|d| *d > 0.0).unwrap_or(f64::INFINITY),
        None => f64::INFINITY,
    };
    let active_ms = active_duration(dom, id, dur_ms).unwrap_or(dur_ms);
    let min_ms = attr("min")
        .map(str::trim)
        .and_then(|t| if t == "media" { Some(0.0) } else { clock_ms(t) })
        .filter(|m| *m >= 0.0)
        .unwrap_or(0.0);
    let max_ms = attr("max")
        .map(str::trim)
        .and_then(|t| if t == "indefinite" { Some(f64::INFINITY) } else { clock_ms(t) })
        .filter(|m| *m >= 0.0)
        .unwrap_or(f64::INFINITY);
    // (A `min` above `max` makes both void.)
    let (min_ms, max_ms) = if min_ms > max_ms { (0.0, f64::INFINITY) } else { (min_ms, max_ms) };
    let restart = match attr("restart").map(str::trim) {
        Some("whenNotActive") => Restart::WhenNotActive,
        Some("never") => Restart::Never,
        _ => Restart::Always,
    };
    Timed {
        node: id,
        id: attr("id").filter(|v| !v.is_empty()).map(str::to_owned),
        target: target_of(dom, doc, id),
        begins,
        ends,
        dur_ms,
        active_ms,
        min_ms,
        max_ms,
        restart,
        disabled: fails_conditions(dom, id),
    }
}

/// The values of a `begin` or `end` attribute, `;` separated; one that does not parse is ignored.
fn parse_specs(list: &str) -> Vec<Spec> {
    list.split(';').filter_map(parse_spec).collect()
}

/// One begin or end value (SMIL 3.6.1 `begin-value`): an offset, `indefinite`, a syncbase value
/// (`id.begin+1s`, a `.` in the id escaped with `\`) or an event value (`id.click`, `click-2s`,
/// `repeat(2)`). `wallclock` values are not read.
fn parse_spec(text: &str) -> Option<Spec> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text == "indefinite" {
        return Some(Spec::Indefinite);
    }
    if let Some(ms) = clock_ms(text) {
        return Some(Spec::Offset(ms));
    }
    // The id ends at the first unescaped `.`; an event name has none before its offset's `+`.
    let mut id = String::new();
    let mut escaped = false;
    let mut after_dot = None;
    for (at, c) in text.char_indices() {
        if escaped {
            id.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '.' => {
                after_dot = Some(at + 1);
                break;
            }
            '+' => break,
            c if c.is_whitespace() => break,
            c => id.push(c),
        }
    }
    let (id, rest) = match after_dot {
        // (`click-0.5s`: the dot is the offset's decimal point, not an id's end.)
        Some(at) if !text[at..].starts_with(|c: char| c.is_ascii_digit()) => (Some(id), &text[at..]),
        _ => (None, text),
    };
    if id.as_deref() == Some("") {
        return None;
    }
    // The name ends at the offset's sign or a space (not inside `repeat(2)`).
    let mut depth = 0_u32;
    let mut name_end = rest.len();
    for (at, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '+' | '-' if depth == 0 => {
                name_end = at;
                break;
            }
            c if c.is_whitespace() && depth == 0 => {
                name_end = at;
                break;
            }
            _ => {}
        }
    }
    let (name, offset_text) = rest.split_at(name_end);
    if name.is_empty() {
        return None;
    }
    let offset_text: String = offset_text.split_whitespace().collect();
    let offset = if offset_text.is_empty() {
        0.0
    } else if offset_text.starts_with('+') || offset_text.starts_with('-') {
        clock_ms(&offset_text)?
    } else {
        return None;
    };
    match (&id, name) {
        // (The events of an animation element happen at its interval's times: a syncbase.)
        (Some(id), "begin" | "beginEvent") => Some(Spec::Sync { id: id.clone(), end: false, offset }),
        (Some(id), "end" | "endEvent") => Some(Spec::Sync { id: id.clone(), end: true, offset }),
        _ => Some(Spec::Event { id: id.clone(), name: name.to_owned(), offset }),
    }
}

/// The instance times of the `begin` (or `end`) list of animation element `i`: its offsets, the
/// times of the intervals `current` has for its syncbases, and what script and events added.
fn instances(read: &Read, dynamic: &HashMap<NodeId, Dynamic>, current: &[Vec<Interval>], i: usize, ends: bool) -> Vec<f64> {
    let timed = &read.timed[i];
    let mut times = Vec::new();
    let specs = if ends { &timed.ends } else { &timed.begins };
    for spec in specs {
        match spec {
            Spec::Offset(ms) => times.push(*ms),
            // (An `end` that is indefinite ends nothing.)
            Spec::Indefinite => {
                if ends {
                    times.push(f64::INFINITY);
                }
            }
            Spec::Sync { id, end, offset } => {
                let Some(&other) = read.ids.get(id.as_str()) else { continue };
                for interval in &current[other] {
                    let at = if *end { interval.end } else { interval.begin };
                    if at.is_finite() {
                        times.push(at + offset);
                    }
                }
            }
            Spec::Event { .. } => {}
        }
    }
    if let Some(added) = dynamic.get(&timed.node) {
        times.extend(if ends { &added.ends } else { &added.begins });
    }
    times.retain(|t| !t.is_nan());
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    times.dedup();
    times
}

/// SMIL 3.6.8 "Interval timing": the intervals of animation element `i`, from its instance times
/// (`current`: what its syncbases have so far).
fn resolve(read: &Read, dynamic: &HashMap<NodeId, Dynamic>, current: &[Vec<Interval>], i: usize) -> Vec<Interval> {
    let timed = &read.timed[i];
    let mut out: Vec<Interval> = Vec::new();
    if timed.disabled {
        return out;
    }
    let begins = instances(read, dynamic, current, i, false);
    let ends = instances(read, dynamic, current, i, true);
    // An `end` with a value that waits for an event or another animation leaves the interval
    // open (to its active duration) until an instance time arrives (so do end instances script
    // added, which need no `end` attribute); one of offsets alone, all before the begin, is no
    // interval at all.
    let has_end = !timed.ends.is_empty() || !ends.is_empty();
    let end_waits = timed.ends.is_empty() || timed.ends.iter().any(|s| !matches!(s, Spec::Offset(_)));
    // The next interval begins after this one (`after`) and not before the last ended (`floor`).
    let mut after = f64::NEG_INFINITY;
    let mut floor = f64::NEG_INFINITY;
    for _ in 0..MAX_INTERVALS {
        let Some(&begin) = begins.iter().find(|b| **b > after && **b >= floor) else { break };
        after = begin;
        let natural = begin + timed.active_ms;
        let mut end = if !has_end {
            natural
        } else {
            match ends.iter().find(|e| **e > begin) {
                Some(e) => (*e).min(natural),
                None if end_waits => natural,
                None => continue,
            }
        };
        // `min` and `max` bound the active duration.
        end = begin + (end - begin).min(timed.max_ms).max(timed.min_ms);
        // The first interval ends before the time container begins: it never was (SMIL 3.6.8,
        // "first interval in the past").
        if begin < 0.0 && end <= 0.0 {
            continue;
        }
        // `restart="always"`: a later begin instance inside the interval ends it.
        if timed.restart == Restart::Always {
            if let Some(&next) = begins.iter().find(|b| **b > begin && **b < end) {
                end = next;
            }
        }
        out.push(Interval { begin, end });
        if timed.restart == Restart::Never || !end.is_finite() {
            break;
        }
        floor = end;
    }
    out
}

/// The intervals of every animation element: each round resolves them all from the syncbase
/// times of the round before, until none changes (a cycle of syncbases settles over rounds).
fn resolve_all(read: &Read, dynamic: &HashMap<NodeId, Dynamic>) -> Vec<Vec<Interval>> {
    let count = read.timed.len();
    let mut current: Vec<Vec<Interval>> = vec![Vec::new(); count];
    let rounds = if read.has_sync { MAX_ROUNDS } else { 1 };
    for _ in 0..rounds {
        let next: Vec<Vec<Interval>> = (0..count).map(|i| resolve(read, dynamic, &current, i)).collect();
        let settled = next == current;
        current = next;
        if settled {
            break;
        }
    }
    current
}

/// A `;` separated list of numbers; one trailing empty item is allowed (`"0;1;"`).
fn parse_number_list(list: &str) -> Option<Vec<f64>> {
    let mut parts: Vec<&str> = list.split(';').map(str::trim).collect();
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts.into_iter().map(|p| p.parse::<f64>().ok().filter(|v| v.is_finite())).collect()
}

/// `keySplines`: each a cubic Bezier `x1 y1 x2 y2`, all in 0..1 (one outside makes the list invalid, and with
/// `calcMode="spline"` the animation has no effect: WPT `keysplines-x-limits` and `keysplines-y-limits`).
fn parse_key_splines(list: &str) -> Option<Vec<[f64; 4]>> {
    let mut parts: Vec<&str> = list.split(';').map(str::trim).collect();
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|s| {
            let p: Vec<f64> = s
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|t| !t.is_empty())
                .map(|t| t.parse::<f64>().ok().filter(|v| v.is_finite()))
                .collect::<Option<_>>()?;
            (p.len() == 4 && p.iter().all(|v| (0.0..=1.0).contains(v))).then(|| [p[0], p[1], p[2], p[3]])
        })
        .collect()
}

fn read_animate(dom: &Dom, doc: NodeId, id: NodeId, kind: Kind) -> Option<Animate> {
    let attr = |name: &str| dom.get_attribute(id, name).ok().flatten();
    let target = match attr("href").or_else(|| attr("xlink:href")) {
        Some(href) => dom.get_element_by_id(doc, href.trim().strip_prefix('#')?).ok().flatten()?,
        None => dom.parent(id).ok().flatten().filter(|p| dom.element(*p).is_ok())?,
    };
    let property = match attr("attributeName")?.trim() {
        "pathLength" => "path-length",
        p => p,
    };
    if property.is_empty() {
        return None;
    }
    let mode = attr("calcMode").map(str::trim).unwrap_or("linear");
    // SVG Animations 4.4 `attributeType="CSS"`: only a CSS property can be animated, so an XML
    // attribute that is none (`points`) is not (WPT `animate-css-xml-attributeType`).
    if attr("attributeType").map(str::trim) == Some("CSS") && !pyro_dom::stylo::is_property(property) {
        return None;
    }
    // A keyword property does not interpolate: a `values` list of one is `calcMode="discrete"` (`n`
    // values take `n` equal parts, WPT `svgstring-animation-fallback-to-discrete`), where CSS would
    // flip `visibility` at the middle of each pair.
    let discrete = mode == "discrete" || (is_keyword_property(property) && attr("values").is_some());
    let color_property = is_smil_color_property(property);
    // The CSS-property reading: the values as declarations (None where it is invalid).
    let css = if kind == Kind::Transform || property.contains(':') {
        None
    } else {
        (|| -> Option<Css> {
            let normalize_css_val = |v: String| -> String {
                if property == "d" {
                    let trimmed = v.trim();
                    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                        "none".to_owned()
                    } else if trimmed.eq_ignore_ascii_case("inherit") || trimmed.starts_with("path(") {
                        trimmed.to_owned()
                    } else {
                        format!("path(\"{}\")", trimmed.replace('\\', "\\\\").replace('"', "\\\""))
                    }
                } else if is_smil_length_property(property)
                    && number_unit(&v).is_some_and(|(_, u)| u.is_empty())
                {
                    format!("{}px", v.trim())
                } else {
                    v
                }
            };
            if kind == Kind::Set {
                return Some(Css {
                    values: vec![normalize_css_val(attr("to")?.trim().to_owned())],
                    key_times: vec![0.0],
                    key_splines: None,
                    discrete: true,
                    additive: false,
                    colors: None,
                });
            }
            let mut additive = false;
            let values: Vec<String> = match attr("values") {
                Some(list) => list.split(';').map(str::trim).filter(|v| !v.is_empty()).map(|v| normalize_css_val(v.to_owned())).collect(),
                None => match (attr("from"), attr("to"), attr("by")) {
                    (Some(from), Some(to), _) => {
                        vec![normalize_css_val(from.trim().to_owned()), normalize_css_val(to.trim().to_owned())]
                    }
                    // `to`-animation (SMIL 3): interpolates from the underlying value to `to`.
                    (None, Some(to), None) if color_property => {
                        let under = underlying_color_for(dom, target, property);
                        vec![rgba_text(&under), to.trim().to_owned()]
                    }
                    (None, Some(to), None) => {
                        let under = dom
                            .get_attribute(target, property)
                            .ok()
                            .flatten()
                            .map(|v| normalize_css_val(v.trim().to_owned()))
                            .or_else(|| {
                                if is_smil_length_property(property) {
                                    Some("0px".to_owned())
                                } else if matches!(property, "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "flood-opacity") {
                                    Some("1".to_owned())
                                } else if property == "d" {
                                    Some("none".to_owned())
                                } else {
                                    None
                                }
                            })?;
                        vec![under, normalize_css_val(to.trim().to_owned())]
                    }
                    // A color: `from` and `from` plus `by`, the channels added.
                    (Some(from), None, Some(by)) if color_property => {
                        let (f, b) = (parse_rgba(from)?, parse_rgba(by)?);
                        vec![from.trim().to_owned(), rgba_text(&add_rgba(f, b))]
                    }
                    // `from` and `by` on `d`: from, and from + by (command-matched).
                    (Some(from), None, Some(by)) if property == "d" => {
                        let from_segs = pyro_dom::svg_geometry::parse_path_data(from);
                        let by_segs = pyro_dom::svg_geometry::parse_path_data(by);
                        if from_segs.is_empty()
                            || from_segs.len() != by_segs.len()
                            || from_segs.iter().zip(&by_segs).any(|(a, b)| a.cmd != b.cmd || a.values.len() != b.values.len())
                        {
                            return None;
                        }
                        let mut to = String::new();
                        for (a, b) in from_segs.iter().zip(&by_segs) {
                            if !to.is_empty() {
                                to.push(' ');
                            }
                            to.push(a.cmd);
                            for (fv, bv) in a.values.iter().zip(&b.values) {
                                use std::fmt::Write as _;
                                let _ = write!(to, " {}", fv + bv);
                            }
                        }
                        vec![normalize_css_val(from.trim().to_owned()), normalize_css_val(to)]
                    }
                    // `from` and `by` of a number with a unit (`10px`): from, and from plus by.
                    (Some(from), None, Some(by)) => {
                        let ((f, unit), (b, by_unit)) = (number_unit(from)?, number_unit(by)?);
                        if unit != by_unit {
                            return None;
                        }
                        vec![from.trim().to_owned(), format!("{}{unit}", f + b)]
                    }
                    // A color `by` alone adds its channels to the underlying color, from none.
                    (None, None, Some(by)) if color_property => {
                        parse_rgba(by)?;
                        additive = true;
                        vec!["rgba(0, 0, 0, 0)".to_owned(), by.trim().to_owned()]
                    }
                    // `by` alone on `d`: add to the underlying path from an all-zero path with matching commands.
                    (None, None, Some(by)) if property == "d" => {
                        let base_attr = dom.get_attribute(target, "d").ok().flatten()?;
                        let base_trimmed = base_attr.trim();
                        if base_trimmed.is_empty() || base_trimmed.eq_ignore_ascii_case("none") {
                            return None;
                        }
                        let base_segs = pyro_dom::svg_geometry::parse_path_data(base_trimmed);
                        let segs = pyro_dom::svg_geometry::parse_path_data(by);
                        if segs.is_empty()
                            || base_segs.len() != segs.len()
                            || base_segs.iter().zip(&segs).any(|(a, b)| a.cmd != b.cmd)
                        {
                            return None;
                        }
                        let mut zero = String::new();
                        for seg in &segs {
                            if !zero.is_empty() {
                                zero.push(' ');
                            }
                            zero.push(seg.cmd);
                            for _ in 0..seg.values.len() {
                                zero.push_str(" 0");
                            }
                        }
                        additive = true;
                        vec![format!("path(\"{zero}\")"), normalize_css_val(by.trim().to_owned())]
                    }
                    // `by` alone adds to the underlying value, from zero.
                    (None, None, Some(by)) => {
                        let (_, unit) = number_unit(by)?;
                        additive = true;
                        vec![format!("0{unit}"), by.trim().to_owned()]
                    }
                    _ => return None,
                },
            };
            if values.is_empty() {
                return None;
            }
            let colors = if color_property {
                let parsed: Vec<Option<[f64; 4]>> = values.iter().map(|v| parse_rgba(v)).collect();
                if parsed.iter().all(Option::is_some) {
                    Some(parsed.into_iter().flatten().collect::<Vec<[f64; 4]>>())
                } else {
                    // A value that is no color at all (`gr   een`) makes the animation invalid: the
                    // property keeps its value (WPT `svgcolor-animation-invalid-value-1`). A color this
                    // reading does not take (`currentcolor`, `oklch()`) goes to the CSS path.
                    if values.iter().zip(&parsed).any(|(v, p)| p.is_none() && pyro_dom::stylo::declarations::normalized_value(property, v).is_none()) {
                        return None;
                    }
                    None
                }
            } else {
                None
            };
            let n = values.len();
            // Evenly spaced without `keyTimes`: `n` intervals of one value each when
            // discrete, `n - 1` between the values otherwise.
            let key_times = match attr("keyTimes") {
                Some(list) => {
                    // (One trailing empty item is allowed: `"0;1;"`.)
                    let times = parse_number_list(list)?;
                    // An invalid list disables the animation (SVG's error handling).
                    let ordered = times.windows(2).all(|w| w[0] <= w[1]);
                    let bounded = times.iter().all(|t| (0.0..=1.0).contains(t));
                    let ends = times.first() == Some(&0.0) && (discrete || times.last() == Some(&1.0));
                    if times.len() != n || !ordered || !bounded || !ends {
                        return None;
                    }
                    times
                }
                None if discrete => (0..n).map(|i| i as f64 / n as f64).collect(),
                None => (0..n).map(|i| if n == 1 { 0.0 } else { i as f64 / (n - 1) as f64 }).collect(),
            };
            let key_splines = match (mode, attr("keySplines")) {
                ("spline", Some(list)) => {
                    let splines = parse_key_splines(list)?;
                    if splines.len() + 1 != n {
                        return None;
                    }
                    Some(splines.iter().map(|p| format!("cubic-bezier({}, {}, {}, {})", p[0], p[1], p[2], p[3])).collect::<Vec<String>>())
                }
                ("spline", None) => return None,
                _ => None,
            };
            Some(Css { values, key_times, key_splines, discrete, additive, colors })
        })()
    };
    // SMIL 3.6.5: no `dur` is an indefinite simple duration, the function stays at its first value
    // (Chrome: `values="100"` without `dur` is 100, `from="50" to="100"` is 50).
    let dur_ms = match attr("dur").map(str::trim) {
        None | Some("indefinite") => f64::INFINITY,
        Some(text) => clock_ms(text).filter(|d| *d > 0.0)?,
    };
    // (An invalid `repeatCount` disables the animation's values; its timing is the element's.)
    active_duration(dom, id, dur_ms)?;
    let freeze = attr("fill").map(str::trim) == Some("freeze");

    let mut valid = kind != Kind::Set || attr("to").is_some();
    let calc = match mode {
        "discrete" => CalcMode::Discrete,
        "paced" => CalcMode::Paced,
        "spline" => CalcMode::Spline,
        _ => CalcMode::Linear,
    };
    let values = attr("values").map(|list| {
        let mut parts: Vec<String> = list.split(';').map(|v| v.trim().to_owned()).collect();
        if parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
        parts
    });
    if values.as_ref().is_some_and(|v| v.is_empty()) {
        valid = false;
    }
    let key_times = match attr("keyTimes") {
        Some(list) => match parse_number_list(list) {
            Some(t) if t.windows(2).all(|w| w[0] <= w[1]) && t.iter().all(|x| (0.0..=1.0).contains(x)) => Some(t),
            _ => {
                valid = false;
                None
            }
        },
        None => None,
    };
    let key_splines = match attr("keySplines").map(parse_key_splines) {
        Some(Some(splines)) => Some(splines),
        Some(None) => {
            if calc == CalcMode::Spline {
                valid = false;
            }
            None
        }
        None => None,
    };
    if calc == CalcMode::Spline && key_splines.is_none() {
        valid = false;
    }
    let text = |name: &str| attr(name).map(|v| v.trim().to_owned());
    Some(Animate {
        target,
        property: property.to_owned(),
        kind,
        css,
        timed: 0,
        dur_ms,
        freeze,
        calc,
        additive_sum: attr("additive").map(str::trim) == Some("sum"),
        accumulate_sum: attr("accumulate").map(str::trim) == Some("sum"),
        values,
        from: text("from"),
        to: text("to"),
        by: text("by"),
        key_times,
        key_splines,
        transform_type: attr("type").map_or("translate", str::trim).to_owned(),
        valid,
    })
}

/// How `<animateMotion rotate>` turns the element.
#[derive(Clone, Copy, PartialEq)]
enum Rotate {
    /// The element's x axis follows the path's direction.
    Auto,
    /// As `Auto`, turned half way round.
    AutoReverse,
    /// A fixed angle in degrees (the default, 0).
    Angle(f64),
}

/// Where an `<animateMotion>` moves its target along.
enum Track {
    /// `path` or `<mpath>`: a position is a distance along it.
    Path(pyro_dom::svg_geometry::MotionPath),
    /// `values`, `from`/`to`/`by`: the positions to move between.
    Points(Vec<(f64, f64)>),
}

/// One `<animateMotion>` element as its attributes describe it (SVG 2, "animateMotion"): the
/// supplemental transform it gives its target at the current SMIL time is a translation to the
/// position on its track, turned by `rotate`.
pub(crate) struct Motion {
    target: NodeId,
    /// The element's timing, an index into [`Read::timed`].
    timed: usize,
    dur_ms: f64,
    freeze: bool,
    calc: CalcMode,
    /// `additive="sum"`, or `by` alone: the motion adds to the one below it.
    additive: bool,
    accumulate: bool,
    rotate: Rotate,
    track: Track,
    /// The element referenced by an `<mpath>` child, if any (for re-evaluating animated paths).
    mpath_target: Option<NodeId>,
    /// A path animation: each key time's distance along the path, as a fraction of its length.
    key_points: Option<Vec<f64>>,
    /// Each position's time (a fraction of the simple duration).
    key_times: Option<Vec<f64>>,
    key_splines: Option<Vec<[f64; 4]>>,
}

/// A point `x,y` (SVG's `animateMotion` `from`, `to`, `by` and `values` items): two numbers and
/// nothing after them.
fn parse_point(text: &str) -> Option<(f64, f64)> {
    let numbers: Vec<f64> = text
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .map(|t| t.parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect::<Option<_>>()?;
    match numbers[..] {
        [x, y] => Some((x, y)),
        _ => None,
    }
}

/// `animateMotion` element `id`; `None` where its attributes make it have no effect (a motion path
/// that does not parse or an `<mpath>` that names nothing, a `keyTimes`, `keyPoints` or `keySplines`
/// that does not fit, a value that is not a point).
fn read_motion(dom: &Dom, doc: NodeId, id: NodeId) -> Option<Motion> {
    let attr = |name: &str| dom.get_attribute(id, name).ok().flatten();
    let target = target_of(dom, doc, id)?;
    let dur_ms = match attr("dur").map(str::trim) {
        Some(text) => clock_ms(text).filter(|d| *d > 0.0).unwrap_or(f64::INFINITY),
        None => f64::INFINITY,
    };
    // (An invalid `repeatCount` disables the animation's values; its timing is the element's.)
    active_duration(dom, id, dur_ms)?;
    let freeze = attr("fill").map(str::trim) == Some("freeze");
    // The default of `animateMotion` is `paced`; along a path that is the path's length, as `linear`.
    let calc = match attr("calcMode").map(str::trim) {
        Some("discrete") => CalcMode::Discrete,
        Some("linear") => CalcMode::Linear,
        Some("spline") => CalcMode::Spline,
        _ => CalcMode::Paced,
    };
    let rotate = match attr("rotate").map(str::trim) {
        Some("auto") => Rotate::Auto,
        Some("auto-reverse") => Rotate::AutoReverse,
        Some(angle) => Rotate::Angle(angle.parse::<f64>().ok().filter(|a| a.is_finite()).unwrap_or(0.0)),
        None => Rotate::Angle(0.0),
    };
    // The path of an `<mpath>` child wins over `path`, which wins over the values.
    let mpath = dom.element_children(id).ok()?.find(|c| dom.element(*c).is_ok_and(|e| e.name.ns == ns!(svg) && &*e.name.local == "mpath"));
    let mut by_only = false;
    let mut mpath_target = None;
    let track = if let Some(mpath) = mpath {
        let href = dom
            .get_attribute_qualified(mpath, "href")
            .ok()
            .flatten()
            .or_else(|| dom.get_attribute_qualified(mpath, "xlink:href").ok().flatten());
        let referenced = href.and_then(|h| dom.get_element_by_id(doc, h.trim().strip_prefix('#')?).ok().flatten())?;
        mpath_target = Some(referenced);
        Track::Path(pyro_dom::svg_geometry::MotionPath::of_element(dom, referenced)?)
    } else if let Some(data) = attr("path") {
        Track::Path(pyro_dom::svg_geometry::MotionPath::parse(data)?)
    } else if let Some(list) = attr("values") {
        let mut parts: Vec<&str> = list.split(';').map(str::trim).collect();
        if parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
        let points: Vec<(f64, f64)> = parts.into_iter().map(parse_point).collect::<Option<_>>()?;
        if points.is_empty() {
            return None;
        }
        Track::Points(points)
    } else {
        // (The motion path's own start is the origin: a `to` or `by` animation starts there.)
        Track::Points(match (attr("from"), attr("to"), attr("by")) {
            (Some(from), Some(to), _) => vec![parse_point(from)?, parse_point(to)?],
            (Some(from), None, Some(by)) => {
                let (from, by) = (parse_point(from)?, parse_point(by)?);
                vec![from, (from.0 + by.0, from.1 + by.1)]
            }
            (None, Some(to), _) => vec![(0.0, 0.0), parse_point(to)?],
            (None, None, Some(by)) => {
                by_only = true;
                vec![(0.0, 0.0), parse_point(by)?]
            }
            _ => return None,
        })
    };
    let discrete = calc == CalcMode::Discrete;
    // `keyPoints` (a path's, one trailing `;` allowed) say how far along the path each key time is.
    let key_points = match (&track, attr("keyPoints")) {
        (Track::Path(_), Some(list)) => {
            let points = parse_number_list(list)?;
            if points.is_empty() || !points.iter().all(|p| (0.0..=1.0).contains(p)) {
                return None;
            }
            Some(points)
        }
        _ => None,
    };
    // The positions the key times are for: a path's key points (without them its end points when
    // discrete, else the whole path: from 0 to 1), the values.
    let count = match (&track, &key_points) {
        (_, Some(points)) => points.len(),
        (Track::Path(path), None) if discrete => path.points().len(),
        (Track::Path(_), None) => 2,
        (Track::Points(points), None) => points.len(),
    };
    let key_times = match attr("keyTimes") {
        // (A path without key points and not discrete is the whole path: no key times to fit.)
        Some(_) if matches!(track, Track::Path(_)) && key_points.is_none() && !discrete => None,
        Some(list) => {
            let times = parse_number_list(list)?;
            let ordered = times.windows(2).all(|w| w[0] <= w[1]) && times.iter().all(|t| (0.0..=1.0).contains(t));
            // The first is 0 and, unless discrete, the last 1 (SMIL 3.2.3; WPT `animateMotion-spline-invalid-keyTimes`).
            let ends = times.first() == Some(&0.0) && (discrete || times.last() == Some(&1.0));
            if times.len() != count || !ordered || !ends {
                return None;
            }
            Some(times)
        }
        None => None,
    };
    // `keyPoints` need `keyTimes` for as many.
    if key_points.is_some() && key_times.is_none() {
        return None;
    }
    let key_splines = match (calc, attr("keySplines")) {
        (CalcMode::Spline, Some(list)) => {
            let splines = parse_key_splines(list)?;
            if splines.len() + 1 != count {
                return None;
            }
            Some(splines)
        }
        (CalcMode::Spline, None) => return None,
        _ => None,
    };
    Some(Motion {
        target,
        timed: 0,
        dur_ms,
        freeze,
        calc,
        additive: by_only || attr("additive").map(str::trim) == Some("sum"),
        accumulate: attr("accumulate").map(str::trim) == Some("sum"),
        rotate,
        track,
        mpath_target,
        key_points,
        key_times,
        key_splines,
    })
}

/// The interval of `times` that `progress` is in, and how far through it (eased by the interval's
/// `splines` entry).
fn motion_interval(times: &[f64], splines: Option<&[[f64; 4]]>, progress: f64) -> (usize, f64) {
    let i = times.iter().rposition(|t| *t <= progress).unwrap_or(0).min(times.len().saturating_sub(2));
    let span = times.get(i + 1).map_or(0.0, |next| next - times[i]);
    let local = if span > 0.0 { ((progress - times[i]) / span).clamp(0.0, 1.0) } else { 1.0 };
    match splines.and_then(|s| s.get(i)) {
        Some(p) => (i, spline(p, local)),
        None => (i, local),
    }
}

impl Motion {
    /// The position on the track at `progress` of the simple duration, and the direction (degrees) of
    /// the motion there.
    fn position(&self, progress: f64) -> (f64, f64, f64) {
        let discrete = self.calc == CalcMode::Discrete;
        let splines = self.key_splines.as_deref();
        match &self.track {
            Track::Path(path) => {
                if discrete {
                    // The value whose time came last: one of the key points, else of the path's end points.
                    let count = self.key_points.as_ref().map_or_else(|| path.points().len(), Vec::len);
                    let i = match &self.key_times {
                        Some(times) => times.iter().rposition(|t| *t <= progress).unwrap_or(0),
                        None => ((progress * count as f64).floor() as usize).min(count.saturating_sub(1)),
                    };
                    return match &self.key_points {
                        Some(points) => path.at(points[i.min(points.len() - 1)]),
                        None => {
                            let (x, y) = path.points()[i.min(count - 1)];
                            (x, y, 0.0)
                        }
                    };
                }
                match (&self.key_points, &self.key_times) {
                    (Some(points), Some(times)) => {
                        let (i, local) = motion_interval(times, splines, progress);
                        let (from, to) = (points[i], points.get(i + 1).copied().unwrap_or(points[i]));
                        path.at(from + (to - from) * local)
                    }
                    // (The whole path, from its start to its end, over the simple duration.)
                    _ => path.at(match splines {
                        Some(_) => motion_interval(&[0.0, 1.0], splines, progress).1,
                        None => progress,
                    }),
                }
            }
            Track::Points(points) => {
                let n = points.len();
                if n == 1 {
                    return (points[0].0, points[0].1, 0.0);
                }
                if discrete {
                    let i = match &self.key_times {
                        Some(times) => times.iter().rposition(|t| *t <= progress).unwrap_or(0),
                        None => ((progress * n as f64).floor() as usize).min(n - 1),
                    };
                    return (points[i].0, points[i].1, 0.0);
                }
                let times: Vec<f64> = match &self.key_times {
                    Some(times) => times.clone(),
                    None if self.calc == CalcMode::Paced => {
                        let distances: Vec<f64> = points.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).collect();
                        let total: f64 = distances.iter().sum();
                        if total > 0.0 {
                            let mut at = 0.0;
                            let mut times = vec![0.0];
                            for step in distances {
                                at += step;
                                times.push(at / total);
                            }
                            times
                        } else {
                            (0..n).map(|i| i as f64 / (n - 1) as f64).collect()
                        }
                    }
                    None => (0..n).map(|i| i as f64 / (n - 1) as f64).collect(),
                };
                let (i, local) = motion_interval(&times, splines, progress);
                let (a, b) = (points[i], points[(i + 1).min(n - 1)]);
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let direction = if dx.hypot(dy) < 1e-9 { 0.0 } else { dy.atan2(dx).to_degrees() };
                (a.0 + dx * local, a.1 + dy * local, direction)
            }
        }
    }

    /// The supplemental transform at `progress` of iteration `iteration` (0-based): the translation
    /// to the position (plus, with `accumulate="sum"`, the end position once per earlier repeat)
    /// times the rotation.
    fn matrix(&self, progress: f64, iteration: f64) -> [f64; 6] {
        let (mut x, mut y, direction) = self.position(progress);
        if self.accumulate && iteration > 0.0 {
            let (end_x, end_y, _) = self.position(1.0);
            x += end_x * iteration;
            y += end_y * iteration;
        }
        let angle = match self.rotate {
            Rotate::Auto => direction,
            Rotate::AutoReverse => direction + 180.0,
            Rotate::Angle(angle) => angle,
        };
        if angle == 0.0 {
            return [1.0, 0.0, 0.0, 1.0, x, y];
        }
        let (sin, cos) = angle.to_radians().sin_cos();
        [cos, sin, -sin, cos, x, y]
    }
}

/// What SMIL animation changes in the geometry of the document's elements at its current time, for
/// `getBBox()`, `getCTM()` and `getScreenCTM()` ([`pyro_dom::svg_geometry::Animated`]).
#[derive(Default)]
pub(crate) struct Geometry {
    /// The supplemental motion transform of each element an `<animateMotion>` moves.
    motion: HashMap<NodeId, [f64; 6]>,
}

impl pyro_dom::svg_geometry::Animated for Geometry {
    fn motion(&self, el: NodeId) -> Option<[f64; 6]> {
        self.motion.get(&el).copied()
    }
}

/// The animated geometry of the document at its current SMIL time. Takes no borrow of the DOM or the
/// layout that outlives it: call it before borrowing them.
pub(crate) fn geometry(page: &PageDom) -> Geometry {
    let mut geometry = Geometry::default();
    let Ok(dom) = page.dom.try_borrow() else { return geometry };
    let cache = &page.animation_events.smil;
    let Some(animations) = cache.animations(&dom, page.document()) else { return geometry };
    let now_ms = page.timeline_now_ms();
    let intervals = cache.intervals(&animations);
    // The sandwich: the motions begun later lie on top of the earlier ones (a stable sort keeps the
    // document order of those that began together).
    let mut found: Vec<(f64, NodeId, [f64; 6], bool)> = Vec::new();
    for m in animations.motions.iter() {
        let Some(time) = svg_time(page, outermost_svg(&dom, m.target), now_ms) else { continue };
        let Some((progress, iteration, begin)) = simple_state(m.dur_ms, m.freeze, time, &intervals[m.timed]) else { continue };
        if dom.is_alive(m.target) {
            found.push((begin, m.target, m.matrix(progress, iteration), m.additive));
        }
    }
    found.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, target, matrix, additive) in found {
        let next = match geometry.motion.get(&target) {
            Some(under) if additive => pyro_dom::svg_geometry::multiply(*under, matrix),
            _ => matrix,
        };
        geometry.motion.insert(target, next);
    }
    geometry
}

/// Properties whose values are keywords: they do not interpolate, so SMIL animates them as
/// `calcMode="discrete"` however `calcMode` says (SVG Animations 3.2: a type that cannot interpolate).
fn is_keyword_property(name: &str) -> bool {
    matches!(
        name,
        "visibility"
            | "display"
            | "fill-rule"
            | "clip-rule"
            | "text-anchor"
            | "pointer-events"
            | "shape-rendering"
            | "text-rendering"
            | "image-rendering"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "paint-order"
            | "color-interpolation"
            | "color-interpolation-filters"
            | "overflow"
            | "direction"
            | "writing-mode"
    )
}

/// The CSS properties whose value is a `<color>` (or a paint) that SMIL mixes by channel.
fn is_smil_color_property(name: &str) -> bool {
    matches!(name, "fill" | "stroke" | "color" | "stop-color" | "flood-color" | "lighting-color")
}

/// SVG presentation properties that accept unitless user-unit lengths in SMIL attributes
/// (which must carry `px` when emitted as CSS declarations in standards mode).
fn is_smil_length_property(name: &str) -> bool {
    matches!(
        name,
        "x" | "y"
            | "width"
            | "height"
            | "rx"
            | "ry"
            | "cx"
            | "cy"
            | "r"
            | "stroke-width"
            | "stroke-dashoffset"
            | "path-length"
            | "font-size"
            | "letter-spacing"
            | "word-spacing"
    )
}

/// `text` as sRGB channels `[r, g, b, a]` (r, g, b 0..=255, a 0..=1); `None` for what is not a plain
/// sRGB color (`currentcolor`, `oklch()`, a paint server).
fn parse_rgba(text: &str) -> Option<[f64; 4]> {
    let css = pyro_dom::computed::serialize_color(text.trim(), &mut || None)?;
    let inner = css.strip_prefix("rgba(").or_else(|| css.strip_prefix("rgb("))?.strip_suffix(')')?;
    let mut parts = inner.split(',').map(|p| p.trim().parse::<f64>().ok().filter(|v| v.is_finite()));
    let (r, g, b) = (parts.next()??, parts.next()??, parts.next()??);
    let a = match parts.next() {
        Some(a) => a?,
        None => 1.0,
    };
    parts.next().is_none().then_some([r, g, b, a])
}

fn rgba_text(c: &[f64; 4]) -> String {
    format!("rgba({}, {}, {}, {})", c[0], c[1], c[2], c[3])
}

/// The sum of two colors by channel, clamped (SMIL `by` and `additive="sum"` on a color).
fn add_rgba(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [(a[0] + b[0]).min(255.0), (a[1] + b[1]).min(255.0), (a[2] + b[2]).min(255.0), (a[3] + b[3]).min(1.0)]
}

/// The color the animation of `a` adds to: the target's attribute, else the property's initial color.
fn underlying_color(dom: &Dom, a: &Animate) -> [f64; 4] {
    underlying_color_for(dom, a.target, &a.property)
}

fn underlying_color_for(dom: &Dom, target: NodeId, property: &str) -> [f64; 4] {
    dom.get_attribute(target, property).ok().flatten().and_then(parse_rgba).unwrap_or(match property {
        "stroke" => [0.0, 0.0, 0.0, 0.0],
        _ => [0.0, 0.0, 0.0, 1.0],
    })
}

/// The color of the animation function at `progress`: the value whose time came last when discrete,
/// else the channels between the two values around it (`splines`: each interval's easing).
fn sample_colors(colors: &[[f64; 4]], times: &[f64], splines: Option<&[[f64; 4]]>, discrete: bool, progress: f64) -> [f64; 4] {
    let n = colors.len();
    let at = times.iter().rposition(|t| *t <= progress).unwrap_or(0);
    if discrete || n == 1 {
        return colors[at.min(n - 1)];
    }
    let i = at.min(n - 2);
    let span = times[i + 1] - times[i];
    let mut local = if span > 0.0 { ((progress - times[i]) / span).clamp(0.0, 1.0) } else { 1.0 };
    if let Some(p) = splines.and_then(|s| s.get(i)) {
        local = spline(p, local);
    }
    let mix = |k: usize| colors[i][k] + (colors[i + 1][k] - colors[i][k]) * local;
    [mix(0), mix(1), mix(2), mix(3)]
}

/// `10px` as `(10, "px")`: a number and its unit (`None` for any other text).
fn number_unit(text: &str) -> Option<(f64, &str)> {
    let text = text.trim();
    let end = text.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let number = number.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    unit.chars().all(|c| c.is_ascii_alphabetic() || c == '%').then_some((number, unit))
}

/// A SMIL clock value in ms: `hh:mm:ss.f`, `mm:ss.f`, or a count with `h`,
/// `min`, `s` or `ms` (seconds without one).
fn clock_ms(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.contains(':') {
        // SMIL 3 "clock values": `Hours ":" Minutes ":" Seconds` or `Minutes ":" Seconds`, hours any
        // number of digits, minutes and seconds two digits below 60, a fraction one digit or more.
        let (sign, body) = match text.as_bytes().first() {
            Some(b'-') => (-1.0, &text[1..]),
            Some(b'+') => (1.0, &text[1..]),
            _ => (1.0, text),
        };
        let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        let sexagesimal = |p: &str| p.len() == 2 && digits(p) && p.parse::<f64>().is_ok_and(|v| v < 60.0);
        let seconds = |p: &str| -> Option<f64> {
            let (whole, fraction) = match p.split_once('.') {
                Some((whole, fraction)) => (whole, Some(fraction)),
                None => (p, None),
            };
            (sexagesimal(whole) && fraction.is_none_or(digits)).then(|| p.parse().ok()).flatten()
        };
        let parts: Vec<&str> = body.split(':').collect();
        let total = match parts.as_slice() {
            [h, m, sec] if digits(*h) && sexagesimal(*m) => h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0 + seconds(*sec)?,
            [m, sec] if sexagesimal(*m) => m.parse::<f64>().ok()? * 60.0 + seconds(*sec)?,
            _ => return None,
        };
        return Some(sign * total * 1000.0);
    }
    let (count, scale) = if let Some(c) = text.strip_suffix("ms") {
        (c, 1.0)
    } else if let Some(c) = text.strip_suffix("min") {
        (c, 60_000.0)
    } else if let Some(c) = text.strip_suffix('h') {
        (c, 3_600_000.0)
    } else if let Some(c) = text.strip_suffix('s') {
        (c, 1000.0)
    } else {
        (text, 1000.0)
    };
    let count: f64 = count.trim().parse().ok()?;
    count.is_finite().then_some(count * scale)
}

/// Each `<animate>` of a CSS property in effect at page time `now`, in document order:
/// `visit(target, effect)`. Returns whether a value moves with time (one
/// running, or one yet to begin). `now` `None`: settled, as Playwright's
/// `animations: "disabled"` leaves CSS animations (a finite one at its end,
/// so only one that freezes shows; an infinite one gone).
pub(crate) fn walk(page: &PageDom, now: Option<f64>, visit: &mut dyn FnMut(NodeId, Effect)) -> bool {
    let Ok(dom) = page.dom.try_borrow() else { return false };
    let cache = &page.animation_events.smil;
    let Some(animations) = cache.animations(&dom, page.document()) else { return false };
    let intervals = cache.intervals(&animations);
    let mut moving = false;
    // The color each target's property has reached so far, for additive color animations to sum onto.
    let mut stacked: HashMap<(NodeId, String), [f64; 4]> = HashMap::new();
    let mut active_animates: Vec<(f64, f64, f64, &Animate, &Css)> = Vec::new();
    for a in animations.animates.iter() {
        let Some(css) = a.css.as_ref() else { continue };
        let svg = outermost_svg(&dom, a.target);
        let time = match now {
            Some(now) => match svg_time(page, svg, now) {
                Some(time) => Some(time),
                None => {
                    moving = true;
                    continue;
                }
            },
            None => None,
        };
        let paused = seek_of(page, svg).paused_ms.is_some();
        let ivs = &intervals[a.timed];
        // The simple time's fraction.
        let (progress, iteration, begin) = match time {
            None => match ivs.last() {
                Some(last) if last.end.is_finite() && a.freeze => {
                    let (p, it) = a.end_state(last.end - last.begin);
                    (p, it, last.begin)
                }
                // (A `set` without `dur` holds its value.)
                Some(last) if a.kind == Kind::Set && !a.dur_ms.is_finite() => (0.0, 0.0, last.begin),
                _ => continue,
            },
            Some(time) => {
                // An interval yet to begin: the value moves.
                if ivs.iter().any(|i| i.begin > time) {
                    moving |= !paused;
                }
                // (A value that does not change over its simple duration does not move.)
                if ivs.iter().any(|i| i.begin <= time && time < i.end) && a.dur_ms.is_finite() {
                    moving |= !paused;
                }
                match a.simple_state(time, ivs) {
                    Some((progress, iteration, begin)) => (progress, iteration, begin),
                    None => continue,
                }
            }
        };
        active_animates.push((begin, progress, iteration, a, css));
    }
    // SMIL sandwich order: sort by begin time, preserving document order for equal begin times.
    active_animates.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_begin, progress, iteration, a, css) in active_animates {
        let to_only = a.values.is_none() && a.from.is_none() && a.by.is_none();
        if a.property == "d"
            && (css.additive || (a.additive_sum && a.kind != Kind::Set))
            && css.values.iter().all(|v| v == "none")
        {
            continue;
        }
        let declaration = |v: &str| format!("{}: {}", a.property, v);
        let effect = |frames: Vec<TextKeyframe>, progress: f64| Effect {
            keyframes: Keyframes::Text(Arc::new(TextKeyframes { frames })),
            progress,
            before: false,
            easing: None,
            // `additive="sum"`: the values add to the value below (Web Animations' `add`).
            // (A color is summed here, by channel, over its attribute: see `colors`.)
            composite: if css.colors.is_none() && (css.additive || (a.additive_sum && a.kind != Kind::Set)) { Composite::Add } else { Composite::Replace },
            iteration_accumulate: if css.colors.is_none() && a.accumulate_sum && a.kind != Kind::Set && !to_only {
                iteration as u64
            } else {
                0
            },
            timeline: None,
        };
        let constant = |v: &str| {
            let frame = |offset| TextKeyframe { offset, easing: None, composite: None, declarations: declaration(v), attr_tainted: false };
            effect(vec![frame(0.0), frame(1.0)], 0.0)
        };
        let e = if let Some(colors) = css.colors.as_ref() {
            let splines = a.key_splines.as_deref().filter(|_| css.key_splines.is_some());
            let mut rgba = sample_colors(colors, &css.key_times, splines, css.discrete, progress);
            // An additive animation sums with what is below it: the animations before it of the
            // same target and property (in full precision, WPT `additive-color-precision-animation`),
            // else the attribute.
            let key = (a.target, a.property.clone());
            if css.additive || (a.additive_sum && a.kind != Kind::Set) {
                let under = stacked.get(&key).copied().unwrap_or_else(|| underlying_color(&dom, a));
                rgba = add_rgba(under, rgba);
            }
            stacked.insert(key, rgba);
            constant(&rgba_text(&rgba))
        } else if css.discrete || css.values.len() == 1 {
            // The value whose time came last.
            let i = css.key_times.iter().rposition(|t| *t <= progress).unwrap_or(0);
            constant(&css.values[i])
        } else {
            let frames = css
                .values
                .iter()
                .zip(&css.key_times)
                .enumerate()
                .map(|(i, (v, t))| TextKeyframe {
                    offset: *t,
                    easing: css.key_splines.as_ref().and_then(|s| s.get(i).cloned()),
                    composite: None,
                    declarations: declaration(v),
                    attr_tainted: false,
                })
                .collect();
            effect(frames, progress)
        };
        if dom.is_alive(a.target) {
            visit(a.target, e);
        }
    }
    // `<animateMotion>` applies a supplemental transform matrix onto its target element.
    let mut motion_found: Vec<(f64, NodeId, [f64; 6], bool)> = Vec::new();
    for m in animations.motions.iter() {
        let svg = outermost_svg(&dom, m.target);
        let time = match now {
            Some(now) => match svg_time(page, svg, now) {
                Some(time) => Some(time),
                None => {
                    moving = true;
                    continue;
                }
            },
            None => None,
        };
        let paused = seek_of(page, svg).paused_ms.is_some();
        let ivs = &intervals[m.timed];
        let (progress, iteration, begin) = match time {
            None => match ivs.last() {
                Some(last) if last.end.is_finite() && m.freeze => {
                    let (p, it) = end_state(m.dur_ms, last.end - last.begin);
                    (p, it, last.begin)
                }
                _ => continue,
            },
            Some(time) => {
                if ivs.iter().any(|i| i.begin > time) {
                    moving |= !paused;
                }
                if ivs.iter().any(|i| i.begin <= time && time < i.end) && m.dur_ms.is_finite() {
                    moving |= !paused;
                }
                match simple_state(m.dur_ms, m.freeze, time, ivs) {
                    Some(state) => state,
                    None => continue,
                }
            }
        };
        if dom.is_alive(m.target) {
            // If `<mpath>` references an element whose geometry attributes are SMIL-animated
            // (e.g. `<line x2="500"><set attributeName="x2" to="0" .../></line>`), re-evaluate
            // the motion path with the animated geometry at `time`.
            let matrix = m
                .mpath_target
                .and_then(|ref_id| {
                    let t = time?;
                    animated_line_motion_matrix(&dom, &animations, &intervals, ref_id, t, m, progress, iteration)
                })
                .unwrap_or_else(|| m.matrix(progress, iteration));
            motion_found.push((begin, m.target, matrix, m.additive));
        }
    }
    motion_found.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut combined_motion: HashMap<NodeId, [f64; 6]> = HashMap::new();
    for (_, target, matrix, additive) in motion_found {
        let next = match combined_motion.get(&target) {
            Some(under) if additive => pyro_dom::svg_geometry::multiply(*under, matrix),
            _ => matrix,
        };
        combined_motion.insert(target, next);
    }
    for (target, [a, b, c, d, e, f]) in combined_motion {
        let decl = format!("transform: matrix({a}, {b}, {c}, {d}, {e}, {f})");
        let frame = |offset| TextKeyframe { offset, easing: None, composite: None, declarations: decl.clone(), attr_tainted: false };
        visit(
            target,
            Effect {
                keyframes: Keyframes::Text(Arc::new(TextKeyframes { frames: vec![frame(0.0), frame(1.0)] })),
                progress: 0.0,
                before: false,
                easing: None,
                composite: Composite::Add,
                iteration_accumulate: 0,
                timeline: None,
            },
        );
    }
    moving
}

/// Re-evaluates `<animateMotion>` along an `<mpath>` referencing a `<line>` whose coordinates
/// (`x1`/`y1`/`x2`/`y2`) are actively animated by SMIL at `time`.
fn animated_line_motion_matrix(
    dom: &Dom,
    animations: &Read,
    intervals: &[Vec<Interval>],
    ref_id: NodeId,
    time: f64,
    m: &Motion,
    progress: f64,
    iteration: f64,
) -> Option<[f64; 6]> {
    let e = dom.element(ref_id).ok()?;
    if e.name.ns != ns!(svg) || &*e.name.local != "line" {
        return None;
    }
    let has_anim = animations.animates.iter().any(|a| a.target == ref_id && matches!(a.property.as_str(), "x1" | "y1" | "x2" | "y2"));
    if !has_anim {
        return None;
    }
    let coord = |name: &str| -> f64 {
        let mut val = dom
            .get_attribute(ref_id, name)
            .ok()
            .flatten()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        for a in animations.animates.iter().filter(|a| a.target == ref_id && a.property == name) {
            let ivs = &intervals[a.timed];
            if let Some((p, _, _)) = a.simple_state(time, ivs) {
                if let Some(css) = &a.css {
                    let i = css.key_times.iter().rposition(|t| *t <= p).unwrap_or(0);
                    if let Some(v) = css.values.get(i).and_then(|s| s.trim().trim_end_matches("px").parse::<f64>().ok()) {
                        val = v;
                    }
                } else if let Some(raw) = a.to.as_deref().or_else(|| a.values.as_deref().and_then(|v| v.last().map(String::as_str))) {
                    if let Ok(v) = raw.trim().trim_end_matches("px").parse::<f64>() {
                        val = v;
                    }
                }
            }
        }
        val
    };
    let (x1, y1, x2, y2) = (coord("x1"), coord("y1"), coord("x2"), coord("y2"));
    let path = pyro_dom::svg_geometry::MotionPath::parse(&format!("M {x1} {y1} L {x2} {y2}"))?;
    let temp = Motion {
        target: m.target,
        timed: m.timed,
        dur_ms: m.dur_ms,
        freeze: m.freeze,
        calc: m.calc,
        additive: m.additive,
        accumulate: m.accumulate,
        rotate: m.rotate,
        track: Track::Path(path),
        mpath_target: m.mpath_target,
        key_points: m.key_points.clone(),
        key_times: m.key_times.clone(),
        key_splines: m.key_splines.clone(),
    };
    Some(temp.matrix(progress, iteration))
}

/// One value of an animation function, before it is parsed as the attribute's type.
#[derive(Clone)]
pub(crate) enum Src {
    /// The underlying value (a `to` animation starts there).
    Underlying,
    /// The type's zero (a `by` animation starts there).
    Zero,
    Text(String),
    /// `from` plus `by`.
    Sum(String, String),
}

/// An animation in effect on an attribute at the current SMIL time: its animation function
/// (values, key times, easing), where in it the time is, and how it combines with the value below it.
#[derive(Clone)]
pub(crate) struct Contribution {
    values: Vec<Src>,
    /// Each value's time (a fraction of the simple duration); `None` evenly spaced.
    key_times: Option<Vec<f64>>,
    splines: Option<Vec<[f64; 4]>>,
    calc: CalcMode,
    progress: f64,
    iteration: f64,
    additive: bool,
    accumulate: bool,
    /// `<animateTransform type>`.
    transform_type: Option<String>,
    /// The values are a `values` list (not `from`/`to`/`by`).
    listed: bool,
}

/// The animations in effect on `attribute` of `target` at the document's current SMIL time, in
/// sandwich order (begin time, then document order); empty when none is.
pub(crate) fn animated(page: &PageDom, target: NodeId, attribute: &str) -> Vec<Contribution> {
    let Ok(dom) = page.dom.try_borrow() else { return Vec::new() };
    let cache = &page.animation_events.smil;
    let Some(animations) = cache.animations(&dom, page.document()) else { return Vec::new() };
    let Some(time) = svg_time(page, outermost_svg(&dom, target), page.timeline_now_ms()) else { return Vec::new() };
    let intervals = cache.intervals(&animations);
    let mut found: Vec<(f64, Contribution)> = Vec::new();
    for a in animations.animates.iter() {
        if a.target != target || a.property != attribute || !a.valid {
            continue;
        }
        let Some((progress, iteration, begin)) = a.simple_state(time, &intervals[a.timed]) else { continue };
        if !dom.is_alive(a.target) {
            continue;
        }
        if let Some(c) = contribution(a, progress, iteration) {
            found.push((begin, c));
        }
    }
    // A stable sort: animations that begin together stay in document order.
    found.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    found.into_iter().map(|(_, c)| c).collect()
}

/// SMIL 3.2: the animation function of `a`: `values`, else `from`/`to`, `from`/`by`, `to` or `by`.
fn contribution(a: &Animate, progress: f64, iteration: f64) -> Option<Contribution> {
    if a.kind == Kind::Set {
        // SVG Animations 4.3: `<set>` holds its `to` for the active duration (not additive).
        return Some(Contribution {
            values: vec![Src::Text(a.to.clone()?)],
            key_times: None,
            splines: None,
            calc: CalcMode::Discrete,
            progress,
            iteration,
            additive: false,
            accumulate: false,
            transform_type: None,
            listed: false,
        });
    }
    let (values, by_only, to_only): (Vec<Src>, bool, bool) = if let Some(list) = &a.values {
        (list.iter().cloned().map(Src::Text).collect(), false, false)
    } else {
        match (&a.from, &a.to, &a.by) {
            (Some(from), Some(to), _) => (vec![Src::Text(from.clone()), Src::Text(to.clone())], false, false),
            (Some(from), None, Some(by)) => (vec![Src::Text(from.clone()), Src::Sum(from.clone(), by.clone())], false, false),
            // (A transform list is not underlying a `to` animation: it starts at the type's zero.)
            (None, Some(to), _) => {
                let first = if a.kind == Kind::Transform { Src::Zero } else { Src::Underlying };
                (vec![first, Src::Text(to.clone())], false, true)
            }
            (None, None, Some(by)) => (vec![Src::Zero, Src::Text(by.clone())], true, false),
            _ => return None,
        }
    };
    let n = values.len();
    let key_times = match (&a.key_times, a.calc) {
        // `paced` ignores `keyTimes`.
        (_, CalcMode::Paced) | (None, _) => None,
        (Some(times), calc) => {
            let ends = times.first() == Some(&0.0) && (calc == CalcMode::Discrete || times.last() == Some(&1.0));
            if times.len() != n || !ends {
                return None;
            }
            Some(times.clone())
        }
    };
    let splines = match (&a.key_splines, a.calc) {
        (Some(splines), CalcMode::Spline) if splines.len() + 1 == n => Some(splines.clone()),
        (_, CalcMode::Spline) => return None,
        _ => None,
    };
    Some(Contribution {
        values,
        key_times,
        splines,
        calc: a.calc,
        progress,
        iteration,
        // `by` alone is additive by definition; a `to` animation is not (it starts at the underlying value).
        additive: (a.additive_sum && !to_only) || by_only,
        accumulate: a.accumulate_sum && !to_only,
        transform_type: (a.kind == Kind::Transform).then(|| a.transform_type.clone()),
        listed: a.values.is_some(),
    })
}

impl Contribution {
    /// Whether the animation adds to the value below it.
    pub(crate) fn additive(&self) -> bool {
        self.additive
    }

    /// `<animateTransform type>`; `None` for `<animate>`.
    pub(crate) fn transform_type(&self) -> Option<&str> {
        self.transform_type.as_deref()
    }
}

/// How the values of one attribute type are parsed and combined.
pub(crate) trait Space {
    type V: Clone;
    /// The value of `text` (`kind`: an `<animateTransform>`'s type); `None` when it is not one.
    fn parse(&self, text: &str, kind: Option<&str>) -> Option<Self::V>;
    /// `a` at `t` of the way to `b` (a type that does not interpolate takes `a` before the middle).
    fn lerp(&self, a: &Self::V, b: &Self::V, t: f64) -> Self::V;
    /// The sum of two values.
    fn add(&self, a: &Self::V, b: &Self::V) -> Self::V;
    fn scale(&self, a: &Self::V, k: f64) -> Self::V;
    /// The zero of the type of `like`.
    fn zero(&self, like: &Self::V) -> Self::V;
    /// The distance between two values (`calcMode="paced"`); `None` for a type without one.
    fn distance(&self, _a: &Self::V, _b: &Self::V) -> Option<f64> {
        None
    }
    /// Whether values of the type can be added at all (`additive="sum"`).
    fn additive(&self) -> bool {
        true
    }
    /// Whether values of the type interpolate; one that does not (a string, a keyword, a boolean) is
    /// animated as `calcMode="discrete"`: `n` values take `n` equal parts of the simple duration.
    fn interpolates(&self) -> bool {
        true
    }
    /// An additive animation's value on top of the underlying one.
    fn combine(&self, under: &Self::V, value: &Self::V) -> Self::V {
        self.add(under, value)
    }
}

/// The cubic Bezier easing of a `keySplines` entry at `x`.
fn spline(p: &[f64; 4], x: f64) -> f64 {
    let bezier = |a: f64, b: f64, s: f64| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if bezier(p[0], p[2], mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bezier(p[1], p[3], (lo + hi) / 2.0)
}

/// The value of the animation function of `c` at its time, over the `under`lying value; `None`
/// when a value does not parse as the type (the animation then has no effect).
pub(crate) fn evaluate<S: Space>(space: &S, c: &Contribution, under: &S::V) -> Option<S::V> {
    // A `by` animation (alone, or with `from`) of a type whose values do not add (a string, a
    // keyword, a boolean) has no effect (WPT svg/animations `non-additive-type-by-animation`).
    if !space.additive() && c.values.iter().any(|v| matches!(v, Src::Zero | Src::Sum(..))) {
        return None;
    }
    let kind = c.transform_type.as_deref();
    let parsed: Vec<Option<S::V>> = c
        .values
        .iter()
        .map(|src| match src {
            Src::Underlying => Some(under.clone()),
            Src::Zero => None,
            Src::Text(text) => space.parse(text, kind),
            Src::Sum(a, b) => {
                let (a, b) = (space.parse(a, kind)?, space.parse(b, kind)?);
                Some(space.add(&a, &b))
            }
        })
        .collect();
    let like = parsed.iter().flatten().next()?.clone();
    let mut values: Vec<S::V> = Vec::with_capacity(parsed.len());
    for (src, value) in c.values.iter().zip(parsed) {
        match (src, value) {
            (_, Some(v)) => values.push(v),
            (Src::Zero, None) => values.push(space.zero(&like)),
            (_, None) => return None,
        }
    }
    let n = values.len();
    let p = c.progress;
    let mut result = if n == 1 {
        values[0].clone()
    } else if c.calc == CalcMode::Discrete || !space.interpolates() {
        // The value whose time came last (`n` intervals of one value each without `keyTimes`).
        let i = match &c.key_times {
            Some(times) => times.iter().rposition(|t| *t <= p).unwrap_or(0),
            // A `from`/`to` of a type that does not interpolate (a boolean) flips after the middle:
            // Chrome has the first value at the middle itself (WPT `svgboolean-animation-1`).
            None if !c.listed && c.calc != CalcMode::Discrete && n == 2 => usize::from(p > 0.5),
            None => ((p * n as f64).floor() as usize).min(n - 1),
        };
        values[i].clone()
    } else {
        let times: Vec<f64> = match &c.key_times {
            Some(times) => times.clone(),
            None if c.calc == CalcMode::Paced => {
                let distances: Option<Vec<f64>> = values.windows(2).map(|w| space.distance(&w[0], &w[1])).collect();
                match distances {
                    Some(d) if d.iter().sum::<f64>() > 0.0 => {
                        let total: f64 = d.iter().sum();
                        let mut at = 0.0;
                        let mut times = vec![0.0];
                        for step in d {
                            at += step;
                            times.push(at / total);
                        }
                        times
                    }
                    _ => (0..n).map(|i| i as f64 / (n - 1) as f64).collect(),
                }
            }
            None => (0..n).map(|i| i as f64 / (n - 1) as f64).collect(),
        };
        let i = times.iter().rposition(|t| *t <= p).unwrap_or(0).min(n - 2);
        let span = times[i + 1] - times[i];
        let mut local = if span > 0.0 { ((p - times[i]) / span).clamp(0.0, 1.0) } else { 1.0 };
        if let Some(p) = c.splines.as_ref().and_then(|s| s.get(i)) {
            local = spline(p, local);
        }
        space.lerp(&values[i], &values[i + 1], local)
    };
    // SMIL 3.3.2: each repeat adds the last value of the function once more.
    if c.accumulate && c.iteration > 0.0 && space.additive() {
        let last = space.scale(&values[n - 1], c.iteration);
        result = space.add(&result, &last);
    }
    Some(result)
}

/// The animated value: the animations of `contributions` (in sandwich order) applied over `base`.
pub(crate) fn fold<S: Space>(space: &S, contributions: &[Contribution], base: S::V) -> S::V {
    let mut current = base;
    for c in contributions {
        if let Some(value) = evaluate(space, c, &current) {
            current = if c.additive && space.additive() { space.combine(&current, &value) } else { value };
        }
    }
    current
}

/// Repeats of one interval one [`pump`] dispatches at most.
const MAX_REPEAT_EVENTS: usize = 1000;

/// Plans a [`pump`] after `delay`, replacing the plan made before.
fn schedule_pump(page: &Rc<PageDom>, delay: Duration) {
    // (A page without an embedder runs its tasks at once: nothing to wait for.)
    if page.hooks().is_none() || page.is_disposed() {
        return;
    }
    let cache = &page.animation_events.smil;
    let plan = cache.plan.get().wrapping_add(1);
    cache.plan.set(plan);
    let weak = Rc::downgrade(page);
    let task: Box<dyn FnOnce()> = Box::new(move || {
        if let Some(page) = weak.upgrade() {
            if page.animation_events.smil.plan.get() == plan {
                pump(&page);
            }
        }
    });
    if delay.is_zero() {
        page.post_task(task);
    } else {
        page.post_delayed_task(delay, task);
    }
}

/// The document finished loading: its SMIL clock starts, and the elements that begin with it
/// dispatch `beginEvent`.
pub(crate) fn start(page: &Rc<PageDom>) {
    if page.dom.try_borrow().is_ok_and(|dom| dom.smil_seen()) {
        schedule_pump(page, Duration::ZERO);
    }
}

/// A listener or handler for `ty` was added to some target (`target.rs`): one for a timing event
/// makes the events due worth working out.
pub(crate) fn listener_added(page: &Rc<PageDom>, ty: &str) {
    if matches!(ty, "beginEvent" | "endEvent" | "repeatEvent") {
        start(page);
    }
}

/// Checkpoint after a task: a changed document (an animation element inserted, `begin`
/// mutated) is looked at again in a task of its own.
pub(crate) fn after_task(page: &Rc<PageDom>) {
    let cache = &page.animation_events.smil;
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        if !dom.smil_seen() || cache.pumped.get() == Some(dom.version_raw()) {
            return;
        }
    }
    if page.is_disposed() || page.timing().load_start.is_none() {
        return;
    }
    schedule_pump(page, Duration::ZERO);
}

/// The iteration (0-based) of an interval of animation element `timed` at `time`.
fn iteration_at(timed: &Timed, interval: &Interval, time: f64) -> u32 {
    if !timed.dur_ms.is_finite() {
        return 0;
    }
    (((time.min(interval.end) - interval.begin) / timed.dur_ms).floor().max(0.0)).min(u32::MAX as f64) as u32
}

/// What the move of the document's SMIL clock to `time` dispatches for animation element `timed`
/// with intervals `ivs`, given what it had dispatched (`st`, updated): `(event type, repeat number)`
/// in order. After a `seeking` move only the change of which interval is active dispatches: the
/// intervals skipped dispatch nothing, a repeat jumped over neither.
fn events_for(timed: &Timed, ivs: &[Interval], time: f64, seeking: bool, st: &mut Fired) -> Vec<(&'static str, u32)> {
    let mut due: Vec<(&'static str, u32)> = Vec::new();
    if seeking {
        match ivs.iter().rev().find(|i| i.begin <= time) {
            Some(iv) if st.begin == Some(iv.begin) => {
                if time < iv.end {
                    // Back inside an interval that ended: it begins again.
                    if st.ended {
                        due.push(("beginEvent", 0));
                        st.ended = false;
                    }
                    st.iteration = iteration_at(timed, iv, time);
                } else if !st.ended {
                    due.push(("endEvent", 0));
                    st.ended = true;
                }
            }
            Some(iv) => {
                if st.begin.is_some() && !st.ended {
                    due.push(("endEvent", 0));
                }
                if time < iv.end {
                    due.push(("beginEvent", 0));
                    *st = Fired { begin: Some(iv.begin), ended: false, iteration: iteration_at(timed, iv, time) };
                } else {
                    // Over without having been seen.
                    *st = Fired { begin: Some(iv.begin), ended: true, iteration: 0 };
                }
            }
            None => {
                if st.begin.is_some() && !st.ended {
                    due.push(("endEvent", 0));
                }
                *st = Fired::default();
            }
        }
        return due;
    }
    for iv in ivs.iter() {
        if iv.begin > time {
            break;
        }
        let seen = st.begin;
        match seen {
            // (Older than what was dispatched: its time passed.)
            Some(begun) if iv.begin < begun => continue,
            Some(begun) if iv.begin == begun => {}
            _ => {
                if st.begin.is_some() && !st.ended {
                    due.push(("endEvent", 0));
                }
                due.push(("beginEvent", 0));
                *st = Fired { begin: Some(iv.begin), ended: false, iteration: 0 };
            }
        }
        if timed.dur_ms.is_finite() {
            // The repeats before the end (none at it), up to now; skipped iterations coalesce into
            // one repeatEvent for the latest iteration reached.
            let mut last_repeat = None;
            for _ in 0..MAX_REPEAT_EVENTS {
                let next = st.iteration.saturating_add(1);
                let at = iv.begin + f64::from(next) * timed.dur_ms;
                if at >= iv.end || at > time || next == u32::MAX {
                    break;
                }
                last_repeat = Some(next);
                st.iteration = next;
            }
            if let Some(n) = last_repeat {
                due.push(("repeatEvent", n));
            }
        }
        if iv.end <= time && !st.ended {
            due.push(("endEvent", 0));
            st.ended = true;
        }
    }
    // The interval it had begun is gone (its `begin` was changed, or the instance removed).
    if let Some(begun) = st.begin {
        if !st.ended && !ivs.iter().any(|iv| iv.begin == begun) {
            due.push(("endEvent", 0));
            st.ended = true;
        }
    }
    due
}

/// Dispatches the `beginEvent`, `repeatEvent` and `endEvent` the document's SMIL time reached, and
/// plans the run at the next one. See [`events_for`].
pub(crate) fn pump(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    // (Handler attributes the parser made are installed before asking who listens.)
    crate::handlers::drain_inline(page);
    sync_classes(page);
    let cache = &page.animation_events.smil;
    let now_ms = page.timeline_now_ms();
    // The element, event type, repeat number, and SVG time of each event.
    let mut due: Vec<(NodeId, &'static str, u32, f64)> = Vec::new();
    let mut next_delay = f64::INFINITY;
    let observed;
    let read;
    {
        let Ok(dom) = page.dom.try_borrow() else {
            schedule_pump(page, Duration::from_millis(1));
            return;
        };
        let Some(found) = cache.animations(&dom, page.document()) else { return };
        read = found;
        cache.pumped.set(Some(dom.version()));
        // (Without a listener the events are consumed all the same: one added later hears what
        // happens from then on.)
        observed = read.has_events || ["beginEvent", "endEvent", "repeatEvent"].iter().any(|ty| dom.listens_for(ty));
        let seeking = cache.seeked.replace(false);
        let intervals = cache.intervals(&read);
        let mut fired = cache.fired.borrow_mut();
        // An element that left the document starts afresh when it is inserted again.
        if fired.len() > read.timed.len() {
            fired.retain(|node, _| read.timed.iter().any(|t| t.node == *node));
        }
        for (i, timed) in read.timed.iter().enumerate() {
            let ivs = &intervals[i];
            if !dom.is_alive(timed.node) {
                continue;
            }
            let svg = outermost_svg(&dom, timed.node);
            let Some(time) = svg_time(page, svg, now_ms) else { continue };
            let unpaused = seek_of(page, svg).paused_ms.is_none();
            // The next begin, end or (for a listener) repeat after now.
            if unpaused {
                for interval in ivs.iter() {
                    for at in [interval.begin, interval.end] {
                        if at > time && (at - time) < next_delay {
                            next_delay = at - time;
                        }
                    }
                    if observed && interval.begin <= time && time < interval.end && timed.dur_ms.is_finite() {
                        let at = interval.begin + (((time - interval.begin) / timed.dur_ms).floor() + 1.0) * timed.dur_ms;
                        if at < interval.end && (at - time) < next_delay {
                            next_delay = at - time;
                        }
                    }
                }
            }
            let state = fired.entry(timed.node).or_default();
            for (ty, repeat) in events_for(timed, ivs, time, seeking, state) {
                due.push((timed.node, ty, repeat, time));
            }
        }
    }
    let plan = cache.plan.get();
    let mut added = false;
    for (node, ty, repeat, time) in due.into_iter().filter(|_| observed) {
        // (The event values `beginEvent` and `endEvent` are syncbase times: `parse_spec`.)
        if ty == "repeatEvent" {
            added |= note_event(page, &read, node, "repeatEvent", false, time);
            added |= note_event(page, &read, node, &format!("repeat({repeat})"), false, time);
        }
        fire_event(page, node, ty);
    }
    // Something a handler did planned the next run already.
    if cache.plan.get() != plan {
        return;
    }
    // An event value of a repeat began or ended an animation now: it dispatches in the next run.
    if added {
        schedule_pump(page, Duration::ZERO);
        return;
    }
    if next_delay.is_finite() {
        schedule_pump(page, crate::util::delay_from_ms(next_delay.max(1.0)));
    }
}

/// Dispatches event `ty` (it does not bubble, and cannot be canceled) at animation element `node`.
fn fire_event(page: &Rc<PageDom>, node: NodeId, ty: &'static str) {
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        if !dom.is_alive(node) || !dom.is_connected(node).unwrap_or(false) {
            return;
        }
    }
    let event = EventCore::trusted(page, EventInterface::Event, ty, false, false);
    crate::target::fire_at_node(page, node, &event);
}

/// Whether `ancestor` is an ancestor of `node`.
fn is_ancestor(dom: &Dom, ancestor: NodeId, node: NodeId) -> bool {
    let mut at = dom.parent(node).ok().flatten();
    while let Some(parent) = at {
        if parent == ancestor {
            return true;
        }
        at = dom.parent(parent).ok().flatten();
    }
    false
}

/// Event `ty` happened at `target` (reaching its ancestors when it `bubbles`) at document time `at`:
/// adds an instance time to each `begin` or `end` list with an event value naming it. Whether any
/// was added.
fn note_event(page: &PageDom, read: &Read, target: NodeId, ty: &str, bubbles: bool, at: f64) -> bool {
    let cache = &page.animation_events.smil;
    let Ok(dom) = page.dom.try_borrow() else { return false };
    let doc = page.document();
    let mut added = false;
    for timed in &read.timed {
        for (ends, specs) in [(false, &timed.begins), (true, &timed.ends)] {
            for spec in specs {
                let Spec::Event { id, name, offset } = spec else { continue };
                if name.as_str() != ty {
                    continue;
                }
                let base = match id {
                    Some(id) => dom.get_element_by_id(doc, id).ok().flatten(),
                    None => timed.target,
                };
                let Some(base) = base else { continue };
                if base == target || (bubbles && is_ancestor(&dom, base, target)) {
                    cache.add_instance(timed.node, ends, at + offset);
                    added = true;
                }
            }
        }
    }
    added
}

/// Dispatch of event `ty` at `target` is about to run (`target::dispatch_at`): the animations with an
/// event value for it begin or end at its time (plus the offset).
pub(crate) fn on_event(page: &Rc<PageDom>, target: NodeId, ty: &str, bubbles: bool) {
    let cache = &page.animation_events.smil;
    let read = {
        let Ok(dom) = page.dom.try_borrow() else { return };
        match cache.animations(&dom, page.document()) {
            Some(read) if read.has_events => read,
            _ => return,
        }
    };
    // (An event before the document's load event happens at the clock's start.)
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, target));
    let at = svg_time(page, svg, page.timeline_now_ms()).unwrap_or_else(|| seek_of(page, svg).offset_ms);
    if note_event(page, &read, target, ty, bubbles, at) {
        schedule_pump(page, Duration::ZERO);
    }
}

/// `beginElement()`, `beginElementAt(offset)` (`end`: false) and `endElement()`, `endElementAt(offset)`
/// (`end`: true): an instance time `offset_s` seconds from now in the element's `begin` or `end` list.
pub(crate) fn add_instance(page: &Rc<PageDom>, node: NodeId, end: bool, offset_s: f64) {
    let cache = &page.animation_events.smil;
    let svg = page.dom.try_borrow().ok().and_then(|dom| outermost_svg(&dom, node));
    let now = svg_time(page, svg, page.timeline_now_ms()).unwrap_or_else(|| seek_of(page, svg).offset_ms);
    cache.add_instance(node, end, now + offset_s * 1000.0);
    schedule_pump(page, Duration::ZERO);
}

/// The first interval of animation element `node` that has not ended at the current time: the
/// current one, else the next. `None`: there is none.
fn current_interval(page: &PageDom, node: NodeId) -> Option<Interval> {
    let dom = page.dom.try_borrow().ok()?;
    let cache = &page.animation_events.smil;
    let read = cache.animations(&dom, page.document())?;
    let index = read.timed.iter().position(|t| t.node == node)?;
    let svg = outermost_svg(&dom, node);
    let time = svg_time(page, svg, page.timeline_now_ms()).unwrap_or_else(|| seek_of(page, svg).offset_ms);
    let intervals = cache.intervals(&read);
    intervals[index].iter().find(|i| i.end > time).copied()
}

/// `getStartTime()` in seconds: the begin of the element's current (else next) interval; `None`
/// (InvalidStateError) when it has none.
pub(crate) fn start_time(page: &PageDom, node: NodeId) -> Option<f64> {
    current_interval(page, node).map(|i| (i.begin / 1000.0) as f32 as f64)
}

/// `getSimpleDuration()` in seconds; `None` (NotSupportedError) when it is indefinite.
pub(crate) fn simple_duration(page: &PageDom, node: NodeId) -> Option<f64> {
    let dom = page.dom.try_borrow().ok()?;
    let read = page.animation_events.smil.animations(&dom, page.document())?;
    let timed = read.timed.iter().find(|t| t.node == node)?;
    timed.dur_ms.is_finite().then_some((timed.dur_ms / 1000.0) as f32 as f64)
}

/// `SVGAnimationElement.targetElement`: `href`, `xlink:href`, else the parent.
pub(crate) fn target_element(page: &PageDom, node: NodeId) -> Option<NodeId> {
    let dom = page.dom.try_borrow().ok()?;
    target_of(&dom, page.document(), node)
}

/// Whether the document has `<animate>` elements to sample (the layout
/// engine then samples the page's animations at its syncs).
/// Whether `page` has any live SMIL animation driving CSS or `class`.
pub(crate) fn present(page: &PageDom, dom: &Dom) -> bool {
    page.animation_events
        .smil
        .animations(dom, page.document())
        .is_some_and(|a| a.animates.iter().any(|a| a.css.is_some() || a.property == "class"))
}

/// Text-valued attributes (`className`, `<textPath>` `method`/`spacing`, SMIL `class`): no blending,
/// later contributions win outright.
pub(crate) struct TextSpace;
impl Space for TextSpace {
    type V = String;
    fn parse(&self, text: &str, _kind: Option<&str>) -> Option<String> {
        Some(text.trim().to_owned())
    }
    fn lerp(&self, a: &String, b: &String, t: f64) -> String {
        if t < 0.5 { a.clone() } else { b.clone() }
    }
    fn add(&self, _a: &String, b: &String) -> String {
        b.clone()
    }
    fn scale(&self, a: &String, _k: f64) -> String {
        a.clone()
    }
    fn zero(&self, _like: &String) -> String {
        String::new()
    }
    fn additive(&self) -> bool {
        false
    }
    fn interpolates(&self) -> bool {
        false
    }
}

/// Applies active SMIL `attributeName="class"` animations onto `Dom::smil_classes` so CSS class
/// selectors reflect animated classes without mutating the base `class` attribute.
pub(crate) fn sync_classes(page: &Rc<PageDom>) {
    let mut updates: Vec<(NodeId, Option<String>)> = Vec::new();
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        if !dom.smil_seen() && !dom.has_smil_classes() {
            return;
        }
        let doc = page.document();
        let mut seen: Vec<NodeId> = Vec::new();
        if let Some(read) = page.animation_events.smil.animations(&dom, doc) {
            for a in &read.animates {
                if a.property != "class" || !dom.is_alive(a.target) || seen.contains(&a.target) {
                    continue;
                }
                seen.push(a.target);
                let contributions = animated(page, a.target, "class");
                let value = if contributions.is_empty() {
                    None
                } else {
                    let base = dom
                        .element(a.target)
                        .ok()
                        .and_then(|e| e.attr_local(&local_name!("class")))
                        .unwrap_or("")
                        .to_owned();
                    Some(fold(&TextSpace, &contributions, base))
                };
                updates.push((a.target, value));
            }
        }
        if dom.has_smil_classes() {
            for id in dom.smil_class_slots() {
                if !seen.contains(&id) {
                    updates.push((id, None));
                }
            }
        }
    }
    if updates.is_empty() {
        return;
    }
    let Ok(mut dom) = page.dom.try_borrow_mut() else { return };
    for (id, value) in updates {
        dom.set_smil_classes(id, value.as_deref());
    }
}

/// The DOM version the animations were read at: a change of the
/// `<animate>` elements is a change of the frame (`animation_frame::stamp`).
pub(crate) fn version(page: &PageDom) -> u64 {
    let read = page.animation_events.smil.read.borrow().as_ref().map_or(0, |(at, _)| *at);
    read ^ page.animation_events.smil.seek_generation.get().rotate_left(17)
}

#[cfg(test)]
mod tests {
    use super::{add_rgba, parse_rgba, sample_colors};
    use super::{
        clock_ms, events_for, number_unit, parse_key_splines, parse_number_list, parse_point, parse_spec, resolve_all, Dynamic,
        Fired, Interval, Read, Restart, Spec, Timed,
    };
    use pyro_dom::Dom;
    use std::collections::HashMap;

    fn timed(begins: Vec<Spec>, ends: Vec<Spec>, dur_ms: f64, active_ms: f64) -> Timed {
        Timed {
            node: node(),
            id: None,
            target: None,
            begins,
            ends,
            dur_ms,
            active_ms,
            min_ms: 0.0,
            max_ms: f64::INFINITY,
            restart: Restart::Always,
            disabled: false,
        }
    }

    fn node() -> pyro_dom::NodeId {
        Dom::new().create_document(pyro_dom::DocumentKind::Html, "about:blank")
    }

    fn read_of(timed: Vec<Timed>) -> Read {
        Read { timed, ..Read::default() }
    }

    #[test]
    fn begin_values() {
        assert_eq!(parse_spec("5s"), Some(Spec::Offset(5000.0)));
        assert_eq!(parse_spec(" indefinite "), Some(Spec::Indefinite));
        assert_eq!(parse_spec("a.end+1s"), Some(Spec::Sync { id: "a".into(), end: true, offset: 1000.0 }));
        assert_eq!(parse_spec("my-anim.begin - 250ms"), Some(Spec::Sync { id: "my-anim".into(), end: false, offset: -250.0 }));
        assert_eq!(parse_spec("a\\.b.end"), Some(Spec::Sync { id: "a.b".into(), end: true, offset: 0.0 }));
        assert_eq!(parse_spec("click"), Some(Spec::Event { id: None, name: "click".into(), offset: 0.0 }));
        assert_eq!(parse_spec("click-0.5s"), Some(Spec::Event { id: None, name: "click".into(), offset: -500.0 }));
        assert_eq!(parse_spec("click+0.5s"), Some(Spec::Event { id: None, name: "click".into(), offset: 500.0 }));
        assert_eq!(parse_spec("e.test"), Some(Spec::Event { id: Some("e".into()), name: "test".into(), offset: 0.0 }));
        assert_eq!(parse_spec("anim.repeat(2)"), Some(Spec::Event { id: Some("anim".into()), name: "repeat(2)".into(), offset: 0.0 }));
        assert_eq!(parse_spec("a.end+"), None);
        assert_eq!(parse_spec(""), None);
    }

    #[test]
    fn intervals_restart_and_end() {
        // begin="0s; 10ms" end="20ms": the second begin ends the first interval.
        let read = read_of(vec![timed(vec![Spec::Offset(0.0), Spec::Offset(10.0)], vec![Spec::Offset(20.0)], f64::INFINITY, f64::INFINITY)]);
        let found = resolve_all(&read, &HashMap::new());
        assert_eq!(found[0], vec![Interval { begin: 0.0, end: 10.0 }, Interval { begin: 10.0, end: 20.0 }]);
        // begin="1s; 3s" dur="1s".
        let read = read_of(vec![timed(vec![Spec::Offset(1000.0), Spec::Offset(3000.0)], Vec::new(), 1000.0, 1000.0)]);
        let found = resolve_all(&read, &HashMap::new());
        assert_eq!(found[0], vec![Interval { begin: 1000.0, end: 2000.0 }, Interval { begin: 3000.0, end: 4000.0 }]);
        // An interval that ended before the time container began never was.
        let read = read_of(vec![timed(vec![Spec::Offset(-1000.0)], Vec::new(), 1000.0, 1000.0)]);
        assert!(resolve_all(&read, &HashMap::new())[0].is_empty());
        // `begin="indefinite"` waits for script.
        let mut read = read_of(vec![timed(vec![Spec::Indefinite], Vec::new(), 100.0, 100.0)]);
        assert!(resolve_all(&read, &HashMap::new())[0].is_empty());
        let node = read.timed[0].node;
        let mut dynamic = HashMap::new();
        dynamic.insert(node, Dynamic { begins: vec![50.0], ends: Vec::new() });
        read.has_sync = false;
        assert_eq!(resolve_all(&read, &dynamic)[0], vec![Interval { begin: 50.0, end: 150.0 }]);
    }

    #[test]
    fn syncbase_intervals() {
        // a: begin 0, dur 10ms; b: begin="a.end+5ms" dur 10ms.
        let a = timed(vec![Spec::Offset(0.0)], Vec::new(), 10.0, 10.0);
        let b = timed(vec![Spec::Sync { id: "a".into(), end: true, offset: 5.0 }], Vec::new(), 10.0, 10.0);
        let mut read = read_of(vec![a, b]);
        read.ids.insert("a".into(), 0);
        read.has_sync = true;
        let found = resolve_all(&read, &HashMap::new());
        assert_eq!(found[0], vec![Interval { begin: 0.0, end: 10.0 }]);
        assert_eq!(found[1], vec![Interval { begin: 15.0, end: 25.0 }]);
    }

    #[test]
    fn events_follow_the_clock() {
        // begin 5s, dur 1s, repeatCount 2: [5000, 7000].
        let t = timed(vec![Spec::Offset(5000.0)], Vec::new(), 1000.0, 2000.0);
        let ivs = [Interval { begin: 5000.0, end: 7000.0 }];
        let mut st = Fired::default();
        assert!(events_for(&t, &ivs, 4000.0, false, &mut st).is_empty());
        assert_eq!(events_for(&t, &ivs, 5000.0, false, &mut st), vec![("beginEvent", 0)]);
        assert_eq!(events_for(&t, &ivs, 6100.0, false, &mut st), vec![("repeatEvent", 1)]);
        assert_eq!(events_for(&t, &ivs, 7000.0, false, &mut st), vec![("endEvent", 0)]);
        // Seeking into an interval begins it; seeking within it, over a repeat, dispatches nothing.
        let mut st = Fired::default();
        assert_eq!(events_for(&t, &ivs, 5500.0, true, &mut st), vec![("beginEvent", 0)]);
        assert!(events_for(&t, &ivs, 6500.0, true, &mut st).is_empty());
        assert_eq!(events_for(&t, &ivs, 8000.0, true, &mut st), vec![("endEvent", 0)]);
        // Seeking past an interval that never began dispatches nothing for it.
        let mut st = Fired::default();
        assert!(events_for(&t, &ivs, 10_000.0, true, &mut st).is_empty());
    }

    #[test]
    fn lists() {
        assert_eq!(parse_number_list("0; 0.5;1;"), Some(vec![0.0, 0.5, 1.0]));
        assert_eq!(parse_number_list("0;;1"), None);
        assert_eq!(number_unit("10px"), Some((10.0, "px")));
        assert_eq!(number_unit("red"), None);
        // Every control point coordinate stays in 0..1.
        assert_eq!(parse_key_splines("0.5 0 0.5 1;"), Some(vec![[0.5, 0.0, 0.5, 1.0]]));
        assert_eq!(parse_key_splines("0.5 -1 0.5 2;"), None);
        assert_eq!(parse_key_splines("0 0 1 -1"), None);
        assert_eq!(parse_key_splines("1.5 0 0.5 1"), None);
    }

    #[test]
    fn colors_mix_by_channel() {
        assert_eq!(parse_rgba("red"), Some([255.0, 0.0, 0.0, 1.0]));
        assert_eq!(parse_rgba("transparent"), Some([0.0, 0.0, 0.0, 0.0]));
        assert_eq!(parse_rgba("gr   een"), None);
        assert_eq!(parse_rgba("currentcolor"), None);
        // `from="transparent" by="red"`: half way is `rgba(127.5, 0, 0, 0.5)`, not premultiplied.
        let to = add_rgba([0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 1.0]);
        assert_eq!(sample_colors(&[[0.0, 0.0, 0.0, 0.0], to], &[0.0, 1.0], None, false, 0.5), [127.5, 0.0, 0.0, 0.5]);
        // The sum is clamped.
        assert_eq!(add_rgba([200.0, 0.0, 0.0, 1.0], [100.0, 0.0, 0.0, 0.5]), [255.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn motion_points() {
        assert_eq!(parse_point("0,0"), Some((0.0, 0.0)));
        assert_eq!(parse_point(" 200 , 100 "), Some((200.0, 100.0)));
        assert_eq!(parse_point("-300,50"), Some((-300.0, 50.0)));
        // Anything after the second number makes it no point.
        assert_eq!(parse_point("200,100 junk"), None);
        assert_eq!(parse_point("1 2 3"), None);
        assert_eq!(parse_point("1"), None);
    }

    #[test]
    fn clock_values() {
        assert_eq!(clock_ms("10s"), Some(10_000.0));
        assert_eq!(clock_ms("0.1s"), Some(100.0));
        assert_eq!(clock_ms("250ms"), Some(250.0));
        assert_eq!(clock_ms("2"), Some(2000.0));
        assert_eq!(clock_ms("1min"), Some(60_000.0));
        assert_eq!(clock_ms("1h"), Some(3_600_000.0));
        assert_eq!(clock_ms("01:30"), Some(90_000.0));
        assert_eq!(clock_ms("00:00:02.5"), Some(2500.0));
        assert_eq!(clock_ms("-1s"), Some(-1000.0));
        assert_eq!(clock_ms("00:59:59"), Some(3_599_000.0));
        assert_eq!(clock_ms("101:00:01"), Some(363_601_000.0));
        assert_eq!(clock_ms("00:01.50"), Some(1500.0));
        for invalid in ["01:99:01", "99:01", "01:30:99", "30:99", "00:59:59.", "00:59:9.9", "00:59:.9", "00:59:009", ":30:01", "01::01", "5:30"] {
            assert_eq!(clock_ms(invalid), None, "{invalid}");
        }
        assert_eq!(clock_ms("click"), None);
        assert_eq!(clock_ms("a.end+1s"), None);
    }
}
