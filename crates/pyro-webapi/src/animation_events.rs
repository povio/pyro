//! CSS animation and transition events: `animationstart`,
//! `animationiteration`, `animationend`, `animationcancel`, `transitionrun`,
//! `transitionstart`, `transitionend` and `transitioncancel`.
//!
//! The layout engine settles every animation and transition at its end
//! state, so nothing is interpolated: this module only keeps the timeline
//! the events follow. It works when a listener for one of the events (or a
//! legacy `webkit*` type) was ever added, since without one nothing can
//! observe them.
//!
//! Animations: after a task changed the document, at the next frame, the
//! elements whose style names an `@keyframes` rule (`pyro_dom::timing`) are
//! compared with the animations already known. A new one fires
//! `animationstart` after its delay, `animationiteration` at each iteration
//! boundary still ahead and `animationend` after its last iteration; one
//! whose name left the style before that fires `animationcancel`. An
//! `infinite` animation fires `animationstart` only. `animation-play-state:
//! paused` holds an animation's events with its time; set running again,
//! the rest fire from there ([`plan_animation`]). Once script controls a
//! CSS animation's object (play, pause, finish, cancel, its time), the
//! events follow the object's state instead ([`scripted_state`]).
//!
//! Transitions need a before-change style. Once a transition listener
//! exists, the layout engine records the elements whose computed style a
//! restyle replaces, with the style before and after
//! (`StyleEngine::take_style_changes`: the traversal sees both, so this
//! costs the restyled elements, not a scan of the document). Every style
//! flush script forces (`getComputedStyle`, `offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`) and each frame after a change
//! is a style change event of those elements: a property of an element's
//! transition list whose computed value differs between the two styles
//! transitions: `transitionrun`, then `transitionstart` after the delay and
//! `transitionend` after the duration. So the usual
//! `el.offsetHeight; el.classList.add('open')` starts a transition, as does
//! a change made in a task after the element was first rendered. An element
//! styled for the first time has no before-change style and transitions
//! nothing.
//!
//! Once script called `getAnimations()` the timelines are kept the same way
//! without listeners, and `getAnimations()` lists them as `CSSAnimation` and
//! `CSSTransition` objects ([`runs`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use pyro_dom::timing::{displays_none, ElementTiming, StyleSnapshot, TimingRules};
use pyro_dom::style::PseudoElement;
use pyro_dom::NodeId;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;

/// How long after a change the document's animations are looked at again.
const FRAME: Duration = Duration::from_millis(16);
/// Iteration events one animation may schedule.
const MAX_ITERATIONS: usize = 1024;

type Stamp = (u64, u64, u32, u32);

/// An animation or transition whose events are (or were) scheduled.
pub(crate) struct Timeline {
    /// Its identity for `getAnimations()`.
    id: u64,
    /// The page clock when it started (its style change), in ms.
    start_ms: f64,
    /// The style change event that started it ([`State::style_events`]).
    generation: u64,
    pub(crate) delay_ms: f64,
    pub(crate) duration_ms: f64,
    /// 1 for a transition.
    pub(crate) iterations: f64,
    el: NodeId,
    /// Connect generation of `el` when this run started; a disconnect/re-parenting bumps it.
    connect_gen: u64,
    /// Its target's `::before`/`::after` (`None`: the element itself).
    pseudo: Option<PseudoElement>,
    /// A CSS animation driven by a scroll or view progress timeline: no time-based events, and the
    /// layout engine takes its progress from the scroll position.
    pub(crate) driven: bool,
    pub(crate) timeline_none: bool,
    /// pyro: a newly created scroll/view-timeline CSS animation does not take effect until the
    /// next rendering update snapshots its timeline (WPT scroll-animations `scroll-timeline-inactive`,
    /// `view-timeline-used-values`).
    pub(crate) snapshotted: Cell<bool>,
    /// Last known local time (ms) for computing `elapsedTime` on cancel events.
    last_local_ms: Option<f64>,
    /// Whether a cancel event has already been dispatched for the current idle transition.
    canceled: bool,
    /// Set when `Animation.effect` is cleared to `null` (so a subsequent `cancel()` does not fire `animationcancel`).
    effect_cleared: bool,
    /// Pending scripted state (`(start, hold, rate, origin)`) to flush at end of task.
    pending_script: Option<(Option<f64>, Option<f64>, f64, Option<f64>)>,
    /// The animation's name, or the transitioning longhand.
    name: String,
    /// Cleared to cancel the events not fired yet.
    live: Rc<Cell<bool>>,
    /// Set once its `end` event fired.
    ended: Rc<Cell<bool>>,
    /// An animation's timing as declared: the same name with another timing
    /// is another run (a finished `spin 2ms` restyled to `spin 1s infinite`
    /// starts again). `None` for transitions.
    timing: Option<pyro_dom::timing::AnimationTiming>,
    /// An animation held by `animation-play-state: paused`: the local time
    /// it holds (ms).
    paused_at: Option<f64>,
    /// An animation: the events of its current plan ([`plan_animation`]),
    /// cleared when it plays on another way (paused, resumed, or script set
    /// its time).
    epoch: Rc<Cell<bool>>,
    /// An animation: how far its events got: 0 none, 1 `animationstart`,
    /// `1 + k` the `animationiteration` of boundary `k`, [`ENDED`] its end.
    progress: Rc<Cell<u32>>,
    /// A transition: its easing (`None`: `ease`) and the keyframes it runs
    /// between (the property's value before and after the style change).
    easing: Option<String>,
    keyframes: Option<std::sync::Arc<pyro_dom::animation::TextKeyframes>>,
    /// A transition: the before-change and after-change styles it runs between
    /// (`getComputedStyle` interpolates them, `animation_frame::Source::transition_value`).
    pub(crate) styles: Option<(StyleSnapshot, StyleSnapshot)>,
    /// A transition: its reversing-adjusted start style (css-transitions-1 §3; `None`: its
    /// before-change style) and its reversing shortening factor (1 unless it reversed another).
    reversing: Option<(StyleSnapshot, f64)>,
    /// pyro: a CSS animation's `animation-timeline` and range as last handed to script (`None`:
    /// time-based), to tell its object of a change.
    timeline_text: Option<(String, String, String)>,
    /// pyro: a triggered animation: its `animationend` fired by playing backwards, so that the
    /// phase it left is `before` and not `after`.
    ended_before: Cell<bool>,
    /// pyro: a triggered animation: the timeline trigger its `animation-trigger` resolved to as
    /// last handed to script, to tell its object of a change.
    trigger_seen: Option<(NodeId, Vec<String>)>,
}

impl Timeline {
    /// The local time now: the time since it started, or the time it holds.
    pub(crate) fn local_ms(&self, now_ms: f64) -> f64 {
        self.paused_at.unwrap_or(now_ms - self.start_ms)
    }
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
    pub(crate) fn el(&self) -> NodeId {
        self.el
    }
    pub(crate) fn pseudo(&self) -> Option<PseudoElement> {
        self.pseudo
    }
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
    pub(crate) fn start_ms(&self) -> f64 {
        self.start_ms
    }
    pub(crate) fn is_live(&self) -> bool {
        self.live.get()
    }
    /// Whether it is over at `now_ms` and holds no value (past its active end, no forwards fill,
    /// not held): what it animated may transition again (css-transitions-1 § 3: the after-change
    /// style is computed without the animations that no longer apply).
    pub(crate) fn is_over_without_fill(&self, now_ms: f64) -> bool {
        if self.driven || self.paused_at.is_some() || !self.iterations.is_finite() {
            return false;
        }
        let fills = self.timing.as_ref().is_some_and(|t| matches!(t.style.fill.as_str(), "forwards" | "both"));
        !fills && now_ms >= self.start_ms + self.delay_ms + self.duration_ms * self.iterations
    }
    /// Its `end` event fired.
    pub(crate) fn has_ended(&self) -> bool {
        self.ended.get()
    }
    pub(crate) fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }
    pub(crate) fn timing(&self) -> Option<&pyro_dom::timing::AnimationTiming> {
        self.timing.as_ref()
    }
    pub(crate) fn easing(&self) -> Option<&str> {
        self.easing.as_deref()
    }
    pub(crate) fn keyframes(&self) -> Option<std::sync::Arc<pyro_dom::animation::TextKeyframes>> {
        self.keyframes.clone()
    }
}

/// Per-document state (`PageDom::animation_events`).
#[derive(Default)]
pub(crate) struct State {
    /// The running task's animation clock reading ([`State::task_now`]).
    task_clock: Cell<Option<(u64, f64)>>,
    /// The sheets' key and the rules read from them.
    rules: RefCell<Option<Rc<TimingRules>>>,
    /// The style stamp the rules' key was last computed at.
    rules_stamp: Cell<Option<Stamp>>,
    /// The style stamp `inline_animations` last looked at, and its answer.
    inline_stamp: Cell<Option<(Stamp, bool)>>,
    /// The element and style stamp `style_read_hidden_content` last handled: a computed style
    /// read property by property (a screenshot library copies ~350 per element) asks once.
    hidden_read: Cell<Option<(NodeId, Stamp)>>,
    /// The style stamp of the last frame update.
    stamp: Cell<Option<Stamp>>,
    /// The style stamp at which `style_flush` already verified there were no
    /// active animations, transitions, or anchor evals to process.
    idle_flush_stamp: Cell<Option<Stamp>>,
    /// The style stamp at which `layout_flush` already synced layout and
    /// verified there were no active animations/transitions.
    idle_layout_stamp: Cell<Option<Stamp>>,
    /// Cached `is_document_object` nodes (`dom.version_raw()`, owners) so
    /// repeated `layout_flush` calls skip walking the full DOM.
    object_owners_cache: RefCell<Option<(u64, Vec<NodeId>)>>,
    queued: Cell<bool>,
    pending_script: RefCell<Vec<u64>>,
    pending_script_cancels: RefCell<Vec<Planned>>,
    pending_frame_cancels: RefCell<Vec<Planned>>,
    script_flush_queued: Cell<bool>,
    animations: RefCell<Vec<Timeline>>,
    transitions: RefCell<Vec<Timeline>>,
    /// Script called `getAnimations()`: timelines are kept without listeners.
    listed: Cell<bool>,
    /// The last timeline id handed out.
    ids: Cell<u64>,
    /// Style change events processed so far ([`update`]): a transition's generation, which orders
    /// `getAnimations()` (one event's transitions share it and list by property name).
    style_events: Cell<u64>,
    /// Content roots seen styled `display: none` where Chrome has
    /// `content-visibility: hidden` (see [`hides_content`]): their content
    /// keeps a before-change style while hidden.
    hidden_roots: RefCell<FxHashSet<NodeId>>,
    /// Bumped whenever the timelines, their play state or the script
    /// animations change (the animated values' stamp,
    /// `animation_frame::stamp`).
    pub(crate) generation: Cell<u64>,
    /// The animations of `Animation` objects (Web Animations, and CSS
    /// animations and transitions script controls), as script reported them
    /// (`animation_frame::report`).
    pub(crate) scripted: RefCell<FxHashMap<u64, crate::animation_frame::Scripted>>,
    /// The CSS animations and transitions whose `Animation` object lost its effect
    /// (`effect = null`): `getComputedStyle` reports no transition value for them.
    pub(crate) effect_removed: RefCell<FxHashSet<u64>>,
    /// The layout engine samples the page's animated values
    /// (`StyleEngine::set_animation_source` was called).
    source_installed: Cell<bool>,
    /// The last [`State::next_report_key`].
    report_keys: Cell<u64>,
    /// The document's SMIL `<animate>` elements (`smil.rs`).
    pub(crate) smil: crate::smil::Cache,
    /// The before-change styles of the elements under such a root that may
    /// transition, by element, with their root: the engine styles none of
    /// them while the root is hidden, and styles them afresh once shown.
    hidden_content: RefCell<FxHashMap<NodeId, (NodeId, StyleSnapshot)>>,
    /// `Dom::removal_count` when `hidden_roots` last dropped the roots that
    /// left the document: a removed subtree loses its styles (Chrome), so a
    /// root removed and inserted again has no before-change styles, and a
    /// removed root does not keep its content's styles until navigation.
    hidden_roots_removals: Cell<u64>,
    /// `Dom::removal_count` when [`cancel_orphaned_transitions`] last looked for running
    /// transitions whose element left its place in the tree.
    transitions_removals: Cell<u64>,
    /// A style change event canceled a running transition: the `CSSTransition` objects script
    /// holds are told ([`sync_canceled_runs`]), so that their `ready` rejects and they go idle.
    runs_canceled: Cell<bool>,
    /// Last computed `::marker` style of `display: list-item` elements (since `::marker` is not an
    /// eager pseudo in Stylo, we diff it here when the host element's style changes).
    marker_before: RefCell<FxHashMap<NodeId, StyleSnapshot>>,
    /// Last computed `::picker(select)` style of `<select>` elements matching animation/transition rules.
    picker_before: RefCell<FxHashMap<NodeId, StyleSnapshot>>,
    /// Last computed `::backdrop` style of top-layer elements matching `::backdrop` rules.
    backdrop_before: RefCell<FxHashMap<NodeId, StyleSnapshot>>,
    /// Last rendered `@position-try` fallback style of out-of-flow elements.
    try_style_before: RefCell<FxHashMap<NodeId, StyleSnapshot>>,
    /// Last `StyleEngine::timeline_epoch()` seen when syncing CSS runs.
    timeline_epoch: Cell<u64>,
}

/// A CSS animation or transition `getAnimations()` lists.
pub(crate) struct Run {
    pub id: u64,
    pub el: NodeId,
    /// Its target's `::before`/`::after` (`None`: the element).
    pub pseudo: Option<PseudoElement>,
    /// A scroll-driven animation's `animation-timeline` (`scroll()`, `view()`, `--name`) and its
    /// `animation-range-start`/`-end`.
    pub timeline: Option<(String, String, String)>,
    pub transition: bool,
    /// The animation's name, or the transitioning property.
    pub name: String,
    pub start_ms: f64,
    /// The style change event that started it (orders simultaneous transitions).
    pub generation: u64,
    pub delay_ms: f64,
    pub duration_ms: f64,
    pub iterations: f64,
    pub direction: String,
    pub fill: String,
    /// The effect's easing (a transition's; `linear` for an animation, whose
    /// timing function applies per keyframe).
    pub easing: String,
    pub keyframe_easing: String,
    pub composition: String,
    /// The local time an animation paused by its style holds.
    pub paused_at: Option<f64>,
    /// pyro: an animation's `animation-trigger` item (`<name> <action>...`), the element declaring
    /// the timeline trigger it names with that trigger's computed values (`[name, source,
    /// activation range start and end, active range start and end]`; `None`: no trigger of that
    /// name is visible to it) and whether its `animation-play-state` is `paused`. `None`: no trigger.
    pub trigger: Option<(String, Option<(NodeId, Vec<String>)>, bool)>,
}

impl State {
    pub(crate) fn transition_frames(&self, id: u64) -> Option<std::sync::Arc<pyro_dom::animation::TextKeyframes>> {
        self.transitions.borrow().iter().find(|run| run.id == id)?.keyframes()
    }

    /// The animation clock (page time, ms) of the running task: its first reading, held for the
    /// rest of the task, so that the CSS animations and transitions a task starts start at the
    /// time the frame samples them (their time is 0 until the clock moves, as a browser's pending
    /// start time; a later reading in the task would put them before their start).
    ///
    /// Outside a task (the driver's hit tests and input, a CDP evaluation) it is the document
    /// timeline's time, which script reads there too: with the clock itself a style change event
    /// found a transition over that script's `CSSTransition` still ran by the timeline's time
    /// (an earlier reading outside a task, up to a task checkpoint away), and dropping it
    /// canceled that object (its `finished` rejected; react-aria's closed menu never unmounted).
    pub(crate) fn task_now(&self, page: &PageDom) -> f64 {
        let Some(seq) = pyro_runtime::task_seq() else { return page.timeline_now_ms() };
        match self.task_clock.get() {
            Some((at, now)) if at == seq => now,
            _ => {
                let now = page.timeline_now_ms();
                self.task_clock.set(Some((seq, now)));
                now
            }
        }
    }

    /// Whether timelines are kept: the sheets animate or transition (their
    /// values are sampled into the layout engine's cascade), a listener could
    /// observe their events, or `getAnimations()` lists them.
    fn tracking(&self, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, doc: NodeId) -> bool {
        dom.has_animation_listeners()
            || self.listed.get()
            || dom.smil_seen()
            || dom.inline_transitions_seen()
            || self.rules(dom, style).animates()
            || self.inline_animations(dom, style, doc)
            || self.transitions.try_borrow().map_or(true, |t| !t.is_empty())
            || self.animations.try_borrow().map_or(true, |a| !a.is_empty())
    }
    /// Whether a `style` attribute asks for an animation of an existing
    /// `@keyframes` rule (no sheet rule declares one): the page times it too,
    /// as Stylo's own animations get negative and changed delays wrong.
    fn inline_animations(&self, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, doc: NodeId) -> bool {
        let stamp = style.observation_stamp(dom);
        if let Some((at, found)) = self.inline_stamp.get() {
            if at == stamp {
                return found;
            }
        }
        let found = !self.rules(dom, style).animation_candidates(dom, doc).is_empty();
        self.inline_stamp.set(Some((stamp, found)));
        found
    }
    fn transitions_tracked(&self, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine) -> bool {
        dom.has_transition_listeners()
            || self.listed.get()
            || dom.inline_transitions_seen()
            || self.rules(dom, style).animates()
            || self.transitions.try_borrow().map_or(true, |t| !t.is_empty())
    }
    fn bump(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
    pub(crate) fn animations(&self) -> std::cell::Ref<'_, Vec<Timeline>> {
        self.animations.borrow()
    }
    pub(crate) fn try_timelines(
        &self,
    ) -> Option<(std::cell::Ref<'_, Vec<Timeline>>, std::cell::Ref<'_, Vec<Timeline>>)> {
        Some((self.animations.try_borrow().ok()?, self.transitions.try_borrow().ok()?))
    }
    fn next_id(&self) -> u64 {
        self.ids.set(self.ids.get() + 1);
        self.ids.get()
    }
    /// A key for an `Animation` object's reports (`animation_frame::report`),
    /// in creation order.
    pub(crate) fn next_report_key(&self) -> u64 {
        self.report_keys.set(self.report_keys.get() + 1);
        self.report_keys.get()
    }

    #[inline]
    pub(crate) fn is_idle_at(&self, dom: &pyro_dom::Dom, stamp: Stamp) -> bool {
        self.idle_flush_stamp.get() == Some(stamp) && !dom.smil_seen() && !self.listed.get()
    }

    pub(crate) fn clear(&self) {
        for timeline in self.animations.take().into_iter().chain(self.transitions.take()) {
            timeline.live.set(false);
        }
        self.rules.borrow_mut().take();
        self.hidden_roots.borrow_mut().clear();
        self.hidden_content.borrow_mut().clear();
        self.marker_before.borrow_mut().clear();
        self.picker_before.borrow_mut().clear();
        self.backdrop_before.borrow_mut().clear();
        self.try_style_before.borrow_mut().clear();
        self.scripted.borrow_mut().clear();
        self.smil.clear();
        self.bump();
    }

    /// Makes the layout engine sample the page's animated values at each
    /// sync, once the page has any.
    pub(crate) fn install_source(&self, page: &Rc<PageDom>, style: &pyro_dom::style::StyleEngine) {
        if self.source_installed.replace(true) {
            return;
        }
        style.set_animation_source(Some(crate::animation_frame::source(page)));
    }

    /// The rules [`Self::rules`] read last (`None` before it ever did): those
    /// the running CSS animations started under, without reading the sheets.
    pub(crate) fn last_rules(&self) -> Option<Rc<TimingRules>> {
        self.rules.try_borrow().ok()?.clone()
    }

    /// The rules of the document's sheets (the style engine's, read again
    /// only when the sheets changed), looked up once per observation stamp.
    pub(crate) fn rules(&self, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine) -> Rc<TimingRules> {
        let stamp = style.observation_stamp(dom);
        if self.rules_stamp.replace(Some(stamp)) == Some(stamp) {
            if let Some(rules) = &*self.rules.borrow() {
                return rules.clone();
            }
        }
        let rules = style.timing_rules(dom);
        *self.rules.borrow_mut() = Some(rules.clone());
        rules
    }
}

/// One event to fire, `after` the moment it was planned.
struct Planned {
    el: NodeId,
    /// `pseudoElement` (`""`: the element).
    pseudo: &'static str,
    ty: &'static str,
    transition: bool,
    name: String,
    elapsed_s: f64,
    after: Duration,
    live: Rc<Cell<bool>>,
    /// Set when the event fires (the timeline's `end`).
    ends: Option<Rc<Cell<bool>>>,
    /// An animation's plan the event belongs to ([`Timeline::epoch`]).
    epoch: Option<Rc<Cell<bool>>>,
    /// An animation's progress and the step this event takes it to.
    step: Option<(Rc<Cell<u32>>, u32)>,
    /// The run (`Timeline::id`) whose `CSSAnimation`/`CSSTransition` the event's `animation` is.
    run: Option<u64>,
    /// Scheduled event time (ms relative to `now_ms`) for sorting simultaneous events.
    scheduled_ms: f64,
}

/// [`Timeline::progress`] once `animationend` fired.
const ENDED: u32 = u32::MAX;

/// Plans the `transitionstart` and `transitionend` of transition `t` from its local time `local`
/// (ms) on, replacing those planned before, as [`plan_animation`] does for an animation: one its
/// time reached already fires now (a transition sought or finished by script, WPT
/// `inherit-background-color-transition`), a later one when its time gets there at `rate`.
fn plan_transition(
    t: &mut Timeline,
    local: f64,
    rate: f64,
    held: bool,
    scripted: bool,
    timing: Option<(f64, f64, f64)>,
    planned: &mut Vec<Planned>,
) {
    t.last_local_ms = Some(local);
    let was_canceled = t.canceled;
    t.canceled = false;
    t.epoch.set(false);
    t.epoch = Rc::new(Cell::new(true));
    if !t.live.get() {
        return;
    }
    let (delay, active, end_delay) = timing.unwrap_or((t.delay_ms, t.duration_ms, 0.0));
    let end = (delay + active + end_delay).max(0.0);
    let before_active = delay.min(end).max(0.0);
    let active_after = (delay + active).min(end).max(0.0);
    let start_elapsed = active.min((-delay).max(0.0));
    let end_elapsed = active.min((active_after - delay).max(0.0));
    if was_canceled && scripted {
        let run_elapsed = start_elapsed;
        let scheduled_ms = if rate != 0.0 { (delay + run_elapsed - local) / rate } else { 0.0 };
        planned.push(Planned {
            el: t.el,
            pseudo: pseudo_name(t.pseudo),
            ty: "transitionrun",
            transition: true,
            name: t.name.clone(),
            elapsed_s: run_elapsed / 1000.0,
            after: Duration::ZERO,
            live: t.live.clone(),
            ends: None,
            epoch: None,
            step: None,
            run: Some(t.id),
            scheduled_ms,
        });
    }
    let moving = !held && rate > 0.0;
    let at = |time: f64| {
        if time <= local {
            Some(0.0)
        } else if moving {
            Some((time - local) / rate)
        } else {
            None
        }
    };
    let event = |ty: &'static str, at_ms: f64, elapsed_ms: f64, step: u32| {
        let due = at_ms <= 0.0;
        if due {
            t.progress.set(if step == ENDED { ENDED } else { step });
            if step == ENDED {
                t.ended.set(true);
            }
        }
        Planned {
            el: t.el,
            pseudo: pseudo_name(t.pseudo),
            ty,
            transition: true,
            name: t.name.clone(),
            elapsed_s: elapsed_ms / 1000.0,
            after: after(at_ms),
            live: t.live.clone(),
            ends: (step == ENDED && !due).then(|| t.ended.clone()),
            epoch: (!due).then(|| t.epoch.clone()),
            step: (!due).then(|| (t.progress.clone(), step)),
            run: Some(t.id),
            scheduled_ms: 0.0,
        }
    };
    if scripted {
        let phase = if local > active_after || (local == active_after && rate >= 0.0) {
            2
        } else if local < before_active || (local == before_active && rate < 0.0) {
            0
        } else {
            1
        };
        let progress = t.progress.get();
        let was = if progress == ENDED {
            if t.ended_before.get() { 0 } else { 2 }
        } else if progress >= 1 {
            1
        } else {
            0
        };
        if was != phase {
            let (start, finish) = match (was, phase) {
                (0, 1) | (2, 1) => (true, false),
                (0, 2) | (2, 0) => (true, true),
                (1, 2) | (1, 0) => (false, true),
                _ => (false, false),
            };
            if progress == ENDED {
                t.progress.set(0);
                t.ended.set(false);
            }
            if start {
                let elapsed = if was == 2 { end_elapsed } else { start_elapsed };
                planned.push(event("transitionstart", 0.0, elapsed, 1));
            }
            if finish {
                t.ended_before.set(phase == 0);
                let elapsed = if phase == 2 { end_elapsed } else { active.min((before_active - delay).max(0.0)) };
                planned.push(event("transitionend", 0.0, elapsed, ENDED));
            }
        }
    }
    let progress = t.progress.get();
    if progress == ENDED {
        return;
    }
    if scripted {
        t.ended_before.set(rate < 0.0);
        if rate < 0.0 {
            if !held && local > before_active {
                let elapsed = active.min((before_active - delay).max(0.0));
                planned.push(event("transitionend", (local - before_active) / -rate, elapsed, ENDED));
            }
            return;
        }
    }
    if progress < 1 {
        if let Some(at_ms) = at(before_active) {
            planned.push(event("transitionstart", at_ms, start_elapsed, 1));
        }
    }
    if active_after.is_finite() {
        if let Some(at_ms) = at(active_after) {
            planned.push(event("transitionend", at_ms, end_elapsed, ENDED));
        }
    }
}

/// Plans the events of animation `t` from its local time `local` (ms) on,
/// replacing those planned before: the ones its time reached already and
/// that did not fire yet fire now (a run resumed or finished by script past
/// them; `animationstart` before the rest), the later ones when it gets
/// there, playing at `rate` (none while `held`). Iteration boundaries it
/// passed without playing through fire nothing.
fn plan_animation(
    t: &mut Timeline,
    local: f64,
    rate: f64,
    held: bool,
    scripted: bool,
    timing: Option<(f64, f64, f64)>,
    planned: &mut Vec<Planned>,
) {
    t.last_local_ms = Some(local);
    t.canceled = false;
    t.epoch.set(false);
    t.epoch = Rc::new(Cell::new(true));
    if !t.live.get() {
        return;
    }
    let (delay, duration, iterations) = timing.unwrap_or((t.delay_ms, t.duration_ms, t.iterations));
    let triggered = t.timing.as_ref().is_some_and(|x| x.trigger.is_some());
    let tracked = scripted || triggered;
    let moving = !held && rate > 0.0;
    let at = |time: f64| {
        if time <= local {
            Some(0.0)
        } else if moving {
            Some((time - local) / rate)
        } else {
            None
        }
    };
    let event = |ty: &'static str, at_ms: f64, elapsed_ms: f64, step: u32| {
        let due = at_ms <= 0.0;
        if due {
            t.progress.set(if step == ENDED { ENDED } else { step });
            if step == ENDED {
                t.ended.set(true);
            }
        }
        let scheduled_ms = if due && rate != 0.0 {
            (delay + elapsed_ms - local) / rate
        } else {
            at_ms
        };
        Planned {
            el: t.el,
            pseudo: pseudo_name(t.pseudo),
            ty,
            transition: false,
            name: t.name.clone(),
            elapsed_s: elapsed_ms / 1000.0,
            after: after(at_ms),
            live: t.live.clone(),
            ends: (step == ENDED && !due).then(|| t.ended.clone()),
            epoch: (!due).then(|| t.epoch.clone()),
            step: (!due).then(|| (t.progress.clone(), step)),
            run: Some(t.id),
            scheduled_ms,
        }
    };
    if tracked {
        let end = delay + duration * iterations;
        // (One held at its start is before it: a triggered animation waits there.)
        let phase = if local > end || (local == end && rate >= 0.0) {
            2
        } else if local < delay || (local == delay && (rate < 0.0 || (triggered && held))) {
            0
        } else {
            1
        };
        let progress = t.progress.get();
        let was = if progress == ENDED {
            if t.ended_before.get() { 0 } else { 2 }
        } else if progress >= 1 {
            1
        } else {
            0
        };
        if was != phase {
            let (start, finish) = match (was, phase) {
                (0, 1) | (2, 1) => (true, false),
                (0, 2) | (2, 0) => (true, true),
                (1, 2) | (1, 0) => (false, true),
                _ => (false, false),
            };
            // (One that ended and is active again starts afresh.)
            if progress == ENDED {
                t.progress.set(0);
                t.ended.set(false);
            }
            if start {
                let start_elapsed = if was == 2 { duration * iterations } else { (-delay).max(0.0) };
                let step = if phase == 1 && duration > 0.0 && iterations > 1.0 {
                    ((local - delay) / duration).floor().clamp(0.0, iterations - 1.0) as u32 + 1
                } else {
                    1
                };
                planned.push(event("animationstart", 0.0, start_elapsed, step));
                if was == 2 && phase == 0 {
                    if let Some(last) = planned.last_mut() {
                        last.scheduled_ms = if rate != 0.0 { (delay - local) / rate } else { 0.0 };
                    }
                }
            }
            if finish {
                t.ended_before.set(phase == 0);
                planned.push(event("animationend", 0.0, if phase == 2 { duration * iterations } else { 0.0 }, ENDED));
            }
        } else if scripted && was == 1 && phase == 1 && duration > 0.0 && iterations > 1.0 && progress >= 1 {
            let cur_iter = ((local - delay) / duration).floor().clamp(0.0, iterations - 1.0) as u32;
            let prev_iter = progress - 1;
            if cur_iter > prev_iter {
                planned.push(event("animationiteration", 0.0, cur_iter as f64 * duration, cur_iter + 1));
            } else if cur_iter < prev_iter {
                planned.push(event("animationiteration", 0.0, (cur_iter + 1) as f64 * duration, cur_iter + 1));
            }
        }
    }
    let progress = t.progress.get();
    if progress == ENDED {
        return;
    }
    if tracked {
        t.ended_before.set(rate < 0.0);
        if rate < 0.0 {
            if !held && local > delay {
                if duration > 0.0 && iterations > 1.0 {
                    let cur_iter = ((local - delay) / duration).floor().clamp(0.0, iterations - 1.0) as u32;
                    for k in (1..=cur_iter).rev() {
                        let boundary = delay + k as f64 * duration;
                        if boundary < local {
                            let at_ms = (local - boundary) / -rate;
                            planned.push(event("animationiteration", at_ms, k as f64 * duration, k));
                        }
                    }
                }
                planned.push(event("animationend", (local - delay) / -rate, 0.0, ENDED));
            }
            return;
        }
    }
    if progress < 1 {
        if let Some(at_ms) = at(delay) {
            planned.push(event("animationstart", at_ms, (-delay).max(0.0), 1));
        }
    }
    if duration > 0.0 {
        if progress >= 1 && local < delay + duration * iterations && iterations > 1.0 {
            let cur_iter = ((local - delay) / duration).floor().min(iterations - 1.0);
            if cur_iter >= 1.0 && (cur_iter as u32 + 1) > progress {
                planned.push(event("animationiteration", 0.0, cur_iter * duration, cur_iter as u32 + 1));
            }
        }
        if moving {
            let boundaries = (1..).map(|k| k as f64).take_while(|k| *k < iterations);
            let ahead = boundaries.filter(|k| delay + k * duration > local && *k as u32 + 1 > progress);
            let limit = if iterations.is_finite() { MAX_ITERATIONS } else { 32 };
            for k in ahead.take(limit) {
                let at_ms = (delay + k * duration - local) / rate;
                planned.push(event("animationiteration", at_ms, k * duration, k as u32 + 1));
            }
        }
    }
    if !iterations.is_finite() {
        return;
    }
    let active = duration * iterations;
    if let Some(at_ms) = at(delay + active) {
        planned.push(event("animationend", at_ms, active, ENDED));
    }
}

fn after(ms: f64) -> Duration {
    crate::util::delay_from_ms(ms)
}

/// Checkpoint from `PageDom::after_task`: a changed document is looked at
/// again one frame later.
pub(crate) fn after_task(page: &Rc<PageDom>) {
    let state = &page.animation_events;
    if state.queued.get() || page.is_disposed() || page.scripting_disabled() {
        return;
    }
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        let Some(layout) = page.try_layout() else { return };
        if !state.tracking(&dom, layout.style(), page.document()) {
            return;
        }
        // The syncs before that update record their style changes too: a
        // read that asks for no style flush (`innerText`) does not lose them.
        track_style_changes(state, &dom, layout.style());
        if state.stamp.get() == Some(layout.style().observation_stamp(&dom)) {
            return;
        }
    }
    state.queued.set(true);
    let weak = Rc::downgrade(page);
    page.post_delayed_task(
        FRAME,
        Box::new(move || {
            if let Some(page) = weak.upgrade() {
                page.animation_events.queued.set(false);
                update(&page, false);
            }
        }),
    );
}

/// A frame: the document's animations and the transitions its style changes start.
/// `defer`: events due now fire in a task of their own.
fn update(page: &Rc<PageDom>, defer: bool) {
    if page.is_disposed() || page.scripting_disabled() {
        return;
    }
    let state = &page.animation_events;
    state.style_events.set(state.style_events.get() + 1);
    let mut planned = Vec::new();
    {
        let dom = page.dom.borrow();
        let layout = page.layout();
        let style = layout.style();
        track_style_changes(state, &dom, style);
        // Styles first: syncing them registers new `<style>` sheets.
        style.engine_styled(&dom);
        let rules = state.rules(&dom, style);
        state.stamp.set(Some(style.observation_stamp(&dom)));
        // Animations the styles ask for now.
        let mut wanted = Vec::new();
        let style_of = |e: NodeId| style.stylo_style(&dom, e);
        let pseudo_rules = rules.has_pseudo_rules();
        let display_effects = std::cell::OnceCell::new();
        let may_sample_display = |target| {
            display_effects.get_or_init(|| {
                crate::animation_frame::frame(page, state.task_now(page), false).elements.into_iter()
                    .filter(|element| element.animations.iter().any(|effect| rules.may_sample_display(effect)))
                    .map(|element| element.key).collect::<FxHashSet<_>>()
            }).contains(&pyro_dom::snapshot::render_key(target))
        };
        let has_containers = rules.has_containers();
        let ccheck = |id: NodeId, cond: &str| style.container_matches(id, cond);
        let container_fn: Option<&dyn Fn(NodeId, &str) -> bool> = has_containers.then_some(&ccheck);
        for el in rules.animation_candidates(&dom, page.document()) {
            if dom.is_connected(el).unwrap_or(false) && dom.in_flat_tree(el) && !animation_display_suppressed(&dom, style, el, &may_sample_display) {
                wanted.extend(rules.element_in(&dom, el, &style_of, container_fn).animations.into_iter().map(|a| (el, None, a)));
                // Its `::before`/`::after`/`::marker`/`::picker(select)`, while it generates a box.
                if pseudo_rules {
                    for pseudo in [
                        PseudoElement::Marker,
                        PseudoElement::Before,
                        PseudoElement::After,
                        PseudoElement::PickerSelect,
                        PseudoElement::Backdrop,
                    ] {
                        if pseudo == PseudoElement::Backdrop && !dom.in_top_layer(el) {
                            continue;
                        }
                        let timing = rules.element_for_in(&dom, el, Some(pseudo), &style_of, container_fn);
                        if !timing.animations.is_empty() && style.pseudo_style(&dom, el, pseudo, pseudo == PseudoElement::Backdrop).is_some() {
                            wanted.extend(timing.animations.into_iter().map(|a| (el, Some(pseudo), a)));
                        }
                    }
                }
            }
        }
        let now_ms = state.task_now(page);
        if !wanted.is_empty() || crate::smil::present(page, &dom) {
            state.install_source(page, style);
        }
        // The CSS animations script controls follow their objects' states.
        let scripted_ids: FxHashSet<u64> = match state.scripted.try_borrow() {
            Ok(scripted) => scripted.values().filter_map(|s| s.css_id()).collect(),
            Err(_) => FxHashSet::default(),
        };
        let mut animations = state.animations.borrow_mut();
        let mut previous: Vec<_> = animations.drain(..).map(Some).collect();
        let mut occurrences = FxHashMap::default();
        for (index, run) in previous.iter().flatten().enumerate() {
            if dom.animated_connect_gen(run.el) == Some(run.connect_gen) {
                occurrences.entry((run.el, run.pseudo, run.name.clone())).or_insert_with(Vec::new).push(index);
            }
        }
        let matches: Vec<_> = wanted
            .into_iter()
            .rev()
            .map(|(el, pseudo, animation)| {
                let known = occurrences
                    .get_mut(&(el, pseudo, animation.name.clone()))
                    .and_then(Vec::pop)
                    .and_then(|index| previous[index].take());
                (el, pseudo, animation, known)
            })
            .collect();
        let mut changed = false;
        for known in previous.into_iter().flatten() {
            changed = true;
            known.live.set(false);
            state.runs_canceled.set(true);
            // (An animation whose element was removed is canceled too: its `animationcancel` reaches the
            // element, as a `transitioncancel` does, in a task of its own; CSS Animations 2 "animation
            // events"; WPT css-animations `cancel-events-on-remove`.)
            if !known.ended.get() && dom.is_alive(known.el) {
                planned.push(Planned {
                    el: known.el,
                    pseudo: pseudo_name(known.pseudo),
                    ty: "animationcancel",
                    transition: false,
                    name: known.name.clone(),
                    elapsed_s: 0.0,
                    after: Duration::ZERO,
                    live: Rc::new(Cell::new(true)),
                    ends: None,
                    epoch: None,
                    step: None,
                    run: Some(known.id),
                    scheduled_ms: 0.0,
                });
            }
        }
        // pyro: a run script controls changed: its object takes the CSS properties script did not
        // override (`animations.js` `cssFollow`), in a task.
        let mut scripted_changed = false;
        let mut force_create = false;
        let mut any_trigger = false;
        // (Each known run is one wanted animation's: two of one name are two runs.)
        for (el, pseudo, animation, known) in matches.into_iter().rev() {
            if let Some(mut known) = known {
                let timing = known.timing.as_mut().unwrap();
                if timing.index != animation.index {
                    timing.index = animation.index;
                    changed = true;
                }
                // pyro: its `animation-trigger` changed, or the timeline trigger it names (the
                // element declaring it, or the values it computes to): its object binds anew.
                let item_changed = timing.trigger != animation.trigger;
                let seen = animation.trigger.as_deref().and_then(|item| resolve_trigger(&rules, &dom, page.document(), el, item, &style_of));
                if item_changed || seen != known.trigger_seen {
                    known.timing.as_mut().unwrap().trigger = animation.trigger.clone();
                    known.trigger_seen = seen;
                    changed = true;
                    scripted_changed = true;
                    any_trigger |= animation.trigger.is_some();
                }
                // pyro: new times change the run, which goes on from its start (CSS Animations 1
                // § 3), its events planned again.
                if !known.timing.as_ref().unwrap().same_times(&animation) {
                    known.delay_ms = animation.delay_ms;
                    known.duration_ms = animation.duration_ms;
                    known.iterations = animation.iterations;
                    let timing = known.timing.as_mut().unwrap();
                    timing.delay_ms = animation.delay_ms;
                    timing.duration_ms = animation.duration_ms;
                    timing.duration_auto = animation.duration_auto;
                    timing.iterations = animation.iterations;
                    changed = true;
                    let driven = timeline_driven_now(&style_of_target(style, &dom, el, pseudo), animation.index);
                    scripted_changed |= scripted_ids.contains(&known.id);
                    if !driven && !scripted_ids.contains(&known.id) {
                        // (One that ended and is before its end again plays it again: its events
                        // from `animationstart` on; WPT css-animations `animation-delay-010`.)
                        let end = known.delay_ms + known.duration_ms * known.iterations;
                        if known.progress.get() == ENDED && known.local_ms(now_ms) < end {
                            known.progress.set(0);
                            known.ended.set(false);
                        }
                        let (local, held) = (known.local_ms(now_ms), known.paused_at.is_some());
                        plan_animation(&mut known, local, 1.0, held, false, None, &mut planned);
                    }
                }
                // A change of how it plays: paused holds its local time,
                // running again goes on from there, and its events follow
                // (unless script controls it: then its object's state does).
                // (Its timeline may have changed: `animation-timeline` is not part of the run.)
                let driven = timeline_driven_now(&style_of_target(style, &dom, el, pseudo), animation.index);
                let timeline_none = timeline_none_now(&style_of_target(style, &dom, el, pseudo), animation.index);
                let was_driven = known.driven;
                if driven != known.driven || timeline_none != known.timeline_none {
                    known.driven = driven;
                    known.timeline_none = timeline_none;
                    if !driven {
                        known.snapshotted.set(false);
                    }
                    changed = true;
                    if was_driven != driven {
                        force_create = true;
                        scripted_changed = true;
                    } else if scripted_ids.contains(&known.id) || state.listed.get() {
                        scripted_changed = true;
                    }
                }
                let text = known.driven.then(|| timeline_text_of(style, &dom, el, pseudo, animation.index)).flatten();
                if text != known.timeline_text {
                    known.timeline_text = text;
                    changed = true;
                    if scripted_ids.contains(&known.id) || state.listed.get() {
                        scripted_changed = true;
                    }
                }
                let timing = known.timing.as_mut().unwrap();
                if timing.style != animation.style {
                    let replan = match (known.paused_at, animation.style.paused) {
                        (None, true) => {
                            known.paused_at = Some(now_ms - known.start_ms);
                            true
                        }
                        (Some(held), false) => {
                            known.start_ms = now_ms - held;
                            known.paused_at = None;
                            true
                        }
                        _ => false,
                    };
                    timing.style = animation.style.clone();
                    changed = true;
                    scripted_changed |= scripted_ids.contains(&known.id);
                    if replan && !scripted_ids.contains(&known.id) {
                        let (local, held) = (known.local_ms(now_ms), known.paused_at.is_some());
                        plan_animation(&mut known, local, 1.0, held, false, None, &mut planned);
                    }
                }
                animations.push(known);
                continue;
            }
            changed = true;
            // pyro: an animation with an `animation-trigger` waits for it, held just before its
            // start (only its backwards fill shows) until its object (`animations.js`) runs the
            // trigger's actions.
            let triggered = animation.trigger.is_some();
            any_trigger |= triggered;
            let paused = animation.style.paused || triggered;
            let driven = timeline_driven_now(&style_of_target(style, &dom, el, pseudo), animation.index);
            let mut timeline = Timeline {
                timeline_text: driven.then(|| timeline_text_of(style, &dom, el, pseudo, animation.index)).flatten(),
                id: state.next_id(),
                start_ms: now_ms,
                generation: state.style_events.get(),
                delay_ms: animation.delay_ms,
                duration_ms: animation.duration_ms,
                iterations: animation.iterations,
                el,
                connect_gen: dom.track_animated_node(el),
                pseudo,
                driven: timeline_driven_now(&style_of_target(style, &dom, el, pseudo), animation.index),
                timeline_none: timeline_none_now(&style_of_target(style, &dom, el, pseudo), animation.index),
                snapshotted: Cell::new(false),
                last_local_ms: None,
                canceled: false,
                effect_cleared: false,
                pending_script: None,
                name: animation.name.clone(),
                live: Rc::new(Cell::new(true)),
                ended: Rc::new(Cell::new(false)),
                timing: Some(animation.clone()),
                // Paused from the start: held at its beginning (a triggered one just before it).
                paused_at: if triggered { Some(-1e-6) } else { paused.then_some(0.0) },
                epoch: Rc::new(Cell::new(true)),
                progress: Rc::new(Cell::new(0)),
                easing: None,
                keyframes: None,
                styles: None,
                reversing: None,
                ended_before: Cell::new(false),
                trigger_seen: animation.trigger.as_deref().and_then(|item| resolve_trigger(&rules, &dom, page.document(), el, item, &style_of)),
            };
            // Held at 0 when paused: it starts only where a negative delay
            // put it in its active phase already, and goes no further. (A scroll-driven one has
            // no time-based events.)
            if !timeline.driven {
                // (A triggered one waits just before its start: no `animationstart` yet.)
                plan_animation(&mut timeline, if triggered { -1e-6 } else { 0.0 }, 1.0, paused, false, None, &mut planned);
            }
            animations.push(timeline);
        }
        let epoch = page.try_layout().map_or(0, |l| l.timeline_epoch());
        if epoch != state.timeline_epoch.replace(epoch) && state.listed.get() {
            scripted_changed = true;
        }
        drop(animations);
        if changed {
            state.bump();
        }
        if scripted_changed || any_trigger {
            crate::animations::push_css_runs(page, any_trigger || force_create);
        }
        // Style change events of the elements whose style changed.
        if state.transitions_tracked(&dom, style) {
            transitions_from_changes(state, &dom, style, now_ms, &mut planned);
        } else {
            // Untracked: drop accumulated style changes and used `anchor()` px changes, so the
            // first tracked style change event does not transition from a long-stale value.
            style.set_track_style_changes(false);
            let _ = style.take_style_changes(&dom);
            let _ = style.take_anchor_evals(&dom);
        }
        let mut transitions = state.transitions.borrow_mut();
        let count = transitions.len();
        // Ended: its `transitionend` fired, or (nobody listening) its end passed.
        let over = |t: &Timeline| t.ended.get() || now_ms > t.start_ms + t.delay_ms + t.duration_ms;
        transitions.retain(|t| t.live.get() && !over(t) && dom.is_alive(t.el));
        if transitions.len() != count {
            state.bump();
        }
        // The states script reported for CSS animations and transitions that
        // are gone.
        if let Ok(mut scripted) = state.scripted.try_borrow_mut() {
            if scripted.values().any(|s| s.css_id().is_some()) {
                let animations = state.animations.borrow();
                let live: FxHashSet<u64> =
                    animations.iter().chain(transitions.iter()).filter(|t| t.live.get()).map(|t| t.id).collect();
                scripted.retain(|_, s| s.css_id().is_none_or(|id| live.contains(&id)));
            }
        }
        if !transitions.is_empty() {
            state.install_source(page, style);
        }
    }
    finish_overlay_exits(page);
    sync_canceled_runs(page);
    schedule(page, planned, defer);
}

/// The `CSSTransition` objects of the transitions a style change event canceled go idle (their
/// `ready` rejects with an `AbortError`), in a task, as `getAnimations()` would find them: Chrome
/// cancels them in the style change event (WPT `CSSTransition-ready`, `CSSTransition-canceling`).
/// Only once script called `getAnimations()` (no object exists before).
fn sync_canceled_runs(page: &Rc<PageDom>) {
    let state = &page.animation_events;
    if state.runs_canceled.replace(false) && state.listed.get() {
        crate::animations::push_css_runs(page, false);
    }
}

/// Script changed the state of CSS animation `id`'s object (play, pause,
/// finish, cancel, its current time or rate): its events follow the object
/// from now on. An idle object (canceled) fires `animationcancel` unless the
/// animation ended, and starts again if played.
pub(crate) fn scripted_state(
    page: &Rc<PageDom>,
    id: u64,
    start: Option<f64>,
    hold: Option<f64>,
    rate: f64,
    origin: Option<f64>,
    has_effect: bool,
) {
    if page.is_disposed() || page.scripting_disabled() {
        return;
    }
    let state = &page.animation_events;
    let now_ms = state.task_now(page);
    let local = match (hold, start, origin) {
        (Some(hold), _, _) => Some(hold),
        (None, Some(start), Some(origin)) => Some((now_ms - origin - start) * rate),
        _ => None,
    };
    let mut queued_cancel = Vec::new();
    let mut should_flush = false;
    if let Ok(mut transitions) = state.transitions.try_borrow_mut() {
        if let Some(t) = transitions.iter_mut().find(|t| t.id == id) {
            if !has_effect {
                t.effect_cleared = true;
                t.pending_script = None;
                t.epoch.set(false);
            } else if local.is_none() {
                let was_cleared = std::mem::take(&mut t.effect_cleared);
                t.pending_script = None;
                t.epoch.set(false);
                if !was_cleared && !t.canceled && t.progress.get() != ENDED {
                    let elapsed_ms = if origin.is_none() && hold.is_none() {
                        0.0
                    } else {
                        t.last_local_ms.map_or(0.0, |l| (l - t.delay_ms).clamp(0.0, t.duration_ms))
                    };
                    t.progress.set(0);
                    t.canceled = true;
                    queued_cancel.push(Planned {
                        el: t.el,
                        pseudo: pseudo_name(t.pseudo),
                        ty: "transitioncancel",
                        transition: true,
                        name: t.name.clone(),
                        elapsed_s: elapsed_ms / 1000.0,
                        after: Duration::ZERO,
                        live: t.live.clone(),
                        ends: None,
                        epoch: None,
                        step: None,
                        run: Some(t.id),
                        scheduled_ms: 0.0,
                    });
                }
            } else {
                t.effect_cleared = false;
                t.pending_script = Some((start, hold, rate, origin));
                should_flush = true;
            }
        }
    }
    if let Ok(mut animations) = state.animations.try_borrow_mut() {
        if let Some(t) = animations.iter_mut().find(|t| t.id == id) {
            if !t.driven {
                if !has_effect {
                    t.effect_cleared = true;
                    t.pending_script = None;
                    t.epoch.set(false);
                } else if local.is_none() {
                    let was_cleared = std::mem::take(&mut t.effect_cleared);
                    let pending_local = t.pending_script.take().and_then(|(s, h, r, o)| match (h, s, o) {
                        (Some(hold), _, _) => Some(hold),
                        (None, Some(start), Some(origin)) => Some((now_ms - origin - start) * r),
                        _ => None,
                    });
                    t.epoch.set(false);
                    if !was_cleared && !t.canceled && t.progress.get() != ENDED {
                        let elapsed_ms = pending_local.or(t.last_local_ms).map_or(0.0, |l| {
                            (l - t.delay_ms).clamp(0.0, t.duration_ms * t.iterations)
                        });
                        t.progress.set(0);
                        t.canceled = true;
                        queued_cancel.push(Planned {
                            el: t.el,
                            pseudo: pseudo_name(t.pseudo),
                            ty: "animationcancel",
                            transition: false,
                            name: t.name.clone(),
                            elapsed_s: elapsed_ms / 1000.0,
                            after: Duration::ZERO,
                            live: t.live.clone(),
                            ends: None,
                            epoch: None,
                            step: None,
                            run: Some(t.id),
                            scheduled_ms: 0.0,
                        });
                    }
                } else {
                    t.effect_cleared = false;
                    t.pending_script = Some((start, hold, rate, origin));
                    should_flush = true;
                }
            }
        }
    }
    if !queued_cancel.is_empty() {
        if let Some(hooks) = page.hooks() {
            state.pending_frame_cancels.borrow_mut().extend(queued_cancel);
            hooks.request_animation_frame();
        } else if state.script_flush_queued.get() {
            state.pending_script_cancels.borrow_mut().extend(queued_cancel);
        } else {
            schedule(page, queued_cancel, true);
        }
    }
    if !should_flush {
        return;
    }
    {
        let mut pending = state.pending_script.borrow_mut();
        if !pending.contains(&id) {
            pending.push(id);
        }
    }
    if !state.script_flush_queued.replace(true) {
        let weak = Rc::downgrade(page);
        page.post_task(Box::new(move || {
            if let Some(page) = weak.upgrade() {
                flush_script_events(&page);
            }
        }));
    }
}

/// Dispatches script-triggered CSS cancel events deferred to HTML "update the rendering" Step 11
/// (after WAAPI playback `cancel` events in `flush_due_finished`).
pub fn flush_frame_cancels(page: &Rc<PageDom>) {
    if page.is_disposed() || page.scripting_disabled() {
        page.animation_events.pending_frame_cancels.borrow_mut().clear();
        return;
    }
    let cancels = std::mem::take(&mut *page.animation_events.pending_frame_cancels.borrow_mut());
    if !cancels.is_empty() {
        schedule(page, cancels, false);
    }
}

fn flush_script_events(page: &Rc<PageDom>) {
    let state = &page.animation_events;
    state.script_flush_queued.set(false);
    if page.is_disposed() || page.scripting_disabled() {
        state.pending_script.borrow_mut().clear();
        state.pending_script_cancels.borrow_mut().clear();
        return;
    }
    let cancels = std::mem::take(&mut *state.pending_script_cancels.borrow_mut());
    let frame_cancels = std::mem::take(&mut *state.pending_frame_cancels.borrow_mut());
    let ids = std::mem::take(&mut *state.pending_script.borrow_mut());
    if cancels.is_empty() && frame_cancels.is_empty() && ids.is_empty() {
        return;
    }
    if !frame_cancels.is_empty() {
        schedule(page, frame_cancels, false);
    }
    if !cancels.is_empty() {
        schedule(page, cancels, true);
    }
    let now_ms = state.task_now(page);
    let mut planned = Vec::new();
    for id in ids {
        if let Ok(mut transitions) = state.transitions.try_borrow_mut() {
            if let Some(t) = transitions.iter_mut().find(|t| t.id == id) {
                if let Some((start, hold, rate, origin)) = t.pending_script.take() {
                    let local = match (hold, start, origin) {
                        (Some(hold), _, _) => Some(hold),
                        (None, Some(start), Some(origin)) => Some((now_ms - origin - start) * rate),
                        _ => None,
                    };
                    if let Some(local) = local {
                        let effect_timing = state
                            .scripted
                            .try_borrow()
                            .ok()
                            .and_then(|s| {
                                s.values().find(|e| e.css_id() == Some(id)).map(|e| {
                                    let tm = e.effect_timing();
                                    let active = if tm.duration > 0.0 && tm.iterations > 0.0 {
                                        tm.duration * tm.iterations
                                    } else {
                                        0.0
                                    };
                                    (tm.delay, active, tm.end_delay)
                                })
                            });
                        plan_transition(t, local, rate, hold.is_some(), true, effect_timing, &mut planned);
                    }
                }
                continue;
            }
        }
        if let Ok(mut animations) = state.animations.try_borrow_mut() {
            if let Some(t) = animations.iter_mut().find(|t| t.id == id) {
                if t.driven {
                    continue;
                }
                if let Some((start, hold, rate, origin)) = t.pending_script.take() {
                    let local = match (hold, start, origin) {
                        (Some(hold), _, _) => Some(hold),
                        (None, Some(start), Some(origin)) => Some((now_ms - origin - start) * rate),
                        _ => None,
                    };
                    if let Some(local) = local {
                        let effect_timing = state
                            .scripted
                            .try_borrow()
                            .ok()
                            .and_then(|s| {
                                s.values().find(|e| e.css_id() == Some(id)).map(|e| {
                                    let tm = e.effect_timing();
                                    (tm.delay, tm.duration, tm.iterations)
                                })
                            });
                        plan_animation(t, local, rate, hold.is_some(), true, effect_timing, &mut planned);
                    }
                }
            }
        }
    }
    planned.sort_by(|a, b| a.scheduled_ms.total_cmp(&b.scheduled_ms).then_with(|| a.run.cmp(&b.run)));
    schedule(page, planned, true);
}

/// pyro: the `ty` event (`animationstart`, `animationiteration`, `animationend`) of scroll-driven CSS
/// animation `id`, in a task of its own. Its phases follow the scroll position, which its object
/// tracks (animations.js `sendCssEvents`; CSS Animations 2 § animation events), so the object says
/// when the phase changed.
pub(crate) fn fire_driven_event(page: &Rc<PageDom>, id: u64, ty: &'static str) {
    if page.is_disposed() || page.scripting_disabled() {
        return;
    }
    let planned = {
        let anim_match = page.animation_events.animations.try_borrow().ok().and_then(|animations| {
            animations.iter().find(|t| t.id == id).map(|t| (t.el, pseudo_name(t.pseudo), false, t.name.clone(), t.live.clone(), t.id))
        });
        let found = anim_match.or_else(|| {
            page.animation_events.transitions.try_borrow().ok().and_then(|transitions| {
                transitions.iter().find(|t| t.id == id).map(|t| (t.el, pseudo_name(t.pseudo), true, t.name.clone(), t.live.clone(), t.id))
            })
        });
        let Some((el, pseudo, transition, name, live, run_id)) = found else { return };
        Planned {
            el,
            pseudo,
            ty,
            transition,
            name,
            elapsed_s: 0.0,
            after: Duration::ZERO,
            live,
            ends: None,
            epoch: None,
            step: None,
            run: Some(run_id),
            scheduled_ms: 0.0,
        }
    };
    schedule(page, vec![planned], true);
}

/// A rendering opportunity (a screenshot or screencast frame): the style
/// changes since the last frame start their transitions and animations now,
/// as a frame would (events due now fire in a task of their own). One flag
/// and stamp check when nothing changed.
fn snapshot_driven(page: &Rc<PageDom>) {
    let state = &page.animation_events;
    let Ok(animations) = state.animations.try_borrow() else { return };
    let mut newly_snapshotted = false;
    let dom = page.dom.try_borrow().ok();
    let layout = page.try_layout();
    for t in animations.iter() {
        if !t.driven || !t.live.get() {
            continue;
        }
        let resolved = match t.timeline_text.as_ref() {
            Some((name, _, _)) if name.starts_with("--") => {
                let pcode = match t.pseudo {
                    Some(PseudoElement::Before) => 2,
                    Some(PseudoElement::After) => 3,
                    _ => 0,
                };
                dom.as_ref().zip(layout.as_ref()).is_some_and(|(d, l)| {
                    let _ = l.synced_geometry_source(d);
                    l.style().named_timeline(t.el(), pcode, name).is_some()
                })
            }
            _ => true,
        };
        if !resolved {
            t.snapshotted.set(false);
        } else if !t.snapshotted.replace(true) {
            newly_snapshotted = true;
        }
    }
    drop(animations);
    if newly_snapshotted {
        state.bump();
    }
}

pub(crate) fn before_render(page: &Rc<PageDom>) {
    before_render_inner(page, true);
}

/// Same as [`before_render`], but runs during HTML "update the rendering" Step 11 so due events
/// fire synchronously before `requestAnimationFrame` callbacks are snapshotted.
pub(crate) fn before_render_in_frame(page: &Rc<PageDom>) {
    before_render_inner(page, false);
}

fn before_render_inner(page: &Rc<PageDom>, defer: bool) {
    let state = &page.animation_events;
    if page.is_disposed() || page.scripting_disabled() {
        return;
    }
    snapshot_driven(page);
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        let Some(layout) = page.try_layout() else { return };
        let style = layout.style();
        if !state.tracking(&dom, style, page.document()) || state.stamp.get() == Some(style.observation_stamp(&dom)) {
            return;
        }
    }
    update(page, defer);
    // Any newly created scroll-driven animation discovered during this rendering frame's own
    // pre-rAF update is also snapshotted for this frame.
    snapshot_driven(page);
}

/// `getAnimations()`: the CSS animations and transitions of the document,
/// its style brought up to date first (as a style flush would; their
/// events due now fire in a task of their own). From the first call on,
/// they are kept without listeners.
pub(crate) fn runs(page: &Rc<PageDom>) -> Vec<Run> {
    let state = &page.animation_events;
    if page.is_disposed() || page.scripting_disabled() {
        return Vec::new();
    }
    state.listed.set(true);
    let current = {
        let Ok(dom) = page.dom.try_borrow() else { return Vec::new() };
        let Some(layout) = page.try_layout() else { return Vec::new() };
        let style = layout.style();
        if state.rules(&dom, style).has_containers() {
            layout.sync_before_rect_query(&dom);
        }
        track_style_changes(state, &dom, style);
        style.engine_styled(&dom);
        state.stamp.get() == Some(style.observation_stamp(&dom))
    };
    if !current {
        update(page, true);
    }
    let dom = page.dom.borrow();
    let animations = state.animations.borrow();
    let transitions = state.transitions.borrow();
    let rules = page.try_layout().map(|layout| state.rules(&dom, layout.style()));
    transitions
        .iter()
        .map(|t| (t, true))
        .chain(animations.iter().map(|t| (t, false)))
        .filter(|(t, _)| t.live.get() && dom.is_alive(t.el) && dom.is_connected(t.el).unwrap_or(false))
        .map(|(t, transition)| {
            let style = t.timing.as_ref().map(|t| &t.style);
            Run {
                id: t.id,
                el: t.el,
                pseudo: t.pseudo,
                timeline: (t.driven && !transition)
                    .then(|| {
                        let layout = page.try_layout()?;
                        let style = style_of_target(layout.style(), &dom, t.el, t.pseudo)?;
                        let index = t.timing.as_ref().map_or(0, |x| x.index);
                        let (start, end) = pyro_dom::timing::range_text(&style, index);
                        Some((pyro_dom::timing::timeline_text(&style, index), start, end))
                    })
                    .flatten(),
                transition,
                name: if transition { shown_property(&t.name).to_owned() } else { t.name.clone() },
                start_ms: t.start_ms,
                generation: t.generation,
                delay_ms: t.delay_ms,
                duration_ms: t.duration_ms,
                iterations: t.iterations,
                direction: style.map_or("normal", |s| s.direction.as_str()).to_owned(),
                fill: match style {
                    Some(s) => s.fill.clone(),
                    None => "backwards".to_owned(),
                },
                easing: match transition {
                    // (Sampled at full precision; shown as it serializes.)
                    true => t.easing.as_deref().map_or_else(|| "ease".to_owned(), pyro_dom::timing::shown_easing),
                    false => "linear".to_owned(),
                },
                keyframe_easing: style.and_then(|s| s.easing.as_deref()).map_or_else(|| "ease".into(), pyro_dom::timing::shown_easing),
                composition: style.map_or("replace", |s| s.composition.as_str()).to_owned(),
                paused_at: t.paused_at,
                trigger: t.timing.as_ref().and_then(|timing| {
                    let item = timing.trigger.clone()?;
                    let resolved = (|| {
                        let layout = page.try_layout()?;
                        let style = layout.style();
                        let style_of = |e: NodeId| style.stylo_style(&dom, e);
                        resolve_trigger(rules.as_ref()?, &dom, page.document(), t.el, &item, &style_of)
                    })();
                    Some((item, resolved, timing.style.paused))
                }),
            }
        })
        .collect()
}

/// pyro: the timeline trigger the `animation-trigger` item (`<name> <action>...`) of `el` names:
/// the element declaring it and its computed values (`TimingRules::timeline_trigger`); `None`:
/// no trigger of that name is visible to `el`.
fn resolve_trigger(
    rules: &TimingRules,
    dom: &pyro_dom::Dom,
    doc: NodeId,
    el: NodeId,
    item: &str,
    style_of: pyro_dom::timing::StyleOf<'_>,
) -> Option<(NodeId, Vec<String>)> {
    let name = item.split_whitespace().next()?;
    rules.timeline_trigger(dom, doc, el, name, style_of)
}

/// Script read `el`'s computed style: a style flush, as any layout read.
pub(crate) fn observe(page: &Rc<PageDom>, el: NodeId) {
    style_flush(page, Some(el));
}

/// Script forced a style flush (a style or layout read, of `read` when
/// known): a style change event of the elements whose style changed. Costs
/// one flag check without a transition listener, and one stamp check while
/// the style is unchanged.
pub(crate) fn style_flush(page: &Rc<PageDom>, read: Option<NodeId>) {
    crate::smil::sync_classes(page);
    let state = &page.animation_events;
    // Fast path: repeated style/layout reads (`getComputedStyle`, `getBoundingClientRect`)
    // within the same unchanged DOM/style stamp when no animations or transitions are
    // tracked skip double-borrowing `dom` and calling `take_anchor_evals`.
    let (stamp, pending, has_containers) = {
        let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return };
        if page.is_disposed() || page.scripting_disabled() {
            return;
        }
        let style = layout.style();
        let has_containers = state.rules(&dom, style).has_containers();
        if has_containers {
            layout.sync_before_rect_query(&dom);
        }
        let stamp = style.observation_stamp(&dom);
        if state.idle_flush_stamp.get() == Some(stamp) && !dom.smil_seen() && !state.listed.get() {
            return;
        }
        let pending = (dom.smil_seen() || state.tracking(&dom, style, page.document()))
            && (state.stamp.get() != Some(stamp) || has_containers);
        (stamp, pending, has_containers)
    };
    if pending {
        state.idle_flush_stamp.set(None);
        update(page, true);
        if has_containers {
            {
                let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return };
                layout.sync_before_rect_query(&dom);
            }
            update(page, true);
        }
    }
    let mut planned = Vec::new();
    {
        let Ok(dom) = page.dom.try_borrow() else { return };
        if page.is_disposed() || page.scripting_disabled() {
            return;
        }
        let Some(layout) = page.try_layout() else { return };
        let style = layout.style();
        if !state.transitions_tracked(&dom, style) {
            // (As `update`: untracked style changes and used `anchor()` px changes are dropped.)
            style.set_track_style_changes(false);
            let _ = style.take_style_changes(&dom);
            let _ = style.take_anchor_evals(&dom);
            if !dom.smil_seen() && !state.tracking(&dom, style, page.document()) {
                state.idle_flush_stamp.set(Some(stamp));
            }
            return;
        }
        track_style_changes(state, &dom, style);
        // The flush itself: syncing styles registers new `<style>` sheets and
        // detects transitions started by DOM/style changes. Paint-only
        // animation ticks (e.g. `animate-pulse` opacity) cannot start a
        // transition, so avoid re-syncing styles on every geometry read.
        style.engine_styled_for_layout(&dom);
        let now_ms = state.task_now(page);
        transitions_from_changes(state, &dom, style, now_ms, &mut planned);
        if let Some(el) = read {
            style_read_hidden_content(state, &dom, style, el);
        }
        // The read that follows reports the transitions just started (`transition_value`).
        if state.transitions.try_borrow().is_ok_and(|t| !t.is_empty()) {
            state.install_source(page, style);
        }
    }
    finish_overlay_exits(page);
    sync_canceled_runs(page);
    schedule(page, planned, true);
}

/// Whether hiding `el` (a popover or modal dialog) may start an `overlay` transition, which keeps
/// it in the top layer until it ends: a transition of `overlay` (or `all`) with
/// `transition-behavior: allow-discrete` (css-position-4 §4.1).
pub(crate) fn may_transition_overlay(page: &Rc<PageDom>, el: NodeId) -> bool {
    let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) else { return false };
    let style = layout.style();
    let rules = page.animation_events.rules(&dom, style);
    if !rules.animates() {
        return false;
    }
    let style_of = |e: NodeId| style.stylo_style(&dom, e);
    rules
        .element(&dom, el, &style_of)
        .transitions
        .iter()
        .any(|t| t.allow_discrete && matches!(t.property.as_str(), "overlay" | "all"))
}

/// Hiding `el` (kept in the top layer for its `overlay` transition) after its style flush
/// ([`style_flush`]): an `overlay` transition of `el` started in this task, its `transitionstart`
/// not fired (a pending transition, its time still 0: typically `none` → `auto` when it was shown
/// and hidden with no rendering in between, the show's flush styling it out of the top layer and
/// the hide's in it), is dropped without events, as if never started. Reversing it at the next
/// style change event would shorten the `auto` → `none` transition that keeps the element in the
/// top layer by its progress, 0, taking the element out at once (WPT css-position
/// `overlay/overlay-transition-backdrop`). One started in an earlier task (an opening that
/// rendered) is reversed as usual. (A `transitionrun` a listener already heard gets no
/// `transitioncancel`.)
pub(crate) fn drop_unrendered_overlay_transition(page: &Rc<PageDom>, el: NodeId) {
    let state = &page.animation_events;
    let now = state.task_now(page);
    let Ok(mut transitions) = state.transitions.try_borrow_mut() else { return };
    let count = transitions.len();
    transitions.retain(|t| {
        let unrendered = t.el == el
            && matches!(t.pseudo, None | Some(PseudoElement::PickerSelect))
            && t.name == "overlay"
            && t.live.get()
            && !t.ended.get()
            && t.start_ms == now
            && t.progress.get() == 0;
        if unrendered {
            t.live.set(false);
        }
        !unrendered
    });
    if transitions.len() != count {
        drop(transitions);
        state.bump();
        // (The `CSSTransition` script may hold goes idle.)
        if state.listed.get() {
            crate::animations::push_css_runs(page, false);
        }
    }
}

/// The elements kept in the top layer after leaving it ([`pyro_dom::Dom::keep_in_top_layer`])
/// whose `overlay` transition did not start or is over leave it now.
fn finish_overlay_exits(page: &Rc<PageDom>) {
    let leaving = match page.dom.try_borrow() {
        Ok(dom) => dom.top_layer_leaving(),
        Err(_) => return,
    };
    if leaving.is_empty() {
        return;
    }
    let done: Vec<NodeId> = {
        let transitions = page.animation_events.transitions.borrow();
        leaving
            .into_iter()
            .filter(|&el| !transitions.iter().any(|t| t.el == el && t.name == "overlay" && t.live.get() && !t.ended.get()))
            .collect()
    };
    if let Ok(mut dom) = page.dom.try_borrow_mut() {
        for el in done {
            dom.finish_top_layer_exit(el);
        }
    }
}

/// Script read layout (a box, an offset, a scroll position) of `el`: the
/// read lays the document out anyway, so the engine is synced whole first
/// and the style flush finds its styles current, instead of a style-only
/// sync right before the read's full one (two syncs per read of a changed
/// document).
pub(crate) fn layout_flush(page: &Rc<PageDom>, el: NodeId) {
    // Embedded `<object>` / `<embed>` documents contribute their SVG intrinsic size to the
    // parent box; refresh their frame documents even when only the child DOM mutated.
    let state = &page.animation_events;
    if let (Ok(dom), Some(hooks)) = (page.dom.try_borrow(), page.hooks()) {
        if dom.object_or_embed_seen() {
            let version = dom.version_raw();
            let mut cache = state.object_owners_cache.borrow_mut();
            let needs_scan = cache.as_ref().is_none_or(|(v, _)| *v != version);
            if needs_scan {
                let owners: Vec<NodeId> = dom
                    .document_element(page.document())
                    .ok()
                    .flatten()
                    .and_then(|root| dom.descendants(root).ok())
                    .into_iter()
                    .flatten()
                    .filter(|&node| dom.is_document_object(node))
                    .collect();
                *cache = Some((version, owners));
            }
            let owners = cache.as_ref().map(|(_, o)| o.clone()).unwrap_or_default();
            drop(cache);
            drop(dom);
            if !owners.is_empty() {
                hooks.refresh_frame_documents(&owners);
            }
        }
    }
    // Fast path: repeated layout reads (`getBoundingClientRect`, `offset*`,
    // `client*`) within the same unchanged DOM/style stamp when no animations
    // or transitions are tracked and layout is already synced.
    if let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) {
        let stamp = layout.style().observation_stamp(&dom);
        if state.idle_layout_stamp.get() == Some(stamp)
            && !dom.smil_seen()
            && !state.listed.get()
            && layout.style().engine_current(&dom)
        {
            return;
        }
    }
    // pyro: an iframe showing a responsively embedded document is read at its content's size.
    page.sync_responsive_frames();
    let mut synced_stamp = None;
    if let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) {
        if !page.is_disposed() && !page.scripting_disabled() {
            track_style_changes(state, &dom, layout.style());
        }
        layout.synced_geometry_source(&dom);
        if !dom.smil_seen() && !state.listed.get() && !state.tracking(&dom, layout.style(), page.document()) {
            synced_stamp = Some(layout.style().observation_stamp(&dom));
        }
    }
    style_flush(page, Some(el));
    crate::layout_api::apply_owed_scroll_anchors(page);
    if let Some(stamp) = synced_stamp {
        if state.idle_flush_stamp.get() == Some(stamp) {
            state.idle_layout_stamp.set(Some(stamp));
        }
    }
}

/// Once transitions are tracked, the engine keeps the elements whose style a
/// restyle replaces ([`pyro_dom::style::StyleEngine::take_style_changes`]).
/// Set before every style sync, so that the first sync after a transition
/// listener appeared records its changes.
/// pyro: style changes are tracked before a layout outside the animation frames (the load gate's,
/// `PageDom::css_images_delay_load`) applies them: the transitions they start are not lost.
pub(crate) fn track_before_layout(page: &PageDom) {
    if let (Ok(dom), Some(layout)) = (page.dom.try_borrow(), page.try_layout()) {
        track_style_changes(&page.animation_events, &dom, layout.style());
    }
}

fn track_style_changes(state: &State, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine) {
    style.set_track_style_changes(state.transitions_tracked(dom, style));
}

/// A style change event of the elements whose computed style the engine
/// replaced since the last one: the transitions their before-change and
/// after-change styles start. Nothing to read when nothing changed.
fn transitions_from_changes(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    now_ms: f64,
    planned: &mut Vec<Planned>,
) {
    drop_removed_hidden_roots(state, dom);
    cancel_orphaned_transitions(state, dom, style, now_ms, planned);
    let mut changes = style.take_style_changes(dom);
    // The elements whose used `anchor()`/`anchor-size()` px changed since the last style change
    // event, with their px then and now.
    let mut evals: FxHashMap<NodeId, ([Option<f32>; 10], [Option<f32>; 10])> =
        style.take_anchor_evals(dom).into_iter().map(|(el, before, after)| (el, (before, after))).collect();
    let rules = state.rules(dom, style);
    let has_marker_rules = rules.has_marker_rules();
    let has_picker_rules = rules.has_picker_rules();
    let has_backdrop_rules = rules.has_backdrop_rules();
    let try_nodes = style.position_try_nodes(dom);
    let has_try = !try_nodes.is_empty() || !state.try_style_before.borrow().is_empty();
    if changes.is_empty() && evals.is_empty() && !has_marker_rules && !has_picker_rules && !has_backdrop_rules && !has_try {
        return;
    }
    // Process ancestors before descendants (and elements before their pseudo-elements) so a
    // descendant's after-change style sees transitions that start on an ancestor in this pass.
    let node_depth = |mut id: NodeId| {
        let mut depth = 0usize;
        while let Some(parent) = pyro_dom::style::flat_tree_parent_element_id(dom, id) {
            depth += 1;
            id = parent;
        }
        depth
    };
    changes.sort_by_key(|(el, pseudo, _, _)| (node_depth(*el), pseudo.is_some()));

    let mut starting = Starting::default();
    let mut hidden = FxHashSet::default();
    let mut try_handled = FxHashSet::default();
    let mut newly_shown = FxHashSet::default();
    let mut active_nodes: FxHashSet<NodeId> = state
        .transitions
        .borrow()
        .iter()
        .filter(|t| t.live.get() && !t.ended.get() && t.pseudo.is_none())
        .map(|t| t.el)
        .collect();
    let mut before_nodes: FxHashMap<NodeId, StyleSnapshot> = FxHashMap::default();
    let root_el = dom.document_element(style.document()).ok().flatten();

    // Returns the `before` style of a transitioning ancestor `anc` for `longhand` (used to check
    // whether a descendant's font-relative change came solely from an ancestor's transitioning
    // `font-size` / `line-height`).
    let anc_before_style = |starting: &Starting,
                            before_nodes: &FxHashMap<NodeId, StyleSnapshot>,
                            anc: NodeId,
                            longhand: &str|
     -> Option<StyleSnapshot> {
        for t in starting.timelines.iter().rev() {
            if t.el == anc && t.pseudo.is_none() && t.name == longhand {
                return t.styles.as_ref().map(|(b, _)| b.clone());
            }
        }
        if starting
            .keys
            .get(&(anc, None))
            .is_some_and(|keys| keys.iter().any(|(name, _)| name == longhand))
        {
            return None;
        }
        let running = state.transitions.borrow();
        for t in running.iter().rev() {
            if t.el == anc
                && t.pseudo.is_none()
                && t.live.get()
                && !t.ended.get()
                && !starting.ended.contains(&t.id)
                && t.name == longhand
            {
                return before_nodes
                    .get(&anc)
                    .cloned()
                    .or_else(|| t.styles.as_ref().map(|(b, _)| b.clone()));
            }
        }
        None
    };

    let ancestor_suppression = |starting: &Starting,
                                active_nodes: &FxHashSet<NodeId>,
                                before_nodes: &FxHashMap<NodeId, StyleSnapshot>,
                                el: NodeId,
                                pseudo: Option<PseudoElement>,
                                before: &StyleSnapshot,
                                now: &StyleSnapshot|
     -> (FxHashSet<String>, Option<StyleSnapshot>) {
        if active_nodes.is_empty() {
            return (FxHashSet::default(), None);
        }
        let mut has_anc = false;
        let mut walk = if pseudo.is_some() {
            Some(el)
        } else {
            pyro_dom::style::flat_tree_parent_element_id(dom, el)
        };
        while let Some(anc) = walk {
            if active_nodes.contains(&anc) {
                has_anc = true;
                break;
            }
            walk = pyro_dom::style::flat_tree_parent_element_id(dom, anc);
        }
        if !has_anc && !root_el.is_some_and(|r| r != el && active_nodes.contains(&r)) {
            return (FxHashSet::default(), None);
        }
        let inherits_both = |s_before: &StyleSnapshot, s_now: &StyleSnapshot, prop: &str| {
            pyro_dom::animation::is_inherited_longhand(s_before, prop)
                && pyro_dom::animation::is_inherited_longhand(s_now, prop)
        };
        let find_inherited_anc = |prop: &str| -> Option<NodeId> {
            if !inherits_both(before, now, prop) {
                return None;
            }
            let mut cur_el = el;
            let mut cur_pseudo = pseudo;
            loop {
                let next_el = match cur_pseudo {
                    Some(_) => cur_el,
                    None => pyro_dom::style::flat_tree_parent_element_id(dom, cur_el)?,
                };
                if active_nodes.contains(&next_el) && anc_before_style(starting, before_nodes, next_el, prop).is_some() {
                    return Some(next_el);
                }
                let next_now = style.stylo_style(dom, next_el)?;
                let next_before = before_nodes.get(&next_el).unwrap_or(&next_now);
                if !inherits_both(next_before, &next_now, prop) {
                    return None;
                }
                cur_el = next_el;
                cur_pseudo = None;
            }
        };
        let mut suppressed = FxHashSet::default();
        let mut anc_walk = if pseudo.is_some() {
            Some(el)
        } else {
            pyro_dom::style::flat_tree_parent_element_id(dom, el)
        };
        while let Some(anc) = anc_walk {
            if active_nodes.contains(&anc) {
                for t in starting.timelines.iter() {
                    if t.el == anc && t.pseudo.is_none() && !suppressed.contains(&t.name) && find_inherited_anc(&t.name).is_some() {
                        suppressed.insert(t.name.clone());
                    }
                }
                for t in state.transitions.borrow().iter() {
                    if t.el == anc
                        && t.pseudo.is_none()
                        && t.live.get()
                        && !t.ended.get()
                        && !starting.ended.contains(&t.id)
                        && !suppressed.contains(&t.name)
                        && find_inherited_anc(&t.name).is_some()
                    {
                        suppressed.insert(t.name.clone());
                    }
                }
            }
            anc_walk = pyro_dom::style::flat_tree_parent_element_id(dom, anc);
        }
        let resampled = if pyro_dom::animation::uses_font_relative_units(now) {
            let size = find_inherited_anc("font-size").and_then(|anc| anc_before_style(starting, before_nodes, anc, "font-size"));
            let line = find_inherited_anc("line-height").and_then(|anc| anc_before_style(starting, before_nodes, anc, "line-height"));
            let root_size = root_el
                .filter(|r| *r != el && active_nodes.contains(r))
                .and_then(|r| anc_before_style(starting, before_nodes, r, "font-size"));
            if size.is_some() || line.is_some() || root_size.is_some() {
                style.resampled_font_style(dom, el, pseudo, size.as_deref(), line.as_deref(), root_size.as_deref())
            } else {
                None
            }
        } else {
            None
        };
        (suppressed, resampled)
    };

    for (el, pseudo, before, now) in changes {
        // Connected elements only (includes shadow trees whose rules `TimingRules` indexes).
        if !dom.is_connected(el).unwrap_or(false) {
            continue;
        }
        // A `::before`/`::after` whose style changed while both styles generate a box (its
        // element's style change event is its own; one that comes or goes has no before-change
        // style, css-transitions-1 §3).
        if let Some(pseudo) = pseudo {
            let generates = pyro_dom::timing::generates_pseudo_box_for;
            if generates(pseudo, &before) && generates(pseudo, &now) && !displays_none_or_hidden(dom, style, el) {
                let (suppressed, resampled) = ancestor_suppression(&starting, &active_nodes, &before_nodes, el, Some(pseudo), &before, &now);
                start_transitions_of(state, dom, style, &rules, el, Some(pseudo), &before, &now, now_ms, &suppressed, resampled.as_ref(), &mut starting);
            }
            continue;
        }
        let (before, now) = if !displays_none(&now) {
            if let Some(try_now) = style.rendered_try_style(el) {
                try_handled.insert(el);
                let prev_try = state.try_style_before.borrow_mut().insert(el, try_now.clone());
                (prev_try.unwrap_or(before), try_now)
            } else if let Some(prev_try) = state.try_style_before.borrow_mut().remove(&el) {
                try_handled.insert(el);
                (prev_try, now)
            } else {
                (before, now)
            }
        } else {
            state.try_style_before.borrow_mut().remove(&el);
            (before, now)
        };
        let (before, now) = anchor_px_styles(style, el, before, now, evals.remove(&el));
        before_nodes.insert(el, before.clone());
        let picker_hidden = enclosing_select_picker(dom, el).map(|select| {
            let was = state
                .picker_before
                .borrow()
                .get(&select)
                .is_none_or(|p| !pyro_dom::timing::generates_pseudo_box_for(PseudoElement::PickerSelect, p));
            let now_style = style.pseudo_style(dom, select, PseudoElement::PickerSelect, false);
            let now = now_style.as_ref().is_none_or(|p| {
                !pyro_dom::timing::generates_pseudo_box_for(PseudoElement::PickerSelect, p)
                    && !transitions_display_for(dom, style, &rules, select, Some(PseudoElement::PickerSelect), p)
            });
            (was, now)
        });
        let (was_none, is_none) = (
            displays_none(&before) || picker_hidden.is_some_and(|(w, _)| w),
            displays_none(&now) || picker_hidden.is_some_and(|(_, n)| n),
        );
        let prev_len = starting.timelines.len();
        if !was_none && !is_none {
            let (suppressed, resampled) = ancestor_suppression(&starting, &active_nodes, &before_nodes, el, None, &before, &now);
            start_transitions_of(state, dom, style, &rules, el, None, &before, &now, now_ms, &suppressed, resampled.as_ref(), &mut starting);
        } else if !was_none && is_none && transitions_display(dom, style, &rules, el, &now) {
            // A box going `display: none` with a discrete `display` transition stays rendered while it
            // runs (css-display-4 §2.1, `transition-behavior: allow-discrete`): its transitions start.
            // (One without its own `display` change, inside such a box, has no rendered box to animate.)
            start_transitions(state, dom, style, &rules, el, &before, &now, now_ms, &mut starting);
        } else {
            // `display: none` at either style change event: not rendered then, so
            // no transitions (and no before-change style once shown), unless the
            // engine's `display: none` is Chrome's `content-visibility: hidden`
            // (a closed `<details>`'s content, `hidden=until-found`), which keeps
            // the style.
            let content = is_none && hides_content(dom, el);
            let was_content = was_none && !is_none && state.hidden_roots.borrow_mut().remove(&el);
            if content {
                keep_hidden_content(state, dom, style, &rules, el);
            } else if is_none {
                drop_hidden_content(state, dom, el);
                if !was_none {
                    hidden.insert(el);
                    if dom.in_top_layer(el) && transitions_discrete_property(dom, style, &rules, el, None, &now, "overlay") {
                        let mut only = Starting::default();
                        start_transitions(state, dom, style, &rules, el, &before, &now, now_ms, &mut only);
                        only.timelines.retain(|t| t.name == "overlay");
                        only.events.retain(|e| e.name == "overlay");
                        only.keys.clear();
                        only.commit(state, planned);
                    }
                }
            }
            if was_content {
                reveal_hidden_content(state, dom, style, &rules, el, now_ms, &mut starting);
            }
            if (content || !is_none) && (was_content || content || !was_none) {
                let (suppressed, resampled) = ancestor_suppression(&starting, &active_nodes, &before_nodes, el, None, &before, &now);
                start_transitions_of(state, dom, style, &rules, el, None, &before, &now, now_ms, &suppressed, resampled.as_ref(), &mut starting);
            } else if was_none && !is_none && !was_content {
                newly_shown.insert(el);
                // Shown from `display: none`: no before-change style, but its starting style
                // (`@starting-style`) stands for one (css-transitions-2 §3.2).
                if let Some(start) = style.starting_style(dom, el) {
                    let (suppressed, resampled) = ancestor_suppression(&starting, &active_nodes, &before_nodes, el, None, &start, &now);
                    start_transitions_of(state, dom, style, &rules, el, None, &start, &now, now_ms, &suppressed, resampled.as_ref(), &mut starting);
                }
                // (Its `::before` and `::after` too: their own starting styles, as they come to
                // generate a box with it.)
                if !is_none {
                    for pseudo in [PseudoElement::Before, PseudoElement::After, PseudoElement::Marker] {
                        let (Some(start), Some(now)) = (style.pseudo_starting_style(dom, el, pseudo), style.pseudo_style(dom, el, pseudo, false)) else {
                            continue;
                        };
                        let generates = pyro_dom::timing::generates_pseudo_box_for;
                        if generates(pseudo, &start) && generates(pseudo, &now) && !displays_none_or_hidden(dom, style, el) {
                            let (suppressed, resampled) = ancestor_suppression(&starting, &active_nodes, &before_nodes, el, Some(pseudo), &start, &now);
                            start_transitions_of(state, dom, style, &rules, el, Some(pseudo), &start, &now, now_ms, &suppressed, resampled.as_ref(), &mut starting);
                        }
                    }
                }
            }
        }
        if starting.timelines.len() > prev_len {
            active_nodes.insert(el);
        }
    }
    if has_try {
        let mut seen = FxHashSet::default();
        let tracked: Vec<NodeId> = state.try_style_before.borrow().keys().copied().collect();
        for el in try_nodes.into_iter().chain(tracked) {
            if !seen.insert(el) || try_handled.contains(&el) {
                continue;
            }
            if !dom.is_connected(el).unwrap_or(false) || hidden.contains(&el) || displays_none_or_hidden(dom, style, el) {
                state.try_style_before.borrow_mut().remove(&el);
                continue;
            }
            let Some(primary) = style.stylo_style(dom, el) else {
                state.try_style_before.borrow_mut().remove(&el);
                continue;
            };
            if let Some(try_now) = style.rendered_try_style(el) {
                let prev = state.try_style_before.borrow_mut().insert(el, try_now.clone());
                let eff_before = if let Some(p) = prev {
                    p
                } else if !newly_shown.contains(&el) {
                    primary
                } else {
                    continue;
                };
                let (before, now) = anchor_px_styles(style, el, eff_before, try_now, evals.remove(&el));
                start_transitions(state, dom, style, &rules, el, &before, &now, now_ms, &mut starting);
            } else if let Some(prev) = state.try_style_before.borrow_mut().remove(&el) {
                let (before, now) = anchor_px_styles(style, el, prev, primary, evals.remove(&el));
                start_transitions(state, dom, style, &rules, el, &before, &now, now_ms, &mut starting);
            }
        }
    }
    // An element whose `anchor()`/`anchor-size()` px changed with no style change (its anchor
    // moved or resized, another element took the anchor name): its computed values changed, as
    // Chrome computes them to px (WPT css-anchor-position `anchor-transition-eval`, `-name`).
    for (el, (px_before, px_now)) in evals {
        if !dom.is_connected(el).unwrap_or(false) || hidden.contains(&el) {
            continue;
        }
        let Some(now) = style.stylo_style(dom, el) else { continue };
        if displays_none(&now) || displays_none_or_hidden(dom, style, el) {
            continue;
        }
        let (before, now) = anchor_px_pair(&now, &now, &px_before, &px_now);
        start_transitions(state, dom, style, &rules, el, &before, &now, now_ms, &mut starting);
    }
    if has_marker_rules {
        let generates = pyro_dom::timing::generates_pseudo_box_for;
        let mut seen = FxHashSet::default();
        let tracked: Vec<NodeId> = state.marker_before.borrow().keys().copied().collect();
        for el in rules
            .marker_candidates(dom, style.document())
            .into_iter()
            .chain(tracked)
            .chain(before_nodes.keys().copied())
        {
            if !seen.insert(el) {
                continue;
            }
            if !dom.is_connected(el).unwrap_or(false) || hidden.contains(&el) || displays_none_or_hidden(dom, style, el) {
                state.marker_before.borrow_mut().remove(&el);
                continue;
            }
            let Some(m_now) = style.pseudo_style(dom, el, PseudoElement::Marker, false) else {
                state.marker_before.borrow_mut().remove(&el);
                continue;
            };
            let prev = state.marker_before.borrow_mut().insert(el, m_now.clone());
            if let Some(m_before) = prev {
                if generates(PseudoElement::Marker, &m_before) && generates(PseudoElement::Marker, &m_now) {
                    let empty = FxHashSet::default();
                    start_transitions_of(
                        state, dom, style, &rules, el, Some(PseudoElement::Marker), &m_before, &m_now, now_ms, &empty, None, &mut starting,
                    );
                }
            }
        }
    }
    if has_picker_rules {
        let generates = pyro_dom::timing::generates_pseudo_box_for;
        let mut seen = FxHashSet::default();
        let tracked: Vec<NodeId> = state.picker_before.borrow().keys().copied().collect();
        for el in rules.picker_candidates(dom, style.document()).into_iter().chain(tracked) {
            if !seen.insert(el) {
                continue;
            }
            if !dom.is_connected(el).unwrap_or(false) || hidden.contains(&el) || displays_none_or_hidden(dom, style, el) {
                state.picker_before.borrow_mut().remove(&el);
                continue;
            }
            let Some(p_now) = style.pseudo_style(dom, el, PseudoElement::PickerSelect, false) else {
                state.picker_before.borrow_mut().remove(&el);
                continue;
            };
            let prev = state.picker_before.borrow_mut().insert(el, p_now.clone());
            let now_shown = generates(PseudoElement::PickerSelect, &p_now);
            let before = match prev {
                Some(p_before)
                    if generates(PseudoElement::PickerSelect, &p_before)
                        && (now_shown
                            || transitions_display_for(dom, style, &rules, el, Some(PseudoElement::PickerSelect), &p_now)) =>
                {
                    Some(p_before)
                }
                _ if now_shown => style
                    .pseudo_starting_style(dom, el, PseudoElement::PickerSelect)
                    .filter(|start| generates(PseudoElement::PickerSelect, start)),
                _ => None,
            };
            if let Some(p_before) = before {
                let empty = FxHashSet::default();
                start_transitions_of(
                    state,
                    dom,
                    style,
                    &rules,
                    el,
                    Some(PseudoElement::PickerSelect),
                    &p_before,
                    &p_now,
                    now_ms,
                    &empty,
                    None,
                    &mut starting,
                );
            }
        }
    }
    if has_backdrop_rules {
        let mut seen = FxHashSet::default();
        let tracked: Vec<NodeId> = state.backdrop_before.borrow().keys().copied().collect();
        for el in dom.top_layer().iter().copied().chain(tracked) {
            if !seen.insert(el) {
                continue;
            }
            if !dom.is_connected(el).unwrap_or(false)
                || !dom.in_top_layer(el)
                || hidden.contains(&el)
                || displays_none_or_hidden(dom, style, el)
            {
                state.backdrop_before.borrow_mut().remove(&el);
                continue;
            }
            let Some(b_now) = style.pseudo_style(dom, el, PseudoElement::Backdrop, true) else {
                state.backdrop_before.borrow_mut().remove(&el);
                continue;
            };
            let prev = state.backdrop_before.borrow_mut().insert(el, b_now.clone());
            let before = prev.or_else(|| style.pseudo_starting_style(dom, el, PseudoElement::Backdrop));
            if let Some(b_before) = before {
                let empty = FxHashSet::default();
                start_transitions_of(
                    state,
                    dom,
                    style,
                    &rules,
                    el,
                    Some(PseudoElement::Backdrop),
                    &b_before,
                    &b_now,
                    now_ms,
                    &empty,
                    None,
                    &mut starting,
                );
            }
        }
    }
    starting.commit(state, planned);
    if !hidden.is_empty() {
        let mut running = state.transitions.borrow_mut();
        let previous = running.len();
        running.retain(|transition| {
            if !hidden.iter().any(|&root| root == transition.el || is_ancestor(dom, root, transition.el))
                || (transition.name == "overlay" && dom.in_top_layer(transition.el))
            {
                return true;
            }
            cancel_running(state, transition, now_ms, planned);
            false
        });
        if running.len() != previous {
            state.bump();
        }
    }
}

/// The before-change and after-change styles `before` and `now` of `el` with their `anchor()` and
/// `anchor-size()` insets and sizes computed to the px layout used then and now (`eval`: the px of
/// an element whose px changed since the last style change event; otherwise its px now, for both),
/// as Chrome computes them before it transitions: a changed `position-anchor` or anchor
/// transitions though the text of `top: anchor(top)` stays the same.
fn anchor_px_styles(
    style: &pyro_dom::style::StyleEngine,
    el: NodeId,
    before: StyleSnapshot,
    now: StyleSnapshot,
    eval: Option<([Option<f32>; 10], [Option<f32>; 10])>,
) -> (StyleSnapshot, StyleSnapshot) {
    let queries = |s: &StyleSnapshot| (0..10).any(|slot| pyro_dom::animation::anchor_slot_queries(s, slot));
    if eval.is_none() && !queries(&before) && !queries(&now) {
        return (before, now);
    }
    let Some((px_before, px_now)) = eval.or_else(|| style.anchor_used(el).map(|px| (px, px))) else {
        return (before, now);
    };
    anchor_px_pair(&before, &now, &px_before, &px_now)
}

/// [`anchor_px_styles`] with the px known: a slot is replaced in both styles, or (one of them
/// without its px) in neither.
fn anchor_px_pair(
    before: &StyleSnapshot,
    now: &StyleSnapshot,
    px_before: &[Option<f32>; 10],
    px_now: &[Option<f32>; 10],
) -> (StyleSnapshot, StyleSnapshot) {
    let queries = pyro_dom::animation::anchor_slot_queries;
    let both = |slot: usize| {
        (!queries(before, slot) || px_before[slot].is_some()) && (!queries(now, slot) || px_now[slot].is_some())
    };
    (
        pyro_dom::animation::with_anchor_px(before, px_before, both).unwrap_or_else(|| before.clone()),
        pyro_dom::animation::with_anchor_px(now, px_now, both).unwrap_or_else(|| now.clone()),
    )
}

/// Cancels running transition `transition` (unless it ended or was canceled already): its
/// `transitioncancel`, whose `elapsedTime` is how far its active phase got.
fn cancel_running(state: &State, transition: &Timeline, now_ms: f64, planned: &mut Vec<Planned>) {
    if transition.live.replace(false) && !transition.ended.get() {
        state.runs_canceled.set(true);
        let local = state.scripted.borrow().values().find(|effect| effect.css_id() == Some(transition.id))
            .and_then(|effect| effect.current(now_ms)).unwrap_or(now_ms - transition.start_ms);
        let mut event = cancel_event(transition.el, transition.pseudo, &transition.name);
        event.elapsed_s = (local - transition.delay_ms).clamp(0.0, transition.duration_ms) / 1000.0;
        planned.push(event);
    }
}

/// The running transitions whose target is no longer rendered where it started are canceled
/// (css-transitions-1 §3: "if an element is no longer in the document, implementations must
/// cancel any running transitions on it"; Chrome cancels them too when the element is moved, even
/// back under the same parent, and when its `::before`/`::after` stops generating a box):
/// - those of the elements removed from the tree (a subtree's) since the last style change
///   event, whether or not they were inserted again since;
/// - those of a pseudo-element its element no longer generates (`content: none`).
///
/// One counter check while nothing was removed and no pseudo-element transitions.
fn cancel_orphaned_transitions(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    now_ms: f64,
    planned: &mut Vec<Planned>,
) {
    let removals = dom.removal_count();
    let since = state.transitions_removals.replace(removals);
    let Ok(mut running) = state.transitions.try_borrow_mut() else { return };
    if running.is_empty() {
        return;
    }
    // `None`: the log does not go back far enough; every element out of the document then.
    let removed: Option<Option<FxHashSet<NodeId>>> =
        (since != removals).then(|| dom.nodes_removed_since(since).map(|nodes| nodes.into_iter().collect()));
    let has_pseudo = running.iter().any(|t| t.pseudo.is_some() && t.live.get());
    if removed.is_none() && !has_pseudo {
        return;
    }
    let active_picker_display: FxHashSet<NodeId> = running
        .iter()
        .filter(|t| {
            t.pseudo == Some(PseudoElement::PickerSelect)
                && t.name == "display"
                && t.live.get()
                && !t.ended.get()
        })
        .map(|t| t.el)
        .collect();
    let previous = running.len();
    running.retain(|transition| {
        let gone = match &removed {
            Some(Some(nodes)) => nodes.contains(&transition.el),
            Some(None) => !dom.is_connected(transition.el).unwrap_or(false),
            None => false,
        };
        let pseudo_gone = !gone
            && transition.live.get()
            && !transition.ended.get()
            && transition.pseudo.is_some_and(|pseudo| {
                if pseudo == PseudoElement::PickerSelect {
                    if !dom.is_alive(transition.el)
                        || !dom.is_connected(transition.el).unwrap_or(false)
                        || displays_none_or_hidden(dom, style, transition.el)
                    {
                        return true;
                    }
                    if active_picker_display.contains(&transition.el) {
                        return false;
                    }
                }
                if pseudo == PseudoElement::Backdrop
                    && (!dom.is_alive(transition.el)
                        || !dom.is_connected(transition.el).unwrap_or(false)
                        || !dom.in_top_layer(transition.el)
                        || displays_none_or_hidden(dom, style, transition.el))
                {
                    return true;
                }
                dom.is_alive(transition.el)
                    && style
                        .pseudo_style(dom, transition.el, pseudo, pseudo == PseudoElement::Backdrop)
                        .is_none_or(|s| !pyro_dom::timing::generates_pseudo_box_for(pseudo, &s))
            });
        if !gone && !pseudo_gone {
            return true;
        }
        cancel_running(state, transition, now_ms, planned);
        false
    });
    if running.len() != previous {
        state.bump();
    }
}

/// Whether `el` (or its `pseudo`, after-change style `now`) runs a discrete transition of `display` (or `all`).
fn transitions_display(
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    el: NodeId,
    now: &StyleSnapshot,
) -> bool {
    transitions_display_for(dom, style, rules, el, None, now)
}

fn transitions_discrete_property(
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    now: &StyleSnapshot,
    prop: &str,
) -> bool {
    let style_of = |e: NodeId| if e == el && pseudo.is_none() { Some(now.clone()) } else { style.stylo_style(dom, e) };
    rules
        .element_for(dom, el, pseudo, &style_of)
        .transitions
        .iter()
        .any(|t| t.allow_discrete && (t.property == prop || t.property == "all"))
}

fn transitions_display_for(
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    now: &StyleSnapshot,
) -> bool {
    transitions_discrete_property(dom, style, rules, el, pseudo, now, "display")
}

fn animation_display_suppressed(
    dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, el: NodeId, may_sample_display: &impl Fn(NodeId) -> bool,
) -> bool {
    if style.displayed_as_synced(dom, el) != Some(false) {
        return false;
    }
    let mut current = Some(el);
    while let Some(target) = current {
        if let Some(snapshot) = style.stylo_style(dom, target).filter(displays_none) {
            let sampled = snapshot.rules.as_ref().is_some_and(|rules| {
                rules.self_and_ancestors().any(|rule| rule.cascade_level().is_animation())
            });
            let ordinary = !sampled || !may_sample_display(target);
            if ordinary && !hides_content(dom, target)
                && !matches!(style.transition_value(target, "display"), Some(pyro_dom::animation::TransitionValue::Text(value)) if value != "none") {
                return true;
            }
        }
        current = dom.assigned_slot_any(target).or_else(|| {
            let parent = dom.parent(target).ok()??;
            if dom.is_shadow_root(parent).unwrap_or(false) { dom.fragment_host(parent).ok().flatten() }
            else { dom.element(parent).ok().map(|_| parent) }
        });
    }
    false
}

/// Whether the engine's `display: none` of `el` is where Chrome has
/// `content-visibility: hidden`: a child of a closed `<details>` other than
/// its first `<summary>`, or a `hidden=until-found` element. Two attribute
/// reads, asked only of elements styled `display: none`.
fn hides_content(dom: &pyro_dom::Dom, el: NodeId) -> bool {
    use markup5ever::local_name;
    let Ok(e) = dom.element(el) else { return false };
    if until_found(e) {
        return true;
    }
    let Some(parent) = dom.parent_element(el).ok().flatten() else { return false };
    let Ok(p) = dom.element(parent) else { return false };
    if !p.is_html() || p.name.local != local_name!("details") || p.attr_local(&local_name!("open")).is_some() {
        return false;
    }
    let is_summary =
        |id: &NodeId| dom.element(*id).is_ok_and(|c| c.is_html() && c.name.local == local_name!("summary"));
    let first_summary = dom.children(parent).ok().and_then(|mut c| c.find(is_summary));
    first_summary != Some(el)
}

/// A `hidden=until-found` element: its own box is rendered in Chrome
/// (`content-visibility: hidden` hides what it contains).
fn until_found(e: &pyro_dom::node::ElementData) -> bool {
    e.attr_local(&markup5ever::local_name!("hidden")).is_some_and(|v| v.eq_ignore_ascii_case("until-found"))
}

/// `root` became hidden content: the elements under it that may transition
/// keep their style as it is now as their before-change style (the engine
/// computes it on demand; it styles none of them while `root` is hidden).
/// An element already kept keeps its older style.
fn keep_hidden_content(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    root: NodeId,
) {
    state.hidden_roots.borrow_mut().insert(root);
    let Ok(descendants) = dom.descendants(root) else { return };
    let mut kept = state.hidden_content.borrow_mut();
    let ccheck = |id: NodeId, cond: &str| style.container_matches(id, cond);
    let container_fn: Option<&dyn Fn(NodeId, &str) -> bool> = rules.has_containers().then_some(&ccheck);
    for d in descendants.filter(|d| *d != root) {
        let style_of = |e: NodeId| style.stylo_style(dom, e);
        if kept.contains_key(&d) || dom.element(d).is_err() || rules.element_in(dom, d, &style_of, container_fn).transitions.is_empty() {
            continue;
        }
        if let Some(snapshot) = style.stylo_style(dom, d) {
            kept.insert(d, (root, snapshot));
        }
    }
}

/// Script read `el` (its style or layout) while it is hidden content (under
/// a root of [`hides_content`] the engine styles `display: none`): Chrome
/// styles such content when script reads it (a forced update of the
/// `content-visibility: hidden` subtree), and that style is its
/// before-change style once the root is shown. So the root's content keeps
/// its style as now ([`keep_hidden_content`]), as when the root was seen
/// becoming hidden; on later reads, only `el` joins it. A read of a
/// `hidden=until-found` root itself styles none of its content (Chrome lays
/// the root out with its content skipped), while a closed `<details>`'s
/// content root is inside what Chrome hides. Content hidden from
/// its first style on is never seen becoming hidden (a first style is no
/// style change), so this is where it gets one. Under a real `display: none`
/// nothing is kept. One engine lookup for a rendered element; a walk up to
/// the hidden subtree's top for a hidden one.
fn style_read_hidden_content(state: &State, dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, el: NodeId) {
    // Idempotent while the element and the styles stay the same.
    let read = (el, style.observation_stamp(dom));
    if state.hidden_read.replace(Some(read)) == Some(read) {
        return;
    }
    if style.engine_displayed(dom, el) != Some(false) {
        return;
    }
    let Some(top) = hidden_content_root(dom, style, el) else { return };
    if el == top && dom.element(top).is_ok_and(until_found) {
        return;
    }
    let rules = state.rules(dom, style);
    if !state.hidden_roots.borrow().contains(&top) {
        keep_hidden_content(state, dom, style, &rules, top);
        return;
    }
    let style_of = |e: NodeId| style.stylo_style(dom, e);
    let ccheck = |id: NodeId, cond: &str| style.container_matches(id, cond);
    let container_fn: Option<&dyn Fn(NodeId, &str) -> bool> = rules.has_containers().then_some(&ccheck);
    if el == top
        || state.hidden_content.borrow().contains_key(&el)
        || rules.element_in(dom, el, &style_of, container_fn).transitions.is_empty()
    {
        return;
    }
    if let Some(snapshot) = style.stylo_style(dom, el) {
        state.hidden_content.borrow_mut().insert(el, (top, snapshot));
    }
}

/// The top of the engine's `display: none` subtree holding `el` (not
/// displayed), if it is a content root ([`hides_content`]): the nearest
/// content root, by its attributes, whose parent the engine displays. The
/// engine is asked only at content roots, so for an element under a plain
/// `display: none` this is a walk over attributes.
fn hidden_content_root(dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, el: NodeId) -> Option<NodeId> {
    let mut at = Some(el);
    let top = loop {
        let x = at?;
        let parent = dom.parent_element(x).ok().flatten();
        if hides_content(dom, x) {
            match parent.map_or(Some(true), |p| style.engine_displayed(dom, p)) {
                Some(true) => break x,
                Some(false) => {}
                None => return None,
            }
        }
        at = parent;
    };
    style.stylo_style(dom, top).is_some_and(|s| displays_none(&s)).then_some(top)
}

/// Drops the hidden roots that left the document since the last style
/// change event, and their content's kept styles. One counter check while
/// nothing was removed.
fn drop_removed_hidden_roots(state: &State, dom: &pyro_dom::Dom) {
    let removals = dom.removal_count();
    if state.hidden_roots_removals.replace(removals) == removals || state.hidden_roots.borrow().is_empty() {
        return;
    }
    let mut roots = state.hidden_roots.borrow_mut();
    let before = roots.len();
    roots.retain(|r| in_document_or_svg_use_shadow(dom, *r));
    if roots.len() != before {
        state.hidden_content.borrow_mut().retain(|d, (r, _)| dom.is_alive(*d) && roots.contains(r));
    }
}

/// Whether `el` is in the document tree or inside an `<svg:use>` shadow tree rooted in the document tree.
fn in_document_or_svg_use_shadow(dom: &pyro_dom::Dom, mut el: NodeId) -> bool {
    for _ in 0..16 {
        if dom.in_document_tree(el) {
            return true;
        }
        let Ok(root) = dom.root_node(el, false) else { return false };
        if !dom.is_shadow_root(root).unwrap_or(false) {
            return false;
        }
        let Ok(Some(host)) = dom.fragment_host(root) else { return false };
        let Ok(e) = dom.element(host) else { return false };
        if e.name.ns != markup5ever::ns!(svg) || &*e.name.local != "use" {
            return false;
        }
        el = host;
    }
    false
}

/// `el` is now really `display: none`: the hidden content it holds (or is)
/// is no longer rendered and loses its before-change styles.
fn drop_hidden_content(state: &State, dom: &pyro_dom::Dom, el: NodeId) {
    state.hidden_roots.borrow_mut().remove(&el);
    let mut kept = state.hidden_content.borrow_mut();
    if !kept.is_empty() {
        kept.retain(|d, (root, _)| dom.is_alive(*d) && *root != el && !is_ancestor(dom, el, *root));
    }
}

/// The hidden content root `root` is shown: its elements' kept styles meet
/// the styles the engine gave them afresh.
fn reveal_hidden_content(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    root: NodeId,
    now_ms: f64,
    starting: &mut Starting,
) {
    let revealed: Vec<(NodeId, StyleSnapshot)> = {
        let mut kept = state.hidden_content.borrow_mut();
        let mut out = Vec::new();
        kept.retain(|d, (r, snapshot)| {
            if *r != root {
                return dom.is_alive(*d);
            }
            out.push((*d, snapshot.clone()));
            false
        });
        out
    };
    for (d, before) in revealed {
        if !in_document_or_svg_use_shadow(dom, d) || !is_ancestor(dom, root, d) {
            continue;
        }
        // Not rendered yet: still hidden content of a root inside this one
        // (it keeps its style there), or under a real `display: none`.
        if style.engine_displayed(dom, d) != Some(true) {
            if let Some(inner) = hidden_content_root(dom, style, d).filter(|inner| *inner != d) {
                state.hidden_roots.borrow_mut().insert(inner);
                state.hidden_content.borrow_mut().entry(d).or_insert((inner, before));
            }
            continue;
        }
        if let Some(now) = style.stylo_style(dom, d).filter(|now| !displays_none(now)) {
            start_transitions(state, dom, style, rules, d, &before, &now, now_ms, starting);
        }
    }
}

/// Whether `ancestor` is a proper ancestor of `node`.
fn is_ancestor(dom: &pyro_dom::Dom, ancestor: NodeId, node: NodeId) -> bool {
    let mut at = dom.parent(node).ok().flatten();
    while let Some(p) = at {
        if p == ancestor {
            return true;
        }
        at = dom.parent(p).ok().flatten();
    }
    false
}

/// The transitions one style change event starts. The ones of an element
/// and property under way are replaced in one pass over the running
/// transitions ([`Starting::commit`]): a page whose rules transition starts
/// hundreds per frame, and a pass per start cost more than the restyle.
#[derive(Default)]
struct Starting {
    changed: FxHashMap<(NodeId, Option<PseudoElement>), (StyleSnapshot, Vec<String>)>,
    timelines: Vec<Timeline>,
    /// The properties started, by element, with their index in `timelines`.
    keys: FxHashMap<(NodeId, Option<PseudoElement>), Vec<(String, usize)>>,
    /// Their events, planned after the cancel events of the transitions
    /// they replace.
    events: Vec<Planned>,
    /// The running transitions canceled ([`start_transitions_of`]): those whose end value the
    /// after-change style no longer has, none replacing them, and those whose current value
    /// already is the after-change value.
    ended: FxHashSet<u64>,
}

fn cancel_event(el: NodeId, pseudo: Option<PseudoElement>, name: &str) -> Planned {
    Planned {
        el,
        pseudo: pseudo_name(pseudo),
        ty: "transitioncancel",
        transition: true,
        name: name.to_owned(),
        elapsed_s: 0.0,
        after: Duration::ZERO,
        live: Rc::new(Cell::new(true)),
        ends: None,
        epoch: None,
        step: None,
        run: None,
        scheduled_ms: 0.0,
    }
}

impl Starting {
    /// Replaces the running transitions of the elements and properties that
    /// start again, and starts the new ones.
    fn commit(self, state: &State, planned: &mut Vec<Planned>) {
        if self.timelines.is_empty() && self.changed.is_empty() && self.ended.is_empty() {
            return;
        }
        let mut running = state.transitions.borrow_mut();
        let previous_count = running.len();
        running.retain(|known| {
            let same = self
                .keys
                .get(&(known.el, known.pseudo))
                .is_some_and(|started| started.iter().any(|(name, _)| *name == known.name));
            let unlisted = self.changed.get(&(known.el, known.pseudo))
                .is_some_and(|(style, properties)| !pyro_dom::timing::lists_transition(style, properties, &known.name));
            let ended = self.ended.contains(&known.id);
            if (same || unlisted || ended) && known.live.get() && !known.ended.get() {
                known.live.set(false);
                state.runs_canceled.set(true);
                planned.push(cancel_event(known.el, known.pseudo, &known.name));
            }
            !same && !unlisted && !ended
        });
        if running.len() == previous_count && self.timelines.is_empty() { return; }
        planned.extend(self.events);
        running.extend(self.timelines);
        state.bump();
    }
}

/// The transitions a style change of `el` from `before` to `now` starts: the
/// properties of its transition list whose computed value differs. A
/// transition of the property still under way is replaced.
#[allow(clippy::too_many_arguments)]
fn start_transitions(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    el: NodeId,
    before: &StyleSnapshot,
    now: &StyleSnapshot,
    now_ms: f64,
    starting: &mut Starting,
) {
    let empty = FxHashSet::default();
    start_transitions_of(state, dom, style, rules, el, None, before, now, now_ms, &empty, None, starting);
}

/// [`start_transitions`] of `el`'s `pseudo` (`None`: of `el`).
#[allow(clippy::too_many_arguments)]
fn start_transitions_of(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    rules: &TimingRules,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    before: &StyleSnapshot,
    now: &StyleSnapshot,
    now_ms: f64,
    suppressed: &FxHashSet<String>,
    resampled: Option<&StyleSnapshot>,
    starting: &mut Starting,
) {
    if StyleSnapshot::ptr_eq(before, now) {
        return;
    }
    // The after-change style's custom properties resolve `var()` (a pseudo-element's: the
    // element's).
    let style_of = |e: NodeId| if e == el && pseudo.is_none() { Some(now.clone()) } else { style.stylo_style(dom, e) };
    let ccheck = |id: NodeId, cond: &str| style.container_matches(id, cond);
    let container_fn: Option<&dyn Fn(NodeId, &str) -> bool> = rules.has_containers().then_some(&ccheck);
    let ElementTiming { transitions, transition_properties, transition_claims, .. } =
        rules.element_for_in(dom, el, pseudo, &style_of, container_fn);
    if !state.transitions.borrow().is_empty() {
        if let Some(properties) = transition_properties {
            starting.changed.insert((el, pseudo), (now.clone(), properties));
        }
    }
    // Whether an item of `transition-property` after `index` names `longhand` (changed): that item
    // decides its transition, even one that starts none (a zero combined duration, or `normal`
    // behavior for a value that does not interpolate).
    let claimed_later = |index: usize, longhand: &str| {
        transition_claims.iter().skip(index + 1).flatten().any(|item| {
            item == "all"
                || item == longhand
                || pyro_dom::timing::changed_longhands_with(before, now, item, true).contains(&longhand)
        })
    };
    let mut started = Vec::new();
    for transition in transitions.iter().rev() {
        let custom = if transition.property == "all" {
            pyro_dom::timing::changed_custom_properties(before, now, transition.allow_discrete)
        } else { Vec::new() };
        let changed =
            pyro_dom::timing::changed_longhands_with(before, now, &transition.property, transition.allow_discrete);
        for longhand in changed.into_iter().chain(custom.iter().map(String::as_str)) {
            if started.iter().any(|name| name == longhand) || claimed_later(transition.index, longhand) {
                continue;
            }
            started.push(longhand.to_owned());
            if suppressed.contains(longhand)
                || resampled.is_some_and(|r| pyro_dom::animation::same_computed_value(longhand, before, r))
            {
                continue;
            }
            // A property a CSS or script animation drives does not
            // transition: its value changes with the animation's.
            if crate::animation_frame::animates(state, rules, el, pseudo, longhand, now_ms) {
                continue;
            }
            // Interrupting a running transition of the property: the new one starts from its
            // current value, and none starts when that already is the after-change value (the
            // running one is canceled; css-transitions-1 §3).
            let mut from = before.clone();
            if let Some((id, sample)) = interrupted_value(state, dom, style, el, pseudo, longhand, before, now, now_ms) {
                if pyro_dom::animation::same_computed_value(longhand, &sample, now) {
                    if let Some(id) = id {
                        starting.ended.insert(id);
                    }
                    continue;
                }
                from = sample;
            }
            // Started already in this style change event (an element of a
            // revealed root that changed too): that one is replaced.
            let index = starting.timelines.len();
            let keys = starting.keys.entry((el, pseudo)).or_default();
            match keys.iter_mut().find(|(name, _)| *name == longhand) {
                Some((_, first)) => {
                    starting.timelines[*first].live.set(false);
                    starting.events.push(cancel_event(el, pseudo, longhand));
                    *first = index;
                }
                None => keys.push((longhand.to_owned(), index)),
            }
            // Reversing a running transition of the property (the after-change value is its
            // reversing-adjusted start value): shortened by how far it got (css-transitions-1 §3;
            // WPT `CSSTransition-currentTime`, `CSSTransition-effect`).
            let (mut delay_ms, mut duration_ms, mut reversing) = (transition.delay_ms, transition.duration_ms, None);
            if let Some((factor, start)) = reversed_portion(state, el, pseudo, longhand, now, now_ms) {
                duration_ms *= factor;
                if delay_ms < 0.0 {
                    delay_ms *= factor;
                }
                reversing = Some((start, factor));
            }
            let timeline = Timeline {
                timeline_text: None,
                id: state.next_id(),
                start_ms: now_ms,
                generation: state.style_events.get(),
                delay_ms,
                duration_ms,
                iterations: 1.0,
                el,
                connect_gen: dom.track_animated_node(el),
                pseudo,
                driven: false,
                timeline_none: false,
                snapshotted: Cell::new(true),
                last_local_ms: Some(0.0),
                canceled: false,
                effect_cleared: false,
                pending_script: None,
                name: longhand.to_owned(),
                live: Rc::new(Cell::new(true)),
                ended: Rc::new(Cell::new(false)),
                timing: None,
                paused_at: None,
                epoch: Rc::new(Cell::new(true)),
                progress: Rc::new(Cell::new(0)),
                easing: transition.easing.clone(),
                keyframes: pyro_dom::timing::transition_keyframes(&from, now, longhand).map(std::sync::Arc::new),
                styles: Some((from, now.clone())),
                reversing,
                ended_before: Cell::new(false),
                trigger_seen: None,
            };
            let (delay, duration) = (delay_ms, duration_ms);
            // (`transitionstart` and `transitionend` belong to the transition's plan, which script
            // replaces through its `CSSTransition`: `scripted_state`.)
            let event = |ty: &'static str, at_ms: f64, elapsed_ms: f64, step: Option<u32>| Planned {
                el,
                pseudo: pseudo_name(pseudo),
                ty,
                transition: true,
                name: longhand.to_owned(),
                elapsed_s: elapsed_ms / 1000.0,
                after: after(at_ms),
                live: timeline.live.clone(),
                ends: (step == Some(ENDED)).then(|| timeline.ended.clone()),
                epoch: step.map(|_| timeline.epoch.clone()),
                step: step.map(|step| (timeline.progress.clone(), step)),
                run: Some(timeline.id),
                scheduled_ms: 0.0,
            };
            starting.events.push(event("transitionrun", 0.0, (-delay).max(0.0), None));
            starting.events.push(event("transitionstart", delay, (-delay).max(0.0), Some(1)));
            starting.events.push(event("transitionend", delay + duration, duration, Some(ENDED)));
            starting.timelines.push(timeline);
        }
    }
    // A running transition of a property no transition started for now whose after-change value
    // is no longer its end value is canceled (css-transitions-1 §3: a zero combined duration, a
    // value it cannot interpolate to, `transition-behavior` back to `normal` for a discrete one;
    // WPT `CSSTransition-canceling`, `transition-behavior`).
    if let Ok(running) = state.transitions.try_borrow() {
        for known in running.iter() {
            if known.el != el || known.pseudo != pseudo || !known.live.get() || known.ended.get() {
                continue;
            }
            if started.iter().any(|name| *name == known.name) {
                continue;
            }
            let Some((_, end)) = &known.styles else { continue };
            if pyro_dom::timing::end_value_differs(end, now, &known.name) {
                starting.ended.insert(known.id);
            }
        }
    }
}

/// When the after-change style `now` of `el`'s `pseudo` reverses its running transition of
/// `longhand` (gives it back that transition's reversing-adjusted start value), the new
/// transition's reversing shortening factor and its reversing-adjusted start style (the running
/// one's end): `|portion × old factor + 1 − old factor|`, at most 1, where `portion` is the running
/// transition's eased progress at its current time (script's, once it set one).
fn reversed_portion(
    state: &State,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    longhand: &str,
    now: &StyleSnapshot,
    now_ms: f64,
) -> Option<(f64, StyleSnapshot)> {
    let running = state.transitions.try_borrow().ok()?;
    let known = running.iter().find(|t| {
        t.el == el && t.pseudo == pseudo && t.name == longhand && t.live.get() && !t.ended.get()
    })?;
    let (before, end) = known.styles.as_ref()?;
    let (start, old_factor) = match &known.reversing {
        Some((start, factor)) => (start, *factor),
        None => (before, 1.0),
    };
    if pyro_dom::timing::end_value_differs(start, now, longhand) {
        return None;
    }
    let local = state
        .scripted
        .try_borrow()
        .ok()
        .and_then(|s| s.values().find(|e| e.css_id() == Some(known.id)).and_then(|e| e.current(now_ms)))
        .unwrap_or(now_ms - known.start_ms);
    let progress = if known.duration_ms > 0.0 {
        ((local - known.delay_ms) / known.duration_ms).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let portion = pyro_dom::animation::eased_progress(progress, false, known.easing.as_deref().unwrap_or("ease"));
    let factor = (portion * old_factor + 1.0 - old_factor).abs().min(1.0);
    Some((factor, end.clone()))
}

/// The running transition of `el`'s `pseudo`'s `longhand` that a new one interrupts and its
/// current value (`au_per_dev_px`: the engine's device pixel), when that value is the transition's
/// own ([`crate::animation_frame::interrupted_transition`]).
#[allow(clippy::too_many_arguments)]
fn interrupted_value(
    state: &State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    longhand: &str,
    before: &StyleSnapshot,
    now: &StyleSnapshot,
    now_ms: f64,
) -> Option<(Option<u64>, StyleSnapshot)> {
    let running = state.transitions.try_borrow().ok()?;
    let known = running.iter().find(|t| {
        t.el == el && t.pseudo == pseudo && t.name == longhand && t.live.get() && !t.ended.get()
    });
    if let Some(effects) = crate::animation_frame::replaced_transition_effects(
        state,
        &running,
        el,
        pseudo,
        now_ms,
        None,
        style,
        dom,
        false,
    ) {
        let cascaded = style.cascade_transition_effects(el, pseudo, before, &effects)?;
        if pyro_dom::animation::same_computed_value(longhand, before, &cascaded) {
            return None;
        }
        return Some((known.map(|t| t.id), cascaded));
    }
    let known = known?;
    let (from, to) = known.styles.as_ref()?;
    if pyro_dom::animation::physical_property(longhand, to)
        != pyro_dom::animation::physical_property(longhand, now)
    {
        return None;
    }
    let (portion, original) = crate::animation_frame::interrupted_transition(state, known, now_ms)?;
    if !original {
        return None;
    }
    let au_per_dev_px = style.app_units_per_device_pixel();
    match pyro_dom::animation::transition_value(longhand, from, to, portion, false, Some("linear"), au_per_dev_px)? {
        pyro_dom::animation::TransitionValue::Style(sample) => Some((Some(known.id), sample)),
        _ if longhand.starts_with("--") => {
            pyro_dom::animation::custom_transition_sample(longhand, from, to, portion)
                .map(|sample| (Some(known.id), sample))
        },
        _ => None,
    }
}

/// Fires the events due now (as a task of their own when `defer`) and sets a
/// timer for each later one; equal delays keep their order.
fn schedule(page: &Rc<PageDom>, planned: Vec<Planned>, defer: bool) {
    // Nobody can observe an event without a listener for its kind: the
    // timelines run for the values they sample, not for events nobody hears
    // (a page whose rules transition starts dozens per frame).
    let (animation_heard, transition_heard) = match page.dom.try_borrow() {
        Ok(dom) => (dom.has_animation_listeners(), dom.has_transition_listeners()),
        Err(_) => (true, true),
    };
    let listed = page.animation_events.listed.get();
    for event in planned {
        let heard = if event.transition { transition_heard } else { animation_heard };
        if !heard && !listed && !(event.transition && !event.after.is_zero()) {
            continue;
        }
        let delay = event.after;
        if delay.is_zero() && !defer {
            deliver(page, event);
            continue;
        }
        let weak = Rc::downgrade(page);
        let task: Box<dyn FnOnce()> = Box::new(move || {
            if let Some(page) = weak.upgrade() {
                deliver(&page, event);
            }
        });
        if delay.is_zero() {
            page.post_task(task);
        } else {
            page.post_delayed_task(delay, task);
        }
    }
}

/// [`fire`], but not while a view transition suppresses the document's rendering: "update animations
/// and send events" is a step of "update the rendering" (HTML), which a suppressed document does
/// not run (css-view-transitions-1 "rendering suppression"; WPT css-view-transitions
/// `no-css-animation-while-render-blocked`). The event waits a frame at a time and fires once the
/// transition's update callback is done (a transition ends its suppression at 4 s at the latest);
/// events held back keep the order they were planned in (equal delays run in order).
fn deliver(page: &Rc<PageDom>, event: Planned) {
    let skipped = !matches!(event.ty, "transitioncancel" | "animationcancel")
        && event.live.get()
        && !event.epoch.as_ref().is_some_and(|e| !e.get())
        && page.dom.try_borrow().is_ok_and(|dom| {
            dom.is_alive(event.el)
                && dom.is_connected(event.el).unwrap_or(false)
                && page.try_layout().is_some_and(|l| l.style().in_ancestors_skipped_contents(&dom, event.el))
        });
    if page.is_disposed() || (!page.view_transition_suppressed() && !skipped) {
        fire(page, &event);
        return;
    }
    let weak = Rc::downgrade(page);
    page.post_delayed_task(
        FRAME,
        Box::new(move || {
            if let Some(page) = weak.upgrade() {
                deliver(&page, event);
            }
        }),
    );
}

/// Dispatches one event at its element, unless its timeline was canceled or
/// the element left the document meanwhile (a `transitioncancel` still reaches it: removing an
/// element is what cancels its transitions, and Chrome fires that event at it).
fn fire(page: &Rc<PageDom>, event: &Planned) {
    if !event.live.get() || event.epoch.as_ref().is_some_and(|e| !e.get()) || page.is_disposed() {
        return;
    }
    {
        let dom = page.dom.borrow();
        let detached_cancel = matches!(event.ty, "transitioncancel" | "animationcancel");
        if !dom.is_alive(event.el) || !(detached_cancel || dom.is_connected(event.el).unwrap_or(false)) {
            return;
        }
    }
    if let Some(ended) = &event.ends {
        ended.set(true);
    }
    // An `overlay` transition that ends lets its element leave the top layer.
    if event.transition && event.name == "overlay" && matches!(event.ty, "transitionend" | "transitioncancel") {
        if let Ok(mut dom) = page.dom.try_borrow_mut() {
            dom.finish_top_layer_exit(event.el);
        }
    }
    if let Some((progress, step)) = &event.step {
        progress.set(progress.get().max(*step));
    }
    let interface = if event.transition { EventInterface::TransitionEvent } else { EventInterface::AnimationEvent };
    let ev = EventCore::trusted(page, interface, event.ty, true, false);
    {
        let mut fields = ev.fields.borrow_mut();
        if event.transition {
            fields.property_name = shown_property(&event.name).to_owned();
        } else {
            fields.animation_name = event.name.clone();
        }
        fields.elapsed_time = event.elapsed_s;
        fields.pseudo_element = event.pseudo.to_owned();
        fields.css_run = event.run;
    }
    if let Some(run_id) = event.run {
        crate::animations::before_css_event(page, run_id, event.ty);
    }
    crate::target::fire_at_node(page, event.el, &ev);
}

/// The name a transition of longhand `name` shows (`propertyName`, `transitionProperty`): Stylo's
/// `vertical-align` is a shorthand of `baseline-shift` (and two discrete longhands), Chrome's a
/// longhand, whose transitions it names `vertical-align` (WPT css-transitions
/// `properties-value-*` 'vertical-align … / events').
fn shown_property(name: &str) -> &str {
    match name {
        "baseline-shift" => "vertical-align",
        _ => name,
    }
}

/// pyro: a scroll-driven CSS animation's `animation-timeline` and range, serialized.
fn timeline_text_of(
    style: &pyro_dom::style::StyleEngine,
    dom: &pyro_dom::Dom,
    el: NodeId,
    pseudo: Option<PseudoElement>,
    index: usize,
) -> Option<(String, String, String)> {
    let style = style_of_target(style, dom, el, pseudo)?;
    let (start, end) = pyro_dom::timing::range_text(&style, index);
    Some((pyro_dom::timing::timeline_text(&style, index), start, end))
}

/// `pseudoElement` of an event of a timeline whose target is `pseudo`.
fn pseudo_name(pseudo: Option<PseudoElement>) -> &'static str {
    match pseudo {
        None => "",
        Some(PseudoElement::Before) => "::before",
        Some(PseudoElement::After) => "::after",
        Some(PseudoElement::Marker) => "::marker",
        Some(PseudoElement::PickerSelect) => "::picker(select)",
        Some(PseudoElement::Backdrop) => "::backdrop",
        Some(PseudoElement::FirstLetter) => "::first-letter",
        Some(PseudoElement::FirstLine) => "::first-line",
    }
}

/// Whether `el` is not rendered (`display: none` or no style): its pseudo-elements have no boxes.
fn displays_none_or_hidden(dom: &pyro_dom::Dom, style: &pyro_dom::style::StyleEngine, el: NodeId) -> bool {
    style.stylo_style(dom, el).is_none_or(|s| displays_none(&s))
}

/// The enclosing `<select>` whose `::picker(select)` wraps `el` (a non-invoker descendant).
fn enclosing_select_picker(dom: &pyro_dom::Dom, el: NodeId) -> Option<NodeId> {
    let mut cur = pyro_dom::style::flat_tree_parent_element_id(dom, el);
    while let Some(anc) = cur {
        if dom.is_select_dropdown_box(anc) && !dom.is_select_invoker_descendant(anc, el) {
            return Some(anc);
        }
        cur = pyro_dom::style::flat_tree_parent_element_id(dom, anc);
    }
    None
}

/// The style of an animation's target: the element's, or its `pseudo`'s.
fn style_of_target(
    style: &pyro_dom::style::StyleEngine,
    dom: &pyro_dom::Dom,
    el: NodeId,
    pseudo: Option<PseudoElement>,
) -> Option<StyleSnapshot> {
    match pseudo {
        None => style.stylo_style(dom, el),
        Some(p) => style.pseudo_style(dom, el, p, false),
    }
}

fn timeline_driven_now(style: &Option<StyleSnapshot>, index: usize) -> bool {
    style.as_ref().is_some_and(|s| pyro_dom::timing::timeline_driven(s, index))
}

fn timeline_none_now(style: &Option<StyleSnapshot>, index: usize) -> bool {
    style.as_ref().is_some_and(|s| pyro_dom::timing::timeline_text(s, index) == "none")
}
