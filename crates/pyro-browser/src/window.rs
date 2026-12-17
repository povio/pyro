//! The `Window` global: timers and scheduling primitives.
//!
//! DOM-facing members and EventTarget inheritance come from pyro-webapi;
//! location/history and timer scheduling stay in pyro-browser.

use crate::nav::{History, Location, PageNav, Performance, PerformanceData};
use crate::Browser;
use pyro_js::{Args, ClassDef, IdentityKey, JsClass, JsError, JsResult, Object, Persistent, Realm, Scope, Value};
use pyro_runtime::{Scheduler, TimerId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

mod idle;

/// Frame interval without rendering. Upstream Lightpanda schedules each
/// animation frame callback 5 ms out (`Window.requestAnimationFrame`).
const FRAME_MS: u64 = 5;
/// Frames run as soon as the thread has nothing else ready (an idle timer)
/// this many times after each client command when no animation moves.
/// Clients that wait for frames (e.g. Bun.WebView's
/// "stable for two frames" click check) get them as soon as the page's work
/// is done instead of on a clock, while a page with a perpetual
/// `requestAnimationFrame` loop falls back to the 5 ms cadence after a few
/// frames instead of spinning.
const EAGER_FRAMES: u32 = 4;

thread_local! {
    /// Eager frames this browser thread may still run.
    static EAGER_FRAMES_LEFT: Cell<u32> = const { Cell::new(0) };
}

/// Notes that an automation client just sent a command (or an `Pyro.run` step
/// acted) on this thread's browser: the next few animation frames run as
/// soon as the page is otherwise idle.
pub fn note_client_activity() {
    EAGER_FRAMES_LEFT.with(|c| c.set(EAGER_FRAMES));
}

/// No eager frame is left ([`crate::reset_thread`]).
pub(crate) fn reset_eager_frames() {
    EAGER_FRAMES_LEFT.with(|c| c.set(0));
}

/// Takes one eager frame, if any is left.
fn take_eager_frame() -> bool {
    EAGER_FRAMES_LEFT.with(|c| {
        let left = c.get();
        c.set(left.saturating_sub(1));
        left > 0
    })
}

/// One-shot timers due within this window count as pending page work
/// ([`WindowData::pending_work`]); later ones and intervals are a page's
/// background schedule (polling, debounces, idle timeouts), not the
/// follow-up of what just happened.
pub const TIMER_HORIZON: Duration = Duration::from_millis(50);
/// A callback requested from a frame callback that was itself requested
/// from one (and so on) this many levels deep belongs to an animation loop,
/// not pending work; a single frame or the double-frame "after paint" idiom
/// still counts.
const LOOP_DEPTH: u32 = 2;

struct RafEntry {
    cb: Persistent,
    depth: u32,
    attribution: u64,
    initiator_url: Option<String>,
    callback_loc: Option<pyro_webapi::perf::script::CallbackLocation>,
}

#[derive(Default)]
struct AnimationFrame {
    /// Queued animation frame callbacks keyed by handle.
    callbacks: rustc_hash::FxHashMap<u32, RafEntry>,
    /// FIFO registration order of handles.
    order: Vec<u32>,
    native_callbacks: Vec<Rc<Cell<bool>>>,
    timer: Option<TimerId>,
    /// With an eager frame (an idle timer, run when nothing else is ready): the frame interval's
    /// timer that runs the frame anyway when tasks keep coming (HTML updates the rendering
    /// between tasks whatever their number), so a page whose tasks never stop still gets frames.
    backup: Option<TimerId>,
    /// Chain depth of the frame callback running now, if any.
    running: Option<u32>,
    /// The waiting frame was asked for by the performance-entry modules alone
    /// (`request_rendering_frame`): nothing else waits for it. Any other request
    /// (`schedule_animation_frame`) clears it.
    rendering_only: bool,
    /// A waiter for the end of render-blocking is registered (`defer_frame_until_unblocked`): a
    /// frame that is due again while it waits registers no second one, so a page that keeps asking
    /// for frames while blocked cannot grow the list.
    deferred: bool,
}

pub struct WindowData {
    sched: Scheduler<Browser>,
    nav: Rc<PageNav>,
    target: pyro_webapi::EventTargetData,
    /// A Window owns its associated Document while the realm is reachable,
    /// including after a child frame navigates and the Document becomes inactive.
    /// A reused initial about:blank Window receives new WindowData at commit.
    _associated_document: pyro_webapi::collections::NodeHold,
    /// JS timer handle -> active timer state.
    timers: RefCell<HashMap<u32, TimerEntry>>,
    /// Timers paused while this Window's document is parked in BFCache.
    paused_timers: RefCell<Vec<PausedTimer>>,
    /// Pending `requestAnimationFrame` callbacks, in registration order, and
    /// the loop timer of the frame that will run them.
    animation: RefCell<AnimationFrame>,
    /// The next timer handle (`setTimeout`, `setInterval`).
    next_handle: Cell<u32>,
    /// The next animation frame callback handle: its own sequence from 1 (HTML "animation
    /// frame callback identifier"), unaffected by timers.
    next_frame_handle: Cell<u32>,
    frames: std::rc::Weak<crate::frames::FrameHost>,
    frame: Option<crate::frames::FrameKey>,
    frame_definer: RefCell<Option<Persistent>>,
    frame_index_count: Cell<usize>,
    /// Identity of this realm's `performance` wrapper once it was made.
    performance: Cell<Option<IdentityKey>>,
    /// HTML timer nesting level of the timer task running now (0: none).
    timer_nesting: Cell<u32>,
    /// Pending `requestIdleCallback`s by handle.
    idle_callbacks: RefCell<HashMap<u32, idle::IdleCallback>>,
    /// idle.js (`IdleDeadline`), once made.
    idle_module: RefCell<Option<Persistent>>,
    /// End of the idle period whose callback is running now, if any.
    idle_period_end: Cell<Option<Instant>>,
    /// Calls a timer callback whose nesting resets for microtasks, made on
    /// the first deeply nested timer ([`call_nested_timer`]).
    nested_timer_call: RefCell<Option<Persistent>>,
}

/// The name the realm keeps ([`pyro_js::Scope::keep_value`]) the function that defines a new
/// Location object's [LegacyUnforgeable] members under, whose prototype gave them up (install.js
/// `locationUnforgeables`): a root of the realm's own, so a lingering window keeps it, and it
/// does not keep the window (WindowData held it as a Persistent of its own, which rooted every
/// navigated-away or removed frame's global).
const LOCATION_INSTALL: &str = "pyro location install";

impl WindowData {
    /// The page's session history shared with `window.history`.
    pub(crate) fn nav(&self) -> &Rc<PageNav> {
        &self.nav
    }

    /// The frame this window belongs to (`None` for a window made outside
    /// a page's frame tree).
    pub(crate) fn frame_key(&self) -> Option<crate::frames::FrameKey> {
        self.frame
    }

    /// The frame tree this window belongs to, while it exists.
    pub(crate) fn frame_host(&self) -> Option<Rc<crate::frames::FrameHost>> {
        self.frames.upgrade()
    }

    pub fn new(sched: Scheduler<Browser>, nav: Rc<PageNav>, page: &Rc<pyro_webapi::PageDom>) -> WindowData {
        let key = page.window_target().expect("document window target");
        // `Event.timeStamp` reads the clock `performance.now()` reads.
        let clock = nav.clone();
        page.set_event_clock(Rc::new(move |at| clock.time_at(at)));
        WindowData {
            sched,
            nav,
            target: pyro_webapi::EventTargetData::window(page, key),
            _associated_document: pyro_webapi::collections::NodeHold::new(page, page.document())
                .expect("live Window document"),
            timers: RefCell::new(HashMap::new()),
            paused_timers: RefCell::new(Vec::new()),
            animation: RefCell::new(AnimationFrame::default()),
            next_handle: Cell::new(1),
            next_frame_handle: Cell::new(1),
            frames: std::rc::Weak::new(),
            frame: None,
            frame_definer: RefCell::new(None),
            frame_index_count: Cell::new(0),
            performance: Cell::new(None),
            timer_nesting: Cell::new(0),
            idle_callbacks: RefCell::new(HashMap::new()),
            idle_module: RefCell::new(None),
            idle_period_end: Cell::new(None),
            nested_timer_call: RefCell::new(None),
        }
    }

    /// HTML Window reuse: this window's state that the realm keeps for its
    /// next document's Window data (`FrameHost::reuse_realm`). Its event
    /// target's listeners stay with the target key, which the new data has.
    pub(crate) fn hand_over(&self, to: &WindowData) {
        self.target.hand_over(&to.target);
        *to.frame_definer.borrow_mut() = self.frame_definer.take();
        to.frame_index_count.set(self.frame_index_count.get());
        *to.idle_module.borrow_mut() = self.idle_module.take();
        *to.nested_timer_call.borrow_mut() = self.nested_timer_call.take();
        to.next_handle.set(self.next_handle.get());
        to.next_frame_handle.set(self.next_frame_handle.get());
    }
    pub(crate) fn for_frame(
        sched: Scheduler<Browser>,
        nav: Rc<PageNav>,
        page: &Rc<pyro_webapi::PageDom>,
        frames: std::rc::Weak<crate::frames::FrameHost>,
        frame: crate::frames::FrameKey,
    ) -> Self {
        let mut data = Self::new(sched, nav, page);
        data.frames = frames;
        data.frame = Some(frame);
        data
    }
    pub fn url(&self) -> String {
        self.nav.url()
    }

    /// Milliseconds since the document's time origin (`performance.now()`).
    pub fn now_ms(&self) -> f64 {
        self.nav.now_ms()
    }

    /// Script work this window has scheduled that can still change the page
    /// soon: `setTimeout`s due by `now + TIMER_HORIZON` (excluding recursive
    /// timer chains beyond [`TIMER_NESTING_LIMIT`] and timers scheduled with
    /// an original delay longer than [`TIMER_HORIZON`]), and animation frame
    /// callbacks unless they belong to an animation loop.
    pub fn pending_work(&self, now: Instant) -> (usize, usize) {
        let horizon = now + TIMER_HORIZON;
        let max_delay_ms = TIMER_HORIZON.as_millis() as u64;
        let timers = self
            .timers
            .borrow()
            .values()
            .filter(|t| {
                t.level <= TIMER_NESTING_LIMIT
                    && t.timer.delay_ms <= max_delay_ms
                    && t.due.is_some_and(|d| d <= horizon)
            })
            .count();
        let animation = self.animation.borrow();
        let frames = animation.callbacks.values().filter(|entry| entry.depth < LOOP_DEPTH).count()
            + animation.native_callbacks.len();
        (timers, frames)
    }

    /// `setTimeout`s (not intervals) due by `deadline`: a redirect or a
    /// render the page has scheduled, for a caller that waits longer than
    /// [`TIMER_HORIZON`] (a fork template before it runs a profile's setup).
    pub fn timeouts_due_by(&self, deadline: Instant) -> usize {
        self.timers.borrow().values().filter(|t| t.due.is_some_and(|d| d <= deadline)).count()
    }

    /// Grows with every timer this window's script sets and every animation
    /// frame it requests (the handles given out): two equal readings mean it
    /// asked for neither between them.
    pub fn handles_issued(&self) -> u32 {
        self.next_handle.get().wrapping_add(self.next_frame_handle.get())
    }
}

/// Identity keys of the per-window singletons (one wrapper per realm).
const KEY_LOCATION: u64 = 0x4c6f_6361_7469_6f6e;
pub(crate) const KEY_HISTORY: u64 = 0x4869_7374_6f72_7900;
const KEY_PERFORMANCE: u64 = 0x5065_7266_6f72_6d00;

/// Realm helper-cache slots that strongly root the per-document `location` and `history`
/// wrappers so GC (including `--fork` pre-fork GC) cannot collect them and drop expando
/// properties such as `history.replaceState = ...`.
const LOCATION_SLOT: &str = "pyroWindowLocation";
const HISTORY_SLOT: &str = "pyroWindowHistory";

/// The realm's `History` wrapper, strongly rooted for the lifetime of the current document.
pub(crate) fn history_object<'s>(s: &Scope<'s>, nav: &Rc<PageNav>) -> JsResult<Object<'s>> {
    let key = IdentityKey(KEY_HISTORY, 0);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o);
    }
    let history = s.wrap::<History>(nav.clone(), Some(key))?;
    s.keep_value(HISTORY_SLOT, history.value());
    Ok(history)
}

/// Drops the realm's cached `History` wrapper when a reused `Window` switches to a new document.
pub(crate) fn reset_history(s: &Scope<'_>) {
    s.forget_identity(IdentityKey(KEY_HISTORY, 0));
    s.keep_value(HISTORY_SLOT, s.undefined());
}

impl pyro_webapi::WindowHost for WindowData {
    fn page(&self) -> &Rc<pyro_webapi::PageDom> {
        &self.target.page
    }
    fn event_target(&self) -> &pyro_webapi::EventTargetData {
        &self.target
    }
}

/// The realm's Location object, with its [LegacyUnforgeable] own members
/// once made ([`init_location_unforgeables`]).
fn location_object<'s>(s: &Scope<'s>, w: &WindowData) -> JsResult<Object<'s>> {
    const PROXY_SLOT: &str = "pyroLocationProxy";
    let key = IdentityKey(KEY_LOCATION, 0);
    if let Some(o) = s.lookup_identity(key) {
        if let Some(proxy) = s.get_hidden(o, PROXY_SLOT)?.and_then(|v| v.as_object()) {
            return Ok(proxy);
        }
        return Ok(o);
    }
    let location = s.wrap::<Location>(w.nav.clone(), Some(key))?;
    s.keep_value(LOCATION_SLOT, location.value());
    let install = s.kept_value(LOCATION_INSTALL);
    if let Some(install) = install.and_then(|v| v.as_object()) {
        let target_frame = w.frame;
        let frames = w.frames.clone();
        let target_page = Rc::downgrade(pyro_webapi::WindowHost::page(w));
        let check_origin = s.function("", move |s, _, _| {
            let (Some(target), Some(host)) = (target_frame, frames.upgrade()) else {
                return Ok(s.boolean(true));
            };
            let Some((inc_host, inc_key)) = crate::frames::incumbent_window() else {
                return Ok(s.boolean(true));
            };
            if Rc::ptr_eq(&inc_host, &host) && inc_key == target {
                return Ok(s.boolean(true));
            }
            if Rc::ptr_eq(&inc_host, &host) && host.same_origin_domain(inc_key, target) {
                return Ok(s.boolean(true));
            }
            if !Rc::ptr_eq(&inc_host, &host) {
                if let (Some(a), Some(b)) = (inc_host.frame(inc_key), host.frame(target)) {
                    if crate::frames::frames_same_origin_domain(&a, &b) {
                        return Ok(s.boolean(true));
                    }
                }
            }
            // Active-but-not-fully-active documents or cross-browsing-context same-origin popups:
            // if neither document modified `document.domain`, allow when they share the same origin
            // (or if the target frame is no longer attached to `host`).
            let inc_dom = inc_host.page_dom(inc_key);
            let tgt_dom = target_page.upgrade().or_else(|| host.page_dom(target));
            let domain_modified = inc_dom.as_ref().and_then(|p| p.document_domain()).is_some()
                || tgt_dom.as_ref().and_then(|p| p.document_domain()).is_some();
            if !domain_modified {
                if let (Some(a), Some(b)) = (inc_dom.as_ref(), tgt_dom.as_ref()) {
                    let ua = a.dom.borrow().document_url_parsed(a.document()).ok().flatten().cloned();
                    let ub = b.dom.borrow().document_url_parsed(b.document()).ok().flatten().cloned();
                    if let (Some(ua), Some(ub)) = (ua, ub) {
                        if ua.origin() == ub.origin() || ua.scheme() == "about" || ub.scheme() == "about" {
                            return Ok(s.boolean(true));
                        }
                    } else {
                        return Ok(s.boolean(true));
                    }
                } else {
                    return Ok(s.boolean(true));
                }
            }
            Ok(s.boolean(false))
        })?;
        let deny = s.function("", |s, _, a| {
            let name = a.get(0).to_string().unwrap_or_default();
            let err = JsError::dom(
                "SecurityError",
                format!("Blocked a frame from accessing property \"{name}\" of a cross-origin Location."),
            );
            if let Some(inc) = pyro_js::entry_realm().filter(|r| r.id() != s.realm().id() && !r.is_disposed()) {
                if let Ok(inc_scope) = inc.scope() {
                    let val = err.to_value(&inc_scope);
                    let rehomed = s.rehome(val);
                    return Err(JsError::Thrown(Box::new(pyro_js::Persistent::new(s, rehomed))));
                }
            }
            Err(err)
        })?;
        let res = install.call(None, &[location.value(), check_origin.value(), deny.value()])?;
        if let Some(proxy) = res.as_object() {
            s.refuse_private_elements(proxy);
            s.set_hidden(location, PROXY_SLOT, proxy.value())?;
            return Ok(proxy);
        }
    }
    Ok(location)
}

/// HTML: every member of Location is [LegacyUnforgeable], an own property
/// of each Location object. Before page script runs: Location.prototype
/// gives its members up once populated, and each new Location object gets
/// them (`location_object`).
pub(crate) fn init_location_unforgeables(s: &Scope<'_>, helpers: Object<'_>) -> JsResult<()> {
    if s.global_data::<Window>().is_none() {
        return Ok(());
    }
    let Some(make) = helpers.get_atom("locationUnforgeables")?.as_object() else { return Ok(()) };
    let Some(pair) = make.call(None, &[])?.as_object() else { return Ok(()) };
    let (Some(hook), install) = (pair.get_index(0)?.as_object(), pair.get_index(1)?) else { return Ok(()) };
    s.keep_value(LOCATION_INSTALL, install);
    s.after_populate::<Location>(hook)
}

/// The realm's `performance` ([SameObject] and an EventTarget: the wrapper
/// carries its event listeners, so the realm keeps it).
fn performance_object<'s>(s: &pyro_js::Scope<'s>, w: &WindowData) -> JsResult<pyro_js::Object<'s>> {
    if let Some(o) = w.performance.get().and_then(|identity| s.lookup_identity(identity)) {
        return Ok(o);
    }
    let data = PerformanceData::new(w.nav.clone(), &w.target.page);
    let identity = data.wrapper_identity().unwrap_or(IdentityKey(KEY_PERFORMANCE, 0));
    let key = data.event_target().key;
    let performance = s.wrap::<Performance>(data, Some(identity))?;
    pyro_webapi::target::pin_target(s, &w.target.page, key, performance);
    w.performance.set(Some(identity));
    Ok(performance)
}

pub struct Window;

impl JsClass for Window {
    const NAME: &'static str = "Window";
    type Data = WindowData;
    type Parent = pyro_webapi::EventTarget;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|w| &w.target);
        def.global_own_only();
        pyro_webapi::define_members::<Window>(def);
        def.method("setTimeout", 1, |s, w, a| set_timer(s, w, a, false));
        def.method("setInterval", 1, |s, w, a| set_timer(s, w, a, true));
        def.method("clearTimeout", 0, clear_timer);
        def.method("clearInterval", 0, clear_timer);
        def.method("requestAnimationFrame", 1, |s, w, a| {
            let cb = a.get(0).as_object().filter(|f| f.is_function()).ok_or_else(|| {
                JsError::Type(
                    "Failed to execute 'requestAnimationFrame' on 'Window': parameter 1 is not of type 'Function'."
                        .into(),
                )
            })?;
            request_animation_frame(s, w, Persistent::new(s, cb.value()))
        });
        def.method("cancelAnimationFrame", 1, cancel_animation_frame);
        // Chrome's prefixed aliases. Each call first reports its deprecation (once per realm),
        // to ReportingObservers and the document's `default` endpoint.
        def.method("webkitRequestAnimationFrame", 1, |s, w, a| {
            pyro_webapi::reporting::deprecation(
                s,
                &w.target.page,
                "PrefixedRequestAnimationFrame",
                "webkitRequestAnimationFrame is vendor-specific. Please use the standard requestAnimationFrame instead.",
            );
            let cb = a.get(0).as_object().filter(|f| f.is_function()).ok_or_else(|| {
                JsError::Type(
                    "Failed to execute 'webkitRequestAnimationFrame' on 'Window': parameter 1 is not of type 'Function'."
                        .into(),
                )
            })?;
            request_animation_frame(s, w, Persistent::new(s, cb.value()))
        });
        def.method("webkitCancelAnimationFrame", 1, |s, w, a| {
            pyro_webapi::reporting::deprecation(
                s,
                &w.target.page,
                "PrefixedCancelAnimationFrame",
                "webkitCancelAnimationFrame is vendor-specific. Please use the standard cancelAnimationFrame instead.",
            );
            cancel_animation_frame(s, w, a)
        });
        def.method("requestIdleCallback", 1, idle::request);
        def.method("cancelIdleCallback", 1, idle::cancel);
        // An interface object made on first use, which reads as the plain data property Web IDL has (idlharness: "should
        // not have a getter"), as the other lazily made interfaces do.
        def.global_value_accessor("IdleDeadline", idle::interface, idle::replace_interface);
        // HTML obsolete APIs: they do nothing.
        def.method("captureEvents", 0, |s, _w, _a| Ok(s.undefined()));
        def.accessor(
            "external",
            |s, w| pyro_webapi::window::external(s, &w.target.page),
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "external", v),
        );
        def.method("releaseEvents", 0, |s, _w, _a| Ok(s.undefined()));
        def.method_this("reportError", 1, |s, _w, this, a| {
            pyro_webapi::report_error::report_error(s, this, &a, "Window", true)
        });
        def.getter("crossOriginIsolated", |s, w| Ok(s.boolean(w.target.page.is_cross_origin_isolated())));
        // WindowOrWorkerGlobalScope `crossOriginEmbedderPolicy`: the document's own enforced policy.
        def.getter("crossOriginEmbedderPolicy", |s, w| {
            Ok(s.string(pyro_webapi::coep_report::embedder_policy_value(w.target.page.embedder_policy())))
        });
        // HTML "credentialless": the document is in a credentialless iframe tree.
        def.getter("credentialless", |s, w| Ok(s.boolean(w.target.page.is_credentialless())));
        def.method("queueMicrotask", 1, |s, _w, a| {
            let cb = a.get(0).as_object().filter(|f| f.is_function()).ok_or_else(|| {
                JsError::Type(
                    "Failed to execute 'queueMicrotask' on 'Window': parameter 1 is not of type 'Function'.".into(),
                )
            })?;
            let cb = Persistent::new(s, cb.value());
            let initiator_url = pyro_webapi::resource_timing::current_initiator_url(Some(s));
            s.then(
                s.undefined(),
                move |s, _| {
                    if let Some(f) = cb.get(s).as_object() {
                        pyro_webapi::resource_timing::with_initiator_url(initiator_url.clone(), || {
                            if let Err(e) = f.call(None, &[]) {
                                report_in_callback_realm(s, Some(f), &e);
                            }
                        });
                    }
                },
                |_, _| {},
            )?;
            Ok(s.undefined())
        });
        def.global_accessor(
            "location",
            |s, w| {
                pyro_webapi::note_window_access(&w.target.page, "location");
                Ok(location_object(s, w)?.value())
            },
            |s, w, v| {
                // `window.location = url` assigns href.
                pyro_webapi::note_window_access(&w.target.page, "location");
                location_object(s, w)?.set("href", v)
            },
        )
        .unforgeable_last_accessor();
        def.getter("history", |s, w| Ok(history_object(s, &w.nav)?.value()));
        // Navigation API, made on the realm's first use.
        def.accessor(
            "navigation",
            |s, w| crate::nav::navigation_module(s, &w.nav)?.get("navigation"),
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "navigation", v),
        );
        macro_rules! navigation_interfaces {
            ($($name:literal),*) => {$(
                def.global_value_accessor(
                    $name,
                    |s, w| {
                        let value = crate::nav::navigation_module(s, &w.nav)?.get($name)?;
                        pyro_webapi::window::replace_window_interface(s, &w.target.page, $name, value)?;
                        Ok(value)
                    },
                    |s, w, v| pyro_webapi::window::replace_window_interface(s, &w.target.page, $name, v),
                );
            )*};
        }
        navigation_interfaces!(
            "Navigation",
            "NavigateEvent",
            "NavigationHistoryEntry",
            "NavigationDestination",
            "NavigationTransition",
            "NavigationCurrentEntryChangeEvent",
            "NavigationActivation",
            "NavigationPrecommitController"
        );
        // [Replaceable], as in Chrome: assignment shadows it on the window. A [Global] interface's
        // attributes are on the global itself, not on Window.prototype (idlharness: "The prototype
        // object should not have a property"), hence a global accessor.
        def.global_accessor(
            "performance",
            |s, w| Ok(performance_object(s, w)?.value()),
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "performance", v),
        );
        // Performance Timeline observers, made on the realm's first use. Interface objects: a
        // custom value on the window itself, which reads as an own non-enumerable data property
        // before the first read (JSC patch 0034) and settles into a plain one on it. Only the
        // name read settles: an assignment to a custom value bypasses the setter, so settling
        // the other name here could overwrite a value the page assigned.
        macro_rules! observer_interfaces {
            ($($name:literal),*) => {$(
                def.global_value_accessor(
                    $name,
                    |s, w| {
                        let value = crate::nav::observer_module(s, performance_object(s, w)?, &w.nav)?.get($name)?;
                        pyro_webapi::window::replace_window_interface(s, &w.target.page, $name, value)?;
                        Ok(value)
                    },
                    |s, w, v| pyro_webapi::window::replace_window_interface(s, &w.target.page, $name, v),
                );
            )*};
        }
        observer_interfaces!("PerformanceObserver", "PerformanceObserverEntryList");
        def.global_getter("top", |s, w| match (w.frames.upgrade(), w.frame) {
            (Some(host), Some(key)) => {
                pyro_webapi::note_window_access(&w.target.page, "top");
                host.relation(s, key, true)
            }
            _ => Ok(s.global().value()),
        })
        .unforgeable_last_accessor();
        def.accessor(
            "parent",
            |s, w| match (w.frames.upgrade(), w.frame) {
                (Some(host), Some(key)) => {
                    pyro_webapi::note_window_access(&w.target.page, "parent");
                    host.relation(s, key, false)
                }
                _ => Ok(s.global().value()),
            },
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "parent", v),
        );
        // HTML `closed`: true once the window's browsing context is gone (its container, or an
        // ancestor's, was removed and the frame detached; or its document was detached).
        def.global_getter("closed", |s, w| {
            pyro_webapi::note_window_access(&w.target.page, "closed");
            let gone = match (w.frames.upgrade(), w.frame) {
                (Some(host), Some(key)) => host.with_frame(key, |_| ()).is_none() || host.container_removed(key),
                _ => false,
            };
            Ok(s.boolean(gone || w.target.page.is_detached() || w.target.page.is_disposed()))
        });
        def.global_getter("frameElement", |s, w| match (w.frames.upgrade(), w.frame) {
            (Some(host), Some(key)) => host.frame_element(s, key),
            _ => Ok(s.null()),
        });
        // `window.name`: the name of the window's navigable. A child frame
        // takes it from its iframe's `name` attribute when it is created (not
        // when the attribute changes later), a popup from `window.open`.
        def.global_accessor(
            "name",
            |s, w| {
                // HTML: the name of the window's navigable; none once the document is not the frame's.
                let name = match (w.frames.upgrade(), w.frame) {
                    (Some(host), Some(key)) if host.owns_realm(key, s.realm().id()) => host.with_frame(key, |f| f.name.clone()),
                    _ => None,
                };
                Ok(s.string(&name.unwrap_or_default()))
            },
            |s, w, v| {
                let name = v.to_string()?;
                let (Some(host), Some(key)) = (w.frames.upgrade(), w.frame) else { return Ok(()) };
                if !host.owns_realm(key, s.realm().id()) {
                    return Ok(());
                }
                match key.child {
                    Some(id) => {
                        if let Some(child) = host.children.borrow_mut().get_mut(&id) {
                            if child.main_frame.origin != "null" {
                                child
                                    .main_frame
                                    .names_by_origin
                                    .insert(child.main_frame.origin.clone(), name.clone());
                            }
                            if child.main_frame.name != name {
                                child.main_frame.name = name;
                                host.invalidate_child_name_cache();
                            }
                        }
                    }
                    None => {
                        // The root frame mirrors the page's main frame: name both.
                        host.root.borrow_mut().name.clone_from(&name);
                        w.target.page.set_window_name(&name);
                        let page = host.page;
                        w.sched.post(pyro_runtime::TaskSource::DomManipulation, move |browser: &mut Browser| {
                            if let Some(p) = browser.page_mut(page) {
                                p.main_frame.name = name;
                            }
                        });
                    }
                }
                Ok(())
            },
        );
        // `opener` is writable: assigning (e.g. null to disown) shadows it.
        def.global_accessor(
            "opener",
            |s, w| {
                if w.target.page.is_detached() || w.target.page.is_disposed() {
                    return Ok(s.null());
                }
                match (w.frames.upgrade(), w.frame) {
                    (Some(host), Some(key))
                        if host.has_frame(key)
                            && !host.container_removed(key)
                            && host.page_dom(key).is_some_and(|d| Rc::ptr_eq(&d, &w.target.page)) =>
                    {
                        pyro_webapi::note_window_access(&w.target.page, "opener");
                        host.opener_window(s, key)
                    }
                    _ => Ok(s.null()),
                }
            },
            |s, w, v| {
                if v.is_null() {
                    if let (Some(host), Some(key)) = (w.frames.upgrade(), w.frame) {
                        host.clear_opener(key);
                    }
                    return Ok(());
                }
                pyro_webapi::window::replace_window_attribute(s, &w.target.page, "opener", v)
            },
        );
        def.global_accessor(
            "length",
            |s, w| {
                pyro_webapi::note_window_access(&w.target.page, "length");
                Ok(s.number(match (w.frames.upgrade(), w.frame) {
                    (Some(host), Some(key)) if host.owns_realm(key, s.realm().id()) => host.document_tree_child_keys(key).len() as f64,
                    _ => 0.0,
                }))
            },
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "length", v),
        );
        // [Replaceable] (WindowOrWorkerGlobalScope): assignment shadows it
        // with an own data property; the realm's origin is left as it is.
        def.accessor(
            "origin",
            |s, _| Ok(s.string(s.realm().origin().as_deref().unwrap_or("null"))),
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "origin", v),
        );
        def.indexed(|s, w, index| match (w.frames.upgrade(), w.frame) {
            (Some(host), Some(key)) => {
                let child = host.document_tree_child_keys(key).get(index as usize).copied();
                if child.is_some() {
                    pyro_webapi::note_window_access(&w.target.page, "indexed");
                }
                child.map(|target| host.window_value_for_incumbent(s, key, target)).transpose()
            }
            _ => Ok(None),
        });
        // [LegacyUnforgeable]: the global's own constant where the
        // JavaScriptCore supports it (`pyro_webapi::install`).
        if !pyro_webapi::window::has_window_constants() {
            def.getter("window", |s, _w| Ok(s.global().value()));
        }
        def.global_accessor(
            "self",
            |s, w| {
                pyro_webapi::note_window_access(&w.target.page, "self");
                Ok(s.global().value())
            },
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "self", v),
        );
        def.global_accessor(
            "frames",
            |s, w| {
                pyro_webapi::note_window_access(&w.target.page, "frames");
                Ok(s.global().value())
            },
            |s, w, v| pyro_webapi::window::replace_window_attribute(s, &w.target.page, "frames", v),
        );
        def.getter("isSecureContext", |s, w| Ok(s.boolean(is_secure_context(w))));
        // HTML: whether the surrounding agent's cluster is origin-keyed. An opaque origin is its own
        // site, so always; otherwise what the first document of the origin in the browsing context
        // group decided (`FrameHost::record_origin_keying`). No COOP/COEP isolation here, which would
        // also make it true.
        def.global_getter("originAgentCluster", |s, w| {
            // This window's document's origin (`opaque:...` for an opaque one), whichever realm asks.
            let origin = w.target.page.origin_key();
            let keyed = origin == "null"
                || origin.starts_with("opaque")
                || w.target.page.has_opaque_origin()
                || w.target.page.is_cross_origin_isolated()
                || w.target.page.origin_keyed()
                || w.target.page.document_isolation() != 0
                || w.frames.upgrade().is_some_and(|host| host.origin_keyed(&origin));
            Ok(s.boolean(keyed))
        });
        def.method("__lpNow", 0, |s, w, _a| Ok(s.number(w.now_ms())));
        // Window post message steps: from the window whose script is running.
        def.method("postMessage", 1, |s, w, a| {
            pyro_webapi::note_window_call(&w.target.page, "postMessage");
            match (w.frames.upgrade(), w.frame) {
                // The window of a document the frame left has no message port: nothing it posts to itself
                // reaches the document the frame shows now.
                (Some(host), Some(key))
                    if !host.page_dom(key).is_some_and(|active| Rc::ptr_eq(&active, &w.target.page)) => {}
                (Some(host), Some(key)) => {
                    crate::frames::post_message(s, &a, crate::frames::incumbent_window_for(s, &host), &host, key)?
                }
                _ => pyro_webapi::window::post_message_to_self(s, &w.target.page, &a)?,
            }
            Ok(s.undefined())
        });
    }
}

/// HTML "secure context" for a window: its document's URL and those of its
/// ancestor frames are potentially trustworthy (Chrome checks every
/// ancestor; an about:blank or about:srcdoc document counts as its parent).
fn is_secure_context(w: &WindowData) -> bool {
    match (w.frames.upgrade(), w.frame) {
        (Some(host), Some(key)) => w.nav.with_url(|url| frame_chain_secure(&host, key, url)),
        _ => w.nav.with_url(trustworthy_url),
    }
}

fn trustworthy_url(url: &str) -> bool {
    pyro_net::Url::parse(url).is_ok_and(|u| pyro_net::is_potentially_trustworthy_url(&u))
}

pub(crate) fn top_level_origin_keying_secure(host: &crate::frames::FrameHost, key: crate::frames::FrameKey, url: &str) -> bool {
    if !trustworthy_url(url) {
        return false;
    }
    if key.child.is_none() {
        return document_trustworthy(host, key, url)
            || ((crate::matches_about_blank(url) || crate::matches_about_srcdoc(url)) && host.creator_secure.get() == Some(true));
    }
    let root = crate::frames::FrameKey::from(key.page);
    let Some(nav) = host.nav(root) else { return false };
    let root_url = nav.url();
    if crate::matches_about_blank(&root_url) || crate::matches_about_srcdoc(&root_url) {
        if let Some(secure) = host.creator_secure.get() {
            return secure;
        }
    }
    document_trustworthy(host, root, &root_url)
}

/// HTML "secure context" for the document of frame `key` at `url`: it and every ancestor frame's
/// document are potentially trustworthy (also the page's `[SecureContext]` members,
/// `PageHooks::is_secure_context`).
pub(crate) fn frame_chain_secure(host: &crate::frames::FrameHost, mut key: crate::frames::FrameKey, url: &str) -> bool {
    if key.child.is_none() {
        if crate::matches_about_blank(url) || crate::matches_about_srcdoc(url) {
            if let Some(secure) = host.creator_secure.get() {
                return secure;
            }
        }
        return document_trustworthy(host, key, url);
    }
    let mut url = url.to_owned();
    loop {
        // A popup's about:blank / about:srcdoc document: its creator's state (`FrameHost::creator_secure`),
        // which already covers the creator's ancestors; it ends the walk, for the popup itself and for
        // the frames inside it. Any URL that matches about:blank counts (`about:blank#foo`).
        if key.child.is_none() && (crate::matches_about_blank(&url) || crate::matches_about_srcdoc(&url)) {
            if let Some(secure) = host.creator_secure.get() {
                return secure;
            }
        }
        if !document_trustworthy(host, key, &url) {
            return false;
        }
        if key.child.is_none() {
            return true;
        }
        let parent = host.parent_key(key);
        if parent == key {
            return false;
        }
        key = parent;
        let Some(nav) = host.nav(key) else { return false };
        url = nav.url();
    }
}

/// Fast path for checking whether a serialized origin string (`Frame::origin`) is a
/// potentially trustworthy tuple origin without invoking `url::Url::parse`.
/// Returns `None` for opaque / non-tuple origins (`"null"`, empty, or unparseable).
#[inline]
fn origin_str_trustworthy(origin: &str) -> Option<bool> {
    if origin == "null" || origin.is_empty() {
        return None;
    }
    fn ascii_host_port(rest: &str) -> Option<&str> {
        let (host, port) = match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };
        if host.is_empty()
            || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            || host
                .strip_suffix('.')
                .unwrap_or(host)
                .rsplit('.')
                .next()
                .is_some_and(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()))
                && host != "127.0.0.1"
        {
            return None;
        }
        if let Some(p) = port {
            if p.is_empty() || p.parse::<u16>().is_err() {
                return None;
            }
        }
        Some(host)
    }
    if let Some(rest) = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("wss://")) {
        if ascii_host_port(rest).is_some() {
            return Some(true);
        }
    } else if let Some(rest) = origin.strip_prefix("http://") {
        if let Some(host) = ascii_host_port(rest) {
            if host == "127.0.0.1" {
                return Some(true);
            }
            let host_no_dot = host.strip_suffix('.').unwrap_or(host);
            if host_no_dot.eq_ignore_ascii_case("localhost")
                || (host_no_dot.len() > ".localhost".len()
                    && host_no_dot[host_no_dot.len() - ".localhost".len()..].eq_ignore_ascii_case(".localhost"))
            {
                return Some(true);
            }
            if !host.as_bytes()[0].is_ascii_digit() {
                return Some(false);
            }
        }
    }
    pyro_net::Url::parse(origin)
        .ok()
        .map(|u| u.origin())
        .filter(|o| o.is_tuple())
        .map(|o| pyro_net::is_potentially_trustworthy_origin(&o))
}

/// Whether any ancestor frame's document of frame `key` is potentially trustworthy (Mixed Content
/// § 4.3 for a document of an opaque origin, `PageHooks::embedder_trustworthy`).
pub(crate) fn ancestor_trustworthy(host: &crate::frames::FrameHost, mut key: crate::frames::FrameKey) -> bool {
    while key.child.is_some() {
        let parent = host.parent_key(key);
        if parent == key {
            return false;
        }
        key = parent;
        // The ancestor's tuple origin only: an opaque one (a `data:` ancestor) is not trustworthy.
        if host.with_frame(key, |f| origin_str_trustworthy(&f.origin)).flatten() == Some(true) {
            return true;
        }
    }
    false
}

/// Whether the document of frame `key` at `url` is potentially trustworthy: by its tuple origin
/// (HTML "secure context" asks of the environment's origin), which an about:blank document inherits
/// from its creator (a popup's initial document from an http page is not trustworthy, though
/// about:blank URLs are); an opaque origin by its URL (data:, a sandboxed frame).
fn document_trustworthy(host: &crate::frames::FrameHost, key: crate::frames::FrameKey, url: &str) -> bool {
    match host.with_frame(key, |f| origin_str_trustworthy(&f.origin)).flatten() {
        Some(trustworthy) => trustworthy,
        None => {
            // A top-level `data:` document has an opaque origin and is NOT a secure context (Secure Contexts §3.1/§3.2).
            // Embedded `data:` iframes are checked via `frame_chain_secure` against their creator/parent.
            if key.child.is_none() && url.len() >= 5 && url[..5].eq_ignore_ascii_case("data:") {
                return false;
            }
            trustworthy_url(url)
        }
    }
}

fn set_timer<'s>(s: &Scope<'s>, w: &WindowData, a: Args<'s>, repeat: bool) -> JsResult<Value<'s>> {
    if w.target.page.scripting_disabled() {
        return Ok(s.number(0.0));
    }
    let handler = a.get(0);
    // A string handler (`TimerHandler` is `(Function or TrustedScript or DOMString)`): converted
    // and checked now (Trusted Types, then CSP's string compilation check, as Chrome: blocked, it
    // returns 0 and sets nothing), compiled when the timer runs (HTML "timer initialization
    // steps"), so a SyntaxError is reported then and does not throw from setTimeout.
    let (cb, source_url) = if handler.is_function() {
        (Persistent::new(s, handler), None)
    } else {
        let sink = if repeat { "Window setInterval" } else { "Window setTimeout" };
        match pyro_webapi::trusted_types::timer_handler_source(s, &w.target.page, handler, sink)? {
            Some(source) => {
                // HTML "timer initialization steps" compiles a string handler as a fresh classic
                // script of this Window's realm (never muting uncaught errors, even when scheduled
                // from a cross-origin classic script).
                let url = pyro_webapi::csp::running_script_location(s)
                    .map(|(url, _, _)| url)
                    .filter(|url| !w.target.page.script_errors_muted(url))
                    .or_else(|| {
                        w.target
                            .page
                            .dom
                            .borrow()
                            .document_base_url(w.target.page.document())
                            .ok()
                            .map(str::to_owned)
                    });
                (Persistent::new(s, s.string(&source)), url)
            }
            None => return Ok(s.number(0.0)),
        }
    };
    // WebIDL `long timeout = 0`: conversion errors propagate.
    let delay = webidl_long(a.get(1).to_number()?);
    let delay = u64::try_from(delay).unwrap_or(0);
    let args: Vec<Persistent> = a.iter().skip(2).map(|v| Persistent::new(s, v)).collect();
    schedule(s, w, cb, source_url, args, delay, repeat)
}

/// Web IDL "invoke a callback function": an exception the callback throws is reported in the
/// callback's realm (its Window's `error` event), not in the realm that called it; a callback whose
/// realm is gone reports in the caller's.
fn report_in_callback_realm(scope: &Scope<'_>, callback: Option<pyro_js::Object<'_>>, error: &JsError) {
    let realm = callback.and_then(|f| scope.object_realm(f)).filter(|r| !r.is_disposed());
    match realm.as_ref().and_then(|r| r.scope().ok()) {
        Some(callback_scope) => callback_scope.report_exception(error),
        None => scope.report_exception(error),
    }
}

/// WebIDL ToInt32 for `long`: NaN and infinities are 0, the rest truncates and wraps modulo 2^32
/// (`setTimeout(f, 2 ** 32)` waits 0 ms, `2 ** 31` is negative and so 0 too).
fn webidl_long(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    n.trunc().rem_euclid(4_294_967_296.0) as u32 as i32
}

/// HTML timer nesting: a timer set from a timer task more than this many
/// levels deep waits at least [`NESTED_TIMER_MIN_MS`] (Chrome's clamp of
/// `setTimeout(f, 0)` polling chains and `setInterval(f, 0)`).
const TIMER_NESTING_LIMIT: u32 = 5;
const NESTED_TIMER_MIN_MS: u64 = 4;

fn schedule<'s>(
    s: &Scope<'s>,
    w: &WindowData,
    cb: Persistent,
    source_url: Option<String>,
    args: Vec<Persistent>,
    delay_ms: u64,
    repeat: bool,
) -> JsResult<Value<'s>> {
    if w.target.page.scripting_disabled() {
        return Ok(s.number(0.0));
    }
    let handle = w.next_handle.get();
    w.next_handle.set(handle.wrapping_add(1).max(1));
    // The running task's nesting level (0 outside a timer task).
    let nesting = w.timer_nesting.get();
    let delay_ms = if nesting > TIMER_NESTING_LIMIT { delay_ms.max(NESTED_TIMER_MIN_MS) } else { delay_ms };
    let initiator_url = pyro_webapi::resource_timing::current_initiator_url(Some(s));
    // String handlers (`source_url.is_some()`) have no function source location in LoAF.
    let callback_loc = source_url
        .is_none()
        .then(|| pyro_webapi::perf::script::capture_callback_location(&w.target.page, s))
        .flatten();
    let timer = Rc::new(JsTimer { handle, cb, source_url, initiator_url, callback_loc, args, delay_ms, repeat });
    let level = nesting.saturating_add(1);
    let delay = Duration::from_millis(delay_ms);
    let id = arm_timer(s.realm().downgrade(), w, Rc::clone(&timer), level, delay);
    let due = (!repeat).then(|| crate::clock::now() + delay);
    w.timers.borrow_mut().insert(handle, TimerEntry { id, due, timer, level });
    Ok(s.number(handle as f64))
}

/// A `setTimeout`/`setInterval` as its loop timer runs it.
#[derive(Clone)]
struct JsTimer {
    handle: u32,
    cb: Persistent,
    source_url: Option<String>,
    initiator_url: Option<String>,
    callback_loc: Option<pyro_webapi::perf::script::CallbackLocation>,
    args: Vec<Persistent>,
    delay_ms: u64,
    repeat: bool,
}

struct TimerEntry {
    id: TimerId,
    due: Option<Instant>,
    timer: Rc<JsTimer>,
    level: u32,
}

struct PausedTimer {
    handle: u32,
    remaining: Duration,
    timer: Rc<JsTimer>,
    level: u32,
}

/// Sets the loop timer of `timer`, whose task runs at nesting level `level`
/// (an interval's repetitions one deeper each).
fn arm_timer(
    realm_weak: pyro_js::WeakRealm,
    w: &WindowData,
    timer: Rc<JsTimer>,
    level: u32,
    initial_delay: Duration,
) -> TimerId {
    let level = Cell::new(level);
    let (delay_ms, repeat) = (timer.delay_ms, timer.repeat);
    // Timers must not keep a disposed realm alive: hold it weakly.
    w.sched.set_timer(initial_delay, repeat, true, move |_browser| {
        let Some(realm) = realm_weak.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        let Some(w) = scope.global_data::<Window>() else { return };
        let handle = timer.handle;
        if !repeat {
            w.timers.borrow_mut().remove(&handle);
        }
        // A string handler compiles now, each time it runs, as a function body in the global
        // scope; a SyntaxError is reported like the callback's own exception.
        let (callee, result) = pyro_webapi::resource_timing::with_initiator_url(timer.initiator_url.clone(), || {
            let cb = timer.cb.get(&scope);
            let compiled = if cb.is_string() {
                let fallback = w.url();
                let url = timer.source_url.as_deref().unwrap_or(&fallback);
                cb.to_string().and_then(|src| scope.eval(&format!("(function () {{\n{src}\n}})"), Some(url), 1))
            } else {
                Ok(cb)
            };
            let callee = compiled.as_ref().ok().and_then(|f| f.as_object());
            let run_level = level.get();
            let outer = w.timer_nesting.replace(run_level);
            // Arguments are rooted by `args` (Persistent) while this call runs.
            let vals: smallvec::SmallVec<[Value<'_>; 4]> = timer.args.iter().map(|p| p.get(&scope)).collect();
            // Long Animation Frames: the callback and its microtask checkpoint are one script entry.
            let span = pyro_webapi::perf::script::ScriptSpan::begin_with_location(
                &w.target.page,
                &scope,
                pyro_webapi::perf::script::ScriptKind::UserCallback,
                pyro_webapi::perf::script::Invoker::Fixed(if repeat { "TimerHandler:setInterval" } else { "TimerHandler:setTimeout" }),
                callee,
                timer.callback_loc.clone(),
            );
            let result = match compiled.map(|f| f.as_object()) {
                Err(e) => Err(e),
                Ok(None) => Ok(()),
                Ok(Some(f)) if run_level > TIMER_NESTING_LIMIT => call_nested_timer(&scope, w, f, &vals),
                Ok(Some(f)) => {
                    // WebIDL "invoke a callback function": enter the callback's realm so
                    // `entry_realm()` reflects the callback's settings object.
                    if let Some(cb_realm) = scope.object_realm(f).filter(|r| !r.is_disposed() && r.id() != realm.id()) {
                        if let Ok(cb_scope) = cb_realm.scope() {
                            let cb_f = cb_scope.rehome_object(f);
                            let cb_vals: smallvec::SmallVec<[Value<'_>; 4]> =
                                vals.iter().map(|v| cb_scope.rehome(*v)).collect();
                            cb_f.call(None, &cb_vals).map(|_| ())
                        } else {
                            f.call(None, &vals).map(|_| ())
                        }
                    } else {
                        f.call(None, &vals).map(|_| ())
                    }
                }
            };
            drop(span);
            w.timer_nesting.set(outer);
            (callee, result)
        });
        let run_level = level.get();
        if let Err(e) = result {
            report_in_callback_realm(&scope, callee, &e);
        }
        if !repeat {
            return;
        }
        level.set(run_level.saturating_add(1));
        // The repetition is set from this task: an interval below 4 ms this
        // deep is clamped from now on (once; later repetitions keep 4 ms).
        if delay_ms < NESTED_TIMER_MIN_MS && run_level > TIMER_NESTING_LIMIT {
            let mut timers = w.timers.borrow_mut();
            if let Some(entry) = timers.get_mut(&handle) {
                let old = entry.id;
                let clamped = Rc::new(JsTimer {
                    handle,
                    cb: timer.cb.clone(),
                    source_url: timer.source_url.clone(),
                    initiator_url: timer.initiator_url.clone(),
                    callback_loc: timer.callback_loc.clone(),
                    args: timer.args.clone(),
                    delay_ms: NESTED_TIMER_MIN_MS,
                    repeat: true,
                });
                let next_level = run_level.saturating_add(1);
                entry.id = arm_timer(
                    realm.downgrade(),
                    w,
                    Rc::clone(&clamped),
                    next_level,
                    Duration::from_millis(NESTED_TIMER_MIN_MS),
                );
                entry.timer = clamped;
                entry.level = next_level;
                drop(timers);
                w.sched.clear_timer(old);
            }
        }
    })
}

/// Calls a timer callback above the nesting limit so that timers set by the
/// microtasks after it are not nested in it (HTML: the microtask checkpoint
/// is no timer task): a microtask queued ahead of the callback's own resets
/// the level. JavaScriptCore drains microtasks when the outermost API call
/// returns, so the callback runs inside a native function that queues the
/// reset first (made once per window, on its first such timer). Only
/// callbacks already clamped to 4 ms come here.
fn call_nested_timer(scope: &Scope<'_>, w: &WindowData, f: Object<'_>, args: &[Value<'_>]) -> JsResult<()> {
    let cached = w.nested_timer_call.borrow().as_ref().and_then(|p| p.get(scope).as_object());
    let call = match cached {
        Some(call) => call,
        None => {
            let call = scope.function("", |s, _this, a| {
                s.then(
                    s.undefined(),
                    |s, _| {
                        if let Some(w) = s.global_data::<Window>() {
                            w.timer_nesting.set(0);
                        }
                    },
                    |_, _| {},
                )?;
                let f = a.get(0).as_object().ok_or(JsError::ContextDestroyed)?;
                let args: Vec<Value<'_>> = a.iter().skip(1).collect();
                f.call(None, &args)?;
                Ok(s.undefined())
            })?;
            *w.nested_timer_call.borrow_mut() = Some(Persistent::new(scope, call.value()));
            call
        }
    };
    let mut call_args = Vec::with_capacity(args.len() + 1);
    call_args.push(f.value());
    call_args.extend_from_slice(args);
    call.call(None, &call_args)?;
    Ok(())
}

/// Queues `cb` for the next animation frame. Every callback queued before a
/// frame runs in it, in order, with the same timestamp; callbacks queued while
/// a frame runs wait for the next one.
fn request_animation_frame<'s>(s: &Scope<'s>, w: &WindowData, cb: Persistent) -> JsResult<Value<'s>> {
    if w.target.page.scripting_disabled() {
        return Ok(s.number(0.0));
    }
    let handle = w.next_frame_handle.get();
    w.next_frame_handle.set(handle.wrapping_add(1).max(1));
    let mut frame = w.animation.borrow_mut();
    let depth = frame.running.map_or(0, |d| d.saturating_add(1));
    let attribution = pyro_runtime::ambient();
    let initiator_url = pyro_webapi::resource_timing::current_initiator_url(Some(s));
    let callback_loc = pyro_webapi::perf::script::capture_callback_location(&w.target.page, s);
    frame.callbacks.insert(handle, RafEntry { cb, depth, attribution, initiator_url, callback_loc });
    frame.order.push(handle);
    schedule_animation_frame(s, w, &mut frame);
    Ok(s.number(handle as f64))
}

fn schedule_animation_frame(s: &Scope<'_>, w: &WindowData, frame: &mut AnimationFrame) {
    schedule_animation_frame_inner(s, w, frame, false);
}

fn root_animation_realm(w: &WindowData) -> Option<Realm> {
    let key = w.frame_key()?;
    key.child?;
    let host = w.frame_host()?;
    let root = crate::FrameKey { page: key.page, child: None };
    let realm = host.with_frame(root, |f| f.main_realm().cloned()).flatten()?;
    (!realm.is_deferred() && !realm.is_disposed()).then_some(realm)
}

fn any_child_has_animation_callbacks(w: &WindowData) -> bool {
    let (Some(host), Some(self_key)) = (w.frame_host(), w.frame_key()) else { return false };
    let mut stack = vec![self_key];
    while let Some(key) = stack.pop() {
        if key != self_key {
            if let Some(realm) = host.with_frame(key, |f| f.main_realm().cloned()).flatten() {
                if !realm.is_deferred() && !realm.is_disposed() {
                    if let Ok(scope) = realm.scope() {
                        if let Some(cw) = scope.global_data::<Window>() {
                            if pyro_webapi::lifecycle::reveal_pending(&cw.target.page) {
                                return true;
                            }
                            if let Ok(f) = cw.animation.try_borrow() {
                                if !f.callbacks.is_empty() || !f.native_callbacks.is_empty() {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
        stack.extend(host.child_keys(key));
    }
    false
}

fn schedule_animation_frame_inner(s: &Scope<'_>, w: &WindowData, frame: &mut AnimationFrame, geometry_only: bool) {
    frame.rendering_only = false;
    if let Some(root_realm) = root_animation_realm(w) {
        if let Ok(root_scope) = root_realm.scope() {
            if let Some(rw) = root_scope.global_data::<Window>() {
                if !rw.target.page.is_prerendering() && !rw.target.page.is_disposed() {
                    if let Ok(mut root_frame) = rw.animation.try_borrow_mut() {
                        schedule_animation_frame_inner(&root_scope, rw, &mut root_frame, geometry_only);
                        return;
                    }
                }
            }
        }
    }
    if frame.timer.is_none() {
        // Timers must not keep a disposed realm alive: hold it weakly.
        let realm_weak = s.realm().downgrade();
        let run = move |browser: &mut Browser| {
            let Some(realm) = realm_weak.upgrade() else { return };
            let Ok(scope) = realm.scope() else { return };
            run_animation_frame(&scope, browser);
        };
        // Moving animations must advance their layout sample between callbacks,
        // including after a client command replenishes the eager-frame budget.
        // Native actionability frames only sample box geometry, so paint-only
        // animations (like `animate-pulse` opacity) do not block eager frames.
        let animation_interval = if geometry_only {
            w.target.page.geometry_animation_frame_interval()
        } else {
            w.target.page.moving_animation_frame_interval()
        };
        frame.timer = Some(if animation_interval.is_none() && take_eager_frame() {
            let realm_weak = s.realm().downgrade();
            frame.backup = Some(w.sched.set_frame_timer(Duration::from_millis(FRAME_MS), true, move |browser: &mut Browser| {
                let Some(realm) = realm_weak.upgrade() else { return };
                let Ok(scope) = realm.scope() else { return };
                run_animation_frame(&scope, browser);
            }));
            w.sched.set_idle_timer(true, run)
        } else {
            // A frame timer: once due the frame runs before the tasks and timers that are
            // waiting, however many, so a page that keeps its thread busy (timers always
            // behind) renders on time and a client waiting for frames (a click's "stable for
            // two frames" check) is not held behind every round of the page's backlog.
            w.sched.set_frame_timer(animation_interval.unwrap_or(Duration::from_millis(FRAME_MS)), true, run)
        });
    }
}

/// A native actionability observer of the next real rendering update.
pub fn request_native_frame(realm: &Realm) -> JsResult<Rc<Cell<bool>>> {
    let scope = realm.scope()?;
    let window = scope.global_data::<Window>().ok_or_else(|| JsError::Type("page has no Window".into()))?;
    let ready = Rc::new(Cell::new(false));
    let mut frame = window.animation.borrow_mut();
    frame.native_callbacks.push(ready.clone());
    schedule_animation_frame_inner(&scope, window, &mut frame, true);
    Ok(ready)
}

/// Runs an animation frame of the realm's window soon, for native work done
/// in it (`requestVideoFrameCallback`).
pub(crate) fn request_frame(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    let Some(window) = scope.global_data::<Window>() else { return };
    let mut frame = window.animation.borrow_mut();
    schedule_animation_frame(&scope, window, &mut frame);
}

/// Whether an `requestAnimationFrame` callback of the realm's window waits for its next frame.
pub(crate) fn animation_frame_pending(realm: &Realm) -> bool {
    if realm.is_deferred() {
        return false;
    }
    let Ok(scope) = realm.scope() else { return false };
    let Some(w) = scope.global_data::<Window>() else { return false };
    w.animation.try_borrow().is_ok_and(|frame| !frame.callbacks.is_empty())
}

/// Asks for the frame a just activated prerender's document had no opportunity for while it
/// prerendered: its animation frame callbacks and `pagereveal`. Nothing for a document with
/// neither.
pub(crate) fn resume_frames(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    let Some(window) = scope.global_data::<Window>() else { return };
    let mut frame = window.animation.borrow_mut();
    let wanted = !(frame.callbacks.is_empty() && frame.native_callbacks.is_empty()) || pyro_webapi::lifecycle::reveal_pending(&window.target.page);
    if wanted {
        schedule_animation_frame(&scope, window, &mut frame);
    }
}

/// Runs a rendering update of the realm's window soon for the performance-entry modules
/// (`pyro_webapi::perf::timeline::request_rendering`): a plain frame timer, never one of the
/// client-activity eager frames, and none when a frame is already waiting.
pub(crate) fn request_rendering_frame(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    let Some(w) = scope.global_data::<Window>() else { return };
    if let Some(root_realm) = root_animation_realm(w) {
        request_rendering_frame(&root_realm);
        return;
    }
    let mut frame = w.animation.borrow_mut();
    if frame.timer.is_some() {
        return;
    }
    frame.rendering_only = true;
    let realm_weak = realm.downgrade();
    frame.timer = Some(w.sched.set_frame_timer(Duration::from_millis(FRAME_MS), true, move |browser: &mut Browser| {
        let Some(realm) = realm_weak.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        run_animation_frame(&scope, browser);
    }));
}

/// Forgets the frame's timers (the one that fired, and the other of an eager frame's pair).
fn clear_frame_timers(w: &WindowData) {
    let mut frame = w.animation.borrow_mut();
    for id in [frame.timer.take(), frame.backup.take()].into_iter().flatten() {
        w.sched.clear_timer(id);
    }
}

/// The NavigationActivation of a cross-document navigation of this realm's document to `url`
/// (navigation.js `activation`), for its `pageswap` event; `ty` is its navigation type.
pub(crate) fn navigation_activation(scope: &Scope<'_>, ty: &str, url: &str) -> Option<Persistent> {
    let w = scope.global_data::<Window>()?;
    let make = crate::nav::navigation_module(scope, &w.nav).ok()?.get("activation").ok()?.as_object()?;
    match make.call(None, &[scope.string(ty), scope.string(url)]) {
        Ok(activation) => Some(Persistent::new(scope, activation)),
        Err(e) => {
            scope.report_exception(&e);
            None
        }
    }
}

/// The frame runs as soon as rendering is no longer blocked (a render-blocking element, or a view
/// transition's rendering suppression): its timers are dropped, the callbacks stay queued.
fn defer_frame_until_unblocked(scope: &Scope<'_>, w: &WindowData) {
    clear_frame_timers(w);
    if std::mem::replace(&mut w.animation.borrow_mut().deferred, true) {
        return;
    }
    let realm_weak = scope.realm().downgrade();
    w.target.page.when_render_unblocked(Box::new(move || {
        let Some(realm) = realm_weak.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        let Some(w) = scope.global_data::<Window>() else { return };
        let mut frame = w.animation.borrow_mut();
        frame.deferred = false;
        // (A smooth scroll that was running when rendering blocked needs a frame too, though
        // no callback asks for one: it would stall otherwise.)
        if frame.timer.is_none()
            && (!(frame.callbacks.is_empty() && frame.native_callbacks.is_empty())
                || any_child_has_animation_callbacks(w)
                || pyro_webapi::smooth_scroll::running(&w.target.page)
                || w.target.page.timeline().wants_rendering())
        {
            let realm_weak = realm.downgrade();
            frame.timer = Some(w.sched.set_timer(Duration::ZERO, false, true, move |browser: &mut Browser| {
                let Some(realm) = realm_weak.upgrade() else { return };
                let Ok(scope) = realm.scope() else { return };
                run_animation_frame(&scope, browser);
            }));
        }
    }));
}

/// Frees the old view transition state a document was handed if it is not revealed within the wait
/// (`view_transition::INBOUND_WAIT`, 4 s): a document that never reveals (render-blocked for good)
/// must not hold the old document's images. The next commit in its frame frees them too (the
/// document goes). The timer does not keep the loop alive.
pub(crate) fn expire_inbound_transition(realm: &Realm, page: &Rc<pyro_webapi::PageDom>) {
    let Ok(scope) = realm.scope() else { return };
    let Some(w) = scope.global_data::<Window>() else { return };
    let weak = Rc::downgrade(page);
    w.sched.set_timer(Duration::from_secs(4), false, false, move |_: &mut Browser| {
        if let Some(page) = weak.upgrade() {
            page.drop_inbound_transition();
        }
    });
}

/// The rendering update that follows a `pageswap`: the window's pending animation frame callbacks
/// run now, before the old state of an outbound view transition is captured (a document with
/// none costs one check).
pub(crate) fn flush_frame_callbacks(scope: &Scope<'_>, browser: &Browser) {
    let Some(w) = scope.global_data::<Window>() else { return };
    if w.animation.borrow().callbacks.is_empty() {
        return;
    }
    run_animation_frame(scope, browser);
}

/// HTML "prerendering": a document that is prerendering has no rendering opportunity, so its
/// animation frame callbacks wait (and `pagereveal` does not fire) until it is activated, when
/// the embedder asks for the frame they need ([`resume_frames`]).
fn run_animation_frame(scope: &Scope<'_>, browser: &Browser) {
    let Some(w) = scope.global_data::<Window>() else { return };
    if w.target.page.is_prerendering() {
        clear_frame_timers(w);
        return;
    }
    // A render-blocked document (a pending render-blocking stylesheet or
    // script, an unresolved `<link rel=expect>`) has no rendering
    // opportunity: the frame runs as soon as rendering is unblocked.
    if w.target.page.render_blocked() {
        defer_frame_until_unblocked(scope, w);
        return;
    }
    // The rendering update starts here (long animation frames' `renderStart`).
    let frame_start_instant = std::time::Instant::now();
    let render_start = if pyro_webapi::perf::FRAME_STAGE_TIMES { w.now_ms() } else { 0.0 };
    // The update's timestamp: the `requestAnimationFrame` callbacks' time and the document
    // timeline's current time for everything this frame does (Web Animations 1, "update
    // animations and send events"). Taken first, so that the animation update below, which
    // reads the timeline, cannot cache an earlier clock reading than the callbacks get.
    let now_ms = w.now_ms();
    w.target.page.clear_pre_paint_snapshot();
    w.target.page.set_timeline_time(now_ms);
    // HTML "update the rendering": a document's first rendering update reveals it (`pagereveal`),
    // then autofocus candidates flush before the scroll steps.
    pyro_webapi::input::flush_move_hover(&w.target.page);
    pyro_webapi::lifecycle::reveal(&w.target.page, scope);
    // (Not while a script-blocking style sheet is pending: step 1 of "flush autofocus candidates";
    // `Browser::stylesheets_changed` asks for the frame that flushes them once it is gone.)
    if !w.frame_key().is_some_and(|key| browser.stylesheets_block_scripts(key)) {
        pyro_webapi::lifecycle::flush_autofocus_candidates(&w.target.page);
    }
    // Sync child frame viewports before Step 8 (resize steps) so iframe dimension changes are
    // reflected in resize and Step 10 media query evaluations during this rendering update.
    // HTML "update the rendering" Step 1: documents are ordered parent-before-child and
    // containers in DOM tree order (`ordered_document_tree_child_keys` sorts via `compare_document_position`).
    let mut frame_tree_extra = Vec::new();
    let mut tree_realms: Vec<(crate::FrameKey, Rc<pyro_webapi::PageDom>, Option<Realm>)> = Vec::new();
    if let (Some(host), Some(self_key)) = (w.frame_host(), w.frame_key()) {
        if self_key.child.is_none() {
            let mut stack = vec![self_key];
            while let Some(key) = stack.pop() {
                if key != self_key {
                    if let Some(dom) = host.page_dom(key) {
                        frame_tree_extra.push(dom.clone());
                        let realm = host
                            .frame(key)
                            .and_then(|f| f.realms.into_iter().find(|r| r.world.is_none()).map(|r| r.realm))
                            .filter(|r| !r.is_deferred() && !r.is_disposed());
                        tree_realms.push((key, dom, realm));
                    }
                }
                let mut children = host.ordered_document_tree_child_keys(key);
                for all_child in host.child_keys(key) {
                    if !children.contains(&all_child) {
                        children.push(all_child);
                    }
                }
                children.reverse();
                stack.extend(children);
            }
        }
    }
    for (child_key, frame, realm) in &tree_realms {
        if frame.render_blocked() {
            continue;
        }
        if let Some(cs) = realm.as_ref().and_then(|r| r.scope().ok()) {
            pyro_webapi::lifecycle::reveal(frame, &cs);
            if !browser.stylesheets_block_scripts(*child_key) {
                pyro_webapi::lifecycle::flush_autofocus_candidates(frame);
            }
        }
    }
    w.target.page.sync_frame_viewport();
    for frame in &frame_tree_extra {
        frame.set_timeline_time(now_ms);
        frame.sync_frame_viewport();
    }
    // The resize steps: child frames resized since the last update (an autofocus listener may
    // have resized one) fire `resize` before the animation frame callbacks.
    pyro_webapi::PageDom::run_pending_frame_resizes();
    // The scroll steps: the initial snap, running smooth scrolls advance a frame (CSSOM View
    // § 4.1), then the scroll and snap events.
    // (A rendering update that only the performance entries asked for, after a change made a
    // moment ago, leaves the `scroll` events script queued to their own frame-paced delivery:
    // Chromium's next frame after a scroll is not the one a paint scan happened to schedule
    // earlier, and a client that scrolls and clicks at once must not see the event first.)
    let rendering_only = std::mem::take(&mut w.animation.borrow_mut().rendering_only);
    // HTML "update the rendering" Step 9: run scroll steps for every document in the frame tree
    // before Step 10 evaluates media queries across documents.
    pyro_webapi::layout_api::run_frame_scroll_steps(&w.target.page, !rendering_only);
    for frame in &frame_tree_extra {
        pyro_webapi::layout_api::run_frame_scroll_steps(frame, !rendering_only);
    }
    // HTML "update the rendering" Step 10: evaluate media queries and report changes,
    // after Step 9 scroll steps and before Step 11 animations.
    pyro_webapi::PageDom::run_pending_media_queries();
    w.target.page.flush_media_query_changes();
    for frame in &frame_tree_extra {
        frame.flush_media_query_changes();
    }
    w.target.page.process_container_queries();
    for frame in &frame_tree_extra {
        frame.process_container_queries();
    }
    pyro_webapi::input::flush_hover_update(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::input::flush_hover_update(frame);
    }
    pyro_webapi::popover::check_select_picker_appearances(&w.target.page);
    // pyro: the frame determines `content-visibility: auto` relevance anew (CSS Contain 2 § 4.1).
    pyro_webapi::layout_api::content_visibility_frame(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::layout_api::content_visibility_frame(frame);
    }
    // The style update of the frame before this one, when the document changed since and none
    // ran yet (the first frame after a load, whose update is a task of its own that this
    // frame's timer can beat): the styles a callback of this frame changes then have their
    // before-change values, and the change starts its transitions. A browser has rendered
    // the document before its first animation frame callback runs. One flag and stamp check
    // for a document that neither animates nor transitions, or did not change.
    w.target.page.update_animations_pre_raf();
    for frame in &frame_tree_extra {
        frame.update_animations_pre_raf();
    }
    // HTML "update the rendering" Step 11: update WAAPI animations that finished and drain their
    // promise reactions before Step 14 animation frame callbacks are snapshotted.
    pyro_webapi::animations::flush_due_finished(scope, &w.target.page);
    pyro_webapi::animations::tick_worklet_animations(scope, &w.target.page);
    for (_, frame, realm) in &tree_realms {
        if let Some(cs) = realm.as_ref().and_then(|r| r.scope().ok()) {
            pyro_webapi::animations::flush_due_finished(&cs, frame);
            pyro_webapi::animations::tick_worklet_animations(&cs, frame);
        }
    }
    // pyro: the `contentvisibilityautostatechange` events of the relevance the frame determined,
    // before its callbacks (CSS Contain 2 § 4.1; none, and no layout, without a listener).
    pyro_webapi::layout_api::content_visibility_events(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::layout_api::content_visibility_events(frame);
    }
    pyro_webapi::fullscreen::flush_pending_events();
    clear_frame_timers(w);
    // HTML video frame callbacks run before the animation frame callbacks, and an animation frame
    // callback they request runs in this same frame (with the same time).
    pyro_webapi::media::run_video_frame_callbacks(&w.target.page, now_ms);
    for frame in &frame_tree_extra {
        pyro_webapi::media::run_video_frame_callbacks(frame, now_ms);
    }
    // Snapshot every document's queued animation frame callbacks before invoking any callback,
    // so a parent callback requesting a frame on a child schedules for the *next* rendering update.
    let (root_handles, root_native): (Vec<u32>, _) = {
        let mut frame = w.animation.borrow_mut();
        (std::mem::take(&mut frame.order), std::mem::take(&mut frame.native_callbacks))
    };
    let mut child_queues: Vec<(Realm, Vec<u32>, Vec<Rc<Cell<bool>>>)> = Vec::new();
    for (_, _, realm) in &tree_realms {
        if let Some(realm) = realm {
            if let Ok(cs) = realm.scope() {
                if let Some(cw) = cs.global_data::<Window>() {
                    clear_frame_timers(cw);
                    let mut cf = cw.animation.borrow_mut();
                    let hs = std::mem::take(&mut cf.order);
                    let nat = std::mem::take(&mut cf.native_callbacks);
                    if !hs.is_empty() || !nat.is_empty() {
                        child_queues.push((realm.clone(), hs, nat));
                    }
                }
            }
        }
    }
    let run_window_callbacks = |win_scope: &Scope<'_>, win_data: &WindowData, handles: Vec<u32>, native: Vec<Rc<Cell<bool>>>| -> bool {
        let now = win_scope.number(now_ms);
        let mut suppressed = false;
        let outer_attribution = pyro_runtime::ambient();
        for (idx, &handle) in handles.iter().enumerate() {
            // A callback that began a view transition's rendering suppression (the update callback runs
            // after its old state was captured, at the start of this frame's callbacks): the callbacks
            // after it stay queued for the first frame after the suppression.
            if win_data.target.page.view_transition_suppressed() {
                let mut frame = win_data.animation.borrow_mut();
                let mut rest = handles[idx..].to_vec();
                rest.extend(frame.order.drain(..));
                frame.order = rest;
                suppressed = true;
                break;
            }
            // A callback may cancel a later one of the same frame.
            let Some(entry) = ({
                let mut frame = win_data.animation.borrow_mut();
                let entry = frame.callbacks.remove(&handle);
                if let Some(ref e) = entry {
                    frame.running = Some(e.depth);
                }
                entry
            }) else {
                continue;
            };
            let RafEntry { cb, attribution, initiator_url, callback_loc, .. } = entry;
            let Some(f) = cb.get(win_scope).as_object() else { continue };
            // The callback (and the microtasks its return runs) descends from what requested it.
            pyro_runtime::set_ambient(attribution);
            let called = pyro_webapi::resource_timing::with_initiator_url(initiator_url, || {
                let span = pyro_webapi::perf::script::ScriptSpan::begin_with_location(
                    &win_data.target.page,
                    win_scope,
                    pyro_webapi::perf::script::ScriptKind::UserCallback,
                    pyro_webapi::perf::script::Invoker::Fixed("FrameRequestCallback"),
                    Some(f),
                    callback_loc,
                );
                let called = f.call(None, &[now]);
                drop(span);
                called
            });
            if let Err(e) = called {
                report_in_callback_realm(win_scope, Some(f), &e);
            }
        }
        pyro_runtime::set_ambient(outer_attribution);
        win_data.animation.borrow_mut().running = None;
        for ready in native {
            ready.set(true);
        }
        suppressed
    };
    let suppressed = run_window_callbacks(scope, w, root_handles, root_native);
    for (realm, hs, nat) in child_queues {
        if let Ok(cs) = realm.scope() {
            if let Some(cw) = cs.global_data::<Window>() {
                let _ = run_window_callbacks(&cs, cw, hs, nat);
            }
        }
    }
    if suppressed {
        defer_frame_until_unblocked(scope, w);
    }
    // Style and layout of the frame start after its callbacks (long animation frames'
    // `styleAndLayoutStart`).
    let style_and_layout_start = if pyro_webapi::perf::FRAME_STAGE_TIMES { w.now_ms() } else { now_ms };
    let (render_style_0, render_layout_0) = if pyro_webapi::perf::FRAME_STAGE_TIMES {
        pyro_dom::layout::sync_style_and_layout_micros()
    } else {
        (0, 0)
    };
    // The frame's style update: what its callbacks changed starts transitions
    // and animations now (the next frame's callbacks see them running).
    w.target.page.update_animations();
    for frame in &frame_tree_extra {
        frame.update_animations();
    }
    if pyro_webapi::perf::FRAME_STAGE_TIMES {
        if let Ok(dom) = w.target.page.dom.try_borrow() {
            if let Some(layout) = w.target.page.try_layout() {
                let _ = layout.synced_geometry_source(&dom);
            }
        }
    }
    // pyro: the frame's ResizeObserver step: last remembered sizes (CSS Sizing 4 § 5.1) are
    // recorded after its callbacks, on the layout they leave (WPT css-sizing
    // `contain-intrinsic-size/auto-006`: two frames, then skipping uses the size).
    pyro_webapi::layout_api::record_remembered_sizes(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::layout_api::record_remembered_sizes(frame);
    }
    // HTML "update the rendering": the ResizeObserver step, after the callbacks' and the style
    // update's changes (no work without an observer, or when the layout did not change).
    pyro_webapi::resize_observer::rendering_step(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::resize_observer::rendering_step(frame);
    }
    // HTML "update the rendering": the focus fixup rule runs after ResizeObserver.
    pyro_webapi::input::run_rendering_focus_fixup(&w.target.page);
    // HTML "update the rendering": update intersection observations after ResizeObserver.
    pyro_webapi::intersection_observer::after_frame(&w.target.page);
    for frame in &frame_tree_extra {
        pyro_webapi::intersection_observer::after_frame(frame);
    }
    // Layout is final from here: the frame's paint time.
    let paint_time = w.now_ms();
    let (style_ms, layout_ms) = if pyro_webapi::perf::FRAME_STAGE_TIMES {
        let (render_style_1, render_layout_1) = pyro_dom::layout::sync_style_and_layout_micros();
        (
            render_style_1.saturating_sub(render_style_0) as f64 / 1000.0,
            render_layout_1.saturating_sub(render_layout_0) as f64 / 1000.0,
        )
    } else {
        (0.0, 0.0)
    };
    // HTML-in-Canvas: the `paint` events of `<canvas content=drawable>` (none without one).
    let captured_pre_paint = pyro_webapi::html_in_canvas::has_paint_work(&w.target.page);
    if captured_pre_paint {
        let frame_base = w
            .frame_key()
            .and_then(|key| browser.doc(key))
            .map(|d| d.main_frame.base_url.clone())
            .unwrap_or_default();
        w.target.page.capture_pre_paint_snapshot(&frame_base);
    }
    for frame in frame_tree_extra.iter().rev() {
        pyro_webapi::html_in_canvas::run_paint_step(frame);
    }
    pyro_webapi::html_in_canvas::run_paint_step(&w.target.page);
    if captured_pre_paint {
        w.target.page.finish_pre_paint_snapshot();
    }
    w.target.page.sync_frame_resources();
    for frame in &frame_tree_extra {
        frame.sync_frame_resources();
    }
    // The performance-entry modules (`pyro_webapi::perf`): the end of the update is its
    // presentation. A presentation is later than its paint by at least one tick of the clock.
    // Both clock reads are on the 0.1 ms grid of `performance.now()`, and a presentation must be
    // later than its paint but never later than a `performance.now()` read after it (tests assert
    // `renderTime <= performance.now()`). When the whole update fits one tick, wait out the rest
    // of that tick (under 100 us) instead of inventing a time ahead of the clock: `paint_time +
    // 0.1` is also off the grid by float error (31.8 + 0.1 = 31.900000000000002 > 31.9). A
    // frozen page clock (virtual time policy) never moves: the bounded wait then falls back to
    // the next grid value.
    let mut presented = w.now_ms();
    let needs_tick = presented <= paint_time
        && (pyro_webapi::perf::needs_presentation_tick(&w.target.page)
            || tree_realms.iter().any(|(_, frame, _)| pyro_webapi::perf::needs_presentation_tick(frame)));
    if needs_tick {
        // A frozen page clock (virtual time policy) never moves: skip the spin-wait completely.
        if !crate::clock::frozen() {
            let waited_from = std::time::Instant::now();
            while presented <= paint_time && waited_from.elapsed() < std::time::Duration::from_micros(110) {
                std::hint::spin_loop();
                presented = w.now_ms();
            }
        }
        if presented <= paint_time {
            presented = ((paint_time * 10.0).round() + 1.0) / 10.0;
        }
    }
    let render_start = if pyro_webapi::perf::FRAME_STAGE_TIMES { render_start } else { now_ms };
    let root_at_anchor = w.nav.time_at(frame_start_instant);
    if pyro_webapi::perf::loaf::ENABLED {
        if let Some(host) = w.frame_host() {
            for (child_key, child_frame, _) in &tree_realms {
                let Some(child_at_anchor) = browser.doc(*child_key).map(|d| d.nav.time_at(frame_start_instant)) else {
                    continue;
                };
                for anc_key in host.same_origin_ancestor_keys(*child_key) {
                    let Some(anc_dom) = host.page_dom(anc_key) else { continue };
                    let Some(anc_at_anchor) = browser.doc(anc_key).map(|d| d.nav.time_at(frame_start_instant)) else {
                        continue;
                    };
                    pyro_webapi::perf::loaf::merge_descendant_user_timing(&anc_dom, child_frame, anc_at_anchor - child_at_anchor);
                }
            }
        }
    }
    let root_frame = pyro_webapi::perf::FrameInfo {
        start: now_ms,
        paint_time,
        presented,
        render_start,
        style_and_layout_start,
        style_ms,
        layout_ms,
    };
    pyro_webapi::perf::rendering_update(&w.target.page, &root_frame);
    for (child_key, frame, _) in &tree_realms {
        let offset = browser
            .doc(*child_key)
            .map_or(0.0, |d| d.nav.time_at(frame_start_instant) - root_at_anchor);
        let child_frame = pyro_webapi::perf::FrameInfo {
            start: (root_frame.start + offset).max(0.0),
            paint_time: (root_frame.paint_time + offset).max(0.0),
            presented: (root_frame.presented + offset).max(0.0),
            render_start: (root_frame.render_start + offset).max(0.0),
            style_and_layout_start: (root_frame.style_and_layout_start + offset).max(0.0),
            style_ms,
            layout_ms,
        };
        pyro_webapi::perf::rendering_update(frame, &child_frame);
        pyro_webapi::smooth_scroll::request_frames(frame);
    }
    if pyro_webapi::perf::loaf::ENABLED && paint_time - render_start > pyro_webapi::perf::LONG_TASK_MS {
        if let Some(host) = w.frame_host() {
            if let Some(key) = w.frame_key().filter(|k| k.child.is_some()) {
                let frame_end_instant = std::time::Instant::now();
                for anc in host.same_origin_ancestor_keys(key) {
                    let Some(dom) = host.page_dom(anc) else { continue };
                    let Some(nav) = browser.doc(anc).map(|state| state.nav.clone()) else { continue };
                    let task = pyro_webapi::perf::TaskInfo {
                        start: nav.time_at(frame_start_instant),
                        end: nav.time_at(frame_end_instant),
                        depth: 1,
                        nested_ms: 0.0,
                    };
                    pyro_webapi::perf::loaf::on_descendant_task(&dom, &task);
                }
            }
        }
    }
    // pyro: a smooth scroll still running asks for the next frame (its frame timers were cleared
    // above).
    pyro_webapi::smooth_scroll::request_frames(&w.target.page);
}

fn clear_timer<'s>(s: &Scope<'s>, w: &WindowData, a: Args<'s>) -> JsResult<Value<'s>> {
    let n = a.get(0).to_number()?;
    if n.is_finite() && n >= 1.0 && n <= u32::MAX as f64 {
        let handle = n as u32;
        if let Some(entry) = w.timers.borrow_mut().remove(&handle) {
            w.sched.clear_timer(entry.id);
        }
        w.paused_timers.borrow_mut().retain(|p| p.handle != handle);
    }
    Ok(s.undefined())
}

/// `cancelAnimationFrame(handle)`: animation frame handles are their own sequence, so only an
/// animation frame callback is cancelled (and `clearTimeout` never cancels one).
fn cancel_animation_frame<'s>(s: &Scope<'s>, w: &WindowData, a: Args<'s>) -> JsResult<Value<'s>> {
    let n = a.get(0).to_number()?;
    if n.is_finite() && n >= 1.0 && n <= u32::MAX as f64 {
        let handle = n as u32;
        let mut frame = w.animation.borrow_mut();
        if frame.callbacks.remove(&handle).is_some()
            && frame.callbacks.is_empty()
            && frame.native_callbacks.is_empty()
        {
            frame.order.clear();
            for id in [frame.timer.take(), frame.backup.take()].into_iter().flatten() {
                w.sched.clear_timer(id);
            }
        }
    }
    Ok(s.undefined())
}

pub(crate) fn suspend_timers(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    if let Some(w) = scope.global_data::<Window>() {
        let now = crate::clock::now();
        let mut paused = w.paused_timers.borrow_mut();
        for (handle, entry) in w.timers.borrow_mut().drain() {
            w.sched.clear_timer(entry.id);
            let remaining = entry
                .due
                .map_or_else(|| Duration::from_millis(entry.timer.delay_ms), |d| d.saturating_duration_since(now));
            paused.push(PausedTimer { handle, remaining, timer: entry.timer, level: entry.level });
        }
        clear_frame_timers(w);
    }
}

pub(crate) fn resume_timers(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    if let Some(w) = scope.global_data::<Window>() {
        let now = crate::clock::now();
        let paused: Vec<PausedTimer> = std::mem::take(&mut *w.paused_timers.borrow_mut());
        let mut timers = w.timers.borrow_mut();
        for mut p in paused {
            if !p.timer.repeat {
                Rc::make_mut(&mut p.timer).delay_ms = p.remaining.as_millis() as u64;
            }
            let id = arm_timer(realm.downgrade(), w, Rc::clone(&p.timer), p.level, p.remaining);
            let due = (!p.timer.repeat).then(|| now + p.remaining);
            timers.insert(p.handle, TimerEntry { id, due, timer: p.timer, level: p.level });
        }
    }
}

/// Cancels every pending timer of a realm's window (navigation/teardown).
pub(crate) fn cancel_timers(realm: &Realm) {
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    if let Some(w) = scope.global_data::<Window>() {
        for (_, entry) in w.timers.borrow_mut().drain() {
            w.sched.clear_timer(entry.id);
        }
        w.paused_timers.borrow_mut().clear();
        let mut frame = w.animation.borrow_mut();
        frame.callbacks.clear();
        frame.order.clear();
        for ready in frame.native_callbacks.drain(..) {
            ready.set(true);
        }
        for id in [frame.timer.take(), frame.backup.take()].into_iter().flatten() {
            w.sched.clear_timer(id);
        }
        drop(frame);
        idle::cancel_all(w);
    }
}

/// Drops what the window of a lingering realm (`Realm::linger`) roots in its
/// own realm, besides its timers: the frame index definer, idle.js, the
/// nested timer caller and its User Timing entries. Each would keep the
/// realm's global alive from the global's own payload, which the collector
/// cannot see through.
pub(crate) fn release_roots(realm: &Realm) {
    // A deferred realm was never made: entering it would make it now.
    if realm.is_deferred() {
        return;
    }
    cancel_timers(realm);
    let Ok(scope) = realm.scope() else { return };
    if let Some(w) = scope.global_data::<Window>() {
        drop(w.frame_definer.borrow_mut().take());
        drop(w.idle_module.borrow_mut().take());
        drop(w.nested_timer_call.borrow_mut().take());
        // (User Timing's marks and measures, `PerformanceData::release_user_timing`.)
        if let Some(performance) = w.performance.get().and_then(|identity| scope.lookup_identity(identity)) {
            if let Some(data) = scope.unwrap::<Performance>(performance.value()) {
                data.release_user_timing();
            }
        }
    }
}

/// Keeps `define`, the step defining a frame index getter on the global
/// (pyro-webapi's install.js `accessor`, which captured the descriptor
/// intrinsic before page init scripts can replace it).
pub(crate) fn init_frame_indices(scope: &pyro_js::Scope<'_>, define: pyro_js::Value<'_>) -> JsResult<()> {
    let w = scope.global_data::<Window>().ok_or(JsError::ContextDestroyed)?;
    *w.frame_definer.borrow_mut() = Some(Persistent::new(scope, define));
    Ok(())
}
pub(crate) fn refresh_frame_indices(
    realm: &Realm,
    host: &Rc<crate::frames::FrameHost>,
    key: crate::frames::FrameKey,
) -> JsResult<()> {
    let scope = realm.scope()?;
    let w = scope.global_data::<Window>().ok_or(JsError::ContextDestroyed)?;
    let count = host.document_tree_child_count(key);
    let old = w.frame_index_count.replace(count);
    if count == old {
        return Ok(());
    }
    let Some(define) = w.frame_definer.borrow().clone() else { return Ok(()) };
    for i in count..old {
        scope.global().delete(&i.to_string())?;
    }
    if old < count {
        let define_obj = define.get(&scope).as_object().ok_or(JsError::ContextDestroyed)?;
        let global = scope.global().value();
        for i in old..count {
            let host = Rc::downgrade(host);
            let get = scope.function("get frame", move |s, this, _| {
                if let Some(obj) = this.as_object() {
                    if s.is_cross_origin_window_proxy(obj) {
                        return Err(JsError::dom("SecurityError", "Blocked a frame from accessing a cross-origin frame."));
                    }
                }
                let Some(host) = host.upgrade() else { return Ok(s.undefined()) };
                let Some(target) = host.document_tree_child_keys(key).get(i).copied() else { return Ok(s.undefined()) };
                host.window_value_for_incumbent(s, key, target)
            })?;
            define_obj.call(None, &[global, scope.string(&i.to_string()), get.value()])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod pending_work_tests {
    use super::*;
    use crate::{BrowserThread, PageId};

    fn eval(t: &BrowserThread, page: PageId, src: &str) {
        let realm = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone();
        let s = realm.scope().unwrap();
        s.eval(src, Some("test.js"), 1).unwrap();
    }

    fn pending_timers(t: &BrowserThread, page: PageId, at: Instant) -> usize {
        let realm = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone();
        let s = realm.scope().unwrap();
        s.global_data::<Window>().unwrap().pending_work(at).0
    }

    #[test]
    fn pending_work_excludes_originally_long_timers_and_deep_polling_chains() {
        let mut t = BrowserThread::new().unwrap();
        let page = t.browser.create_page().unwrap();

        // A timer scheduled with delay_ms > 50 ms must not count even in its final 50 ms.
        eval(&t, page, "setTimeout(() => {}, 200);");
        let now = crate::clock::now();
        assert_eq!(pending_timers(&t, page, now), 0);
        assert_eq!(
            pending_timers(&t, page, now + Duration::from_millis(180)),
            0,
            "originally-long timer must remain excluded in its final 50 ms"
        );

        // A recursive timer chain counts up to TIMER_NESTING_LIMIT (5) and is excluded past it.
        eval(
            &t,
            page,
            "window.levelTicks = 0; function tick() { levelTicks++; if (levelTicks < 7) setTimeout(tick, 10); } setTimeout(tick, 10);",
        );
        assert_eq!(pending_timers(&t, page, crate::clock::now()), 1, "level 1 counts");

        // Advance until tick 5 has run and scheduled tick 6 (level 6 > TIMER_NESTING_LIMIT).
        let r = t.run_until(Some(Instant::now() + Duration::from_secs(2)), |b| {
            let realm = b.page(page).unwrap().main_frame.main_realm().unwrap().clone();
            let s = realm.scope().unwrap();
            s.eval("window.levelTicks >= 5", Some("test.js"), 1).unwrap().to_string().unwrap() == "true"
        });
        assert_eq!(r, pyro_runtime::RunOutcome::Done);
        assert_eq!(
            pending_timers(&t, page, crate::clock::now()),
            0,
            "timer chain past TIMER_NESTING_LIMIT must not count as pending settle work"
        );
    }
}
