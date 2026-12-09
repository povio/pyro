//! The Performance Timeline's entries and User Timing, shared by a Window's
//! `performance` (pyro-browser `nav`) and a worker's ([`WorkerPerformance`]).
//!
//! The entry interfaces (`PerformanceEntry`, `PerformanceResourceTiming`,
//! `PerformanceNavigationTiming`, `PerformancePaintTiming`, `PerformanceMark`,
//! `PerformanceMeasure`) wrap a [`PerformanceEntryData`]; a `resource` entry
//! shares its values with the document's buffer (`resource_timing`).
//! [`UserTiming`] is a realm's marks and measures. `PerformanceObserver`
//! (performance_observer.js) is made on a realm's first use of it.
//!
//! A worker's global has its own timeline: [`WorkerPerformance`] reads the
//! worker's `PageDom` (its resource entries: the fetches the worker made)
//! and its own User Timing. Made on the first read of `performance`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Persistent, Scope, Value};

use crate::page::PageDom;
use crate::resource_timing::ResourceEntry;
use crate::server_timing::PerformanceServerTiming;
use crate::target::EventTargetData;

pub struct PerformanceEntryData {
    pub id: u64,
    pub name: String,
    pub entry_type: &'static str,
    pub start: f64,
    pub duration: f64,
    /// `detail` of a mark or measure (a structured clone), null when absent.
    pub detail: Option<Persistent>,
    /// The document's Navigation Timing (`navigation` entries only).
    pub navigation: Option<Box<NavigationValues>>,
    /// Live Navigation Timing source (`navigation` entries only), so cached JS objects
    /// reflect updated `responseEnd`, `duration`, and load milestones.
    pub live_navigation: Option<Rc<dyn Fn() -> NavigationValues>>,
    /// A `resource` entry's values (shared with the document's buffer).
    pub resource: Option<Rc<ResourceEntry>>,
    /// A `paint` entry's `paintTime` (PaintTimingMixin); `None` for other entries.
    pub paint_time: Option<f64>,
    /// A `paint` entry's `presentationTime`; `None` reads as null.
    pub presentation_time: Option<f64>,
    /// `PerformanceBackForwardCacheRestoration.pageshowEventStart` / `pageshowEventEnd`.
    pub pageshow_event_start: f64,
    pub pageshow_event_end: f64,
    /// `PerformanceEntry.navigationId`: the navigation (hard or soft) the entry was made in; 0 is
    /// "absent" (a worker's entries).
    pub navigation_id: u64,
}

thread_local! {
    /// The `navigationId` [`PerformanceEntryData::new`] gives the entries it makes: set by
    /// [`with_navigation_id`] around the wrapping of an entry the timeline queued, so a module's
    /// `TimelineEntry::wrap` needs no knowledge of it. 0 everywhere else.
    static WRAP_NAVIGATION_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Runs `f` with `id` as the `navigationId` of the entries it makes through `PerformanceEntryData::new`.
pub(crate) fn with_navigation_id<R>(id: u64, f: impl FnOnce() -> R) -> R {
    let previous = WRAP_NAVIGATION_ID.with(|c| c.replace(id));
    let result = f();
    WRAP_NAVIGATION_ID.with(|c| c.set(previous));
    result
}

/// The `navigationId` an entry made now in `s`'s realm has: the document's current one; 0 in a
/// worker ("0 indicates the absence of a navigation id").
pub(crate) fn current_navigation_id(s: &Scope<'_>) -> u64 {
    if crate::worker_scope::is_worker(s) {
        return 0;
    }
    crate::target::page_of(s).map_or(0, |page| page.timeline().navigation_id())
}

static NEXT_ENTRY_ID: AtomicU64 = AtomicU64::new(1);

fn next_entry_id() -> u64 {
    NEXT_ENTRY_ID.fetch_add(1, Ordering::Relaxed)
}

impl PerformanceEntryData {
    pub fn new(name: &str, entry_type: &'static str, start: f64, duration: f64) -> PerformanceEntryData {
        PerformanceEntryData {
            id: next_entry_id(),
            name: name.to_owned(),
            entry_type,
            start,
            duration,
            detail: None,
            navigation: None,
            live_navigation: None,
            resource: None,
            paint_time: None,
            presentation_time: None,
            pageshow_event_start: 0.0,
            pageshow_event_end: 0.0,
            navigation_id: WRAP_NAVIGATION_ID.with(|c| c.get()),
        }
    }
    /// Live navigation values when this entry is backed by a document's navigation state.
    pub fn navigation_values(&self) -> Option<Cow<'_, NavigationValues>> {
        if let Some(live) = &self.live_navigation {
            Some(Cow::Owned(live()))
        } else {
            self.navigation.as_deref().map(Cow::Borrowed)
        }
    }
    /// Duration: live `loadEventEnd` for live navigation entries, otherwise `self.duration`.
    pub fn current_duration(&self) -> f64 {
        if let Some(live) = &self.live_navigation {
            live().load_end
        } else {
            self.duration
        }
    }
    /// Runs `f` with the fetch phases: a resource entry's, or the navigation entry's document fetch.
    pub fn with_fetch<R>(&self, f: impl FnOnce(Option<&ResourceEntry>) -> R) -> R {
        if let Some(r) = self.resource.as_deref() {
            f(Some(r))
        } else if let Some(live) = &self.live_navigation {
            let n = live();
            f(n.fetch.as_deref())
        } else {
            f(self.navigation.as_ref().and_then(|n| n.fetch.as_deref()))
        }
    }
    /// The fetch phases: a resource entry's, or the navigation entry's
    /// document fetch.
    pub fn fetch(&self) -> Option<&ResourceEntry> {
        self.resource.as_deref().or_else(|| self.navigation.as_ref()?.fetch.as_deref())
    }
}

/// The wrapper of a `resource` entry: one object per entry and realm while
/// script holds it (identity by the entry's sequence number).
pub fn resource_object<'s>(s: &Scope<'s>, entry: Rc<ResourceEntry>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(KEY_RESOURCE, entry.seq);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    let mut data = PerformanceEntryData::new("", "resource", entry.start, entry.duration());
    data.name = entry.name.clone();
    data.navigation_id = current_navigation_id(s);
    data.resource = Some(entry);
    Ok(s.wrap::<PerformanceResourceTiming>(data, Some(key))?.value())
}

/// Identity key space of `resource` entry wrappers.
const KEY_RESOURCE: u64 = 0x5265_736f_7572_6300;

/// A document's Navigation Timing as its `navigation` entry reports it, in
/// milliseconds since the time origin (the start of the document's fetch);
/// 0 for a step that has not run. `unload_*` time the previous document's
/// unload when it was same-origin (0 otherwise).
#[derive(Clone)]
pub struct NavigationValues {
    pub dom_interactive: f64,
    pub dom_content_loaded_start: f64,
    pub dom_content_loaded_end: f64,
    pub dom_complete: f64,
    pub load_start: f64,
    pub load_end: f64,
    pub nav_type: &'static str,
    pub unload_start: f64,
    pub unload_end: f64,
    /// `activationStart`: when a prerendered document was activated (0 for any other).
    pub activation_start: f64,
    /// The document's fetch (`None`: none, as for a document without one).
    pub fetch: Option<Rc<ResourceEntry>>,
}

impl NavigationValues {
    pub const EMPTY: NavigationValues = NavigationValues {
        dom_interactive: 0.0,
        dom_content_loaded_start: 0.0,
        dom_content_loaded_end: 0.0,
        dom_complete: 0.0,
        load_start: 0.0,
        load_end: 0.0,
        nav_type: "navigate",
        unload_start: 0.0,
        unload_end: 0.0,
        activation_start: 0.0,
        fetch: None,
    };
}

fn entry_json<'s>(s: &Scope<'s>, e: &PerformanceEntryData, detail: bool) -> JsResult<Value<'s>> {
    let o = s.object();
    o.set("id", s.number(e.id as f64))?;
    o.set("name", s.string(&e.name))?;
    o.set("entryType", s.string(e.entry_type))?;
    o.set("startTime", s.number(e.start))?;
    o.set("duration", s.number(e.current_duration()))?;
    o.set("navigationId", s.number(e.navigation_id as f64))?;
    if detail {
        o.set("detail", e.detail.as_ref().map_or(s.null(), |d| d.get(s)))?;
    }
    if e.entry_type == "paint" {
        o.set("paintTime", s.number(e.paint_time.unwrap_or(e.start)))?;
        o.set("presentationTime", e.presentation_time.map_or(s.null(), |t| s.number(t)))?;
    }
    if e.entry_type == "back-forward-cache-restoration" {
        o.set("pageshowEventStart", s.number(e.pageshow_event_start))?;
        o.set("pageshowEventEnd", s.number(e.pageshow_event_end))?;
    }
    let nav = e.navigation_values();
    if nav.is_some() || e.resource.is_some() {
        e.with_fetch(|f| {
            o.set("initiatorType", s.string(initiator_type(e)))?;
            o.set("initiatorUrl", s.string(f.map_or("", |f| &f.initiator_url)))?;
            o.set("deliveryType", s.string(f.map_or("", |f| f.delivery_type)))?;
            o.set("nextHopProtocol", s.string(f.map_or("", |f| f.next_hop_protocol)))?;
            o.set("renderBlockingStatus", s.string(render_blocking_status(e)))?;
            o.set("contentType", s.string(f.map_or("", |f| &f.content_type)))?;
            o.set("contentEncoding", s.string(f.map_or("", |f| f.content_encoding)))?;
            o.set("workerRouterEvaluationStart", s.number(f.map_or(0.0, |f| f.worker_router_evaluation_start)))?;
            o.set("workerCacheLookupStart", s.number(f.map_or(0.0, |f| f.worker_cache_lookup_start)))?;
            o.set("workerMatchedRouterSource", s.string(f.map_or("", |f| f.worker_matched_router_source)))?;
            o.set("workerFinalRouterSource", s.string(f.map_or("", |f| f.worker_final_router_source)))?;
            for (key, value) in RESOURCE_TIMES.iter().chain(&RESOURCE_SIZES) {
                o.set(key, s.number(f.map_or(0.0, value)))?;
            }
            Ok::<_, JsError>(())
        })?;
        o.set("serverTiming", server_metrics(s, e)?)?;
    }
    if let Some(n) = &nav {
        for (key, value) in navigation_fields(n) {
            o.set(key, s.number(value))?;
        }
        o.set("type", s.string(n.nav_type))?;
        o.set("redirectCount", s.number(redirect_count(n)))?;
        o.set("notRestoredReasons", not_restored_reasons_value(s)?)?;
        // The default toJSON operation reads the attribute: the [SameObject] PerformanceTimingConfidence itself
        // (idlharness: "instanceof PerformanceTimingConfidence"); JSON.stringify then calls its own toJSON.
        o.set("confidence", confidence(s)?)?;
    }
    Ok(o.value())
}

fn server_metrics<'s>(s: &Scope<'s>, e: &PerformanceEntryData) -> JsResult<Value<'s>> {
    e.with_fetch(|fetch| {
        let mut values = Vec::new();
        if let Some(fetch) = fetch {
            values.reserve(fetch.server_timing.len());
            for metric in &fetch.server_timing {
                values.push(s.wrap::<PerformanceServerTiming>(metric.clone(), None)?.value());
            }
        }
        s.frozen_array(&values)
    })
}

fn initiator_type(e: &PerformanceEntryData) -> &'static str {
    if e.navigation.is_some() || e.live_navigation.is_some() {
        "navigation"
    } else if let Some(r) = &e.resource {
        r.initiator
    } else {
        ""
    }
}

fn render_blocking_status(e: &PerformanceEntryData) -> &'static str {
    if e.resource.as_ref().is_some_and(|r| r.render_blocking) {
        "blocking"
    } else {
        "non-blocking"
    }
}

pub fn redirect_count(n: &NavigationValues) -> f64 {
    n.fetch.as_ref().map_or(0.0, |f| f64::from(f.redirect_count))
}

pub type FetchValue = fn(&ResourceEntry) -> f64;

/// PerformanceResourceTiming's times (no interim responses: those are 0;
/// `workerStart` is 0 for a fetch no service worker saw).
pub const RESOURCE_TIMES: [(&str, FetchValue); 14] = [
    ("workerStart", |f| f.worker_start),
    ("redirectStart", |f| f.redirect_start),
    ("redirectEnd", |f| f.redirect_end),
    ("fetchStart", |f| f.fetch_start),
    ("domainLookupStart", |f| f.domain_lookup_start),
    ("domainLookupEnd", |f| f.domain_lookup_end),
    ("connectStart", |f| f.connect_start),
    ("connectEnd", |f| f.connect_end),
    ("secureConnectionStart", |f| f.secure_connection_start),
    ("requestStart", |f| f.request_start),
    ("responseStart", |f| f.response_start),
    ("firstInterimResponseStart", |f| f.first_interim_response_start),
    ("finalResponseHeadersStart", |f| f.final_response_headers_start),
    ("responseEnd", |f| f.response_end),
];
/// Sizes and status.
pub const RESOURCE_SIZES: [(&str, FetchValue); 4] = [
    ("transferSize", |f| f.transfer_size as f64),
    ("encodedBodySize", |f| f.encoded_body_size as f64),
    ("decodedBodySize", |f| f.decoded_body_size as f64),
    ("responseStatus", |f| f64::from(f.response_status)),
];

pub fn navigation_fields(n: &NavigationValues) -> [(&'static str, f64); 10] {
    [
        ("unloadEventStart", n.unload_start),
        ("unloadEventEnd", n.unload_end),
        ("domInteractive", n.dom_interactive),
        ("domContentLoadedEventStart", n.dom_content_loaded_start),
        ("domContentLoadedEventEnd", n.dom_content_loaded_end),
        ("domComplete", n.dom_complete),
        ("loadEventStart", n.load_start),
        ("loadEventEnd", n.load_end),
        ("activationStart", n.activation_start),
        ("criticalCHRestart", n.fetch.as_ref().map_or(0.0, |f| f.critical_ch_restart)),
    ]
}

pub struct PerformanceEntry;

fn define_entry_core_getters<C: JsClass<Data = PerformanceEntryData>>(def: &mut ClassDef<C>) {
    def.getter("name", |s, e| Ok(s.string(&e.name)));
    def.getter("entryType", |s, e| Ok(s.string(e.entry_type)));
    def.getter("startTime", |s, e| Ok(s.number(e.start)));
    def.getter("duration", |s, e| Ok(s.number(e.current_duration())));
}

impl JsClass for PerformanceEntry {
    const NAME: &'static str = "PerformanceEntry";
    type Data = PerformanceEntryData;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("id", |s, e| Ok(s.number(e.id as f64)));
        define_entry_core_getters(def);
        def.getter("navigationId", |s, e| Ok(s.number(e.navigation_id as f64)));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

/// Paint Timing: `first-paint` / `first-contentful-paint`.
pub struct PerformancePaintTiming;

/// Scroll Performance Timing: `scroll`.
pub struct PerformanceScrollTiming;

impl JsClass for PerformanceScrollTiming {
    const NAME: &'static str = "PerformanceScrollTiming";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

/// Page Visibility: `visibility-state` (`visible` / `hidden`).
pub struct VisibilityStateEntry;

impl JsClass for VisibilityStateEntry {
    const NAME: &'static str = "VisibilityStateEntry";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        // HTML `VisibilityStateEntry` re-declares the core entry attributes on its interface.
        define_entry_core_getters(def);
    }
}

/// BFCache restoration timing: `back-forward-cache-restoration`.
pub struct PerformanceBackForwardCacheRestoration;

impl JsClass for PerformanceBackForwardCacheRestoration {
    const NAME: &'static str = "PerformanceBackForwardCacheRestoration";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("pageshowEventStart", |s, e| Ok(s.number(e.pageshow_event_start)));
        def.getter("pageshowEventEnd", |s, e| Ok(s.number(e.pageshow_event_end)));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

impl JsClass for PerformancePaintTiming {
    const NAME: &'static str = "PerformancePaintTiming";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        // PaintTimingMixin: `paintTime` is when the frame was painted,
        // `presentationTime` when it was presented (null when unknown, then
        // `startTime` is the paint time).
        def.getter("paintTime", |s, e| Ok(s.number(e.paint_time.unwrap_or(e.start))));
        def.getter("presentationTime", |s, e| Ok(e.presentation_time.map_or(s.null(), |t| s.number(t))));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

/// Resource Timing: the document's `resource` entries (pyro-webapi
/// `resource_timing`) and its `navigation` entry.
pub struct PerformanceResourceTiming;

impl JsClass for PerformanceResourceTiming {
    const NAME: &'static str = "PerformanceResourceTiming";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        macro_rules! values {
            ($table:ident: $($i:literal),*) => {$(
                def.getter($table[$i].0, |s, e| Ok(s.number(e.with_fetch(|f| f.map_or(0.0, $table[$i].1)))));
            )*};
        }
        values!(RESOURCE_TIMES: 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13);
        values!(RESOURCE_SIZES: 0, 1, 2, 3);
        def.getter("initiatorType", |s, e| Ok(s.string(initiator_type(e))));
        def.getter("initiatorUrl", |s, e| e.with_fetch(|f| Ok(s.string(f.map_or("", |f| &f.initiator_url)))));
        def.getter("nextHopProtocol", |s, e| Ok(s.string(e.with_fetch(|f| f.map_or("", |f| f.next_hop_protocol)))));
        def.getter("deliveryType", |s, e| Ok(s.string(e.with_fetch(|f| f.map_or("", |f| f.delivery_type)))));
        def.getter("renderBlockingStatus", |s, e| Ok(s.string(render_blocking_status(e))));
        def.getter("contentType", |s, e| e.with_fetch(|f| Ok(s.string(f.map_or("", |f| &f.content_type)))));
        def.getter("contentEncoding", |s, e| Ok(s.string(e.with_fetch(|f| f.map_or("", |f| f.content_encoding)))));
        def.getter("workerRouterEvaluationStart", |s, e| Ok(s.number(e.with_fetch(|f| f.map_or(0.0, |f| f.worker_router_evaluation_start)))));
        def.getter("workerCacheLookupStart", |s, e| Ok(s.number(e.with_fetch(|f| f.map_or(0.0, |f| f.worker_cache_lookup_start)))));
        def.getter("workerMatchedRouterSource", |s, e| Ok(s.string(e.with_fetch(|f| f.map_or("", |f| f.worker_matched_router_source)))));
        def.getter("workerFinalRouterSource", |s, e| Ok(s.string(e.with_fetch(|f| f.map_or("", |f| f.worker_final_router_source)))));
        def.getter("serverTiming", server_metrics);
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

/// Navigation Timing Level 2: the document's `navigation` entry.
pub struct PerformanceNavigationTiming;

impl JsClass for PerformanceNavigationTiming {
    const NAME: &'static str = "PerformanceNavigationTiming";
    type Data = PerformanceEntryData;
    type Parent = PerformanceResourceTiming;

    fn define(def: &mut ClassDef<Self>) {
        macro_rules! fields {
            ($($i:literal),*) => {$(
                def.getter(navigation_fields(&NavigationValues::EMPTY)[$i].0, |s, e| {
                    Ok(s.number(e.navigation_values().as_deref().map_or(0.0, |n| navigation_fields(n)[$i].1)))
                });
            )*};
        }
        fields!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9);
        def.getter("type", |s, e| Ok(s.string(e.navigation_values().as_deref().map_or("navigate", |n| n.nav_type))));
        def.getter("redirectCount", |s, e| Ok(s.number(e.navigation_values().as_deref().map_or(0.0, redirect_count))));
        def.getter("notRestoredReasons", |s, _e| not_restored_reasons_value(s));
        def.getter("confidence", |s, _e| confidence(s));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, false));
    }
}

/// Navigation Timing's `PerformanceTimingConfidence`: how far the timings can be trusted.
/// Pyro never clamps, jitters or throttles a document's timers (no background throttling, no
/// reduced-precision mode, no randomized flips), so the rate is 0 and the value "high".
pub struct PerformanceTimingConfidence;

pub struct ConfidenceData;

impl JsClass for PerformanceTimingConfidence {
    const NAME: &'static str = "PerformanceTimingConfidence";
    type Data = ConfidenceData;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("randomizedTriggerRate", |s, _c| Ok(s.number(0.0)));
        def.getter("value", |s, _c| Ok(s.string("high")));
        def.method("toJSON", 0, |s, _c, _a| confidence_json(s));
    }
}

const KEY_CONFIDENCE: u64 = 0x5065_7254_436f_6e00;

/// The realm's `confidence` object (`[SameObject]`).
fn confidence<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(KEY_CONFIDENCE, 0);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    Ok(s.wrap::<PerformanceTimingConfidence>(ConfidenceData, Some(key))?.value())
}

fn confidence_json<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let o = s.object();
    o.set("randomizedTriggerRate", s.number(0.0))?;
    o.set("value", s.string("high"))?;
    Ok(o.value())
}

/// HTML `NotRestoredReasonDetails` (`{ reason }`).
#[derive(Clone, Debug)]
pub struct NotRestoredReasonDetails {
    pub reason: String,
}

/// HTML `NotRestoredReasons` tree attached to a document's `PerformanceNavigationTiming`.
#[derive(Clone, Debug)]
pub struct NotRestoredReasons {
    pub src: Option<String>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    pub reasons: Option<Vec<NotRestoredReasonDetails>>,
    pub children: Option<Vec<NotRestoredReasons>>,
}

pub struct NotRestoredReasonDetailsClass;

impl JsClass for NotRestoredReasonDetailsClass {
    const NAME: &'static str = "NotRestoredReasonDetails";
    type Data = NotRestoredReasonDetails;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("reason", |s, d| Ok(s.string(&d.reason)));
        def.method("toJSON", 0, |s, d, _a| {
            let o = s.object();
            o.set("reason", s.string(&d.reason))?;
            Ok(o.value())
        });
    }
}

pub struct NotRestoredReasonsClass;

impl JsClass for NotRestoredReasonsClass {
    const NAME: &'static str = "NotRestoredReasons";
    type Data = NotRestoredReasons;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("src", |s, d| Ok(d.src.as_deref().map_or_else(|| s.null(), |v| s.string(v))));
        def.getter("id", |s, d| Ok(d.id.as_deref().map_or_else(|| s.null(), |v| s.string(v))));
        def.getter("name", |s, d| Ok(d.name.as_deref().map_or_else(|| s.null(), |v| s.string(v))));
        def.getter("url", |s, d| Ok(d.url.as_deref().map_or_else(|| s.null(), |v| s.string(v))));
        def.getter("reasons", |s, d| match &d.reasons {
            None => Ok(s.null()),
            Some(list) => {
                let mut vals = Vec::with_capacity(list.len());
                for item in list {
                    vals.push(s.wrap::<NotRestoredReasonDetailsClass>(item.clone(), None)?.value());
                }
                Ok(s.array(&vals)?.value())
            }
        });
        def.getter("children", |s, d| match &d.children {
            None => Ok(s.null()),
            Some(list) => {
                let mut vals = Vec::with_capacity(list.len());
                for child in list {
                    vals.push(s.wrap::<NotRestoredReasonsClass>(child.clone(), None)?.value());
                }
                Ok(s.array(&vals)?.value())
            }
        });
        def.method("toJSON", 0, |s, d, _a| not_restored_reasons_json(s, d));
    }
}

fn not_restored_reasons_json<'s>(s: &Scope<'s>, d: &NotRestoredReasons) -> JsResult<Value<'s>> {
    let o = s.object();
    o.set("src", d.src.as_deref().map_or_else(|| s.null(), |v| s.string(v)))?;
    o.set("id", d.id.as_deref().map_or_else(|| s.null(), |v| s.string(v)))?;
    o.set("name", d.name.as_deref().map_or_else(|| s.null(), |v| s.string(v)))?;
    o.set("url", d.url.as_deref().map_or_else(|| s.null(), |v| s.string(v)))?;
    let reasons = match &d.reasons {
        None => s.null(),
        Some(list) => {
            let mut vals = Vec::with_capacity(list.len());
            for item in list {
                let ro = s.object();
                ro.set("reason", s.string(&item.reason))?;
                vals.push(ro.value());
            }
            s.array(&vals)?.value()
        }
    };
    o.set("reasons", reasons)?;
    let children = match &d.children {
        None => s.null(),
        Some(list) => {
            let mut vals = Vec::with_capacity(list.len());
            for child in list {
                vals.push(not_restored_reasons_json(s, child)?);
            }
            s.array(&vals)?.value()
        }
    };
    o.set("children", children)?;
    Ok(o.value())
}

fn not_restored_reasons_value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let Ok(page) = crate::target::page_of(s) else { return Ok(s.null()) };
    let Some(nrr) = page.not_restored_reasons() else { return Ok(s.null()) };
    Ok(s.wrap::<NotRestoredReasonsClass>(nrr, None)?.value())
}

/// Navigation Timing's `PerformanceTiming` attribute names: not usable as
/// mark names in a Window (User Timing).
pub const TIMING_ATTRIBUTES: &[&str] = &[
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

/// A member of an options dictionary, `None` when absent or undefined.
fn member<'s>(options: Option<pyro_js::Object<'s>>, name: &str) -> JsResult<Option<Value<'s>>> {
    match options {
        Some(o) => Ok(Some(o.get(name)?).filter(|v| !v.is_undefined())),
        None => Ok(None),
    }
}

/// The structured clone of a `detail` member (null when absent).
fn clone_detail<'s>(s: &Scope<'s>, detail: Option<Value<'s>>) -> JsResult<Option<Persistent>> {
    let Some(detail) = detail.filter(|v| !v.is_null()) else { return Ok(None) };
    let clone = s.global().get("structuredClone")?;
    let clone = clone.as_object().ok_or_else(|| JsError::Type("structuredClone is unavailable".into()))?;
    Ok(Some(Persistent::new(s, clone.call(None, &[detail])?)))
}

/// User Timing "create a PerformanceMark": `now` is the current time.
pub fn mark_data<'s>(s: &Scope<'s>, name: &str, options: Value<'s>, now: f64) -> JsResult<PerformanceEntryData> {
    if TIMING_ATTRIBUTES.contains(&name) && !crate::worker_scope::is_worker(s) {
        return Err(JsError::dom(
            "SyntaxError",
            format!("'{name}' is part of the PerformanceTiming interface, and cannot be used as a mark name."),
        ));
    }
    if !options.is_nullish() && options.as_object().is_none() {
        return Err(JsError::Type("The mark options are not an object.".into()));
    }
    let options = options.as_object();
    let start = match member(options, "startTime")? {
        Some(v) => {
            let t = v.to_number()?;
            if !t.is_finite() {
                return Err(JsError::Type("startTime is not a finite number.".into()));
            }
            if t < 0.0 {
                return Err(JsError::Type(format!("'{name}' cannot have a negative start time.").into()));
            }
            t
        }
        None => now,
    };
    let detail = clone_detail(s, member(options, "detail")?)?;
    Ok(PerformanceEntryData {
        id: next_entry_id(),
        name: name.to_owned(),
        entry_type: "mark",
        start,
        duration: 0.0,
        detail,
        navigation: None,
        live_navigation: None,
        resource: None,
        paint_time: None,
        presentation_time: None,
        pageshow_event_start: 0.0,
        pageshow_event_end: 0.0,
        navigation_id: current_navigation_id(s),
    })
}

pub struct PerformanceMark;

impl JsClass for PerformanceMark {
    const NAME: &'static str = "PerformanceMark";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            a.require(1, "PerformanceMark")?;
            let name = a.get(0).to_string()?;
            let now = crate::event::page_now_ms(&*crate::target::page_of(s)?);
            s.wrap_new::<PerformanceMark>(mark_data(s, &name, a.get(1), now)?, nt, None)
        });
        def.getter("detail", |s, e| Ok(e.detail.as_ref().map_or(s.null(), |d| d.get(s))));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, true));
    }
}

pub struct PerformanceMeasure;

impl JsClass for PerformanceMeasure {
    const NAME: &'static str = "PerformanceMeasure";
    type Data = PerformanceEntryData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("detail", |s, e| Ok(e.detail.as_ref().map_or(s.null(), |d| d.get(s))));
        def.method("toJSON", 0, |s, e, _a| entry_json(s, e, true));
    }
}

/// A realm's User Timing marks and measures (its performance entry
/// buffer's), in the order they were added.
#[derive(Default)]
pub struct UserTiming {
    entries: RefCell<Vec<UserEntry>>,
}

/// A `PerformanceMark` or `PerformanceMeasure` in the entry buffer.
struct UserEntry {
    name: String,
    mark: bool,
    start: f64,
    object: Persistent,
}

/// What a timeline does with a name that is not a mark (User Timing
/// "convert a name to a timestamp"): `Some` for a name it knows.
pub type NameTimestamp<'a> = &'a dyn Fn(&str) -> Option<JsResult<f64>>;

impl UserTiming {
    /// `performance.mark(name, options)` at `now`: the new mark.
    pub fn mark<'s>(&self, s: &Scope<'s>, a: &pyro_js::Args<'s>, now: f64) -> JsResult<Value<'s>> {
        a.require(1, "Performance.mark")?;
        let name = a.get(0).to_string()?;
        let data = mark_data(s, &name, a.get(1), now)?;
        let start = data.start;
        let object = s.wrap::<PerformanceMark>(data, None)?.value();
        self.entries.borrow_mut().push(UserEntry { name, mark: true, start, object: Persistent::new(s, object) });
        Ok(object)
    }

    /// User Timing "convert a mark to a timestamp".
    fn timestamp(&self, mark: Value<'_>, names: NameTimestamp<'_>) -> JsResult<f64> {
        if mark.is_number() {
            let t = mark.to_number()?;
            if t < 0.0 {
                return Err(JsError::Type("A measure cannot start or end at a negative time.".into()));
            }
            return Ok(t);
        }
        self.mark_timestamp(&mark.to_string()?, names)
    }

    /// "Convert a mark to a timestamp" for a DOMString (`measure(name, startMark, endMark)`'s
    /// arguments: a number there is its string, a mark name like "1", never a time).
    fn mark_timestamp(&self, name: &str, names: NameTimestamp<'_>) -> JsResult<f64> {
        let name = name.to_owned();
        if let Some(t) = names(&name) {
            return t;
        }
        let found = self.entries.borrow().iter().rev().find(|e| e.mark && e.name == name).map(|e| e.start);
        found.ok_or_else(|| JsError::dom("SyntaxError", format!("The mark '{name}' does not exist.")))
    }

    /// `performance.measure(name, startOrOptions, endMark)` at `now`: the
    /// new measure.
    pub fn measure<'s>(
        &self,
        s: &Scope<'s>,
        a: &pyro_js::Args<'s>,
        now: f64,
        names: NameTimestamp<'_>,
    ) -> JsResult<Value<'s>> {
        a.require(1, "Performance.measure")?;
        let name = a.get(0).to_string()?;
        let end_mark = a.opt(2).filter(|v| !v.is_undefined());
        // A dictionary only when it is an object (a string or number is a mark).
        let options = a.get(1).as_object();
        let (start, end, duration) = (member(options, "start")?, member(options, "end")?, member(options, "duration")?);
        let detail = member(options, "detail")?;
        let is_options = start.is_some() || end.is_some() || duration.is_some() || detail.is_some();
        if is_options {
            if end_mark.is_some() {
                return Err(JsError::Type(
                    "If a non-empty measure options object is given, endMark must not be.".into(),
                ));
            }
            if start.is_none() && end.is_none() {
                return Err(JsError::Type("The measure options need at least one of start and end.".into()));
            }
            if start.is_some() && end.is_some() && duration.is_some() {
                return Err(JsError::Type("The measure options cannot have all of start, duration and end.".into()));
            }
        }
        let duration = duration.map(|d| d.to_number()).transpose()?;
        let end_time = match (end_mark, end, start, duration) {
            (Some(mark), ..) => self.mark_timestamp(&mark.to_string()?, names)?,
            (None, Some(end), ..) => self.timestamp(end, names)?,
            (None, None, Some(start), Some(duration)) => self.timestamp(start, names)? + duration,
            _ => now,
        };
        let start_time = match (start, duration, end) {
            (Some(start), ..) => self.timestamp(start, names)?,
            (None, Some(duration), Some(end)) => self.timestamp(end, names)? - duration,
            // A dictionary, empty or with unknown members only, is the default options: start 0.
            // Anything else (a string, a number) is a mark name.
            _ if !is_options && !a.get(1).is_nullish() && options.is_none() => self.mark_timestamp(&a.get(1).to_string()?, names)?,
            _ => 0.0,
        };
        let data = PerformanceEntryData {
            id: next_entry_id(),
            name: name.clone(),
            entry_type: "measure",
            start: start_time,
            duration: end_time - start_time,
            detail: clone_detail(s, detail)?,
            navigation: None,
            live_navigation: None,
            resource: None,
            paint_time: None,
            presentation_time: None,
            pageshow_event_start: 0.0,
            pageshow_event_end: 0.0,
            navigation_id: current_navigation_id(s),
        };
        let object = s.wrap::<PerformanceMeasure>(data, None)?.value();
        self.entries.borrow_mut().push(UserEntry {
            name,
            mark: false,
            start: start_time,
            object: Persistent::new(s, object),
        });
        Ok(object)
    }

    /// Drops every mark and measure: their objects are `Persistent`s of the realm's, which a
    /// removed frame's realm must not keep for itself (`PerformanceData::release_user_timing`).
    pub fn release(&self) {
        drop(std::mem::take(&mut *self.entries.borrow_mut()));
    }

    /// `clearMarks(name)` / `clearMeasures(name)` (`a.get(0)`).
    pub fn clear(&self, marks: bool, a: &pyro_js::Args<'_>) -> JsResult<()> {
        let name = a.opt(0).filter(|v| !v.is_undefined()).map(|v| v.to_string()).transpose()?;
        let removed: Vec<UserEntry> = {
            let mut entries = self.entries.borrow_mut();
            let (gone, kept) = std::mem::take(&mut *entries)
                .into_iter()
                .partition(|e| e.mark == marks && name.as_ref().is_none_or(|n| *n == e.name));
            *entries = kept;
            gone
        };
        drop(removed);
        Ok(())
    }

    /// Adds the marks and measures matching the filters to `out`, with
    /// their start times.
    pub fn collect<'s>(
        &self,
        s: &Scope<'s>,
        name: Option<&str>,
        entry_type: Option<&str>,
        out: &mut Vec<(f64, Value<'s>)>,
    ) {
        for entry in self.entries.borrow().iter() {
            let ty = if entry.mark { "mark" } else { "measure" };
            if name.is_none_or(|n| n == entry.name) && entry_type.is_none_or(|t| t == ty) {
                out.push((entry.start, entry.object.get(s)));
            }
        }
    }
}

/// Adds the document's `resource` entries matching `name` to `out` (the
/// fetches that ended are added to the buffer first).
pub fn collect_resources<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    name: Option<&str>,
    out: &mut Vec<(f64, Value<'s>)>,
) -> JsResult<()> {
    page.add_finished_fetches();
    for entry in page.resource_timings().entries() {
        if name.is_none_or(|n| n == entry.name) {
            out.push((entry.start, resource_object(s, entry)?));
        }
    }
    Ok(())
}

/// `entries` sorted by start time as an array (stable: entries with equal
/// start times keep the order they were added in).
pub fn sorted_entries<'s>(s: &Scope<'s>, mut entries: Vec<(f64, Value<'s>)>) -> JsResult<Value<'s>> {
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let values: Vec<Value<'s>> = entries.into_iter().map(|(_, v)| v).collect();
    Ok(s.array(&values)?.value())
}

/// `setResourceTimingBufferSize(n)` of the document's buffer.
pub fn set_buffer_size(page: &Rc<PageDom>, a: &pyro_js::Args<'_>) -> JsResult<()> {
    a.require(1, "Performance.setResourceTimingBufferSize")?;
    // WebIDL `unsigned long`.
    let n = a.get(0).to_number()?;
    let n = if n.is_finite() { n.trunc().rem_euclid(4_294_967_296.0) } else { 0.0 };
    page.add_finished_fetches();
    page.resource_timings().set_limit(n as usize);
    Ok(())
}

/// `clearResourceTimings()` of the document's buffer.
pub fn clear_resources(page: &Rc<PageDom>) {
    page.add_finished_fetches();
    page.resource_timings().clear();
}

/// performance_observer.js: `PerformanceObserver` and
/// `PerformanceObserverEntryList` for one realm.
pub const OBSERVER_SOURCE: &str = include_str!("performance_observer.js");
const OBSERVER_URL: &str = "pyro://internal/performance-observer.js";
/// Hidden key of the observer module on the realm's `performance`.
const OBSERVER_KEY: &str = "lpPerformanceObserver";

/// The realm's performance_observer.js module, made on first use and kept on
/// its `performance` object. `watch(queue | null)` registers the realm's
/// queue function; `page` is the document whose resource buffer counts the
/// dropped entries; `supported` is `PerformanceObserver.supportedEntryTypes`.
pub fn observer_module<'s>(
    s: &Scope<'s>,
    performance: pyro_js::Object<'s>,
    page: &Rc<PageDom>,
    watch: impl Fn(&Scope<'_>, Value<'_>) + 'static,
    supported: &[&str],
) -> JsResult<pyro_js::Object<'s>> {
    if let Some(module) = s.get_hidden(performance, OBSERVER_KEY)?.and_then(|v| v.as_object()) {
        return Ok(module);
    }
    let unavailable = || JsError::Type("PerformanceObserver is unavailable".into());
    let natives = s.object();
    let timeline_page = Rc::downgrade(page);
    let watch = s.function("watch", move |s, _this, a| {
        watch(s, a.get(0));
        // The `perf/` entry types reach the realm's queue function too.
        if let Some(page) = timeline_page.upgrade() {
            page.timeline().watch(s, a.get(0));
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("watch", watch.value())?;
    let report = s.function("reportException", |s, _this, a| {
        s.report_exception(&JsError::thrown(Persistent::new(s, a.get(0))));
        Ok(s.undefined())
    })?;
    natives.set_atom("reportException", report.value())?;
    // Soft Navigations' task attribution (`pyro_runtime::ambient`): an observer remembers the attribution it
    // began observing under and its callback runs under it.
    let ambient = s.function("ambient", |s, _this, _a| Ok(s.number(pyro_runtime::ambient() as f64)))?;
    natives.set_atom("ambient", ambient.value())?;
    let set_ambient = s.function("setAmbient", |s, _this, a| {
        pyro_runtime::set_ambient(a.get(0).to_number()? as u64);
        Ok(s.undefined())
    })?;
    natives.set_atom("setAmbient", set_ambient.value())?;
    let page_rc = page.clone();
    let page = Rc::downgrade(page);
    let dropped = s.function("droppedResources", move |s, _this, _a| {
        let Some(page) = page.upgrade() else { return Ok(s.number(0.0)) };
        page.add_finished_fetches();
        Ok(s.number(page.resource_timings().dropped() as f64))
    })?;
    natives.set_atom("droppedResources", dropped.value())?;
    // The page's timeline buffers (`perf/timeline.rs`): the entries of the
    // `perf/` types, their drop counts, and which types observers watch.
    let weak = Rc::downgrade(&page_rc);
    let buffered = s.function("buffered", move |s, _this, a| {
        let Some(page) = weak.upgrade() else { return Ok(s.array(&[])?.value()) };
        let ty = a.get(0).to_string()?;
        page.timeline().buffered(s, &ty, a.get(1).to_bool())
    })?;
    natives.set_atom("buffered", buffered.value())?;
    let weak = Rc::downgrade(&page_rc);
    let dropped_of = s.function("dropped", move |s, _this, a| {
        let Some(page) = weak.upgrade() else { return Ok(s.number(0.0)) };
        let ty = a.get(0).to_string()?;
        Ok(s.number(f64::from(page.timeline().dropped(&ty))))
    })?;
    natives.set_atom("dropped", dropped_of.value())?;
    let weak = Rc::downgrade(&page_rc);
    let queue_deliver = s.function("queueDeliver", move |s, _this, a| {
        let Some(page) = weak.upgrade() else { return Ok(s.undefined()) };
        if page.is_disposed() {
            return Ok(s.undefined());
        }
        let cb = Persistent::new(s, a.get(0));
        let realm = s.realm().downgrade();
        let page_clone = Rc::clone(&page);
        page.post_task(Box::new(move || {
            if page_clone.is_disposed() {
                return;
            }
            let Some(realm) = realm.upgrade() else { return };
            let Ok(s) = realm.scope() else { return };
            if let Some(f) = cb.get(&s).as_object() {
                if let Err(e) = f.call(None, &[]) {
                    s.report_exception(&e);
                }
            }
        }));
        Ok(s.undefined())
    })?;
    natives.set_atom("queueDeliver", queue_deliver.value())?;
    let weak = Rc::downgrade(&page_rc);
    let invoke_cb = s.function("invokeCallback", move |s, _this, a| {
        let Some(cb) = a.get(3).as_object() else { return Ok(s.undefined()) };
        let observer = a.get(0);
        let list = a.get(1);
        let options = a.get(2);
        if let Some(page) = weak.upgrade() {
            let _span = crate::perf::script::ScriptSpan::begin_always(
                &page,
                s,
                crate::perf::script::ScriptKind::UserCallback,
                crate::perf::script::Invoker::Fixed("PerformanceObserverCallback"),
                Some(cb),
            );
            cb.call(observer.as_object(), &[list, observer, options])?;
        } else {
            cb.call(observer.as_object(), &[list, observer, options])?;
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("invokeCallback", invoke_cb.value())?;
    let weak = Rc::downgrade(&page_rc);
    let observing = s.function("observing", move |s, _this, a| {
        let Some(page) = weak.upgrade() else { return Ok(s.undefined()) };
        // The types, joined by commas (entry type names have none).
        let joined = a.get(0).to_string()?;
        let types: Vec<String> = joined.split(',').filter(|t| !t.is_empty()).map(str::to_owned).collect();
        crate::perf::observing(&page, s, types);
        Ok(s.undefined())
    })?;
    natives.set_atom("observing", observing.value())?;
    let types: Vec<Value<'s>> = supported.iter().map(|t| s.string(t)).collect();
    let types = s.array(&types)?;
    let root = Persistent::new(s, natives.value());
    let make = s.eval(OBSERVER_SOURCE, Some(OBSERVER_URL), 1)?;
    let module =
        make.as_object().ok_or_else(unavailable)?.call(None, &[performance.value(), root.get(s), types.value()])?;
    s.set_hidden(performance, OBSERVER_KEY, module)?;
    module.as_object().ok_or_else(unavailable)
}

// ---- Workers --------------------------------------------------------------

/// A worker's `performance`: its time origin is the worker's start, its
/// timeline the worker's User Timing and the `resource` entries of the
/// fetches the worker made (its `PageDom`'s buffer, Timing-Allow-Origin
/// checked against the worker's origin).
pub struct WorkerPerformanceData {
    target: EventTargetData,
    started: Instant,
    origin_wall_ms: f64,
    user: UserTiming,
    /// The realm's observer queue (performance_observer.js), while some
    /// observer observes.
    watcher: RefCell<Option<Rc<Persistent>>>,
}

impl Drop for WorkerPerformanceData {
    fn drop(&mut self) {
        self.target.page.resource_timings().remove_target(self.target.key);
    }
}

impl WorkerPerformanceData {
    fn now_ms(&self) -> f64 {
        now_since(self.started)
    }

    fn notify(&self, s: &Scope<'_>, entry_type: &'static str, entry: Value<'_>) -> JsResult<()> {
        let watcher = self.watcher.borrow().clone();
        if let Some(f) = watcher.and_then(|w| w.get(s).as_object()) {
            f.call(None, &[s.string(entry_type), entry])?;
        }
        Ok(())
    }
}

/// Milliseconds since `origin`, in steps of 100 microseconds (the
/// resolution of `performance.now()` without cross-origin isolation).
pub(crate) fn now_since(origin: Instant) -> f64 {
    time_since(origin, Instant::now())
}

pub(crate) fn time_since(origin: Instant, at: Instant) -> f64 {
    (at.saturating_duration_since(origin).as_micros() / 100) as f64 / 10.0
}

/// `PerformanceObserver.supportedEntryTypes` in a worker.
const WORKER_ENTRY_TYPES: &[&str] = &["mark", "measure", "resource"];

fn worker_entries<'s>(
    s: &Scope<'s>,
    p: &WorkerPerformanceData,
    name: Option<&str>,
    entry_type: Option<&str>,
) -> JsResult<Value<'s>> {
    let mut entries = Vec::new();
    p.user.collect(s, name, entry_type, &mut entries);
    if entry_type.is_none_or(|t| t == "resource") {
        collect_resources(s, &p.target.page, name, &mut entries)?;
    }
    sorted_entries(s, entries)
}

/// In a worker, a `PerformanceTiming` attribute name is no timestamp.
fn worker_name_timestamp(name: &str) -> Option<JsResult<f64>> {
    TIMING_ATTRIBUTES.contains(&name).then(|| {
        Err(JsError::Type(format!("Failed to execute 'measure' on 'Performance': '{name}' is not a mark in a worker.").into()))
    })
}

pub struct WorkerPerformance;

impl JsClass for WorkerPerformance {
    const NAME: &'static str = "Performance";
    type Data = WorkerPerformanceData;
    type Parent = crate::target::EventTarget;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|p: &WorkerPerformanceData| &p.target);
        def.pure_method("now", 0, |s, p, _a| Ok(s.number(p.now_ms())));
        def.getter("timeOrigin", |s, p| Ok(s.number(p.origin_wall_ms)));
        def.method("mark", 1, |s, p, a| {
            let mark = p.user.mark(s, &a, p.now_ms())?;
            p.notify(s, "mark", mark)?;
            Ok(mark)
        });
        def.method("measure", 1, |s, p, a| {
            let measure = p.user.measure(s, &a, p.now_ms(), &worker_name_timestamp)?;
            p.notify(s, "measure", measure)?;
            Ok(measure)
        });
        def.method("clearMarks", 0, |s, p, a| p.user.clear(true, &a).map(|()| s.undefined()));
        def.method("clearMeasures", 0, |s, p, a| p.user.clear(false, &a).map(|()| s.undefined()));
        def.pure_method("getEntries", 0, |s, p, _a| worker_entries(s, p, None, None));
        def.pure_method("getEntriesByName", 1, |s, p, a| {
            a.require(1, "Performance.getEntriesByName")?;
            let name = a.get(0).to_string()?;
            let ty = a.opt(1).filter(|v| !v.is_undefined()).map(|v| v.to_string()).transpose()?;
            worker_entries(s, p, Some(&name), ty.as_deref())
        });
        def.pure_method("getEntriesByType", 1, |s, p, a| {
            a.require(1, "Performance.getEntriesByType")?;
            let ty = a.get(0).to_string()?;
            worker_entries(s, p, None, Some(&ty))
        });
        def.method("setResourceTimingBufferSize", 1, |s, p, a| {
            set_buffer_size(&p.target.page, &a).map(|()| s.undefined())
        });
        def.method("clearResourceTimings", 0, |s, p, _a| {
            clear_resources(&p.target.page);
            Ok(s.undefined())
        });
        def.accessor(
            "onresourcetimingbufferfull",
            |s, p| crate::resource_timing::buffer_full_handler(s, &p.target),
            |s, p, v| crate::resource_timing::set_buffer_full_handler(s, &p.target, v),
        );
        def.method("toJSON", 0, |s, p, _a| {
            let o = s.object();
            o.set("timeOrigin", s.number(p.origin_wall_ms))?;
            Ok(o.value())
        });
        def.promise_method("measureUserAgentSpecificMemory", 0, |s, p, _a| {
            if !p.target.page.is_cross_origin_isolated() {
                return Err(JsError::dom(
                    "SecurityError",
                    "performance.measureUserAgentSpecificMemory requires cross-origin isolation.",
                ));
            }
            let url = p
                .target
                .page
                .dom
                .borrow()
                .document_data(p.target.page.document())
                .ok()
                .map(|d| d.url.to_string())
                .unwrap_or_default();
            let scope_name = s
                .global()
                .get_atom("constructor")
                .ok()
                .and_then(|c| c.as_object())
                .and_then(|c| c.get_atom("name").ok())
                .and_then(|n| n.as_string())
                .unwrap_or_else(|| "DedicatedWorkerGlobalScope".to_owned());
            let bytes = 65536.0_f64;
            let result = s.object();
            result.set_atom("bytes", s.number(bytes))?;
            let breakdown = s.array(&[])?;
            let entry = s.object();
            entry.set_atom("bytes", s.number(bytes))?;
            entry.set_atom("types", s.array(&[s.string("JavaScript")])?.value())?;
            let attr = s.object();
            attr.set_atom("url", s.string(&url))?;
            attr.set_atom("scope", s.string(&scope_name))?;
            attr.set_atom("container", s.null())?;
            entry.set_atom("attribution", s.array(&[attr.value()])?.value())?;
            let empty = s.object();
            empty.set_atom("bytes", s.number(0.0))?;
            empty.set_atom("types", s.array(&[])?.value())?;
            empty.set_atom("attribution", s.array(&[])?.value())?;
            if random_coin_flip() {
                breakdown.set_index(0, empty.value())?;
                breakdown.set_index(1, entry.value())?;
            } else {
                breakdown.set_index(0, entry.value())?;
                breakdown.set_index(1, empty.value())?;
            }
            result.set_atom("breakdown", breakdown.value())?;
            let d = s.deferred()?;
            let promise = d.promise.get(s);
            d.resolve(s, result.value())?;
            Ok(promise)
        });
    }
}

/// Returns a pseudo-random boolean for randomizing `measureUserAgentSpecificMemory` breakdown order.
pub fn random_coin_flip() -> bool {
    thread_local! {
        static SEED: std::cell::Cell<u64> = std::cell::Cell::new(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64 | 1)
                .unwrap_or(0x9e37_79b9_7f4a_7c15),
        );
    }
    SEED.with(|cell| {
        let mut x = cell.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        cell.set(x);
        (x & 1) == 0
    })
}

/// `performance.bind(callback, thisArg, ...args)` (`user-entry-point` LoAF attribution).
pub fn bind_callback<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    a.require(1, "Performance.bind")?;
    let Some(cb) = a.get(0).as_object().filter(|f| f.is_function()) else {
        return Err(JsError::Type(
            "Failed to execute 'bind' on 'Performance': parameter 1 is not of type 'Function'.".into(),
        ));
    };
    let cb = Persistent::new(s, cb.value());
    let this_arg = a.opt(1).map(|v| Persistent::new(s, v));
    let mut preset = Vec::new();
    for i in 2..a.len() {
        preset.push(Persistent::new(s, a.get(i)));
    }
    let callback_loc = crate::perf::script::capture_callback_location(page, s);
    let page = Rc::downgrade(page);
    let wrapped = s.function("bound", move |s, _this, call_args| {
        let Some(cb_obj) = cb.get(s).as_object() else {
            return Ok(s.undefined());
        };
        let this_obj = this_arg.as_ref().and_then(|t| t.get(s).as_object());
        let mut args = Vec::with_capacity(preset.len() + call_args.len());
        for p in &preset {
            args.push(p.get(s));
        }
        for i in 0..call_args.len() {
            args.push(call_args.get(i));
        }
        if let Some(page) = page.upgrade() {
            let _span = crate::perf::script::ScriptSpan::begin_user_entry_point(&page, s, Some(cb_obj), callback_loc.clone());
            cb_obj.call(this_obj, &args)
        } else {
            cb_obj.call(this_obj, &args)
        }
    })?;
    Ok(wrapped.value())
}

/// Identity of a worker realm's `performance` when its target has none.
const KEY_WORKER_PERFORMANCE: u64 = 0x5065_7257_6f72_6b00;

/// The worker realm's `performance` ([SameObject], an EventTarget whose
/// wrapper the realm keeps for its listeners), made on first read; `slot`
/// keeps its identity. `started` is the worker's time origin.
pub(crate) fn worker_performance<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    slot: &std::cell::Cell<Option<pyro_js::IdentityKey>>,
    started: Instant,
    origin_wall_ms: f64,
) -> JsResult<pyro_js::Object<'s>> {
    if let Some(o) = slot.get().and_then(|identity| s.lookup_identity(identity)) {
        return Ok(o);
    }
    let target = EventTargetData::new(page);
    let key = target.key;
    let identity = target.wrapper_identity().unwrap_or(pyro_js::IdentityKey(KEY_WORKER_PERFORMANCE, 0));
    page.resource_timings().add_target(key);
    let data = WorkerPerformanceData {
        target,
        started,
        origin_wall_ms,
        user: UserTiming::default(),
        watcher: RefCell::new(None),
    };
    let performance = s.wrap::<WorkerPerformance>(data, Some(identity))?;
    crate::target::pin_target(s, page, key, performance);
    slot.set(Some(identity));
    Ok(performance)
}

/// The worker realm's observer module (`PerformanceObserver`,
/// `PerformanceObserverEntryList`).
pub(crate) fn worker_observer_module<'s>(s: &Scope<'s>, performance: pyro_js::Object<'s>) -> JsResult<pyro_js::Object<'s>> {
    let p = s
        .unwrap::<WorkerPerformance>(performance.value())
        .ok_or_else(|| JsError::Type("PerformanceObserver is unavailable".into()))?;
    let page = p.target.page.clone();
    let realm = s.realm().downgrade();
    let watch_page = Rc::downgrade(&page);
    let watch = move |s: &Scope<'_>, queue: Value<'_>| {
        let Some(page) = watch_page.upgrade() else { return };
        let Ok(performance) = worker_performance_of(s) else { return };
        let Some(p) = s.unwrap::<WorkerPerformance>(performance.value()) else { return };
        let queue = queue.as_object().filter(|f| f.is_function()).map(|f| Rc::new(Persistent::new(s, f.value())));
        let watched = queue.is_some();
        *p.watcher.borrow_mut() = queue;
        // New resource entries reach the observers only while some watch.
        let realm = realm.clone();
        let listener = watched.then(|| {
            Rc::new(move |entry: &Rc<ResourceEntry>| {
                let Some(realm) = realm.upgrade().filter(|r| !r.is_disposed()) else { return };
                let Ok(s) = realm.scope() else { return };
                let Ok(performance) = worker_performance_of(&s) else { return };
                let Some(p) = s.unwrap::<WorkerPerformance>(performance.value()) else { return };
                let queued = resource_object(&s, entry.clone()).and_then(|o| p.notify(&s, "resource", o));
                if let Err(e) = queued {
                    s.report_exception(&e);
                }
            }) as crate::resource_timing::EntryListener
        });
        page.resource_timings().set_listener(listener);
    };
    observer_module(s, performance, &page, watch, WORKER_ENTRY_TYPES)
}

/// The worker realm's `performance`.
fn worker_performance_of<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    crate::worker_scope::performance(s)
}

pub(crate) fn register_for_worker(engine: &pyro_js::Engine) {
    engine.register::<PerformanceEntry>();
    engine.register::<PerformanceResourceTiming>();
    engine.register::<PerformanceServerTiming>();
    engine.register::<PerformanceMark>();
    engine.register::<PerformanceMeasure>();
    engine.register::<WorkerPerformance>();
}
