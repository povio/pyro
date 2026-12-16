//! The page's animated values at one moment
//! ([`pyro_dom::animation::AnimationFrame`]): what the layout engine samples
//! into its cascade, so that layout, computed styles, screenshots, PDFs and
//! screencast frames show CSS animations, CSS transitions and Web Animations
//! where they are now.
//!
//! The timelines are the page's own: CSS animations and transitions as
//! `animation_events.rs` keeps them (started at the style change that started
//! them), and the `Animation` objects of Web Animations as animations.js
//! reports them on every change of their state ([`report`]). A CSS animation
//! or transition that script paused, seeked or otherwise controlled through
//! its `CSSAnimation`/`CSSTransition` object follows that object's state
//! instead of its own. Each effect's iteration progress is computed here with
//! the Web Animations timing model ([`progress`]); the layout engine resolves
//! the keyframes and interpolates (blitz-dom's `animation` module).
//!
//! Layout queries and computed styles see CSS and script animations;
//! transitions only reach captures: a transition's own value would hide the
//! property's base value from the style change events that start and
//! retarget transitions (`animation_events.rs` reads them from the layout
//! engine's styles).
//!
//! Nothing ticks: a sync asks for the frame when its stamp changed ([`stamp`]:
//! the timelines' state, and the clock in frames of [`FRAME_MS`] while a value
//! moves), and a screenshot or screencast frame asks at the moment it is
//! taken.

use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use pyro_dom::animation::{
    AnimationFrame, Composite, Effect, ElementAnimations, Keyframes, TextKeyframe, TextKeyframes,
};
use pyro_dom::NodeId;
use rustc_hash::FxHashMap;

use crate::page::PageDom;

/// The clock's step for layout syncs: within one, layout queries and
/// computed styles read the same animated values (Chrome's animation time is
/// the frame's).
pub(crate) const FRAME_MS: f64 = 16.0;

/// How an effect fills outside its active interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
}

impl Fill {
    fn parse(text: &str) -> Fill {
        match text {
            "forwards" => Fill::Forwards,
            "backwards" => Fill::Backwards,
            "both" => Fill::Both,
            _ => Fill::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

impl Direction {
    fn parse(text: &str) -> Direction {
        match text {
            "reverse" => Direction::Reverse,
            "alternate" => Direction::Alternate,
            "alternate-reverse" => Direction::AlternateReverse,
            _ => Direction::Normal,
        }
    }
}

/// An effect's timing (Web Animations `EffectTiming`, `auto` resolved).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Timing {
    pub delay: f64,
    pub end_delay: f64,
    pub fill: Fill,
    pub iteration_start: f64,
    pub iterations: f64,
    pub duration: f64,
    pub direction: Direction,
}

/// Where an effect is at one local time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Progress {
    /// The directed progress (before the effect's easing).
    pub progress: f64,
    /// The before flag its easing takes.
    pub before: bool,
    /// In the before or active phase: the value moves as time goes on.
    pub moving: bool,
    /// The current iteration (Web Animations 1, "calculating the current iteration"), 0 where it
    /// is unresolved or infinite: the count `iterationComposite: accumulate` accumulates.
    pub iteration: u64,
}

/// pyro: an animation's progress where it is in effect ([`Level::Animation`]), or, in its delay
/// without a backwards fill while it plays forwards (a "current" effect in Web Animations 1;
/// not when `settled`), none ([`Level::Current`]: the progress is not read).
#[cfg(test)]
fn in_effect_or_current(timing: &Timing, local: f64, rate: f64, settled: bool) -> Option<(Progress, Level)> {
    in_effect_or_current_bounded(timing, local, rate, settled, (false, false))
}

/// [`in_effect_or_current`] on a progress-based timeline at (start, end) of its range
/// ([`progress_bounded`]).
fn in_effect_or_current_bounded(
    timing: &Timing,
    local: f64,
    rate: f64,
    settled: bool,
    bounds: (bool, bool),
) -> Option<(Progress, Level)> {
    if let Some(p) = progress_bounded(timing, local, rate, bounds) {
        return Some((p, Level::Animation));
    }
    let duration = timing.duration.max(0.0);
    let active = if duration == 0.0 || timing.iterations == 0.0 { 0.0 } else { duration * timing.iterations };
    let end = (timing.delay + active + timing.end_delay).max(0.0);
    let active_after = (timing.delay + active).min(end).max(0.0);
    let before_phase = local < timing.delay.min(end).max(0.0);
    let after_phase = local > active_after;
    (!settled && ((rate > 0.0 && before_phase) || (rate < 0.0 && after_phase)))
        .then_some((Progress { progress: 0.0, before: before_phase, moving: false, iteration: 0 }, Level::Current))
}

/// The iteration progress of an effect with `timing` at `local` time, for
/// playback `rate` (Web Animations, "calculating the iteration progress";
/// animations.js's `computeTiming` without the easing). `None`: not in
/// effect.
pub(crate) fn progress(timing: &Timing, local: f64, rate: f64) -> Option<Progress> {
    progress_bounded(timing, local, rate, (false, false))
}

/// [`progress`] on a progress-based timeline whose scroll position is at the start or the end of its
/// range (`bounds`): there the active interval's boundary on that side is inclusive (Web Animations 2,
/// "at progress timeline boundary"; WPT scroll-animations `view-timelines/range-boundary.tentative`).
pub(crate) fn progress_bounded(timing: &Timing, local: f64, rate: f64, (at_start, at_end): (bool, bool)) -> Option<Progress> {
    let duration = timing.duration.max(0.0);
    let active = if duration == 0.0 || timing.iterations == 0.0 { 0.0 } else { duration * timing.iterations };
    let end = (timing.delay + active + timing.end_delay).max(0.0);
    let backwards = rate < 0.0;
    let before_active = timing.delay.min(end).max(0.0);
    let active_after = (timing.delay + active).min(end).max(0.0);
    let at = |a: f64, b: f64| if at_start || at_end { (a - b).abs() < 1e-5 } else { a == b };
    let at_start_hit = at_start && at(local, before_active);
    let at_end_hit = at_end && at(local, active_after);
    let phase_before = (local < before_active && !at_start_hit) || (backwards && at(local, before_active) && !at_start);
    let phase_after = !phase_before && ((local > active_after && !at_end_hit) || (!backwards && at(local, active_after) && !at_end));
    let active_time = if phase_before {
        match timing.fill {
            Fill::Backwards | Fill::Both => (local - timing.delay).max(0.0),
            _ => return None,
        }
    } else if !phase_after {
        (local - timing.delay).min(active).max(0.0)
    } else {
        match timing.fill {
            Fill::Forwards | Fill::Both => (local - timing.delay).min(active).max(0.0),
            _ => return None,
        }
    };
    let overall = if duration == 0.0 {
        if phase_before {
            timing.iteration_start
        } else {
            timing.iteration_start + timing.iterations
        }
    } else {
        active_time / duration + timing.iteration_start
    };
    let mut simple = if overall.is_infinite() { timing.iteration_start % 1.0 } else { overall % 1.0 };
    if simple == 0.0 && !phase_before && active_time == active && timing.iterations != 0.0 && overall != 0.0 {
        simple = 1.0;
    }
    let iteration = if phase_after && timing.iterations.is_infinite() {
        f64::INFINITY
    } else if simple == 1.0 {
        overall.floor() - 1.0
    } else {
        overall.floor()
    };
    let forwards = match timing.direction {
        Direction::Normal => true,
        Direction::Reverse => false,
        Direction::Alternate | Direction::AlternateReverse => {
            let d = if timing.direction == Direction::AlternateReverse { iteration + 1.0 } else { iteration };
            d.is_infinite() || d % 2.0 == 0.0
        }
    };
    let directed = if forwards { simple } else { 1.0 - simple };
    let before = (phase_before && !backwards) || (phase_after && backwards);
    // The limit side follows the direction the directed progress runs: out of the active interval a
    // step easing's discontinuity is approached from the other side when it runs backwards (Web
    // Animations 1 "calculating the transformed progress"; WPT `effect-value-step-easing-reversed-direction`).
    let before = if !forwards && (phase_before || phase_after) { !before } else { before };
    // (Infinite after a zero-duration infinite run only: nothing to accumulate there.)
    let iteration = if iteration.is_finite() && iteration > 0.0 { iteration as u64 } else { 0 };
    Some(Progress { progress: directed, before, moving: !phase_after, iteration })
}

/// An `Animation` object's state, as animations.js reports it.
pub(crate) struct Scripted {
    /// Its target element (`None`: no target, or a pseudo-element's).
    el: Option<NodeId>,
    /// The CSS animation or transition (`animation_events` id) this object
    /// is, or `None` for a script animation.
    css: Option<u64>,
    keyframes: Arc<TextKeyframes>,
    start: Option<f64>,
    hold: Option<f64>,
    rate: f64,
    /// The timeline's origin on the page clock (`None`: no timeline).
    origin: Option<f64>,
    timing: Timing,
    easing: Option<Arc<str>>,
    composite: Composite,
    /// Its place in the composite order (creation order).
    seq: u64,
    /// It shows nothing (a CSS animation's or transition's object canceled,
    /// finished without fill, or without a target).
    gone: bool,
    /// Its effect's target: the element, or one of its pseudo-elements.
    pseudo: Pseudo,
    /// Its timeline is a scroll or view progress timeline: times are percentages of it, and its
    /// time is the scroll position's.
    scroll: Option<ScrollRef>,
    /// A CSS transition's object whose own keyframes script replaced (even with none). Read for
    /// transitions only: a CSS animation's object without keyframes of its own (on a pseudo-element)
    /// reports it too.
    replaced_keyframes: bool,
    /// Its keyframe effect's iteration composite operation is `accumulate` (Web Animations 2).
    iteration_accumulate: bool,
}

/// A script animation's scroll or view progress timeline (`ScrollTimeline`, `ViewTimeline`).
#[derive(Clone, Debug)]
pub(crate) struct ScrollRef {
    /// The scroll container (`None`: the viewport) of a scroll timeline.
    pub source: Option<NodeId>,
    /// A view timeline's subject.
    pub subject: Option<NodeId>,
    /// 0 block, 1 inline, 2 x, 3 y.
    pub axis: u8,
    /// (0 auto, 1 px, 2 fraction, value), start and end.
    pub inset: [(u8, f64); 2],
    /// A scroll timeline whose source is null: never active.
    pub inactive: bool,
    /// A view timeline's subject's pseudo-element: 2 `::before`, 3 `::after` (0: the element).
    pub pseudo: u8,
}

/// A progress-based timeline's current time now (a percentage), from the engine's last layout;
/// `None` while inactive.
fn scroll_time(page: &PageDom, r: &ScrollRef) -> Option<f64> {
    if r.inactive {
        return None;
    }
    let layout = page.try_layout()?;
    let (offset, start, end, _) = layout.style().timeline_state(r.source, r.subject, r.pseudo, r.axis, r.inset)?;
    if end > start {
        Some((offset - start) / (end - start) * 100.0)
    } else if r.subject.is_some() {
        Some(if offset >= end { 100.0 } else { 0.0 })
    } else {
        None
    }
}

/// Whether the scroll position of `r`'s timeline is at the start or the end of its scroll range
/// (a view progress timeline's end is not known here: false).
fn scroll_bounds(page: &PageDom, r: &ScrollRef, s: &Scripted) -> (bool, bool) {
    if r.inactive {
        return (false, false);
    }
    let Some(layout) = page.try_layout() else { return (false, false) };
    let Some((offset, _, _, scroll_max)) = layout.style().timeline_state(r.source, r.subject, r.pseudo, r.axis, r.inset) else {
        return (false, false);
    };
    let duration = s.timing.duration.max(0.0);
    let active = if duration == 0.0 || s.timing.iterations == 0.0 { 0.0 } else { duration * s.timing.iterations };
    let end = (s.timing.delay + active + s.timing.end_delay).max(0.0);
    let active_after = (s.timing.delay + active).min(end).max(0.0);
    let unclamped = scroll_time(page, r).and_then(|tt| Some((tt - s.start?) * s.rate));
    let at_start = offset <= 0.0 || (s.rate == -1.0 && offset >= scroll_max);
    let at_end = offset >= scroll_max && unclamped.is_none_or(|u| u <= active_after + 1e-5);
    (at_start, at_end)
}

impl Scripted {
    pub(crate) fn effect_timing(&self) -> &Timing {
        &self.timing
    }

    /// The current time at `now`: on a progress-based timeline, from the scroll position.
    fn current_on(&self, page: &PageDom, now: f64) -> Option<f64> {
        let Some(r) = &self.scroll else { return self.current(now) };
        if self.gone {
            return None;
        }
        if let Some(hold) = self.hold {
            return Some(hold);
        }
        Some((scroll_time(page, r)? - self.start?) * self.rate)
    }
}

/// The pseudo-element an effect targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Pseudo {
    #[default]
    None,
    Marker,
    Before,
    After,
    /// pyro: a top-layer element's `::backdrop`.
    Backdrop,
    /// pyro: an `<option>`'s `::checkmark`.
    Checkmark,
    /// pyro: a `<select>`'s `::picker-icon`.
    PickerIcon,
    /// pyro: a `<select>`'s `::picker(select)`.
    PickerSelect,
    /// pyro: an element's `::first-letter`.
    FirstLetter,
    /// pyro: an element's `::first-line`.
    FirstLine,
}

impl Pseudo {
    /// animations.js's code: 0 none, 1 `::marker`, 2 `::before`, 3 `::after`, 4 `::backdrop`, 5 `::checkmark`, 6 `::picker-icon`, 7 `::picker(select)`, 8 `::first-letter`, 9 `::first-line`.
    pub(crate) fn from_code(code: f64) -> Pseudo {
        match code as i32 {
            1 => Pseudo::Marker,
            2 => Pseudo::Before,
            3 => Pseudo::After,
            4 => Pseudo::Backdrop,
            5 => Pseudo::Checkmark,
            6 => Pseudo::PickerIcon,
            7 => Pseudo::PickerSelect,
            8 => Pseudo::FirstLetter,
            9 => Pseudo::FirstLine,
            _ => Pseudo::None,
        }
    }

    /// The target of an animation of `pseudo` (`None`: the element).
    pub(crate) fn of(pseudo: Option<pyro_dom::style::PseudoElement>) -> Pseudo {
        match pseudo {
            None => Pseudo::None,
            Some(pyro_dom::style::PseudoElement::Before) => Pseudo::Before,
            Some(pyro_dom::style::PseudoElement::After) => Pseudo::After,
            Some(pyro_dom::style::PseudoElement::Marker) => Pseudo::Marker,
            Some(pyro_dom::style::PseudoElement::PickerSelect) => Pseudo::PickerSelect,
            Some(pyro_dom::style::PseudoElement::Backdrop) => Pseudo::Backdrop,
            Some(pyro_dom::style::PseudoElement::FirstLetter) => Pseudo::FirstLetter,
            Some(pyro_dom::style::PseudoElement::FirstLine) => Pseudo::FirstLine,
        }
    }

    /// `ElementAnimations::pseudos`' index of `::before`/`::after`.
    pub(crate) fn generated_index(self) -> Option<usize> {
        match self {
            Pseudo::Before => Some(0),
            Pseudo::After => Some(1),
            _ => None,
        }
    }
}

impl Scripted {
    /// The CSS animation or transition this object is.
    pub(crate) fn css_id(&self) -> Option<u64> {
        self.css
    }

    /// The current time at `now` (`None`: idle, gone, or no timeline time).
    pub(crate) fn current(&self, now: f64) -> Option<f64> {
        if self.gone {
            return None;
        }
        if let Some(hold) = self.hold {
            return Some(hold);
        }
        Some((now - self.origin? - self.start?) * self.rate)
    }
}

/// `report(seq, state)` from animations.js: an `Animation` object's state
/// after a change (`state` `None`: it has no effect any more).
pub(crate) fn report(page: &Rc<PageDom>, seq: u64, state: Option<ReportedState>) {
    let events = &page.animation_events;
    // A CSS animation's object: its events follow the object's state.
    let css_state = state.as_ref().and_then(|s| Some((s.css?, s.start, s.hold, s.rate, s.origin, s.el.is_some())));
    {
        let Ok(mut scripted) = events.scripted.try_borrow_mut() else { return };
        match state {
            Some(s) => {
                scripted.insert(
                    seq,
                    Scripted {
                        el: s.el,
                        css: s.css,
                        keyframes: s.keyframes,
                        start: s.start,
                        hold: s.hold,
                        rate: s.rate,
                        origin: s.origin,
                        timing: s.timing,
                        easing: s.easing,
                        composite: s.composite,
                        seq,
                        gone: s.gone,
                        pseudo: s.pseudo,
                        scroll: s.scroll,
                        replaced_keyframes: s.replaced_keyframes,
                        iteration_accumulate: s.iteration_accumulate,
                    },
                );
            }
            None => {
                if let Some(id) = scripted.remove(&seq).and_then(|s| s.css) {
                    if let Ok(mut removed) = events.effect_removed.try_borrow_mut() {
                        removed.insert(id);
                    }
                }
            }
        }
    }
    events.generation.set(events.generation.get().wrapping_add(1));
    if let Some(layout) = page.try_layout() {
        events.install_source(page, layout.style());
    }
    if let Some((id, start, hold, rate, origin, has_effect)) = css_state {
        crate::animation_events::scripted_state(page, id, start, hold, rate, origin, has_effect);
    }
}

/// What [`report`] takes.
pub(crate) struct ReportedState {
    pub el: Option<NodeId>,
    pub css: Option<u64>,
    pub keyframes: Arc<TextKeyframes>,
    pub start: Option<f64>,
    pub hold: Option<f64>,
    pub rate: f64,
    pub origin: Option<f64>,
    pub timing: Timing,
    pub easing: Option<Arc<str>>,
    pub composite: Composite,
    pub gone: bool,
    pub pseudo: Pseudo,
    pub scroll: Option<ScrollRef>,
    /// A CSS transition's object whose own keyframes script replaced (even with none). Read for
    /// transitions only: a CSS animation's object without keyframes of its own (on a pseudo-element)
    /// reports it too.
    pub replaced_keyframes: bool,
    /// Its keyframe effect's iteration composite operation is `accumulate` (Web Animations 2).
    pub iteration_accumulate: bool,
}

impl ReportedState {
    /// The timing from animations.js's strings: `fill` (`auto` is `none`)
    /// and `direction`.
    pub fn timing(
        delay: f64,
        end_delay: f64,
        fill: &str,
        iteration_start: f64,
        iterations: f64,
        duration: f64,
        direction: &str,
    ) -> Timing {
        Timing {
            delay,
            end_delay,
            fill: Fill::parse(fill),
            iteration_start,
            iterations,
            duration,
            direction: Direction::parse(direction),
        }
    }
}

/// Keyframes from animations.js: `[offset, easing|null, composite|null,
/// declarations]` each.
pub(crate) fn keyframes(frames: Vec<(f64, Option<String>, Option<String>, String)>) -> Arc<TextKeyframes> {
    Arc::new(TextKeyframes {
        frames: frames
            .into_iter()
            .map(|(offset, easing, composite, declarations)| TextKeyframe {
                offset,
                easing: easing.filter(|e| e != "linear"),
                composite: composite.as_deref().and_then(Composite::parse),
                declarations,
                attr_tainted: false,
            })
            .collect(),
    })
}

/// A CSS animation's timing from its style.
fn css_animation_timing(t: &crate::animation_events::Timeline) -> Option<(Timing, &pyro_dom::timing::AnimationStyle)> {
    let timing = t.timing()?;
    Some((
        Timing {
            delay: t.delay_ms,
            end_delay: 0.0,
            fill: Fill::parse(&timing.style.fill),
            iteration_start: 0.0,
            iterations: t.iterations,
            duration: t.duration_ms,
            direction: Direction::parse(&timing.style.direction),
        },
        &timing.style,
    ))
}

/// The current portion of running transition `timeline` at page time `now` (its eased progress, in
/// the whole frames [`Source::sample_timeline`] samples it at, or at the current time and easing of
/// its `CSSTransition`'s effect once script has one), and whether that effect still animates the
/// transition's own target and property (script did not replace its keyframes, not even with
/// none: WPT css-transitions `KeyframeEffect-setKeyframes`): then its sampled value is the
/// transition's current value, from which a transition interrupting it starts (css-transitions-1
/// §3). `None`: not in effect.
pub(crate) fn interrupted_transition(
    state: &crate::animation_events::State,
    timeline: &crate::animation_events::Timeline,
    now: f64,
) -> Option<(f64, bool)> {
    let scripted = state.scripted.try_borrow().ok()?;
    let (sample, easing, original) = if let Some(effect) = scripted.values().find(|effect| effect.css == Some(timeline.id())) {
        let sample = progress(&effect.timing, effect.current(now)?, effect.rate)?;
        let original_target = effect.el == Some(timeline.el()) && effect.pseudo == Pseudo::of(timeline.pseudo());
        let own_keyframes = !effect.replaced_keyframes && effect.keyframes.frames.is_empty();
        (sample, effect.easing.as_deref().unwrap_or("linear"), original_target && own_keyframes)
    } else {
        let local = ((now - timeline.start_ms()) / FRAME_MS).floor().max(0.0) * FRAME_MS;
        (progress(&transition_timing(timeline), local, 1.0)?, timeline.easing().unwrap_or("ease"), true)
    };
    Some((pyro_dom::animation::eased_progress(sample.progress, sample.before, easing), original))
}

/// A CSS transition's timing (a `CSSTransition`'s effect fills backwards).
fn transition_timing(t: &crate::animation_events::Timeline) -> Timing {
    Timing {
        delay: t.delay_ms,
        end_delay: 0.0,
        fill: Fill::Backwards,
        iteration_start: 0.0,
        iterations: 1.0,
        duration: t.duration_ms,
        direction: Direction::Normal,
    }
}

/// The animated values at page time `now` (`transitions`: with the CSS
/// transitions, for a capture).
pub(crate) fn frame(page: &PageDom, now: f64, transitions: bool) -> AnimationFrame {
    let mut out = Builder::default();
    walk(page, now, transitions, &mut |el, level, effect| out.push(el, level, effect));
    let Ok(dom) = page.dom.try_borrow() else { return AnimationFrame::default() };
    AnimationFrame {
        elements: out
            .elements
            .into_iter()
            .filter(|(el, _)| dom.is_alive(*el) && dom.is_connected(*el).unwrap_or(false))
            .map(|(el, mut e)| {
                e.key = pyro_dom::snapshot::render_key(el);
                e
            })
            .collect(),
    }
}

#[derive(Default)]
struct Builder {
    elements: Vec<(NodeId, ElementAnimations)>,
    index: FxHashMap<NodeId, usize>,
}

impl Builder {
    fn push(&mut self, el: NodeId, level: Level, effect: Effect) {
        let i = *self.index.entry(el).or_insert_with(|| {
            self.elements.push((el, ElementAnimations::default()));
            self.elements.len() - 1
        });
        let e = &mut self.elements[i].1;
        match level {
            Level::Transition => e.transitions.push(effect),
            Level::Animation => e.animations.push(effect),
            Level::Current => e.current.push(effect),
            Level::Marker => e.marker.push(effect),
            Level::Backdrop => e.backdrop.push(effect),
            Level::FirstLetter => e.first_letter.push(effect),
            Level::FirstLine => e.first_line.push(effect),
            Level::Checkmark => e.checkmark.push(effect),
            Level::PickerIcon => e.picker_icon.push(effect),
            Level::PseudoTransition(i) => e.pseudos[i].transitions.push(effect),
            Level::PseudoAnimation(i) => e.pseudos[i].animations.push(effect),
            Level::PickerTransition => e.picker.transitions.push(effect),
            Level::PickerAnimation => e.picker.animations.push(effect),
        }
    }
}

/// Where a walked effect goes ([`ElementAnimations`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Transition,
    Animation,
    /// pyro: current but not in effect (`ElementAnimations::current`).
    Current,
    /// pyro: in effect on the element's `::marker` (`ElementAnimations::marker`).
    Marker,
    /// pyro: in effect on the element's `::backdrop` (`ElementAnimations::backdrop`).
    Backdrop,
    /// pyro: in effect on the element's `::first-letter` (`ElementAnimations::first_letter`).
    FirstLetter,
    /// pyro: in effect on the element's `::first-line` (`ElementAnimations::first_line`).
    FirstLine,
    /// pyro: in effect on an `<option>`'s `::checkmark` (`ElementAnimations::checkmark`).
    Checkmark,
    /// pyro: in effect on a `<select>`'s `::picker-icon` (`ElementAnimations::picker_icon`).
    PickerIcon,
    /// In effect on the element's `::before` (0) or `::after` (1), at the transitions or the
    /// animations level (`ElementAnimations::pseudos`).
    PseudoTransition(usize),
    PseudoAnimation(usize),
    /// In effect on a `<select>`'s `::picker(select)`, at transitions or animations level.
    PickerTransition,
    PickerAnimation,
}

/// When the effects are sampled.
#[derive(Clone, Copy)]
enum Clock {
    /// At this page time.
    At(f64),
    /// As Playwright's `animations: "disabled"` leaves them for a screenshot:
    /// finite animations finished (at their end, where they fill forwards),
    /// infinite ones and transitions canceled.
    Settled,
}

impl Clock {
    /// The local time to sample an effect with `timing` at, from its local
    /// time `now`; `None`: canceled.
    fn local(self, timing: &Timing, now: f64, rate: f64) -> Option<f64> {
        match self {
            Clock::At(_) => Some(now),
            Clock::Settled if timing.iterations.is_finite() && timing.duration.is_finite() => {
                let active = if timing.duration == 0.0 || timing.iterations == 0.0 {
                    0.0
                } else {
                    timing.duration * timing.iterations
                };
                Some(if rate < 0.0 { 0.0 } else { (timing.delay + active + timing.end_delay).max(0.0) })
            }
            Clock::Settled => None,
        }
    }

    fn now(self) -> f64 {
        match self {
            Clock::At(now) => now,
            Clock::Settled => 0.0,
        }
    }
}

/// Every effect in effect at `now`, in composite order per level: `visit(el,
/// transition, effect)`. Returns whether a value moves with time.
fn walk(page: &PageDom, now: f64, transitions: bool, visit: &mut dyn FnMut(NodeId, Level, Effect)) -> bool {
    walk_at(page, Clock::At(now), transitions, visit)
}

fn walk_at(page: &PageDom, clock: Clock, transitions: bool, visit: &mut dyn FnMut(NodeId, Level, Effect)) -> bool {
    walk_motion(page, clock, transitions, visit).moving
}

/// What moves at a walk's time.
#[derive(Clone, Copy, Default)]
struct Motion {
    /// A value moves with time.
    moving: bool,
    /// [`Self::moving`], of a value that can change layout, bounding-box
    /// geometry, or hit-testing (excludes strictly paint-only properties like
    /// `opacity` and colors).
    geometry: bool,
    /// [`Self::moving`], of a value that can change the size of a box: not
    /// only properties that are painted ([`paints_only`]).
    resizing: bool,
    /// One of those values ends within [`ENDING_HORIZON_MS`] (a panel growing
    /// open). Not one that repeats forever or runs longer: an action's settle
    /// could not wait those out (the driver's limit is a second), only lose
    /// its time.
    resizing_ending: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Impact {
    PaintOnly,
    GeometryOnly,
    Resizing,
}

impl Impact {
    fn max(self, other: Self) -> Self {
        match (self, other) {
            (Self::Resizing, _) | (_, Self::Resizing) => Self::Resizing,
            (Self::GeometryOnly, _) | (_, Self::GeometryOnly) => Self::GeometryOnly,
            (Self::PaintOnly, Self::PaintOnly) => Self::PaintOnly,
        }
    }
}

impl Motion {
    /// One more effect: whether it `moves`, how long it has `left`, its
    /// layout/geometry impact, and whether a resizing ending effect can affect
    /// an observed target (asked only of one that moves).
    fn add(
        &mut self,
        moves: bool,
        left: f64,
        impact: impl FnOnce() -> Impact,
        relevant: impl FnOnce() -> bool,
    ) {
        if !moves {
            return;
        }
        let ending = left <= ENDING_HORIZON_MS;
        self.moving = true;
        if !(self.geometry && self.resizing && (self.resizing_ending || !ending)) {
            match impact() {
                Impact::PaintOnly => {}
                Impact::GeometryOnly => {
                    self.geometry = true;
                }
                Impact::Resizing => {
                    self.geometry = true;
                    self.resizing = true;
                    if ending && !self.resizing_ending && relevant() {
                        self.resizing_ending = true;
                    }
                }
            }
        }
    }
}

/// Longhands that are strictly paint-only: they cannot change flow layout,
/// transformed bounding boxes, or hit-testing (e.g. `animate-pulse` `opacity`,
/// colors, shadows, filters). Animations of these alone do not invalidate
/// layout geometry or pointer stability.
fn paints_only_no_geometry(longhand: &str) -> bool {
    matches!(
        longhand,
        "opacity"
            | "color"
            | "caret-color"
            | "accent-color"
            | "box-shadow"
            | "text-shadow"
            | "filter"
            | "backdrop-filter"
            | "mix-blend-mode"
            | "isolation"
            | "z-index"
            | "cursor"
            | "will-change"
            | "outline-color"
            | "text-decoration-color"
            | "text-decoration-fill"
            | "text-decoration-stroke"
            | "text-emphasis-color"
            | "column-rule-color"
            | "scrollbar-color"
            | "-webkit-text-fill-color"
            | "-webkit-text-stroke-color"
            | "fill"
            | "fill-color"
            | "fill-opacity"
            | "stroke"
            | "stroke-color"
            | "stroke-opacity"
            | "stop-color"
            | "stop-opacity"
            | "flood-color"
            | "flood-opacity"
            | "lighting-color"
    ) || longhand.starts_with("background-")
        || (longhand.starts_with("border-") && longhand.ends_with("-color"))
}

fn longhand_impact(longhand: &str) -> Impact {
    if paints_only_no_geometry(longhand) {
        Impact::PaintOnly
    } else if paints_only(longhand) {
        Impact::GeometryOnly
    } else {
        Impact::Resizing
    }
}

fn property_impact(name: &str) -> Impact {
    let name = name.trim().to_ascii_lowercase();
    match pyro_dom::animation::shorthand_longhands(&name) {
        Some(longhands) => longhands.iter().fold(Impact::PaintOnly, |acc, l| acc.max(longhand_impact(l))),
        None => longhand_impact(&name),
    }
}

fn keyframes_impact(keyframes: &TextKeyframes) -> Impact {
    let mut impact = Impact::PaintOnly;
    for frame in &keyframes.frames {
        for decl in pyro_dom::style::parse_declarations(&frame.declarations) {
            impact = impact.max(property_impact(&decl.name));
            if impact == Impact::Resizing {
                return impact;
            }
        }
    }
    impact
}

/// Longhands whose values are only painted: they move no box and change no
/// box's size (a transform moves the painted box; layout and every box
/// ResizeObserver measures stay put, RO § 1: "Observation will not be
/// triggered by CSS transforms"). An animation of these alone (a toast's
/// progress bar scaling, a popover fading in, a chevron turning) is nothing
/// a ResizeObserver could see change. Anything not listed counts as able to
/// resize (custom properties too: a `var()` can size a box).
fn paints_only(longhand: &str) -> bool {
    matches!(
        longhand,
        "opacity"
            | "transform"
            | "translate"
            | "rotate"
            | "scale"
            | "transform-origin"
            | "transform-style"
            | "perspective"
            | "perspective-origin"
            | "backface-visibility"
            | "offset-path"
            | "offset-distance"
            | "offset-rotate"
            | "offset-anchor"
            | "offset-position"
            | "color"
            | "caret-color"
            | "accent-color"
            | "box-shadow"
            | "text-shadow"
            | "filter"
            | "backdrop-filter"
            | "clip-path"
            | "mix-blend-mode"
            | "isolation"
            | "z-index"
            | "cursor"
            | "pointer-events"
            | "will-change"
            | "outline-color"
            | "outline-style"
            | "outline-width"
            | "outline-offset"
            | "text-decoration-color"
            | "text-decoration-fill"
            | "text-decoration-stroke"
            | "text-emphasis-color"
            | "column-rule-color"
            | "scrollbar-color"
            | "-webkit-text-fill-color"
            | "-webkit-text-stroke-color"
            | "fill"
            | "fill-color"
            | "fill-opacity"
            | "stroke"
            | "stroke-color"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "stop-color"
            | "stop-opacity"
            | "flood-color"
            | "flood-opacity"
            | "lighting-color"
    ) || longhand.starts_with("background-")
        || longhand.starts_with("mask-")
        || (longhand.starts_with("border-") && (longhand.ends_with("-color") || longhand.ends_with("-radius")))
}

/// How soon a moving value must end for settling to wait for it: the driver's
/// settle limit (pyro-cdp `SETTLE_MAX`).
const ENDING_HORIZON_MS: f64 = 1_000.0;

/// Milliseconds of wall time until a value at local time `local`, playing at
/// `rate`, leaves its active interval and end delay (infinite for one that
/// repeats forever or does not play).
fn remaining_ms(timing: &Timing, local: f64, rate: f64) -> f64 {
    if rate == 0.0 {
        return f64::INFINITY;
    }
    let active = if timing.duration == 0.0 || timing.iterations == 0.0 { 0.0 } else { timing.duration * timing.iterations };
    if !active.is_finite() {
        return f64::INFINITY;
    }
    let left = if rate > 0.0 { timing.delay + active + timing.end_delay - local } else { local };
    (left / rate.abs()).max(0.0)
}

fn walk_motion(page: &PageDom, clock: Clock, transitions: bool, visit: &mut dyn FnMut(NodeId, Level, Effect)) -> Motion {
    walk_motion_for(page, clock, transitions, visit, &mut |_| true)
}

fn walk_motion_for(
    page: &PageDom,
    clock: Clock,
    transitions: bool,
    visit: &mut dyn FnMut(NodeId, Level, Effect),
    relevant_resizing: &mut dyn FnMut(NodeId) -> bool,
) -> Motion {
    let now = clock.now();
    let settled = matches!(clock, Clock::Settled);
    let state = &page.animation_events;
    let Ok(scripted) = state.scripted.try_borrow() else { return Motion::default() };
    let Some((animations, transition_list)) = state.try_timelines() else { return Motion::default() };
    let overrides: FxHashMap<u64, &Scripted> = scripted.values().filter_map(|s| Some((s.css?, s))).collect();
    let mut motion = Motion::default();
    // (The `@keyframes` CSS animations run, as last read: the rules they started under.)
    let rules = state.last_rules();
    // Transitions, in the order they started (none when settled: finished;
    // none for the layout engine, which samples no transitions).
    for t in transition_list.iter().filter(|t| transitions && !settled && t.is_live()) {
        let Some(keyframes) = t.keyframes() else { continue };
        let (local, rate, timing, easing) = match overrides.get(&t.id()) {
            Some(s) => match s.current(now) {
                Some(local) => (local, s.rate, s.timing.clone(), s.easing.clone()),
                None => continue,
            },
            None => (now - t.start_ms(), 1.0, transition_timing(t), Some(Arc::from(t.easing().unwrap_or("ease")))),
        };
        let Some(p) = progress(&timing, local, rate) else { continue };
        let moves = p.moving && overrides.get(&t.id()).is_none_or(|s| s.hold.is_none() && s.rate != 0.0);
        // An effect script gave the object replaces the transition's.
        let (el, keyframes, composite, iteration_accumulate) = match overrides.get(&t.id()) {
            Some(s) if s.replaced_keyframes || !s.keyframes.frames.is_empty() => (
                s.el.unwrap_or(t.el()),
                s.keyframes.clone(),
                s.composite,
                if s.iteration_accumulate { p.iteration } else { 0 },
            ),
            Some(s) => (
                t.el(),
                keyframes,
                s.composite,
                if s.iteration_accumulate { p.iteration } else { 0 },
            ),
            None => (t.el(), keyframes, Composite::Replace, 0),
        };
        motion.add(
            moves,
            remaining_ms(&timing, local, rate),
            || match overrides.get(&t.id()) {
                Some(s) if !s.keyframes.frames.is_empty() => keyframes_impact(&s.keyframes),
                _ => longhand_impact(t.name()),
            },
            || relevant_resizing(el),
        );
        if keyframes.frames.is_empty() {
            continue;
        }
        // On the element's `::before`/`::after`/`::backdrop`/`::picker(select)`: at its transitions level.
        let level = match Pseudo::of(t.pseudo()) {
            Pseudo::Backdrop => Level::Backdrop,
            Pseudo::PickerSelect => Level::PickerTransition,
            p => match p.generated_index() {
                Some(i) => Level::PseudoTransition(i),
                None => Level::Transition,
            },
        };
        let effect = Effect {
            keyframes: Keyframes::Text(keyframes),
            progress: p.progress,
            before: p.before,
            easing,
            composite,
            iteration_accumulate,
            timeline: None,
        };
        visit(el, level, effect);
    }
    // SMIL `<animate>` elements, under the CSS animations of their targets.
    let now_or_settled = (!settled).then_some(now);
    let mut smil_relevant = false;
    let smil = crate::smil::walk(page, now_or_settled, &mut |el, effect| {
        if !smil_relevant && relevant_resizing(el) {
            smil_relevant = true;
        }
        visit(el, Level::Animation, effect);
    });
    motion.add(smil, 0.0, || Impact::Resizing, || smil_relevant);
    // CSS animations, in each element's `animation-name` order.
    for t in animations.iter().filter(|t| t.is_live()) {
        let Some((own_timing, style)) = css_animation_timing(t) else { continue };
        // Driven by a scroll or view progress timeline: the layout engine places it at the scroll
        // position (`TimelineDriven`); its time does not matter. `animation-timeline: none` holds
        // the animation at current time 0 without a timeline.
        if t.driven && !overrides.contains_key(&t.id()) {
            let index = t.timing().map_or(0, |timing| timing.index);
            let pseudo = Pseudo::of(t.pseudo());
            let level = match pseudo {
                Pseudo::PickerSelect => Level::PickerAnimation,
                p => match p.generated_index() {
                    Some(i) => Level::PseudoAnimation(i),
                    None => Level::Animation,
                },
            };
            if t.timeline_none {
                if let Some(p) = progress(&own_timing, 0.0, 1.0) {
                    let effect = Effect {
                        keyframes: Keyframes::Css {
                            name: Arc::from(t.name()),
                            easing: style.easing.as_deref().map(Arc::from),
                            composite: Composite::parse(&style.composition).unwrap_or_default(),
                        },
                        progress: p.progress,
                        before: p.before,
                        easing: None,
                        composite: Composite::Replace,
                        iteration_accumulate: 0,
                        timeline: None,
                    };
                    visit(t.el(), level, effect);
                }
                continue;
            }
            if !t.snapshotted.get() {
                continue;
            }
            let effect = Effect {
                keyframes: Keyframes::Css {
                    name: Arc::from(t.name()),
                    easing: style.easing.as_deref().map(Arc::from),
                    composite: Composite::parse(&style.composition).unwrap_or_default(),
                },
                progress: 0.0,
                before: false,
                easing: None,
                composite: Composite::Replace,
                iteration_accumulate: 0,
                timeline: Some(pyro_dom::animation::TimelineDriven {
                    index,
                    iterations: own_timing.iterations,
                    direction: match style.direction.as_str() {
                        "reverse" => 1,
                        "alternate" => 2,
                        "alternate-reverse" => 3,
                        _ => 0,
                    },
                    fill: match style.fill.as_str() {
                        "forwards" => 1,
                        "backwards" => 2,
                        "both" => 3,
                        _ => 0,
                    },
                    delay_ms: own_timing.delay,
                    duration_ms: match t.timing().is_some_and(|timing| timing.duration_auto) {
                        true => None,
                        false => Some(own_timing.duration),
                    },
                    pseudo: match pseudo {
                        Pseudo::Before => 1,
                        Pseudo::After => 2,
                        _ => 0,
                    },
                }),
            };
            visit(t.el(), level, effect);
            continue;
        }
        let (local, rate, timing, held) = match overrides.get(&t.id()) {
            Some(s) => match s.current_on(page, now) {
                Some(local) => (local, s.rate, s.timing.clone(), s.hold.is_some() || s.rate == 0.0 || s.scroll.is_some()),
                None => continue,
            },
            None => (t.local_ms(now), 1.0, own_timing, t.is_paused()),
        };
        let Some(local) = clock.local(&timing, local, rate) else { continue };
        let bounds = overrides
            .get(&t.id())
            .and_then(|s| s.scroll.as_ref().map(|r| scroll_bounds(page, r, s)))
            .unwrap_or((false, false));
        let Some((p, level)) = in_effect_or_current_bounded(&timing, local, rate, settled, bounds) else { continue };
        let moves = p.moving && !held;
        let el = overrides.get(&t.id()).and_then(|s| s.el).unwrap_or(t.el());
        motion.add(
            moves,
            remaining_ms(&timing, local, rate),
            || match overrides.get(&t.id()) {
                Some(s) if !s.keyframes.frames.is_empty() => keyframes_impact(&s.keyframes),
                _ => match rules.as_ref().and_then(|rules| rules.keyframes_longhands(t.name())) {
                    Some(longhands) => longhands.iter().fold(Impact::PaintOnly, |acc, l| acc.max(longhand_impact(l))),
                    None => Impact::Resizing,
                },
            },
            || relevant_resizing(el),
        );
        let el = overrides.get(&t.id()).and_then(|s| s.el).unwrap_or(t.el());
        let effect = match overrides.get(&t.id()) {
            // An effect script gave the object replaces the `@keyframes`.
            Some(s) if !s.keyframes.frames.is_empty() => Effect {
                keyframes: Keyframes::Text(s.keyframes.clone()),
                progress: p.progress,
                before: p.before,
                easing: s.easing.clone(),
                composite: s.composite,
                iteration_accumulate: if s.iteration_accumulate { p.iteration } else { 0 },
                timeline: None,
            },
            _ => Effect {
                keyframes: Keyframes::Css {
                    name: Arc::from(t.name()),
                    easing: style.easing.as_deref().map(Arc::from),
                    composite: Composite::parse(&style.composition).unwrap_or_default(),
                },
                progress: p.progress,
                before: p.before,
                // The object's effect easing (`linear` unless script set one).
                easing: overrides.get(&t.id()).and_then(|s| s.easing.clone()),
                composite: Composite::Replace,
                iteration_accumulate: 0,
                timeline: None,
            },
        };
        // On the element's `::before`/`::after` (as its object's effect targets, once script
        // reported it): its values in effect only.
        let pseudo = match overrides.get(&t.id()) {
            Some(s) if s.el.is_some() => s.pseudo,
            _ => Pseudo::of(t.pseudo()),
        };
        let level = match (pseudo, level) {
            (Pseudo::None, level) => level,
            (Pseudo::Marker, Level::Animation) => Level::Marker,
            (Pseudo::Backdrop, Level::Animation) => Level::Backdrop,
            (Pseudo::FirstLetter, Level::Animation) => Level::FirstLetter,
            (Pseudo::FirstLine, Level::Animation) => Level::FirstLine,
            (Pseudo::Checkmark, Level::Animation) => Level::Checkmark,
            (Pseudo::PickerIcon, Level::Animation) => Level::PickerIcon,
            (Pseudo::PickerSelect, Level::Animation) => Level::PickerAnimation,
            (pseudo, Level::Animation) if pseudo.generated_index().is_some() => Level::PseudoAnimation(pseudo.generated_index().unwrap()),
            _ => continue,
        };
        visit(el, level, effect);
    }
    // Script animations, in the order they were made.
    let mut script: Vec<&Scripted> = scripted.values().filter(|s| s.css.is_none()).collect();
    script.sort_by_key(|s| s.seq);
    let use_clones = (!script.is_empty()).then(|| crate::svg_use::shadow_instances(page));
    for s in script {
        let Some(el) = s.el else { continue };
        let Some(local) = s.current_on(page, now) else { continue };
        let Some(local) = clock.local(&s.timing, local, s.rate) else { continue };
        let bounds = s.scroll.as_ref().map_or((false, false), |r| scroll_bounds(page, r, s));
        let Some((p, level)) = in_effect_or_current_bounded(&s.timing, local, s.rate, settled, bounds) else { continue };
        // (One on a progress-based timeline moves with scrolling: the stamp follows the scroll.)
        let moves = p.moving && s.hold.is_none() && s.rate != 0.0 && s.scroll.is_none();
        motion.add(
            moves,
            remaining_ms(&s.timing, local, s.rate),
            || keyframes_impact(&s.keyframes),
            || {
                relevant_resizing(el)
                    || use_clones
                        .as_ref()
                        .and_then(|m| m.get(&el))
                        .is_some_and(|clones| clones.iter().any(|&c| relevant_resizing(c)))
            },
        );
        let effect = Effect {
            keyframes: Keyframes::Text(s.keyframes.clone()),
            progress: p.progress,
            before: p.before,
            easing: s.easing.clone(),
            composite: s.composite,
            iteration_accumulate: if s.iteration_accumulate { p.iteration } else { 0 },
            timeline: None,
        };
        // An effect on a pseudo-element: its values in effect only.
        let level = match (s.pseudo, level) {
            (Pseudo::None, level) => level,
            (Pseudo::Marker, Level::Animation) => Level::Marker,
            (Pseudo::Backdrop, Level::Animation) => Level::Backdrop,
            (Pseudo::FirstLetter, Level::Animation) => Level::FirstLetter,
            (Pseudo::FirstLine, Level::Animation) => Level::FirstLine,
            (Pseudo::Checkmark, Level::Animation) => Level::Checkmark,
            (Pseudo::PickerIcon, Level::Animation) => Level::PickerIcon,
            (Pseudo::PickerSelect, Level::Animation) => Level::PickerAnimation,
            (pseudo, Level::Animation) if pseudo.generated_index().is_some() => {
                Level::PseudoAnimation(pseudo.generated_index().unwrap())
            }
            _ => continue,
        };
        if let Some(clones) = use_clones.as_ref().and_then(|m| m.get(&el)) {
            for &clone in clones {
                visit(clone, level, effect.clone());
            }
        }
        visit(el, level, effect);
    }
    // pyro: a moving transform (or other box-moving value) of an anchor moves what is positioned
    // by it, which can change that box's size (`position-area`): where anchor positioning is in
    // use, such motion is observed by a ResizeObserver as well (WPT css-anchor-position
    // `transform-010` to `-017`).
    if motion.geometry && !motion.resizing && page.layout.try_borrow().is_ok_and(|layout| layout.style().has_anchor_sources()) {
        motion.resizing = true;
    }
    motion
}

/// `(full_stamp, layout_stamp)` in a single walk: `full_stamp` ticks whenever
/// any animation moves, while `layout_stamp` ticks only when a geometry- or
/// hit-test-affecting animation moves (skipping paint-only animations like
/// `opacity` / colors).
pub(crate) fn stamps_pair(page: &PageDom, now: f64) -> (u64, u64) {
    let motion = walk_motion(page, Clock::At(now), false, &mut |_, _, _| {});
    let generation = generation_stamp(page);
    (with_frame(generation, motion.moving, now), with_frame(generation, motion.geometry, now))
}

/// [`stamp`] for what a ResizeObserver measures: it moves with the clock
/// only while a value that can change a box's size moves ([`Motion::resizing`],
/// transitions included), not with an animation that is only painted (a
/// toast's progress bar running for seconds would have every observer
/// gather, and a settle wait, on every frame of it).
pub(crate) fn resize_stamp(page: &PageDom, now: f64) -> u64 {
    let motion = walk_motion(page, Clock::At(now), true, &mut |_, _, _| {});
    with_frame(generation_stamp(page), motion.resizing, now)
}

fn with_frame(generation: u64, moving: bool, now: f64) -> u64 {
    if moving {
        generation ^ ((now / FRAME_MS).floor() as i64 as u64).wrapping_add(1)
    } else {
        generation
    }
}

/// The part of [`stamp`] that does not move with the clock: the timelines'
/// state (after a walk read the `<animate>` elements) and, for scroll-driven
/// animations, the scroll position.
fn generation_stamp(page: &PageDom) -> u64 {
    let generation = page.animation_events.generation.get() ^ crate::smil::version(page).rotate_left(29);
    let mut generation = generation.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
    // Scroll-driven animations move with the scroll position: each scroll is a new frame.
    let driven = page.animation_events.try_timelines().is_some_and(|(animations, _)| animations.iter().any(|t| t.driven && t.is_live()))
        || page.animation_events.scripted.try_borrow().is_ok_and(|s| s.values().any(|s| s.scroll.is_some() && !s.gone));
    if driven {
        if let Some(layout) = page.try_layout() {
            generation ^= layout.timeline_scroll_generation().wrapping_mul(0xD6E8_FEB8_6659_FD93).rotate_left(7);
            generation ^= layout.sync_count().wrapping_mul(0x94D0_49BB_1331_11EB).rotate_left(19);
            generation ^= layout.timeline_epoch().wrapping_mul(0xBF58_476D_1CE4_E5B9).rotate_left(23);
        }
        if let Ok(dom) = page.dom.try_borrow() {
            generation ^= dom.version().wrapping_mul(0x517C_C1B7_2722_0A95).rotate_left(13);
        }
    }
    generation
}

/// Whether a CSS or script animation of `el` animates `longhand` (no
/// transition starts for it: its value changes with the animation's).
pub(crate) fn animates(
    state: &crate::animation_events::State,
    rules: &pyro_dom::timing::TimingRules,
    el: NodeId,
    pseudo: Option<pyro_dom::style::PseudoElement>,
    longhand: &str,
    now_ms: f64,
) -> bool {
    // (Animations of the same target: the element, or the same pseudo-element of it; one that is
    // over without a fill animates nothing any more.)
    let css = state.animations().iter().any(|t| {
        t.is_live() && t.el() == el && t.pseudo() == pseudo && !t.is_over_without_fill(now_ms) && rules.keyframes_declare(t.name(), longhand)
    });
    if css {
        return true;
    }
    let Ok(scripted) = state.scripted.try_borrow() else { return false };
    scripted.values().any(|s| {
        s.css.is_none()
            && s.el == Some(el)
            && s.pseudo == Pseudo::of(pseudo)
            && s.keyframes
                .frames
                .iter()
                .any(|f| f.declarations.split(';').any(|d| d.split(':').next().is_some_and(|p| p.trim() == longhand)))
    })
}

/// The page's [`pyro_dom::animation::AnimationSource`]: what the layout
/// engine samples at each sync (no transitions).
pub(crate) fn source(page: &Rc<PageDom>) -> pyro_dom::animation::SharedAnimationSource {
    Rc::new(Source { page: Rc::downgrade(page), stamps: Cell::new(None) })
}

struct Source {
    page: Weak<PageDom>,
    /// The `(full, layout)` stamps last computed in this task, with the
    /// animation and `<animate>` generations they saw: every style and layout
    /// query asks for them, and computing them walks every animation of the
    /// page (axe-core asks some 10^5 times in one run on a large page).
    stamps: Cell<Option<((u64, u64, u64), (u64, u64))>>,
}

impl Source {
    fn now(&self, page: &PageDom) -> f64 {
        // (The task's clock reading the CSS animations and transitions it starts start at.)
        page.animation_events.task_now(page)
    }

    fn cached_stamps(&self) -> (u64, u64) {
        let Some(page) = self.page.upgrade().filter(|page| !page.is_disposed()) else { return (0, 0) };
        let now = self.now(&page);
        // Outside an event-loop task (e.g. a direct CDP `eval` or driver hit test),
        // `task_seq()` is `None`, but `self.now(&page)` still uses the document
        // timeline's frozen task time (`timeline_now_ms`, cleared at `end_task_time`).
        // Key by `(seq_or_0, now.to_bits(), generation, smil^pushed)` so repeated
        // style/layout queries inside one `eval` never re-walk animations or advance
        // the frame bucket mid-evaluation.
        let seq = pyro_runtime::task_seq().unwrap_or(0);
        let key = |page: &PageDom| {
            let pushed = page.layout.try_borrow().map_or(0, |layout| layout.timeline_scroll_generation());
            let gen_mix = page.animation_events.generation.get() ^ now.to_bits().rotate_left(13);
            (seq, gen_mix, crate::smil::version(page) ^ pushed.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        };
        if let Some((at, value)) = self.stamps.get() {
            if at == key(&page) {
                return value;
            }
        }
        let value = stamps_pair(&page, now);
        // Keyed by the generations after the walk (it reads `<animate>`).
        self.stamps.set(Some((key(&page), value)));
        value
    }
}

impl pyro_dom::animation::AnimationSource for Source {
    fn stamp(&self) -> u64 {
        self.cached_stamps().0
    }

    fn layout_stamp(&self) -> u64 {
        self.cached_stamps().1
    }

    fn frame(&self) -> AnimationFrame {
        match self.page.upgrade() {
            Some(page) if !page.is_disposed() => frame(&page, self.now(&page), false),
            _ => AnimationFrame::default(),
        }
    }

    fn transition_value(&self, el: NodeId, longhand: &str) -> Option<pyro_dom::animation::TransitionValue> {
        self.transition_value_of(el, None, longhand)
    }

    fn pseudo_transition_value(
        &self,
        el: NodeId,
        pseudo: pyro_dom::style::PseudoElement,
        longhand: &str,
    ) -> Option<pyro_dom::animation::TransitionValue> {
        self.transition_value_of(el, Some(pseudo), longhand)
    }
}

impl Source {
    fn transition_value_of(
        &self,
        el: NodeId,
        pseudo: Option<pyro_dom::style::PseudoElement>,
        longhand: &str,
    ) -> Option<pyro_dom::animation::TransitionValue> {
        self.transition_sample(el, pseudo, longhand, true)
    }

    fn transition_sample(
        &self, el: NodeId, pseudo: Option<pyro_dom::style::PseudoElement>, longhand: &str, include_font_dependencies: bool,
    ) -> Option<pyro_dom::animation::TransitionValue> {
        // Combine direct longhand transitions once, on top of a cascade using the
        // current font metrics when any shorthand component depends on them.
        let components = pyro_dom::animation::shorthand_longhands(longhand);
        let page = self.page.upgrade().filter(|page| !page.is_disposed())?;
        let state = &page.animation_events;
        let (_, transitions) = state.try_timelines()?;
        if transitions.is_empty() { return None }
        if let (Some(dom), Some(layout)) = (page.dom.try_borrow().ok(), page.try_layout()) {
            if let Some(effects) = replaced_transition_effects(
                state,
                &transitions,
                el,
                pseudo,
                self.now(&page),
                Some(&page),
                layout.style(),
                &dom,
                true,
            ) {
                let base = match pseudo {
                    Some(p) => layout.style().pseudo_style(&dom, el, p, true)?,
                    None => layout.style().stylo_style(&dom, el)?,
                };
                let cascaded = layout.style().cascade_transition_effects(el, pseudo, &base, &effects)?;
                if pyro_dom::stylo::serialize(&base, longhand)? != pyro_dom::stylo::serialize(&cascaded, longhand)? {
                    return Some(pyro_dom::animation::TransitionValue::Style(cascaded));
                }
                return None;
            }
        }
        let mut font_size = None;
        let mut line_height = None;
        let mut root_font_size = None;
        let root_el = if include_font_dependencies {
            page.dom.try_borrow().ok().and_then(|dom| dom.document_element(page.document()).ok().flatten())
        } else {
            None
        };
        let matches_prop = |t: &crate::animation_events::Timeline, prop: &str| {
            if t.name() == prop {
                return true;
            }
            let Some((_, after)) = t.styles.as_ref() else { return false };
            let current = page.dom.try_borrow().ok().zip(page.try_layout()).and_then(|(dom, layout)| {
                match t.pseudo() {
                    Some(p) => layout.style().pseudo_style(&dom, t.el(), p, true),
                    None => layout.style().stylo_style(&dom, t.el()),
                }
            });
            let style = current.as_ref().unwrap_or(after);
            let p = pyro_dom::animation::physical_property(prop, style);
            p.is_some() && pyro_dom::animation::physical_property(t.name(), style) == p
        };
        for t in transitions.iter().rev().filter(|t| t.is_live()) {
            if t.el() == el && t.pseudo() == pseudo {
                if components.is_none() && matches_prop(t, longhand) {
                    return self.sample_timeline(&page, t);
                }
                if include_font_dependencies {
                    match t.name() {
                        "font-size" => { font_size.get_or_insert(t); }
                        "line-height" => { line_height.get_or_insert(t); }
                        _ => {}
                    }
                }
            } else if include_font_dependencies && root_el == Some(t.el()) && t.pseudo().is_none() && t.name() == "font-size" {
                root_font_size.get_or_insert(t);
            }
        }
        // Check inherited transitions along the inheritance chain (direct inheritance,
        // `font-size`/`line-height` for font-relative units, and `color` for `currentcolor`).
        let mut inherited_color = None;
        if components.is_none() || (include_font_dependencies && (font_size.is_none() || line_height.is_none())) {
            let layout = page.try_layout();
            let dom = page.dom.try_borrow().ok();
            if let (Some(layout), Some(dom)) = (layout, dom) {
                let style_engine = layout.style();
                let base = match pseudo {
                    Some(p) => style_engine.pseudo_style(&dom, el, p, true),
                    None => style_engine.stylo_style(&dom, el),
                };
                if let Some(base) = base {
                    let find_inherited = |prop: &str| -> Option<&crate::animation_events::Timeline> {
                        let mut cur_el = el;
                        let mut cur_pseudo = pseudo;
                        let mut cur_style = base.clone();
                        loop {
                            if !pyro_dom::animation::is_inherited_longhand(&cur_style, prop) {
                                return None;
                            }
                            let (next_el, next_pseudo) = match cur_pseudo {
                                Some(_) => (cur_el, None),
                                None => {
                                    let parent = pyro_dom::style::flat_tree_parent_element_id(&dom, cur_el)?;
                                    if dom.is_select_dropdown_box(parent) && !dom.is_select_invoker_descendant(parent, cur_el) {
                                        (parent, Some(pyro_dom::style::PseudoElement::PickerSelect))
                                    } else {
                                        (parent, None)
                                    }
                                }
                            };
                            if let Some(t) = transitions.iter().rev().find(|t| {
                                t.is_live() && t.el() == next_el && t.pseudo() == next_pseudo && matches_prop(t, prop)
                            }) {
                                return Some(t);
                            }
                            cur_style = match next_pseudo {
                                Some(p) => style_engine.pseudo_style(&dom, next_el, p, false)?,
                                None => style_engine.stylo_style(&dom, next_el)?,
                            };
                            cur_el = next_el;
                            cur_pseudo = next_pseudo;
                        }
                    };
                    if components.is_none() {
                        if let Some(t) = find_inherited(longhand) {
                            return match self.sample_timeline(&page, t)? {
                                pyro_dom::animation::TransitionValue::Style(anc_sample) => {
                                    Some(pyro_dom::animation::TransitionValue::Style(
                                        pyro_dom::animation::with_longhand_of(base, &anc_sample, longhand),
                                    ))
                                }
                                other => Some(other),
                            };
                        }
                        if longhand != "color" {
                            if let Some(t) = transitions.iter().rev().find(|t| {
                                t.is_live() && t.el() == el && t.pseudo() == pseudo && t.name() == "color"
                            }).or_else(|| find_inherited("color")) {
                                if let Some(pyro_dom::animation::TransitionValue::Style(color_sample)) = self.sample_timeline(&page, t) {
                                    let updated = pyro_dom::animation::with_longhand_of(base.clone(), &color_sample, "color");
                                    if pyro_dom::stylo::serialize(&base, longhand) != pyro_dom::stylo::serialize(&updated, longhand) {
                                        inherited_color = Some(updated);
                                    }
                                }
                            }
                        }
                    }
                    if include_font_dependencies {
                        if font_size.is_none() {
                            font_size = find_inherited("font-size");
                        }
                        if line_height.is_none() {
                            line_height = find_inherited("line-height");
                        }
                    }
                }
            }
        }
        let custom_chain = if include_font_dependencies && !longhand.starts_with("--")
            && transitions.iter().any(|t| t.is_live() && t.name().starts_with("--"))
        {
            if let Ok(dom) = page.dom.try_borrow() {
                let mut steps: Vec<(NodeId, Option<pyro_dom::style::PseudoElement>, Vec<(String, String, bool)>)> = Vec::new();
                let mut cur = Some((el, pseudo));
                let mut highest_non_empty = None;
                while let Some((cur_el, cur_pseudo)) = cur {
                    let mut vars: Vec<(String, String, bool)> = Vec::new();
                    for t in transitions.iter().filter(|t| {
                        t.is_live() && t.el() == cur_el && t.pseudo() == cur_pseudo && t.name().starts_with("--")
                    }) {
                        let sampled = match self.sample_timeline(&page, t) {
                            Some(pyro_dom::animation::TransitionValue::Text(val)) => Some((val, false)),
                            Some(pyro_dom::animation::TransitionValue::TaintedText(val)) => Some((val, true)),
                            _ => None,
                        };
                        if let Some((val, tainted)) = sampled {
                            if let Some((_, existing, existing_tainted)) = vars.iter_mut().find(|(n, _, _)| n == t.name()) {
                                *existing = val;
                                *existing_tainted = tainted;
                            } else {
                                vars.push((t.name().to_owned(), val, tainted));
                            }
                        }
                    }
                    if !vars.is_empty() {
                        highest_non_empty = Some(steps.len());
                    }
                    steps.push((cur_el, cur_pseudo, vars));
                    cur = match cur_pseudo {
                        Some(_) => Some((cur_el, None)),
                        None => pyro_dom::style::flat_tree_parent_element_id(&dom, cur_el).map(|p| (p, None)),
                    };
                }
                if let Some(top) = highest_non_empty {
                    steps.truncate(top + 1);
                    steps.reverse();
                    steps
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let mut out = if !custom_chain.is_empty() || font_size.is_some() || line_height.is_some() || root_font_size.is_some() {
            let sampled = |timeline| match self.sample_timeline(&page, timeline) {
                Some(pyro_dom::animation::TransitionValue::Style(style)) => Some(style),
                _ => None,
            };
            let size = font_size.and_then(sampled);
            let line = line_height.and_then(sampled);
            let root_size = root_font_size.and_then(sampled);
            if !custom_chain.is_empty() || size.is_some() || line.is_some() || root_size.is_some() {
                let layout = page.try_layout()?;
                let dom = page.dom.try_borrow().ok()?;
                if !custom_chain.is_empty() {
                    layout.style().sampled_transition_style(
                        &dom, el, pseudo, longhand, &custom_chain, size.as_deref(), line.as_deref(), root_size.as_deref(),
                    )
                } else {
                    layout.style().sampled_font_style(
                        &dom, el, pseudo, longhand, size.as_deref(), line.as_deref(), root_size.as_deref(),
                    )
                }
            } else { None }
        } else { None };
        if out.is_none() {
            out = inherited_color;
        }
        if let Some(components) = components {
            for component in components {
                if let Some(pyro_dom::animation::TransitionValue::Style(s)) = self.transition_sample(el, pseudo, component, false) {
                    out = Some(match out {
                        None => s,
                        Some(into) => pyro_dom::animation::with_longhand_of(into, &s, component),
                    });
                }
            }
        }
        out.map(pyro_dom::animation::TransitionValue::Style)
    }

    fn sample_timeline(
        &self, page: &Rc<PageDom>, t: &crate::animation_events::Timeline,
    ) -> Option<pyro_dom::animation::TransitionValue> {
        sample_timeline_at(page, t, self.now(page))
    }
}

pub(crate) fn sample_timeline_at(
    page: &PageDom, t: &crate::animation_events::Timeline, now: f64,
) -> Option<pyro_dom::animation::TransitionValue> {
    let dom = page.dom.try_borrow().ok()?;
    let style = page.try_layout()?;
    sample_timeline_with(&page.animation_events, &dom, style.style(), t, now)
}

pub(crate) fn sample_timeline_with(
    state: &crate::animation_events::State,
    dom: &pyro_dom::Dom,
    style: &pyro_dom::style::StyleEngine,
    t: &crate::animation_events::Timeline,
    now: f64,
) -> Option<pyro_dom::animation::TransitionValue> {
    let el = t.el();
    let pseudo = t.pseudo();
    let longhand = t.name();
    if state.effect_removed.try_borrow().ok()?.contains(&t.id()) {
        return None;
    }
    let (before, after) = t.styles.as_ref()?;
    let au_per_dev_px = style.app_units_per_device_pixel();
    // A transition the style no longer runs to (removed, or the value changed again before the
    // next style change event) is not reported.
    let current = match pseudo {
        None => style.stylo_style(dom, el),
        Some(pseudo) => style.pseudo_style(dom, el, pseudo, false),
    };
    if let Some(current) = current {
        let current = match style.anchor_used(el) {
            Some(px) => pyro_dom::animation::with_anchor_px(&current, &px, |_| true).unwrap_or(current),
            None => current,
        };
        if !pyro_dom::animation::same_computed_value(longhand, &current, after) {
            return None;
        }
    }
    // In whole frames: a transition started since the last frame is at its start, as in a
    // browser, whose timeline time moves only at frames.
    let scripted = state.scripted.try_borrow().ok()?;
    let (sample, easing) = if let Some(effect) = scripted.values().find(|effect| effect.css == Some(t.id())) {
        if effect.el != Some(el)
            || effect.pseudo != Pseudo::of(pseudo)
            || effect.scroll.is_some()
            || effect.replaced_keyframes
            || !effect.keyframes.frames.is_empty()
        {
            return None;
        }
        (progress(&effect.timing, effect.current(now)?, effect.rate)?, Some(effect.easing.as_deref().unwrap_or("linear")))
    } else {
        // Over by the clock itself, it is over: its `CSSTransition` finishes on that time
        // (a drawer's `await finished` then read the value a frame short of its end).
        if t.has_ended() || now - t.start_ms() >= t.delay_ms + t.duration_ms {
            return None;
        }
        let local = ((now - t.start_ms()) / FRAME_MS).floor().max(0.0) * FRAME_MS;
        (progress(&transition_timing(t), local, 1.0)?, Some(t.easing().unwrap_or("ease")))
    };
    pyro_dom::animation::transition_value(longhand, before, after, sample.progress, sample.before, easing, au_per_dev_px)
}

/// Live CSS transition effects on `(el, pseudo)` when any of them has script-replaced keyframes
/// (`KeyframeEffect.setKeyframes`). `None` when none has replaced keyframes so callers can take the
/// fast single-property path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replaced_transition_effects(
    state: &crate::animation_events::State,
    transitions: &[crate::animation_events::Timeline],
    el: NodeId,
    pseudo: Option<pyro_dom::style::PseudoElement>,
    now: f64,
    page: Option<&PageDom>,
    style: &pyro_dom::style::StyleEngine,
    dom: &pyro_dom::Dom,
    require_same_after: bool,
) -> Option<Vec<Effect>> {
    let scripted = state.scripted.try_borrow().ok()?;
    let removed = state.effect_removed.try_borrow().ok()?;
    let target_pseudo = Pseudo::of(pseudo);
    let targets_slot = |t: &crate::animation_events::Timeline, ov: Option<&Scripted>| {
        let ov_el = ov.and_then(|s| s.el).unwrap_or_else(|| t.el());
        let ov_pseudo = ov.map(|s| s.pseudo).unwrap_or_else(|| Pseudo::of(t.pseudo()));
        ov_el == el && ov_pseudo == target_pseudo
    };
    let any_replaced = transitions.iter().any(|t| {
        if !t.is_live() || t.has_ended() || removed.contains(&t.id()) {
            return false;
        }
        let ov = scripted.values().find(|s| s.css == Some(t.id()));
        targets_slot(t, ov) && ov.is_some_and(|s| s.replaced_keyframes || !s.keyframes.frames.is_empty())
    });
    if !any_replaced {
        return None;
    }
    let current_style = if require_same_after {
        let current = match pseudo {
            None => style.stylo_style(dom, el),
            Some(p) => style.pseudo_style(dom, el, p, false),
        };
        current.map(|c| match style.anchor_used(el) {
            Some(px) => pyro_dom::animation::with_anchor_px(&c, &px, |_| true).unwrap_or(c),
            None => c,
        })
    } else {
        None
    };
    let mut effects = Vec::new();
    for t in transitions.iter().filter(|t| t.is_live() && !t.has_ended() && !removed.contains(&t.id())) {
        let ov = scripted.values().find(|s| s.css == Some(t.id()));
        if !targets_slot(t, ov) {
            continue;
        }
        let (p, easing, composite, iteration_accumulate, keyframes) = if let Some(s) = ov {
            let local = match page {
                Some(page) => s.current_on(page, now),
                None => s.current(now),
            };
            let Some(local) = local else { continue };
            let Some(p) = progress(&s.timing, local, s.rate) else { continue };
            let keyframes = if s.replaced_keyframes || !s.keyframes.frames.is_empty() {
                s.keyframes.clone()
            } else {
                let Some(kf) = t.keyframes() else { continue };
                kf
            };
            if keyframes.frames.is_empty() {
                continue;
            }
            (
                p,
                s.easing.clone(),
                s.composite,
                if s.iteration_accumulate { p.iteration } else { 0 },
                keyframes,
            )
        } else {
            if now - t.start_ms() >= t.delay_ms + t.duration_ms {
                continue;
            }
            if let (Some(current), Some((_, after))) = (&current_style, t.styles.as_ref()) {
                if !pyro_dom::animation::same_computed_value(t.name(), current, after) {
                    continue;
                }
            }
            let local = ((now - t.start_ms()) / FRAME_MS).floor().max(0.0) * FRAME_MS;
            let Some(p) = progress(&transition_timing(t), local, 1.0) else { continue };
            let Some(keyframes) = t.keyframes() else { continue };
            (p, Some(Arc::from(t.easing().unwrap_or("ease"))), Composite::Replace, 0, keyframes)
        };
        effects.push(Effect {
            keyframes: Keyframes::Text(keyframes),
            progress: p.progress,
            before: p.before,
            easing,
            composite,
            iteration_accumulate,
            timeline: None,
        });
    }
    Some(effects)
}

impl PageDom {
    /// Minimum interval between rendering opportunities while a timeline moves.
    /// Layout samples animation geometry in these same clock steps; callbacks
    /// closer together could mistake repeated samples for a stable element.
    pub fn moving_animation_frame_interval(&self) -> Option<std::time::Duration> {
        walk(self, crate::event::page_now_ms(self), true, &mut |_, _, _| {})
            .then(|| std::time::Duration::from_millis(FRAME_MS as u64))
    }

    /// [`Self::moving_animation_frame_interval`], restricted to animations that
    /// can move or resize a box (excludes paint-only animations like `opacity`
    /// / `animate-pulse`).
    pub fn geometry_animation_frame_interval(&self) -> Option<std::time::Duration> {
        walk_motion(self, Clock::At(crate::event::page_now_ms(self)), true, &mut |_, _, _| {})
            .geometry
            .then(|| std::time::Duration::from_millis(FRAME_MS as u64))
    }

    /// The frame interval while a value that can change a box's size moves
    /// ([`Motion::resizing`]): ResizeObservers sample such motion. And whether
    /// one ends soon enough for settling to wait for it ([`Motion::resizing_ending`]).
    /// Motion that is only painted (opacity, transforms, colors) changes no
    /// observed size, so neither samples nor holds a settle.
    pub(crate) fn resizing_animation_pacing(&self) -> Option<(std::time::Duration, bool)> {
        self.resizing_animation_pacing_for(|_| true)
    }

    pub(crate) fn resizing_animation_pacing_for(
        &self,
        mut relevant: impl FnMut(NodeId) -> bool,
    ) -> Option<(std::time::Duration, bool)> {
        let motion = walk_motion_for(
            self,
            Clock::At(crate::event::page_now_ms(self)),
            true,
            &mut |_, _, _| {},
            &mut relevant,
        );
        motion.resizing.then(|| (std::time::Duration::from_millis(FRAME_MS as u64), motion.resizing_ending))
    }

    /// [`resize_stamp`] now, `None` before the document has an animation
    /// source (as [`pyro_dom::style::StyleEngine::animation_stamp`]). On the
    /// clock the layout samples animations at ([`Source`]'s): a value is over
    /// here when the sizes measured show its end.
    pub(crate) fn resize_animation_stamp(&self) -> Option<u64> {
        self.layout().style().animation_stamp()?;
        Some(resize_stamp(self, self.animation_events.task_now(self)))
    }

    /// The style update at the end of an animation frame (after its
    /// callbacks): the style changes since the last one start their
    /// transitions and animations now, as in a browser's frame. Every frame:
    /// two frames give an element inserted in the first a style before the
    /// second changes it (a double `requestAnimationFrame` before a change
    /// that should transition), however fast frames come without a client.
    /// One flag and stamp check for a document that neither animates nor
    /// transitions, or did not change.
    pub fn update_animations(self: &Rc<Self>) {
        self.update_animations_inner(true);
    }

    /// Pre-rAF style update before animation frame callbacks run: skips updating
    /// `scroll-state(stuck)` snapshots, which per HTML "update the rendering" only update
    /// during the ResizeObserver loop after animation frame callbacks.
    pub fn update_animations_pre_raf(self: &Rc<Self>) {
        self.update_animations_inner(false);
    }

    fn update_animations_inner(self: &Rc<Self>, push_stuck: bool) {
        // Scroll timelines take the frame's scroll position (their times hold still until a frame).
        // Sync the geometry mirror first so newly-inserted scroll containers exist before `push_scroll`.
        if let Some(layout) = self.try_layout() {
            if let Ok(dom) = self.dom.try_borrow() {
                let _ = layout.synced_geometry_source(&dom);
            }
            layout.push_scroll();
            layout.set_scroll_pushed_at(crate::event::page_now_ms(self));
            layout.bump_timeline_epoch();
            // (`scroll-state(stuck)`: the boxes sticky offsets hold at an edge now.)
            if push_stuck {
                if let Ok(dom) = self.dom.try_borrow() {
                    layout.push_stuck(&dom);
                }
            }
        }
        if push_stuck {
            crate::animation_events::before_render(self);
        } else {
            crate::animation_events::before_render_in_frame(self);
        }
        crate::animations::sync_css_runs_now(self);
        self.sync_image_animations();
    }

    /// The animated values now, transitions included: what a screenshot or
    /// screencast frame shows ([`pyro_dom::animation::AnimationFrame`]). The
    /// style changes since the last frame start their transitions and
    /// animations first, as at a rendering opportunity.
    pub fn animation_frame(self: &Rc<Self>) -> AnimationFrame {
        if let Some(layout) = self.try_layout() {
            if let Ok(dom) = self.dom.try_borrow() {
                let _ = layout.synced_geometry_source(&dom);
            }
            layout.push_scroll();
            layout.set_scroll_pushed_at(crate::event::page_now_ms(self));
            layout.bump_timeline_epoch();
            // (`scroll-state(stuck)`: the boxes sticky offsets hold at an edge now.)
            if let Ok(dom) = self.dom.try_borrow() {
                layout.push_stuck(&dom);
            }
        }
        crate::animation_events::before_render(self);
        frame(self, crate::event::page_now_ms(self), true)
    }

    /// [`PageDom::animation_frame`] as Playwright's `animations: "disabled"`
    /// leaves the page for a screenshot assertion (`matchScreenshot` steps):
    /// finite CSS and script animations at their end (their last values where
    /// they fill forwards), infinite ones and transitions canceled; the same
    /// whenever it is taken.
    pub fn settled_animation_frame(self: &Rc<Self>) -> AnimationFrame {
        crate::animation_events::before_render(self);
        let mut out = Builder::default();
        walk_at(self, Clock::Settled, true, &mut |el, level, effect| out.push(el, level, effect));
        let Ok(dom) = self.dom.try_borrow() else { return AnimationFrame::default() };
        AnimationFrame {
            elements: out
                .elements
                .into_iter()
                .filter(|(el, _)| dom.is_alive(*el) && dom.is_connected(*el).unwrap_or(false))
                .map(|(el, mut e)| {
                    e.key = pyro_dom::snapshot::render_key(el);
                    e
                })
                .collect(),
        }
    }

    /// Changes whenever [`PageDom::animation_frame`] could show something
    /// else: the animations' state, and the clock while a value moves (in
    /// [`FRAME_MS`] steps). 0 while nothing animates.
    pub fn animation_stamp(&self) -> u64 {
        let now = crate::event::page_now_ms(self);
        let generation = self.animation_events.generation.get();
        let moving = walk(self, now, true, &mut |_, _, _| {});
        let generation = generation.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
        if moving {
            generation ^ ((now / FRAME_MS).floor() as i64 as u64).wrapping_add(1)
        } else {
            generation
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(delay: f64, duration: f64, iterations: f64, fill: Fill, direction: Direction) -> Timing {
        Timing { delay, end_delay: 0.0, fill, iteration_start: 0.0, iterations, duration, direction }
    }

    #[test]
    fn progress_follows_the_web_animations_timing_model() {
        // A negative delay starts the effect partway (paused CSS animations).
        let t = timing(-2000.0, 4000.0, 1.0, Fill::None, Direction::Normal);
        assert_eq!(progress(&t, 0.0, 1.0).map(|p| p.progress), Some(0.5));
        // Before the delay: only a backwards fill gives a value.
        let t = timing(100.0, 1000.0, 1.0, Fill::None, Direction::Normal);
        assert_eq!(progress(&t, 50.0, 1.0), None);
        let t = timing(100.0, 1000.0, 1.0, Fill::Backwards, Direction::Normal);
        let p = progress(&t, 50.0, 1.0).unwrap();
        assert_eq!((p.progress, p.before, p.moving), (0.0, true, true));
        // After the end: forwards fill holds the end, and the value stops moving.
        let t = timing(0.0, 1000.0, 2.0, Fill::Forwards, Direction::Alternate);
        let p = progress(&t, 5000.0, 1.0).unwrap();
        assert_eq!((p.progress, p.moving), (0.0, false));
        assert_eq!(progress(&timing(0.0, 1000.0, 2.0, Fill::None, Direction::Normal), 5000.0, 1.0), None);
        // Directions: the second iteration of `alternate` runs backwards.
        let t = timing(0.0, 1000.0, f64::INFINITY, Fill::None, Direction::Alternate);
        assert_eq!(progress(&t, 1250.0, 1.0).map(|p| p.progress), Some(0.75));
        let t = timing(0.0, 1000.0, 1.0, Fill::None, Direction::Reverse);
        assert_eq!(progress(&t, 250.0, 1.0).map(|p| p.progress), Some(0.75));
        // A zero duration with `both` fills at its end once started.
        let t = timing(0.0, 0.0, 1.0, Fill::Both, Direction::Normal);
        assert_eq!(progress(&t, 0.0, 1.0).map(|p| p.progress), Some(1.0));
    }

    /// A step easing's discontinuity is approached from the side the directed progress comes from:
    /// out of the active interval a reversed effect flips the before/after limit (Web Animations 1,
    /// "calculating the transformed progress"; WPT `effect-value-step-easing-reversed-direction`).
    #[test]
    fn the_easing_limit_side_follows_the_direction() {
        let before_flag = |direction: Direction, local: f64| progress(&timing(0.0, 1000.0, 1.0, Fill::Both, direction), local, 1.0).map(|p| p.before);
        assert_eq!(before_flag(Direction::Normal, -1.0), Some(true));
        assert_eq!(before_flag(Direction::Normal, 1001.0), Some(false));
        assert_eq!(before_flag(Direction::Reverse, 1001.0), Some(true));
        assert_eq!(before_flag(Direction::Reverse, -1.0), Some(false));
        // (In the active interval the flag is not read.)
        assert_eq!(before_flag(Direction::Reverse, 500.0), Some(false));
    }

    /// The current iteration `iterationComposite: accumulate` accumulates: the one the time is in,
    /// and, at the end of a filling finite run, the last (not one past it).
    #[test]
    fn progress_reports_the_current_iteration() {
        let t = timing(0.0, 1000.0, 3.0, Fill::Forwards, Direction::Normal);
        assert_eq!(progress(&t, 250.0, 1.0).map(|p| p.iteration), Some(0));
        assert_eq!(progress(&t, 2500.0, 1.0).map(|p| (p.iteration, p.progress)), Some((2, 0.5)));
        assert_eq!(progress(&t, 9000.0, 1.0).map(|p| (p.iteration, p.progress)), Some((2, 1.0)));
        let t = timing(0.0, 1000.0, f64::INFINITY, Fill::None, Direction::Alternate);
        assert_eq!(progress(&t, 5250.0, 1.0).map(|p| p.iteration), Some(5));
    }

    /// An animation in its delay without a backwards fill is current (it makes a stacking context
    /// for what it animates) while it plays forwards; after its end, or settled, it is neither.
    #[test]
    fn an_animation_in_its_delay_is_current() {
        let level = |t: &Timing, local: f64, rate: f64, settled: bool| {
            in_effect_or_current(t, local, rate, settled).map(|(_, l)| l)
        };
        let t = timing(100_000.0, 100_000.0, 1.0, Fill::None, Direction::Normal);
        assert!(level(&t, 50.0, 1.0, false) == Some(Level::Current), "in its delay");
        assert!(level(&t, 150_000.0, 1.0, false) == Some(Level::Animation), "active");
        assert!(level(&t, 250_000.0, 1.0, false).is_none(), "after its end");
        assert!(level(&t, 50.0, 1.0, true).is_none(), "settled");
        assert!(level(&t, 50.0, 0.0, false).is_none(), "paused at a rate of 0");
        let t = timing(100_000.0, 100_000.0, 1.0, Fill::Backwards, Direction::Normal);
        assert!(level(&t, 50.0, 1.0, false) == Some(Level::Animation), "a backwards fill is in effect");
    }
}
