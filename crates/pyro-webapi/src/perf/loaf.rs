//! Long Animation Frames (lane perf-6): `PerformanceLongAnimationFrameTiming`.
//!
//! A frame of a document starts at the first task in which its script ran after the previous
//! frame ended (`on_task`, with the engine's own record of which documents' realms were entered:
//! `longtask::ran_script`) and ends with the paint time of the rendering update that follows
//! (`on_frame`). A frame that took more than 50 ms is an entry:
//! - `startTime`/`duration`: from that first task's start to the end of the update's style and
//!   layout (`FrameInfo::paint_time`), so `paintTime` is `startTime + duration`; `presentationTime`
//!   is the end of the update (`FrameInfo::presented`: nothing is rasterized);
//! - `renderStart` and `styleAndLayoutStart`: where the update began and where its animation frame
//!   callbacks ended (`FrameInfo`);
//! - `blockingDuration`: the sum of what each task before the update ran over 50 ms (its own time,
//!   less any nested event loop's), with the update's own time added to the longest task first
//!   (a task that ran the update blocked as long as the update did);
//! - `firstUIEventTimestamp`: the `timeStamp` of the first pointer, mouse, key or input event of
//!   the frame, 0 when none.
//! A long task asks for the update (`timeline::request_rendering`): a task that dirtied nothing
//! still ends its frame at the next rendering opportunity, as the spec has it. A frame whose
//! first task is more than [`GAP_MS`] before the update began is an earlier frame that never got
//! to render (it was short): the update starts a new one.
//!
//! `scripts`: the entry points of script of the frame that took 5 ms or more (`perf/script.rs`:
//! listeners, timers, animation frame callbacks, scripts, promise reactions of natively settled
//! promises), recorded by the code that calls into JavaScript with `ScriptSpan` and kept here
//! until the frame closes. Frames of invisible documents are not told apart (the engine has no
//! visibility notion here), and an event loop spun by a nested task counts as a part of its outer
//! task.
//!
//! Cost with the module enabled and no observer: a task that ran no script costs one thread-local
//! length read (`pyro_js::entered_any`) in `Browser::task_finished`, no document is visited and
//! nothing allocates; a task that ran script costs one check per document (`ran_script`, a thread-local
//! list lookup) and, for each document that ran script, five numbers updated; nothing else
//! allocates until a frame is long.

use std::cell::RefCell;
use std::rc::Rc;

use pyro_js::{ClassDef, IdentityKey, JsClass, JsResult, Scope, Value};

use crate::page::PageDom;
use crate::performance::{PerformanceEntry, PerformanceEntryData};

use super::script::{self, ScriptRecord, MAX_SCRIPTS};
use super::timeline::{self, TimelineEntry};
use super::{FrameInfo, LONG_TASK_MS};

/// Entry types this module makes real.
pub const ENTRY_TYPES: &[&str] = &["long-animation-frame"];
/// Entries come from the task hook, the frame hook and the engine's script entries.
///
/// On: `Browser::task_finished` returns before any allocation or document visit for a task in which
/// no realm was entered (`pyro_js::entered_any`), and otherwise only hands the task to the documents
/// that ran script in it. `perf::FRAME_STAGE_TIMES`, `TASK_HOOKS` and `TASK_BOOKKEEPING` follow it.
pub const ENABLED: bool = true;

/// A frame whose first task is more than [`GAP_MS`] before the update began is an earlier frame
/// that never got to render (when it was short): the update starts a new one.
const GAP_MS: f64 = 10.0;

/// Maximum conditional user timing entries retained per animation frame.
const MAX_USER_TIMING: usize = 200;

/// Hidden key of the cached empty `scripts` array on an entry's wrapper.
const SCRIPTS_KEY: &str = "lpLoafScripts";
/// Hidden key of the cached `userTimingEntries` array on an entry's wrapper.
const USER_TIMING_KEY: &str = "lpLoafUserTiming";

#[derive(Clone)]
pub struct ConditionalEntry {
    name: String,
    is_mark: bool,
    start: f64,
    duration: f64,
    taken_at: f64,
    source_page_id: u64,
}

#[derive(Default)]
struct Inner {
    /// Start of the first task of the open frame.
    frame_start: Option<f64>,
    /// End of the last task counted.
    last_end: f64,
    /// A frame closed here: the task that ran its update started before, and is no new frame.
    closed_until: f64,
    /// Sum over the open frame's tasks of what they ran over 50 ms, and the longest task.
    excess: f64,
    longest: f64,
    /// UI events (`timeStamp`, processing start, processing end) noted while no frame was open:
    /// the one whose processing ran the frame's first script is its `firstUIEventTimestamp`.
    ui_pending: Vec<(f64, f64, f64)>,
    /// A rendering update was asked for the open frame.
    requested: bool,
    /// The scripts (5 ms or more) that ran since the last frame closed, in the order they ended.
    scripts: Vec<ScriptRecord>,
    /// Start times of all top-level entry points (including `< 5 ms`) since the last frame closed.
    script_starts: Vec<f64>,
    /// Conditional marks and measures taken during the open frame.
    user_timing: Vec<ConditionalEntry>,
}

impl Inner {
    fn discard(&mut self) {
        *self = Inner { closed_until: self.closed_until, last_end: self.last_end, ..Inner::default() };
    }
}

/// A document's Long Animation Frames state (`TimelineBuffers::loaf`).
#[derive(Default)]
pub struct LoafState {
    inner: RefCell<Inner>,
}

/// A script of `page`'s document ended (`perf/script.rs`): kept for the frame it is part of.
pub(super) fn push_script(page: &PageDom, record: ScriptRecord) {
    let mut st = page.timeline().loaf.inner.borrow_mut();
    if st.scripts.len() < MAX_SCRIPTS {
        st.scripts.push(record);
    }
}

/// Records any top-level script entry point (even `< 5 ms`) for `scriptCount`.
pub(super) fn note_top_level_script(page: &PageDom, start: f64) {
    let mut st = page.timeline().loaf.inner.borrow_mut();
    if st.script_starts.len() < 4096 {
        st.script_starts.push(start);
    }
}

/// Whether a script of 5 ms or more of `page`'s document started at or after `start` (its clock)
/// and is still waiting for its frame: Long Tasks tell the frame whose script made a long task
/// from the ones that only touched it (an iframe's `load` handler ran at the end of the child's
/// parsing task).
pub fn ran_long_script_since(page: &PageDom, start: f64) -> bool {
    page.timeline().loaf.inner.borrow().scripts.iter().any(|r| r.start >= start - SCRIPT_EPSILON_MS)
}

/// A trusted UI event (pointer, mouse, key, input) was processed at `time_stamp` (its `timeStamp`):
/// the open frame's `firstUIEventTimestamp` if it has none. Called from `perf/event.rs`.
pub(super) fn note_ui_event(page: &PageDom, time_stamp: f64) {
    note_ui_event_processed(page, time_stamp, time_stamp, time_stamp);
}

/// [`note_ui_event`] for an event whose listeners ran from `processing_start` to `processing_end`.
pub(super) fn note_ui_event_processed(page: &PageDom, time_stamp: f64, processing_start: f64, processing_end: f64) {
    let mut st = page.timeline().loaf.inner.borrow_mut();
    if st.ui_pending.len() >= 16 {
        st.ui_pending.remove(0);
    }
    st.ui_pending.push((time_stamp, processing_start, processing_end));
}

/// The `firstUIEventTimestamp` of a frame whose first task started at `task_start`, whose
/// rendering update began at `render_start`, and whose first script (5 ms or more) at
/// `first_script` (infinite: none): the earliest UI event of the task before rendering whose
/// processing ran that script (a click's listener, not the `pointerup` before it), else the
/// earliest one at or after the script's start (before rendering), else the earliest of the task.
fn pick_first_ui(pending: &[(f64, f64, f64)], task_start: f64, first_script: f64, render_start: f64) -> Option<f64> {
    let eps = SCRIPT_EPSILON_MS;
    // The events processed in this task before the rendering update (events dispatched during
    // rendering, such as hover-update boundary events from DOM removal, are not UI input).
    let ours = || pending.iter().filter(|(_, from, _)| *from >= task_start - eps && *from < render_start);
    let earliest = |it: &mut dyn Iterator<Item = &(f64, f64, f64)>| it.map(|(ts, ..)| *ts).reduce(f64::min);
    if first_script.is_finite() {
        // The event being processed when the script started: of several whose windows contain
        // it (one clock tick apart), the one that began last (a click, not the pointerup before).
        let tick = 0.1;
        let running = ours()
            .filter(|(_, from, to)| *from - tick <= first_script && first_script <= *to + tick)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(ts, ..)| *ts);
        running.or_else(|| earliest(&mut ours().filter(|(_, from, _)| *from >= first_script - eps)))
    } else {
        earliest(&mut ours())
    }
}

/// Whether `ty` is a UI event that Event Timing does not time but a frame notes.
pub(super) fn is_untimed_ui_event(ty: &str) -> bool {
    matches!(ty, "pointermove" | "mousemove")
}

#[derive(Clone)]
struct Frame {
    start: f64,
    duration: f64,
    render_start: f64,
    style_and_layout_start: f64,
    blocking: f64,
    first_ui: f64,
    presentation: f64,
    style_duration: f64,
    layout_duration: f64,
    script_count: u32,
    scripts: Rc<Vec<ScriptRecord>>,
    user_timing: Rc<Vec<ConditionalEntry>>,
}

impl TimelineEntry for Frame {
    fn entry_type(&self) -> &'static str {
        "long-animation-frame"
    }
    fn start_time(&self) -> f64 {
        self.start
    }
    fn duration(&self) -> f64 {
        self.duration
    }
    fn wrap<'s>(&self, s: &Scope<'s>, key: IdentityKey) -> JsResult<Value<'s>> {
        let base = PerformanceEntryData::new("long-animation-frame", "long-animation-frame", self.start, self.duration);
        Ok(s.wrap::<PerformanceLongAnimationFrameTiming>(FrameData { base, frame: self.clone() }, Some(key))?.value())
    }
}

/// The payload of a `PerformanceLongAnimationFrameTiming` wrapper.
pub struct FrameData {
    base: PerformanceEntryData,
    frame: Frame,
}

pub struct PerformanceLongAnimationFrameTiming;

impl JsClass for PerformanceLongAnimationFrameTiming {
    const NAME: &'static str = "PerformanceLongAnimationFrameTiming";
    type Data = FrameData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &FrameData| &d.base);
        def.getter("renderStart", |s, d| Ok(s.number(d.frame.render_start)));
        def.getter("styleAndLayoutStart", |s, d| Ok(s.number(d.frame.style_and_layout_start)));
        def.getter("blockingDuration", |s, d| Ok(s.number(d.frame.blocking)));
        def.getter("firstUIEventTimestamp", |s, d| Ok(s.number(d.frame.first_ui)));
        def.getter("paintTime", |s, d| Ok(s.number(d.frame.start + d.frame.duration)));
        def.getter("presentationTime", |s, d| Ok(s.number(d.frame.presentation)));
        def.getter("styleDuration", |s, d| Ok(s.number(d.frame.style_duration)));
        def.getter("layoutDuration", |s, d| Ok(s.number(d.frame.layout_duration)));
        def.getter("scriptCount", |s, d| Ok(s.number(f64::from(d.frame.script_count))));
        def.getter_this("scripts", |s, d, this| scripts(s, &d.frame, this));
        def.getter_this("userTimingEntries", |s, d, this| user_timing_entries(s, &d.frame, this));
        def.method_this("toJSON", 0, |s, d, this, _a| {
            let f = &d.frame;
            let o = s.object();
            o.set("name", s.string(&d.base.name))?;
            o.set("entryType", s.string(d.base.entry_type))?;
            o.set("startTime", s.number(f.start))?;
            o.set("duration", s.number(f.duration))?;
            o.set("renderStart", s.number(f.render_start))?;
            o.set("styleAndLayoutStart", s.number(f.style_and_layout_start))?;
            o.set("blockingDuration", s.number(f.blocking))?;
            o.set("firstUIEventTimestamp", s.number(f.first_ui))?;
            o.set("paintTime", s.number(f.start + f.duration))?;
            o.set("presentationTime", s.number(f.presentation))?;
            o.set("styleDuration", s.number(f.style_duration))?;
            o.set("layoutDuration", s.number(f.layout_duration))?;
            o.set("scriptCount", s.number(f.script_count as f64))?;
            o.set("scripts", scripts(s, f, this)?)?;
            o.set("userTimingEntries", user_timing_entries(s, f, this)?)?;
            Ok(o.value())
        });
    }
}

/// `scripts`: the frozen array of the frame's scripts (one per wrapper, [SameObject]).
fn scripts<'s>(s: &Scope<'s>, frame: &Frame, this: pyro_js::Object<'s>) -> JsResult<Value<'s>> {
    if let Some(list) = s.get_hidden(this, SCRIPTS_KEY)?.filter(|v| !v.is_undefined()) {
        return Ok(list);
    }
    let list = script::wrap_scripts(s, &frame.scripts)?;
    s.set_hidden(this, SCRIPTS_KEY, list)?;
    Ok(list)
}

pub struct UserTimingEntryData {
    base: PerformanceEntryData,
    source_page_id: u64,
}

pub struct PerformanceLongAnimationFrameUserTiming;

impl JsClass for PerformanceLongAnimationFrameUserTiming {
    const NAME: &'static str = "PerformanceLongAnimationFrameUserTiming";
    type Data = UserTimingEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &UserTimingEntryData| &d.base);
        def.getter("window", |s, d| {
            let Ok(page) = crate::target::page_of(s) else {
                return Ok(s.null());
            };
            if page.id() == d.source_page_id {
                return if !page.is_disposed() && !page.is_detached() {
                    Ok(s.global().value())
                } else {
                    Ok(s.null())
                };
            }
            let window = page.hooks().and_then(|h| h.script_window_object(s, d.source_page_id));
            Ok(window.unwrap_or_else(|| s.null()))
        });
        def.method("toJSON", 0, |s, d, _a| {
            let o = s.object();
            o.set("name", s.string(&d.base.name))?;
            o.set("entryType", s.string(d.base.entry_type))?;
            o.set("startTime", s.number(d.base.start))?;
            o.set("duration", s.number(d.base.duration))?;
            Ok(o.value())
        });
    }
}

fn user_timing_entries<'s>(s: &Scope<'s>, frame: &Frame, this: pyro_js::Object<'s>) -> JsResult<Value<'s>> {
    if let Some(list) = s.get_hidden(this, USER_TIMING_KEY)?.filter(|v| !v.is_undefined()) {
        return Ok(list);
    }
    let mut wrapped = Vec::with_capacity(frame.user_timing.len());
    for entry in frame.user_timing.iter() {
        let base = PerformanceEntryData::new(
            &entry.name,
            if entry.is_mark { "mark-conditional" } else { "measure-conditional" },
            entry.start,
            entry.duration,
        );
        let obj = s.wrap::<PerformanceLongAnimationFrameUserTiming>(
            UserTimingEntryData { base, source_page_id: entry.source_page_id },
            None,
        )?;
        wrapped.push(obj.value());
    }
    let array = s.array(&wrapped)?;
    if let Ok(obj) = s.global().get_atom("Object").and_then(|o| o.as_object().ok_or(pyro_js::JsError::ContextDestroyed)) {
        if let Ok(freeze) = obj.get_atom("freeze").and_then(|f| f.as_object().ok_or(pyro_js::JsError::ContextDestroyed)) {
            let _ = freeze.call(Some(obj), &[array.value()]);
        }
    }
    let list = array.value();
    s.set_hidden(this, USER_TIMING_KEY, list)?;
    Ok(list)
}

/// Records `performance.markConditional(name, options?)` on `page`'s open frame.
pub fn mark_conditional(s: &Scope<'_>, page: &PageDom, a: &pyro_js::Args<'_>, now: f64) -> JsResult<()> {
    a.require(1, "Performance.markConditional")?;
    let name = a.get(0).to_string()?;
    let options = a.get(1);
    if !options.is_nullish() && options.as_object().is_none() {
        return Err(pyro_js::JsError::Type("The mark options are not an object.".into()));
    }
    let start = match options.as_object().and_then(|o| o.get("startTime").ok()).filter(|v| !v.is_undefined()) {
        Some(v) => {
            let t = v.to_number()?;
            if !t.is_finite() {
                return Err(pyro_js::JsError::Type("startTime is not a finite number.".into()));
            }
            if t < 0.0 {
                return Err(pyro_js::JsError::Type(format!("'{name}' cannot have a negative start time.").into()));
            }
            t
        }
        None => now,
    };
    let _ = s;
    let mut st = page.timeline().loaf.inner.borrow_mut();
    if st.user_timing.len() < MAX_USER_TIMING {
        st.user_timing.push(ConditionalEntry {
            name,
            is_mark: true,
            start,
            duration: 0.0,
            taken_at: now,
            source_page_id: page.id(),
        });
    }
    Ok(())
}

/// Records `performance.measureConditional(name, startOrOptions?, endMark?)` on `page`'s open frame.
pub fn measure_conditional(s: &Scope<'_>, page: &PageDom, a: &pyro_js::Args<'_>, now: f64) -> JsResult<()> {
    a.require(1, "Performance.measureConditional")?;
    let name = a.get(0).to_string()?;
    let end_arg = a.opt(2).filter(|v| !v.is_undefined());
    let arg1 = a.get(1);
    let options = arg1.as_object();
    let get_opt = |k: &str| -> JsResult<Option<Value<'_>>> {
        Ok(options
            .map(|o| o.get(k))
            .transpose()?
            .filter(|v| !v.is_undefined()))
    };
    let (opt_start, opt_end, opt_duration) = (get_opt("start")?, get_opt("end")?, get_opt("duration")?);
    let is_options = opt_start.is_some() || opt_end.is_some() || opt_duration.is_some();
    if is_options {
        if end_arg.is_some() {
            return Err(pyro_js::JsError::Type(
                "If a non-empty measure options object is given, endMark must not be.".into(),
            ));
        }
        if opt_start.is_none() && opt_end.is_none() {
            return Err(pyro_js::JsError::Type("The measure options need at least one of start and end.".into()));
        }
        if opt_start.is_some() && opt_end.is_some() && opt_duration.is_some() {
            return Err(pyro_js::JsError::Type("The measure options cannot have all of start, duration and end.".into()));
        }
    }
    let _ = s;
    let mut st = page.timeline().loaf.inner.borrow_mut();
    let resolve_mark = |mark_name: &str| -> f64 {
        st.user_timing
            .iter()
            .rev()
            .find(|e| e.is_mark && e.name == mark_name)
            .map_or(0.0, |e| e.start)
    };
    let resolve_val = |v: Value<'_>| -> JsResult<f64> {
        if v.is_number() {
            let t = v.to_number()?;
            if t < 0.0 {
                return Err(pyro_js::JsError::Type("A measure cannot start or end at a negative time.".into()));
            }
            return Ok(t);
        }
        Ok(resolve_mark(&v.to_string()?))
    };
    let duration_opt = opt_duration.map(|d| d.to_number()).transpose()?;
    let end_time = match (end_arg, opt_end, opt_start, duration_opt) {
        (Some(mark), ..) => resolve_mark(&mark.to_string()?),
        (None, Some(end), ..) => resolve_val(end)?,
        (None, None, Some(start), Some(dur)) => resolve_val(start)? + dur,
        _ => now,
    };
    let start_time = match (opt_start, duration_opt, opt_end) {
        (Some(start), ..) => resolve_val(start)?,
        (None, Some(dur), Some(end)) => resolve_val(end)? - dur,
        _ if !is_options && !arg1.is_nullish() && options.is_none() => resolve_mark(&arg1.to_string()?),
        _ => 0.0,
    };
    if st.user_timing.len() < MAX_USER_TIMING {
        st.user_timing.push(ConditionalEntry {
            name,
            is_mark: false,
            start: start_time,
            duration: end_time - start_time,
            taken_at: now,
            source_page_id: page.id(),
        });
    }
    Ok(())
}

/// Copies pending conditional user timing entries from a same-origin `descendant` frame into
/// `ancestor`'s open frame buffer, converted to `ancestor`'s clock via `offset_ms`.
pub fn merge_descendant_user_timing(ancestor: &PageDom, descendant: &PageDom, offset_ms: f64) {
    let items: Vec<ConditionalEntry> = {
        let d_st = descendant.timeline().loaf.inner.borrow();
        if d_st.user_timing.is_empty() {
            return;
        }
        d_st.user_timing.clone()
    };
    let mut a_st = ancestor.timeline().loaf.inner.borrow_mut();
    for mut item in items {
        item.start = (item.start + offset_ms).max(0.0);
        item.taken_at = (item.taken_at + offset_ms).max(0.0);
        a_st.user_timing.push(item);
    }
}

/// Registers the module's classes (`JsClass`es); called once per engine when ENABLED.
pub fn register(engine: &pyro_js::Engine) {
    pyro_dom::layout::set_style_layout_timing(true);
    engine.register::<PerformanceLongAnimationFrameTiming>();
    engine.register::<PerformanceLongAnimationFrameUserTiming>();
    engine.register::<script::PerformanceScriptTiming>();
}

/// A task of the event loop ended; called when ENABLED, for every document.
pub fn on_task(page: &Rc<PageDom>, task: &super::TaskInfo) {
    // A nested task is inside its outer task, which carries its time (`own_duration`).
    if task.is_nested() || page.is_disposed() || !super::longtask::ran_script(page) {
        return;
    }
    on_task_inner(page, task);
}

/// Records a task from a same-origin descendant frame for `page`'s Long Animation Frame timeline.
pub fn on_descendant_task(page: &Rc<PageDom>, task: &super::TaskInfo) {
    if task.is_nested() || page.is_disposed() {
        return;
    }
    on_task_inner(page, task);
}

fn on_task_inner(page: &Rc<PageDom>, task: &super::TaskInfo) {
    // The long promise reactions this task ran (natively settled promises: `scripts`).
    settled_scripts(page);
    let ask = {
        let mut st = page.timeline().loaf.inner.borrow_mut();
        // The task that ran a frame's update started before that frame closed.
        if task.start < st.closed_until {
            return;
        }
        if st.frame_start.is_some() && !st.requested && task.start - st.last_end > GAP_MS {
            // The abandoned frame's scripts go with it; this task's stay.
            let mut kept = std::mem::take(&mut st.scripts);
            kept.retain(|r| r.start >= task.start - SCRIPT_EPSILON_MS);
            let mut kept_starts = std::mem::take(&mut st.script_starts);
            kept_starts.retain(|t| *t >= task.start - SCRIPT_EPSILON_MS);
            let mut pending = std::mem::take(&mut st.ui_pending);
            pending.retain(|(_, from, _)| *from >= task.start - SCRIPT_EPSILON_MS);
            let mut kept_ut = std::mem::take(&mut st.user_timing);
            kept_ut.retain(|e| e.taken_at >= task.start - SCRIPT_EPSILON_MS);
            st.discard();
            st.scripts = kept;
            st.script_starts = kept_starts;
            st.ui_pending = pending;
            st.user_timing = kept_ut;
        }
        let start = match st.frame_start {
            Some(start) => start,
            None => {
                st.scripts.retain(|r| r.start >= task.start - SCRIPT_EPSILON_MS);
                st.script_starts.retain(|t| *t >= task.start - SCRIPT_EPSILON_MS);
                st.user_timing.retain(|e| e.taken_at >= task.start - SCRIPT_EPSILON_MS);
                st.frame_start = Some(task.start);
                task.start
            }
        };
        let own = task.own_duration();
        st.excess += (own - LONG_TASK_MS).max(0.0);
        st.longest = st.longest.max(own);
        st.last_end = task.end;
        let ask = !st.requested && task.end - start > LONG_TASK_MS;
        let pending_frame = !st.requested && page.hooks().is_some_and(|h| h.animation_frame_pending());
        st.requested |= ask || pending_frame;
        ask
    };
    // A long frame ends at the next rendering update, whether or not anything else asks for one.
    if ask {
        timeline::request_rendering(page);
    }
}

/// Clock quantization (0.1 ms) and the time between a task's start and its first script.
const SCRIPT_EPSILON_MS: f64 = 1.0;

/// The 5 ms or longer promise settlements of the task that ended (`pyro_js::SettleSpan`) as
/// `resolve-promise` / `reject-promise` scripts: the reactions ran when the settling call returned.
fn settled_scripts(page: &PageDom) {
    let realms: Vec<_> = page.realms.borrow().values().filter_map(|r| r.upgrade()).collect();
    let mut spans = Vec::new();
    for realm in realms {
        spans.extend(realm.take_settle_spans());
    }
    let Some(clock) = (!spans.is_empty()).then(|| page.clock_for_entries()).flatten() else { return };
    for span in spans {
        let (start, end) = (clock(span.start), clock(span.end));
        note_top_level_script(page, start);
        push_script(
            page,
            ScriptRecord {
                kind: if span.reject { script::ScriptKind::RejectPromise } else { script::ScriptKind::ResolvePromise },
                invoker: if span.reject { "Promise.catch" } else { "Promise.then" }.to_owned(),
                source_url: String::new(),
                function_name: String::new(),
                char_position: -1,
                source_line: -1,
                source_column: -1,
                start,
                duration: end - start,
                pause: 0.0,
                forced_style_and_layout: 0.0,
                forced_style: 0.0,
                forced_layout: 0.0,
                source_page_id: page.id(),
                attribution: crate::page::ScriptWindowRelation::SelfWindow,
            },
        );
    }
}

/// The end of a rendering update of `page`'s document: closes the open frame.
pub fn on_frame(page: &Rc<PageDom>, frame: &FrameInfo) {
    let long = {
        let mut st = page.timeline().loaf.inner.borrow_mut();
        let carried = st.frame_start.filter(|_| st.requested || frame.render_start - st.last_end <= GAP_MS);
        let render = (frame.paint_time - frame.render_start).max(0.0);
        let (start, blocking, first_ui) = match carried {
            Some(start) => {
                let longest_over = (st.longest - LONG_TASK_MS).max(0.0);
                let blocking = st.excess - longest_over + (st.longest + render - LONG_TASK_MS).max(0.0);
                // The UI event whose processing ran the frame's first script (events are kept
                // until a frame closes; those before this frame's first task do not count).
                let first_script = st
                    .scripts
                    .iter()
                    .map(|r| r.start)
                    .filter(|t| *t >= start - SCRIPT_EPSILON_MS)
                    .fold(f64::INFINITY, f64::min);
                (start, blocking, pick_first_ui(&st.ui_pending, start, first_script, frame.render_start))
            }
            // No task before the update that ran script: the update alone is the frame, unless
            // script ran outside any loop task since (input the embedder dispatches directly, as
            // an automation client's click does: no task hook runs for it). Such script is the
            // frame's first task, as the event is processed before the update that follows it.
            None => {
                let pre = |r: &&ScriptRecord| {
                    r.start < frame.render_start - SCRIPT_EPSILON_MS && frame.render_start - (r.start + r.duration) <= GAP_MS
                };
                let first = st.scripts.iter().filter(pre).map(|r| r.start).reduce(f64::min);
                match first {
                    Some(first) => {
                        let over = |d: f64| (d - LONG_TASK_MS).max(0.0);
                        let excess: f64 = st.scripts.iter().filter(pre).map(|r| over(r.duration)).sum();
                        let longest = st.scripts.iter().filter(pre).map(|r| r.duration).fold(0.0, f64::max);
                        let blocking = excess - over(longest) + (longest + render - LONG_TASK_MS).max(0.0);
                        (first, blocking, pick_first_ui(&st.ui_pending, first - SCRIPT_EPSILON_MS, first, frame.render_start))
                    }
                    None => (frame.render_start, (render - LONG_TASK_MS).max(0.0), None),
                }
            }
        };
        let mut scripts = std::mem::take(&mut st.scripts);
        scripts.retain(|r| r.start >= start - SCRIPT_EPSILON_MS);
        let mut script_starts = std::mem::take(&mut st.script_starts);
        script_starts.retain(|t| *t >= start - SCRIPT_EPSILON_MS);
        let mut user_timing = std::mem::take(&mut st.user_timing);
        user_timing.retain(|e| e.taken_at >= start - SCRIPT_EPSILON_MS);
        user_timing.sort_by(|a, b| a.start.total_cmp(&b.start));
        user_timing.truncate(MAX_USER_TIMING);
        let script_count = (script_starts.len().max(scripts.len())) as u32;
        st.discard();
        st.closed_until = frame.presented;
        let duration = (frame.paint_time - start).max(0.0);
        let render_start = frame.render_start.max(start);
        let style_and_layout_start = frame.style_and_layout_start.max(render_start);
        let render_window = (frame.paint_time - style_and_layout_start).max(0.0);
        let mut in_render_forced_style = 0.0_f64;
        let mut in_render_forced_layout = 0.0_f64;
        let mut in_render_callback_ms = 0.0_f64;
        for r in &scripts {
            if r.start >= style_and_layout_start - SCRIPT_EPSILON_MS && r.start <= frame.paint_time {
                in_render_forced_style += r.forced_style;
                in_render_forced_layout += r.forced_layout;
                in_render_callback_ms += r.duration;
            }
        }
        let max_sl = (render_window - in_render_callback_ms).max(0.0).min(duration);
        let style_duration = (frame.style_ms - in_render_forced_style).max(0.0).min(max_sl);
        let layout_duration = (frame.layout_ms - in_render_forced_layout)
            .max(0.0)
            .min((max_sl - style_duration).max(0.0));
        (duration > LONG_TASK_MS).then(|| Frame {
            start,
            duration,
            render_start,
            style_and_layout_start,
            blocking,
            first_ui: first_ui.unwrap_or(0.0),
            presentation: frame.presented,
            style_duration,
            layout_duration,
            script_count,
            scripts: Rc::new(scripts),
            user_timing: Rc::new(user_timing),
        })
    };
    if let Some(long) = long {
        timeline::queue_entry(page, Rc::new(long));
    }
}

/// The document's `long-animation-frame` entries as `getEntries*()` lists them (Long Animation
/// Frames: they are on the performance timeline), as `(startTime, entry)` pairs; `name` filters.
pub fn timeline_entries<'s>(s: &Scope<'s>, page: &PageDom, name: Option<&str>) -> JsResult<Vec<(f64, Value<'s>)>> {
    if name.is_some_and(|n| n != "long-animation-frame") {
        return Ok(Vec::new());
    }
    super::event::buffered_entries(s, page, "long-animation-frame")
}
