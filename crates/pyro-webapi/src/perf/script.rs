//! Long Animation Frames' `PerformanceScriptTiming` (`scripts`): the entry points of script a
//! frame ran, recorded where the embedder calls into JavaScript.
//!
//! An entry point is a call from native code with no script already running (`pyro_js::in_script`):
//! an event listener or handler, a timer or animation frame callback, a classic or module script,
//! or a promise settled natively (`pyro_js::SettleSpan`: the reactions it queued ran when the
//! settling call returned). Script a callback calls is part of its entry. A span shorter than
//! [`MIN_SCRIPT_MS`] is dropped (Long Animation Frames: "script entries under 5 ms are not
//! reported"), so a short callback costs two clock reads, two counter reads and a push of nothing.
//!
//! `invoker` is what Chrome names: `<TAG>#id.on<type>` / `<TAG>[src="…"].on<type>` / `<TAG>.on<type>`
//! (or the interface name for a target that is no element), `TimerHandler:setTimeout|setInterval`,
//! `FrameRequestCallback`, the script's URL for a script, `Promise.then` / `Promise.catch` for a
//! settled promise (Chrome names the API that made the promise; the tests accept this).
//!
//! Not known (the engine has no source for them): the URL and character position of a callback's
//! function (`sourceURL` is `""`, `sourceCharPosition` -1; a script's are its URL and 0), the
//! origin-based sanitization of `sourceFunctionName` (a bound function's name, which hides its
//! target, is reported as `""`; any other name is the function's own `name`), `windowAttribution`
//! other than `self`, and the compile time of a script (`executionStart` is its start).

use std::cell::Cell;
use std::time::{Duration, Instant};

use pyro_dom::events::TargetKey;
use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope, Value};

use crate::event::EventCore;
use crate::page::{PageDom, ScriptWindowRelation};
use crate::performance::{PerformanceEntry, PerformanceEntryData};

/// Scripts shorter than this (ms) are not reported.
pub const MIN_SCRIPT_MS: f64 = 5.0;
/// The most scripts a frame keeps.
pub(super) const MAX_SCRIPTS: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScriptKind {
    UserCallback,
    EventListener,
    ResolvePromise,
    RejectPromise,
    ClassicScript,
    ModuleScript,
    UserEntryPoint,
}

impl ScriptKind {
    fn name(self) -> &'static str {
        match self {
            ScriptKind::UserCallback => "user-callback",
            ScriptKind::EventListener => "event-listener",
            ScriptKind::ResolvePromise => "resolve-promise",
            ScriptKind::RejectPromise => "reject-promise",
            ScriptKind::ClassicScript => "classic-script",
            ScriptKind::ModuleScript => "module-script",
            ScriptKind::UserEntryPoint => "user-entry-point",
        }
    }
}

/// One `PerformanceScriptTiming`, in the document's clock.
#[derive(Clone, Debug)]
pub struct ScriptRecord {
    pub kind: ScriptKind,
    pub invoker: String,
    pub source_url: String,
    pub function_name: String,
    pub char_position: i32,
    pub source_line: i32,
    pub source_column: i32,
    pub start: f64,
    pub duration: f64,
    pub pause: f64,
    pub forced_style_and_layout: f64,
    pub forced_style: f64,
    pub forced_layout: f64,
    pub source_page_id: u64,
    pub attribution: ScriptWindowRelation,
}

thread_local! {
    /// Microseconds this thread spent paused in a synchronous XHR so far.
    static PAUSED_MICROS: Cell<u64> = const { Cell::new(0) };
    /// Entry points timed so far, and scripts of [`MIN_SCRIPT_MS`] or more kept (whose strings
    /// were made): what the per-callback bookkeeping did, for tests that assert it is bounded.
    static TIMED: Cell<u64> = const { Cell::new(0) };
    static RECORDED: Cell<u64> = const { Cell::new(0) };
}

/// For a browser thread about to serve another client ([`crate::thread_state::reset_thread`]): the running totals
/// start again. Nothing reads them but as a difference within one script entry, or a test.
pub(crate) fn reset_thread() {
    PAUSED_MICROS.with(|p| p.set(0));
    TIMED.with(|n| n.set(0));
    RECORDED.with(|n| n.set(0));
}

/// What the script bookkeeping of this thread has done so far: `(entry points timed, scripts
/// recorded)`. A callback shorter than [`MIN_SCRIPT_MS`] only adds to the first.
pub fn counters() -> (u64, u64) {
    (TIMED.with(Cell::get), RECORDED.with(Cell::get))
}

/// A script waited `paused` for something synchronous (a synchronous XHR): `pauseDuration`.
pub(crate) fn note_pause(paused: Duration) {
    PAUSED_MICROS.with(|p| p.set(p.get().saturating_add(paused.as_micros() as u64)));
}

/// What invoked a recorded script (the string is made only for a script that is recorded).
pub enum Invoker<'a, 's> {
    Fixed(&'static str),
    /// An event listener or handler of `event` on `target` (`this` is its wrapper).
    Listener { event: &'a EventCore, target: TargetKey, this: Option<Object<'s>> },
    /// A script: its URL is the invoker.
    Url(&'a str),
    /// A `performance.bind(...)` entry point: invoker is the wrapped function's name.
    UserEntryPoint,
}

/// Source location captured when a LoAF-attributed callback is registered.
#[derive(Clone, Debug)]
pub struct CallbackLocation {
    pub url: String,
    pub char_position: i32,
    pub source_line: i32,
    pub source_column: i32,
    pub is_opaque: bool,
}

/// Resolves a script URL + 1-based line/column into LoAF `CallbackLocation`, sanitizing
/// cross-origin opaque classic scripts to their pre-redirect URL with redacted positions.
pub fn resolve_callback_location(page: &PageDom, raw_url: &str, line: u32, column: u32) -> CallbackLocation {
    if raw_url.starts_with("https://opaque.invalid/pyro-sanitized/") {
        let exposed = page.resolve_sanitized_script_url(raw_url).unwrap_or_else(|| raw_url.to_owned());
        return CallbackLocation {
            url: exposed,
            char_position: -1,
            source_line: -1,
            source_column: -1,
            is_opaque: true,
        };
    }
    let url = page.resolve_full_script_url(raw_url).unwrap_or_else(|| raw_url.to_owned());
    if page.script_url_muted_exact(&url) {
        let exposed = page.muted_script_redirect(&url).unwrap_or(url);
        return CallbackLocation {
            url: exposed,
            char_position: -1,
            source_line: -1,
            source_column: -1,
            is_opaque: true,
        };
    }
    let source_line = line.max(1) as i32;
    let source_column = column.max(1) as i32;
    let char_position = (line.saturating_sub(1)).saturating_add(column.saturating_sub(1)) as i32;
    CallbackLocation {
        url,
        char_position,
        source_line,
        source_column,
        is_opaque: false,
    }
}

/// Captures the calling script's location on `s`'s stack for LoAF callback attribution.
pub fn capture_callback_location(page: &PageDom, s: &Scope<'_>) -> Option<CallbackLocation> {
    if !super::loaf::ENABLED {
        return None;
    }
    let (raw_url, line, col) = crate::csp::running_script_location(s)?;
    Some(resolve_callback_location(page, &raw_url, line, col))
}

/// Times one entry point of script; dropping it records the script when it took long enough.
pub struct ScriptSpan<'a, 's> {
    page: &'a PageDom,
    scope: &'a Scope<'s>,
    kind: ScriptKind,
    invoker: Invoker<'a, 's>,
    func: Option<Object<'s>>,
    location: Option<CallbackLocation>,
    /// The document's clock at the start; `None`: not an entry point, or no clock (not recorded).
    start: Option<f64>,
    start_instant: Instant,
    counts_top_level: bool,
    paused: u64,
    synced: u64,
    synced_style: u64,
    synced_layout: u64,
}

impl<'a, 's> ScriptSpan<'a, 's> {
    /// Starts timing a call of `func` (when it is a function) into script, from native code.
    pub fn begin(
        page: &'a PageDom,
        scope: &'a Scope<'s>,
        kind: ScriptKind,
        invoker: Invoker<'a, 's>,
        func: Option<Object<'s>>,
    ) -> Self {
        Self::begin_with_location(page, scope, kind, invoker, func, None)
    }

    /// Starts timing a call of `func` with an optional pre-captured callback registration location.
    pub fn begin_with_location(
        page: &'a PageDom,
        scope: &'a Scope<'s>,
        kind: ScriptKind,
        invoker: Invoker<'a, 's>,
        func: Option<Object<'s>>,
        location: Option<CallbackLocation>,
    ) -> Self {
        let top_level = super::loaf::ENABLED && !pyro_js::in_script();
        Self::begin_inner(page, scope, kind, invoker, func, location, top_level, top_level)
    }

    /// Starts timing an entry point whose immediate caller in the engine is internal JS plumbing.
    pub fn begin_always(
        page: &'a PageDom,
        scope: &'a Scope<'s>,
        kind: ScriptKind,
        invoker: Invoker<'a, 's>,
        func: Option<Object<'s>>,
    ) -> Self {
        Self::begin_inner(page, scope, kind, invoker, func, None, super::loaf::ENABLED, super::loaf::ENABLED)
    }

    /// Starts timing a `performance.bind` user entry point regardless of outer script nesting.
    pub fn begin_user_entry_point(
        page: &'a PageDom,
        scope: &'a Scope<'s>,
        func: Option<Object<'s>>,
        location: Option<CallbackLocation>,
    ) -> Self {
        let count_top = super::loaf::ENABLED && !pyro_js::in_script();
        Self::begin_inner(page, scope, ScriptKind::UserEntryPoint, Invoker::UserEntryPoint, func, location, super::loaf::ENABLED, count_top)
    }

    fn begin_inner(
        page: &'a PageDom,
        scope: &'a Scope<'s>,
        kind: ScriptKind,
        invoker: Invoker<'a, 's>,
        func: Option<Object<'s>>,
        location: Option<CallbackLocation>,
        measure: bool,
        counts_top_level: bool,
    ) -> Self {
        let start = if measure { page.event_time() } else { None };
        let start_instant = Instant::now();
        if start.is_some() {
            TIMED.with(|n| n.set(n.get() + 1));
        }
        let (synced_style, synced_layout) = pyro_dom::layout::sync_style_and_layout_micros();
        ScriptSpan {
            page,
            scope,
            kind,
            invoker,
            func,
            location,
            start,
            start_instant,
            counts_top_level,
            paused: PAUSED_MICROS.with(|p| p.get()),
            synced: pyro_dom::layout::sync_micros(),
            synced_style,
            synced_layout,
        }
    }
}

impl Drop for ScriptSpan<'_, '_> {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        if self.counts_top_level {
            super::loaf::note_top_level_script(self.page, start);
            if !matches!(self.page.container(), crate::page::FrameContainer::Top) {
                if let Some(ancestors) = self.page.hooks().map(|h| h.same_origin_ancestors()) {
                    for ancestor in &ancestors {
                        if let Some(clock) = ancestor.clock_for_entries() {
                            super::loaf::note_top_level_script(ancestor, clock(self.start_instant));
                        }
                    }
                }
            }
        }
        let Some(end) = self.page.event_time() else { return };
        let duration = end - start;
        if duration < MIN_SCRIPT_MS {
            return;
        }
        let source_page_id = source_page_for_callback(self.page, self.scope, self.func);
        let loc = self.location.take();
        let opaque_loc = loc.as_ref().is_some_and(|l| l.is_opaque);
        // Strip a single `bound ` prefix for non-opaque callbacks while keeping double-bound
        // functions sanitized to `""` so opaque double-bound wrappers cannot leak target names.
        let function_name = if opaque_loc {
            String::new()
        } else {
            self.func
                .map(|f| self.scope.function_name(f))
                .and_then(|name| {
                    if let Some(stripped) = name.strip_prefix("bound ") {
                        (!stripped.starts_with("bound ")).then(|| stripped.to_owned())
                    } else {
                        Some(name)
                    }
                })
                .unwrap_or_default()
        };
        let (loc_url, loc_pos, loc_line, loc_col) = match loc {
            Some(l) => (l.url, l.char_position, l.source_line, l.source_column),
            None => (String::new(), -1, -1, -1),
        };
        let (invoker, source_url, char_position, source_line, source_column) = match &self.invoker {
            Invoker::Fixed(name) => ((*name).to_owned(), loc_url, loc_pos, loc_line, loc_col),
            Invoker::Url(url) => ((*url).to_owned(), (*url).to_owned(), 0, 1, 1),
            Invoker::Listener { event, target, this } => {
                (listener_invoker(self.page, self.scope, *target, &event.state.borrow().ty, *this), loc_url, loc_pos, loc_line, loc_col)
            }
            Invoker::UserEntryPoint => (function_name.clone(), loc_url, loc_pos, loc_line, loc_col),
        };
        finish_script_record(
            self.page,
            self.kind,
            invoker,
            source_url,
            function_name,
            char_position,
            source_line,
            source_column,
            start,
            self.start_instant,
            source_page_id,
            false,
            self.paused,
            self.synced,
            self.synced_style,
            self.synced_layout,
        );
    }
}

/// Owned script span for async module evaluation, which finishes when the evaluation promise settles.
pub struct OwnedModuleScriptSpan {
    page: std::rc::Rc<PageDom>,
    url: String,
    start: f64,
    start_instant: Instant,
    paused: u64,
    synced: u64,
    synced_style: u64,
    synced_layout: u64,
}

impl OwnedModuleScriptSpan {
    /// Starts timing a module script evaluation when LoAF is enabled and `page` has an event clock.
    pub fn begin(page: &std::rc::Rc<PageDom>, url: &str) -> Option<Self> {
        if !super::loaf::ENABLED {
            return None;
        }
        let start = page.event_time()?;
        let start_instant = Instant::now();
        TIMED.with(|n| n.set(n.get() + 1));
        let (synced_style, synced_layout) = pyro_dom::layout::sync_style_and_layout_micros();
        let url = if url.starts_with("\u{1}inline-module-") {
            url.split_once(' ').map_or(url, |(_, base)| base)
        } else {
            url
        };
        Some(Self {
            page: page.clone(),
            url: url.to_owned(),
            start,
            start_instant,
            paused: PAUSED_MICROS.with(|p| p.get()),
            synced: pyro_dom::layout::sync_micros(),
            synced_style,
            synced_layout,
        })
    }

    /// Finishes timing and records the module script entry if it met `MIN_SCRIPT_MS`.
    pub fn finish(self) {
        let source_page_id = self.page.id();
        finish_script_record(
            &self.page,
            ScriptKind::ModuleScript,
            self.url.clone(),
            self.url,
            String::new(),
            0,
            1,
            1,
            self.start,
            self.start_instant,
            source_page_id,
            true,
            self.paused,
            self.synced,
            self.synced_style,
            self.synced_layout,
        );
    }
}

fn source_page_for_callback(page: &PageDom, scope: &Scope<'_>, func: Option<Object<'_>>) -> u64 {
    let Some(f) = func else { return page.id() };
    let Some(realm) = scope.object_realm(f) else { return page.id() };
    let id = realm.id();
    if id == scope.realm_id() || page.realms.borrow().contains_key(&id) {
        return page.id();
    }
    page.hooks().and_then(|h| h.page_id_for_realm(id)).unwrap_or(0)
}

fn attribution_for(observer: &PageDom, source_page_id: u64) -> ScriptWindowRelation {
    if source_page_id == observer.id() {
        return ScriptWindowRelation::SelfWindow;
    }
    if source_page_id == 0 {
        return ScriptWindowRelation::Other;
    }
    observer.hooks().map_or(ScriptWindowRelation::Other, |h| h.script_window_relation(source_page_id))
}

#[allow(clippy::too_many_arguments)]
fn finish_script_record(
    page: &PageDom,
    kind: ScriptKind,
    invoker: String,
    source_url: String,
    function_name: String,
    char_position: i32,
    source_line: i32,
    source_column: i32,
    start: f64,
    start_instant: Instant,
    source_page_id: u64,
    counts_top_level: bool,
    paused: u64,
    synced: u64,
    synced_style: u64,
    synced_layout: u64,
) {
    let ancestors = page.hooks().map(|h| h.same_origin_ancestors()).unwrap_or_default();
    if counts_top_level {
        super::loaf::note_top_level_script(page, start);
        for ancestor in &ancestors {
            if let Some(clock) = ancestor.clock_for_entries() {
                super::loaf::note_top_level_script(ancestor, clock(start_instant));
            }
        }
    }
    let Some(end) = page.event_time() else { return };
    let duration = end - start;
    if duration < MIN_SCRIPT_MS {
        return;
    }
    RECORDED.with(|n| n.set(n.get() + 1));
    let micros = |now: u64, before: u64| now.saturating_sub(before) as f64 / 1000.0;
    let pause = micros(PAUSED_MICROS.with(|p| p.get()), paused).min(duration);
    let forced = micros(pyro_dom::layout::sync_micros(), synced).min(duration - pause);
    let (now_style, now_layout) = pyro_dom::layout::sync_style_and_layout_micros();
    let mut forced_style = micros(now_style, synced_style).min(forced);
    let forced_layout = micros(now_layout, synced_layout).min((forced - forced_style).max(0.0));
    if forced_style + forced_layout > forced {
        forced_style = (forced - forced_layout).max(0.0);
    }
    let base_record = ScriptRecord {
        kind,
        invoker,
        source_url,
        function_name,
        char_position,
        source_line,
        source_column,
        start,
        duration,
        pause,
        forced_style_and_layout: forced,
        forced_style,
        forced_layout,
        source_page_id,
        attribution: attribution_for(page, source_page_id),
    };
    for ancestor in &ancestors {
        let Some(clock) = ancestor.clock_for_entries() else { continue };
        let mut ancestor_record = base_record.clone();
        ancestor_record.start = clock(start_instant);
        ancestor_record.attribution = attribution_for(ancestor, source_page_id);
        super::loaf::push_script(ancestor, ancestor_record);
    }
    super::loaf::push_script(page, base_record);
}

/// `<TAG>#id.on<type>` for an element with an id, `<TAG>[src="…"].on<type>` with a `src`, else
/// `<TAG>.on<type>`; a target that is no element is named by its interface (`XMLHttpRequest`).
fn listener_invoker(page: &PageDom, scope: &Scope<'_>, target: TargetKey, ty: &str, this: Option<Object<'_>>) -> String {
    if page.window_target() == Some(target) {
        return format!("Window.on{ty}");
    }
    let element = {
        let dom = page.dom.borrow();
        dom.key_node(target).and_then(|id| {
            let tag = dom.tag_name(id).ok()?;
            let attr = |name: &str| dom.get_attribute(id, name).ok().flatten().filter(|v| !v.is_empty());
            Some(match (attr("id"), attr("src")) {
                (Some(id), _) => format!("{tag}#{id}"),
                (None, Some(src)) => format!("{tag}[src=\"{src}\"]"),
                (None, None) => tag,
            })
        })
    };
    let name = element.unwrap_or_else(|| {
        this.map(|o| scope.interface_name(o)).filter(|n| !n.is_empty()).unwrap_or_else(|| "EventTarget".to_owned())
    });
    format!("{name}.on{ty}")
}

/// The payload of a `PerformanceScriptTiming` wrapper.
pub struct ScriptData {
    base: PerformanceEntryData,
    record: ScriptRecord,
}

pub struct PerformanceScriptTiming;

impl JsClass for PerformanceScriptTiming {
    const NAME: &'static str = "PerformanceScriptTiming";
    type Data = ScriptData;
    type Parent = PerformanceEntry;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ScriptData| &d.base);
        def.getter("invoker", |s, d| Ok(s.string(&d.record.invoker)));
        def.getter("invokerType", |s, d| Ok(s.string(d.record.kind.name())));
        def.getter("windowAttribution", |s, d| Ok(s.string(d.record.attribution.as_str())));
        def.getter("executionStart", |s, d| Ok(s.number(d.record.start)));
        def.getter("sourceURL", |s, d| Ok(s.string(&d.record.source_url)));
        def.getter("sourceFunctionName", |s, d| Ok(s.string(&d.record.function_name)));
        def.getter("sourceCharPosition", |s, d| Ok(s.number(f64::from(d.record.char_position))));
        def.getter("sourceLine", |s, d| Ok(s.number(f64::from(d.record.source_line))));
        def.getter("sourceColumn", |s, d| Ok(s.number(f64::from(d.record.source_column))));
        def.getter("pauseDuration", |s, d| Ok(s.number(d.record.pause)));
        def.getter("forcedStyleAndLayoutDuration", |s, d| Ok(s.number(d.record.forced_style_and_layout)));
        def.getter("forcedStyleDuration", |s, d| Ok(s.number(d.record.forced_style)));
        def.getter("forcedLayoutDuration", |s, d| Ok(s.number(d.record.forced_layout)));
        def.getter("window", |s, d| {
            match d.record.attribution {
                ScriptWindowRelation::Other => Ok(s.null()),
                ScriptWindowRelation::SelfWindow => Ok(s.global().value()),
                ScriptWindowRelation::Descendant
                | ScriptWindowRelation::Ancestor
                | ScriptWindowRelation::SamePage => {
                    let window = crate::target::page_of(s)
                        .ok()
                        .and_then(|page| page.hooks()?.script_window_object(s, d.record.source_page_id));
                    Ok(window.unwrap_or_else(|| s.null()))
                }
            }
        });
        def.method("toJSON", 0, |s, d, _a| {
            let r = &d.record;
            let o = s.object();
            o.set("name", s.string("script"))?;
            o.set("entryType", s.string("script"))?;
            o.set("startTime", s.number(r.start))?;
            o.set("duration", s.number(r.duration))?;
            o.set("invoker", s.string(&r.invoker))?;
            o.set("invokerType", s.string(r.kind.name()))?;
            o.set("windowAttribution", s.string(r.attribution.as_str()))?;
            o.set("executionStart", s.number(r.start))?;
            o.set("sourceURL", s.string(&r.source_url))?;
            o.set("sourceFunctionName", s.string(&r.function_name))?;
            o.set("sourceCharPosition", s.number(f64::from(r.char_position)))?;
            o.set("sourceLine", s.number(f64::from(r.source_line)))?;
            o.set("sourceColumn", s.number(f64::from(r.source_column)))?;
            o.set("pauseDuration", s.number(r.pause))?;
            o.set("forcedStyleAndLayoutDuration", s.number(r.forced_style_and_layout))?;
            o.set("forcedStyleDuration", s.number(r.forced_style))?;
            o.set("forcedLayoutDuration", s.number(r.forced_layout))?;
            Ok(o.value())
        });
    }
}

/// The frozen `scripts` array of a frame's records, in `s`'s realm.
pub(super) fn wrap_scripts<'s>(s: &Scope<'s>, records: &[ScriptRecord]) -> JsResult<Value<'s>> {
    // Rooted one by one: building a wrapper may collect the ones made before.
    let mut rooted = pyro_js::RootedVec::new();
    for record in records {
        let base = PerformanceEntryData::new("script", "script", record.start, record.duration);
        rooted.push(s, s.wrap::<PerformanceScriptTiming>(ScriptData { base, record: record.clone() }, None)?.value());
    }
    s.frozen_array(&rooted.iter(s).collect::<Vec<_>>())
}
