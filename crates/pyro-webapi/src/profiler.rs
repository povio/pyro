//! JS Self-Profiling (https://wicg.github.io/js-self-profiling/): `Profiler` on a window, made in JS
//! (profiler.js) on a realm's first use. What is native is JavaScriptCore's sampling profiler and a few answers
//! about the document:
//!
//!  - the document's `Document-Policy: js-profiling` (`PageDom::set_js_profiling`, set by the loader at commit):
//!    without it the constructor throws `NotAllowedError`;
//!  - which scripts the document fetched cross-origin without CORS (`PageDom::script_errors_muted`, the "muted
//!    errors" set): their frames are not observable and are cut from the traces;
//!  - which cross-origin scripts the document fetched itself (`PageDom::script_fetched`): the sampler is the
//!    thread's, and a cross-origin frame's scripts run on it too, so a script that is neither the document's own,
//!    fetched by it, nor same-origin with it is not shown;
//!  - whose each sample is. The sampler sees every frame, popup and tab of the thread, and JavaScriptCore names
//!    only a frame's source, not its document. `pyro_js::take_entry_log` says which realm's script the thread was
//!    in at each moment (the realm of the innermost Rust-to-JavaScript entry), and a sample goes to that realm's
//!    profilers alone. That log is a first lock, and a leaky one, so the URL rules are a second: the log says nothing
//!    of a promise job another realm queued (its `unload` listener, run synchronously by this realm's
//!    `iframe.remove()`), which JavaScriptCore runs when the outermost lock is released, inside this realm's entry; and
//!    the sampler reads the clock, then stops the thread, so a stack can belong to the realm that started running in
//!    between ([`GUARD`]). A sample whose stack starts in a script that is not this document's is dropped, not kept
//!    empty: its presence would tell when another document ran. Everything is parsed and filtered here: no raw
//!    sample is ever a JS value, so nothing a page patched in its own realm (`JSON.parse`, `URL`, `Map`, iterators)
//!    sees another document's data. Memory is bounded in frames as well as samples ([`MAX_FRAMES`], [`PENDING_MAX`],
//!    [`PENDING_FRAMES_MAX`]).
//!  - the sampler's start/pause (one sampler per JavaScriptCore context group, so per thread, shared by every
//!    realm that has a running `Profiler`), its samples, and its clock.
//!
//! The first `new Profiler()` of a thread creates the sampler (`JSContextGroupEnableSamplingProfiler`). Nothing
//! else does: a document that merely allows profiling costs the thread nothing, and no other tab pays for it until
//! someone constructs a `Profiler`. After that the sampler thread stays for the life of the process (JavaScriptCore
//! has no call to stop it): every later outermost script entry of the thread takes the sampler's lock twice
//! (`JSLock::didAcquireLock` -> `SamplingProfiler::noticeJSLockAcquisition`, `VMEntryScope::setUpSlow` ->
//! `noticeVMEntry`; Source/JavaScriptCore/runtime/JSLock.cpp, VMEntryScope.cpp, SamplingProfiler.cpp) and the sampler
//! thread wakes every `JSC_sampleInterval` (10 ms) to take it once more, paused or not. The cost of creating it late:
//! the sampler learns which thread runs script only at the next lock acquisition, so the profile of the first
//! `Profiler` of a thread has no samples of the task that constructed it (a test that constructs one and spins in
//! the same task sees an empty trace; every later task, and every later `Profiler`, is sampled from its start). A
//! one-line JavaScriptCore patch (`VM::enableSamplingProfiler` calling
//! `noticeCurrentThreadAsJSCExecutionThread()`) would remove that.
//!
//! The samples are drained into the running profilers from one host timer per realm (profiler.js, the media
//! timers' mechanism: no `setTimeout` id, and the page's event loop can go idle) and when one stops.

use std::cell::RefCell;

use pyro_js::{ClassDef, JsClass, JsResult, Object, Persistent, RealmId, Scope, WeakRealm};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpProfiler",
    source: include_str!("profiler.js"),
    url: "pyro://internal/profiler.js",
    natives: Some(natives),
};

/// `Profiler` on a window global.
pub(crate) fn define<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "Profiler");
}

/// Installs `Profiler` on a `DedicatedWorkerGlobalScope`.
pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    struct Profiler;
    impl pyro_js::LazyGlobalInterface for Profiler {
        const NAME: &'static str = "Profiler";
        fn value<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Value<'s>> {
            MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
        }
    }
    s.define_lazy_global_interface::<Profiler>()
}

/// One frame of a sample as JavaScriptCore reports it. Parsed and filtered here, in Rust: the sampler sees the whole
/// thread, so raw samples hold other documents' script URLs and function names, which no page-visible JS value (and
/// no JS function a page could have patched) may ever see.
struct RawFrame {
    name: String,
    /// JavaScriptCore's id of the frame's source: [`NATIVE_SOURCE`] (or 0) for native code.
    source_id: u64,
    /// A function of JavaScriptCore's own builtins (`Array.prototype.forEach`).
    builtin: bool,
    url: Option<String>,
}

/// The source id JavaScriptCore gives native frames (`internalSourceID`: host functions, C code, unknown frames).
const NATIVE_SOURCE: u64 = u32::MAX as u64;

/// One sample: its time (the sampler's clock, seconds) and its stack, root first.
struct Sample {
    at: f64,
    frames: Vec<RawFrame>,
}

/// A realm with a running `Profiler`, and the samples that were taken while it ran script and not yet handed over.
struct Running {
    realm_id: RealmId,
    realm: WeakRealm,
    pending: Vec<Sample>,
    /// The frames of `pending`, in all.
    frames: usize,
}

/// The most frames of a sample that are kept (the root-most: where the sample's owner is told).
const MAX_FRAMES: usize = 256;
/// The most samples, and the most frames in all, a realm keeps waiting for its next drain (the oldest go first).
const PENDING_MAX: usize = 1 << 15;
const PENDING_FRAMES_MAX: usize = 1 << 20;

thread_local! {
    /// The realms of this thread with a running `Profiler`: the sampler runs while there is one. JavaScriptCore's
    /// sampler is one per thread and a drain empties it; each sample goes to the one realm whose script was running
    /// when it was taken (`pyro_js::take_entry_log`), and to no other. A realm that is gone without stopping its
    /// profilers (its document navigated away) is dropped at the next change.
    static RUNNING: RefCell<Vec<Running>> = const { RefCell::new(Vec::new()) };
}

/// A `Profiler` of `s`'s realm started (its first one): the sampler runs. False: this JavaScriptCore has none.
fn start(s: &Scope<'_>) -> bool {
    if !s.sampling_profiler_enable() {
        return false;
    }
    let first = RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        running.retain(|r| r.realm.upgrade().is_some());
        let first = running.is_empty();
        if !running.iter().any(|r| r.realm_id == s.realm_id()) {
            running.push(Running { realm_id: s.realm_id(), realm: s.realm().downgrade(), pending: Vec::new(), frames: 0 });
        }
        first
    });
    if first {
        // Which realm runs script from now on: what tells whose a sample is.
        pyro_js::record_entries(true);
    }
    true
}

/// The last `Profiler` of `s`'s realm stopped: the sampler is paused when no other realm has one.
fn stop(s: &Scope<'_>) {
    let none_left = RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        running.retain(|r| r.realm_id != s.realm_id() && r.realm.upgrade().is_some());
        running.is_empty()
    });
    if none_left {
        pyro_js::record_entries(false);
        s.sampling_profiler_disable();
    }
}

/// The document of `page` is going away (`PageDom::release_activity`: its frame navigated, it was closed or
/// disposed): its realms' profilers can no longer be stopped or read. They leave `RUNNING` now, and when no realm of
/// the thread has a profiler any more the sampler is paused and entry logging stops, so a page that started a
/// `Profiler` and navigated away leaves neither running for the tabs that remain. O(1) when no profiler runs.
pub(crate) fn page_gone(page: &PageDom) {
    if RUNNING.with(|running| running.borrow().is_empty()) {
        return;
    }
    let ids: Vec<RealmId> = page.realms.borrow().keys().copied().collect();
    let emptied = RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        running.retain(|r| !ids.contains(&r.realm_id) && r.realm.upgrade().is_some());
        running.is_empty()
    });
    if emptied {
        pyro_js::record_entries(false);
        pyro_js::sampling_profiler_disable_on_thread();
    }
}

/// For a browser thread about to serve another client ([`crate::thread_state::reset_thread`]): realms that are gone
/// leave `RUNNING`, and with none left the sampler is paused and entry logging stops. Names the static when a live
/// realm still has a profiler running (a page of the old client is alive).
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if RUNNING.with(|running| running.borrow().is_empty()) {
        return None;
    }
    let emptied = RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        running.retain(|r| r.realm.upgrade().is_some());
        running.is_empty()
    });
    if emptied {
        pyro_js::record_entries(false);
        pyro_js::sampling_profiler_disable_on_thread();
        return None;
    }
    Some("profiler::RUNNING")
}

/// JavaScriptCore's JSON of samples (`Scope::sampling_profiler_take`) as samples.
fn parse(json: &str) -> Vec<Sample> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    let mut urls = std::collections::HashMap::new();
    for source in v["sources"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        if let (Some(id), Some(url)) = (source["sourceID"].as_f64(), source["url"].as_str()) {
            if !url.is_empty() {
                urls.insert(id as u64, url.to_owned());
            }
        }
    }
    let mut samples = Vec::new();
    for trace in v["traces"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let Some(at) = trace["timestamp"].as_f64() else { continue };
        let leaf_first = trace["frames"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let frames = leaf_first
            .iter()
            .rev()
            .take(MAX_FRAMES)
            .map(|f| {
                let source_id = f["sourceID"].as_f64().unwrap_or(0.0) as u64;
                RawFrame {
                    name: f["name"].as_str().unwrap_or("").to_owned(),
                    source_id,
                    builtin: f["flags"].as_f64().is_some_and(|flags| (flags as u32) & 1 != 0),
                    url: urls.get(&source_id).cloned(),
                }
            })
            .collect();
        samples.push(Sample { at, frames });
    }
    samples
}

/// How long after a sample's time another realm may start running script before the sample is not trusted to be the
/// first realm's. JavaScriptCore reads the clock for a sample, then suspends the thread, and nothing bounds the gap
/// (the sampler thread can be descheduled in between): two sampler intervals (`JSC_sampleInterval`, 10 ms) is far
/// past what a loaded machine shows, and a sample lost this way is only a missing one. It is the first lock; the URL
/// rules of [`visible`] are the second.
const GUARD: f64 = 0.02;

/// The realm whose script ran at time `at`, by the entry log (oldest first); none when the log does not say, or
/// when the realm changed within [`GUARD`] after `at`.
fn owner_at(log: &[(f64, Option<RealmId>)], at: f64) -> Option<RealmId> {
    let after = log.partition_point(|(changed, _)| *changed <= at);
    let owner = after.checked_sub(1).and_then(|i| log[i].1)?;
    for (changed, realm) in &log[after..] {
        if *changed > at + GUARD {
            break;
        }
        // The end of a task (no script) is no other realm: only another realm's entry spoils the owner.
        if realm.is_some() && *realm != Some(owner) {
            return None;
        }
    }
    Some(owner)
}

/// Whether a script at `url` may show in a profile of the document at `doc`: its own URL, a script it fetched, or
/// a script of its own origin. (A script of another document is never in a sample of this one, which is routed by
/// realm; this is the second lock.)
fn shown(url: &str, doc: Option<&::url::Url>, fetched: &dyn Fn(&str) -> bool) -> bool {
    if doc.is_some_and(|d| d.as_str() == url) || fetched(url) {
        return true;
    }
    let (Some(doc), Ok(parsed)) = (doc, ::url::Url::parse(url)) else { return false };
    let origin = parsed.origin();
    origin.is_tuple() && origin == doc.origin()
}

/// The frames of `stack` (root first) a profile of the document may show, as (name, resource), or `None` when the
/// sample is not the document's to have at all. The stack ends where a frame is not the document's to see: a script
/// it fetched cross-origin without CORS (`muted`: its own, but unobservable, so the sample stays, empty from there),
/// a script that is neither its own nor same-origin, or script code that has no URL (`eval`, `new Function`, a
/// string handler: nothing says whose it is). What such a frame called goes with it; its callers stay. A stack that
/// ends at a foreign or unattributable frame before any script of the document was seen (its root is foreign: a
/// microtask of another realm run inside this one's entry, or a sample taken just after that realm started) is
/// dropped whole. Engine-internal scripts are skipped, native and builtin frames have no resource, and a stack of
/// nothing but those says nothing of whose it is: dropped too.
fn visible(
    stack: &[RawFrame],
    doc: Option<&::url::Url>,
    muted: &dyn Fn(&str) -> bool,
    fetched: &dyn Fn(&str) -> bool,
) -> Option<Vec<(String, Option<String>)>> {
    let mut out = Vec::new();
    let mut own_script = false;
    for frame in stack {
        if frame.builtin {
            out.push((frame.name.clone(), None));
            continue;
        }
        match &frame.url {
            Some(url) => {
                if url.starts_with("pyro://") || url.starts_with("lightpanda://") {
                    continue;
                }
                if muted(url) {
                    return Some(out);
                }
                if !shown(url, doc, fetched) {
                    return own_script.then_some(out);
                }
                own_script = true;
                out.push((frame.name.clone(), Some(url.clone())));
            }
            None if frame.source_id == 0 || frame.source_id == NATIVE_SOURCE => {
                if !frame.name.starts_with("(unknown") {
                    out.push((frame.name.clone(), None));
                }
            }
            None => return own_script.then_some(out),
        }
    }
    own_script.then_some(out)
}

/// The samples taken while `s`'s realm ran script and not yet handed over: a drain of the sampler, whose samples go
/// to the realms they belong to, then this realm's.
fn drain(s: &Scope<'_>) -> Vec<Sample> {
    let fresh = s.sampling_profiler_take();
    let log = pyro_js::take_entry_log();
    RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        for sample in fresh.as_deref().map(parse).unwrap_or_default() {
            let Some(owner) = owner_at(&log, sample.at) else { continue };
            if let Some(realm) = running.iter_mut().find(|r| r.realm_id == owner) {
                realm.frames += sample.frames.len();
                realm.pending.push(sample);
            }
        }
        for realm in running.iter_mut() {
            // The oldest go first, past either bound.
            let mut drop_to = 0;
            while realm.pending.len() - drop_to > PENDING_MAX || (realm.frames > PENDING_FRAMES_MAX && drop_to < realm.pending.len()) {
                realm.frames -= realm.pending[drop_to].frames.len();
                drop_to += 1;
            }
            realm.pending.drain(..drop_to);
        }
        running
            .iter_mut()
            .find(|r| r.realm_id == s.realm_id())
            .map(|r| {
                r.frames = 0;
                std::mem::take(&mut r.pending)
            })
            .unwrap_or_default()
    })
}

/// The URL of `page`'s document.
fn document_url(page: &PageDom) -> Option<::url::Url> {
    let dom = page.dom.borrow();
    let data = dom.document_data(page.document()).ok()?;
    ::url::Url::parse(&data.url.to_string()).ok()
}

/// `samples` as JS arrays `[time, name, resource, name, resource, ...]` (the stack root first, `undefined` for no
/// resource) after the document's filter: all that reaches script.
fn to_js<'s>(s: &Scope<'s>, samples: &[Sample]) -> JsResult<pyro_js::Object<'s>> {
    let page = crate::target::page_of(s)?;
    let doc = document_url(&page);
    let out = s.array(&[])?;
    let mut next = 0;
    for sample in samples {
        let Some(stack) = visible(
            &sample.frames,
            doc.as_ref(),
            &|u: &str| page.script_errors_muted(u),
            &|u: &str| page.script_fetched(u),
        ) else {
            continue;
        };
        let item = s.array(&[])?;
        item.set_index(0, s.number(sample.at))?;
        for (k, (name, resource)) in stack.iter().enumerate() {
            item.set_index(1 + 2 * k as u32, s.string(name))?;
            item.set_index(2 + 2 * k as u32, resource.as_deref().map_or_else(|| s.undefined(), |r| s.string(r)))?;
        }
        out.set_index(next, item.value())?;
        next += 1;
    }
    Ok(out)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // active(): the realm's document is fully active; allowed(): its `Document-Policy` allows `js-profiling`.
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    native.set_atom("allowed", s.function("allowed", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.js_profiling_allowed())))?.value())?;
    // enable() / disable(): the realm's first `Profiler` started / its last one stopped; enable() is false when this
    // JavaScriptCore has no sampling profiler.
    native.set_atom("enable", s.function("enable", |s, _, _| Ok(s.boolean(start(s))))?.value())?;
    native.set_atom(
        "disable",
        s.function("disable", |s, _, _| {
            stop(s);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // take(): the samples taken while this realm ran script since it last asked, filtered for its document, as arrays
    // `[time, name, resource, name, resource, ...]` (see `to_js`).
    native.set_atom("take", s.function("take", |s, _, _| Ok(to_js(s, &drain(s))?.value()))?.value())?;
    // clock(): now on the clock of the samples' timestamps, in seconds.
    native.set_atom("clock", s.function("clock", |s, _, _| Ok(s.number(pyro_js::monotonic_seconds())))?.value())?;
    // timer(ms, fn) -> id: runs `fn` once after `ms` on a host timer that takes no `setTimeout` id and does not keep
    // the page's event loop busy (the media timers' mechanism); -1 when the realm has no event loop to time it.
    native.set_atom(
        "timer",
        s.function("timer", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let delay = crate::util::delay_from_ms(args.get(0).to_number()?);
            let callback = Persistent::new(s, args.get(1));
            let realm = s.realm().downgrade();
            let Some(hooks) = page.hooks() else { return Ok(s.number(-1.0)) };
            let id = hooks.set_media_timer(
                delay,
                Box::new(move || {
                    let Some(realm) = realm.upgrade() else { return };
                    let Ok(s) = realm.scope() else { return };
                    if let Some(f) = callback.get(&s).as_object() {
                        if let Err(e) = f.call(None, &[]) {
                            s.report_exception(&e);
                        }
                    }
                }),
            );
            Ok(s.number(id.map_or(0.0, |id| id as f64)))
        })?
        .value(),
    )?;
    // clearTimer(id): cancels a timer `timer` returned.
    native.set_atom(
        "clearTimer",
        s.function("clearTimer", |s, _, args| {
            let id = args.get(0).to_number()?;
            if id >= 1.0 {
                if let Some(hooks) = crate::target::page_of(s)?.hooks() {
                    hooks.clear_media_timer(id as u64);
                }
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(name: &str, source_id: u64, url: Option<&str>, builtin: bool) -> RawFrame {
        RawFrame { name: name.to_owned(), source_id, builtin, url: url.map(str::to_owned) }
    }

    fn run(stack: &[RawFrame]) -> Option<Vec<String>> {
        let doc = ::url::Url::parse("https://a.test/page.html").unwrap();
        let muted = |u: &str| u == "https://a.test/muted.js";
        let fetched = |u: &str| u == "https://cdn.test/lib.js";
        visible(stack, Some(&doc), &muted, &fetched).map(|shown| shown.into_iter().map(|(n, _)| n).collect())
    }

    #[test]
    fn foreign_muted_and_unattributable_frames_end_the_stack() {
        let stack = vec![
            frame("(program)", 1, Some("https://a.test/page.html"), false),
            frame("lib", 2, Some("https://cdn.test/lib.js"), false),
            frame("engine", 3, Some("pyro://internal/helpers.js"), false),
            frame("forEach", 9, None, true),
            frame("native", NATIVE_SOURCE, None, false),
            frame("native0", 0, None, false),
            frame("own", 4, Some("https://a.test/own.js"), false),
            frame("foreign", 5, Some("https://b.test/other.js"), false),
            frame("after", 6, Some("https://a.test/own.js"), false),
        ];
        assert_eq!(run(&stack).unwrap(), ["(program)", "lib", "forEach", "native", "native0", "own"]);
        // A script the document fetched without CORS is its own but unobservable: the sample stays, empty from there.
        let stack = vec![
            frame("root", 1, Some("https://a.test/page.html"), false),
            frame("m", 2, Some("https://a.test/muted.js"), false),
            frame("leaf", 1, Some("https://a.test/page.html"), false),
        ];
        assert_eq!(run(&stack).unwrap(), ["root"]);
        let muted_root = vec![frame("m", 2, Some("https://a.test/muted.js"), false), frame("leaf", 1, Some("https://a.test/page.html"), false)];
        assert_eq!(run(&muted_root).unwrap(), Vec::<String>::new());
        // Script code with no URL cuts like a foreign one.
        let stack = vec![
            frame("root", 1, Some("https://a.test/page.html"), false),
            frame("eval", 7, None, false),
            frame("leaf", 1, Some("https://a.test/page.html"), false),
        ];
        assert_eq!(run(&stack).unwrap(), ["root"]);
    }

    /// Another realm's microtask run inside this realm's entry, or a stack taken just after another realm started: the
    /// root is not the document's, whatever the leaf is. No sample, not an empty one.
    #[test]
    fn a_stack_with_a_foreign_root_is_no_sample() {
        let foreign_root_own_leaf = vec![
            frame("foreignJob", 5, Some("https://b.test/other.js"), false),
            frame("own", 1, Some("https://a.test/page.html"), false),
        ];
        assert_eq!(run(&foreign_root_own_leaf), None);
        let eval_root = vec![frame("evalJob", 7, None, false), frame("own", 1, Some("https://a.test/page.html"), false)];
        assert_eq!(run(&eval_root), None);
        // Native frames before the foreign one say nothing of whose it is.
        let native_then_foreign = vec![
            frame("native", NATIVE_SOURCE, None, false),
            frame("forEach", 9, None, true),
            frame("foreignJob", 5, Some("https://b.test/other.js"), false),
        ];
        assert_eq!(run(&native_then_foreign), None);
        // A stack of nothing but engine and native frames is nobody's.
        let internal = vec![frame("engine", 3, Some("pyro://internal/helpers.js"), false), frame("native", NATIVE_SOURCE, None, false)];
        assert_eq!(run(&internal), None);
        // Own root, foreign leaf: the own prefix stays.
        let own_then_foreign = vec![frame("own", 1, Some("https://a.test/page.html"), false), frame("foreignLeaf", 5, Some("https://b.test/other.js"), false)];
        assert_eq!(run(&own_then_foreign).unwrap(), ["own"]);
        // No document URL: only the document's own fetches could show, and there are none.
        assert!(visible(&own_then_foreign, None, &|_| false, &|_| false).is_none());
    }

    #[test]
    fn samples_belong_to_the_realm_that_ran() {
        let a = RealmId(1);
        let b = RealmId(2);
        let log = vec![(10.0, Some(a)), (20.0, Some(b)), (30.0, None), (40.0, Some(a))];
        assert_eq!(owner_at(&log, 5.0), None);
        assert_eq!(owner_at(&log, 15.0), Some(a));
        assert_eq!(owner_at(&log, 25.0), Some(b));
        assert_eq!(owner_at(&log, 35.0), None);
        assert_eq!(owner_at(&log, 45.0), Some(a));
        // Another realm starts within the guard after the sample's time: not trusted.
        assert_eq!(owner_at(&log, 19.999), None);
        assert_eq!(owner_at(&log, 20.0 - GUARD - 0.001), Some(a));
        // The same realm entered again changes nothing.
        // The end of a task (no script) is not another realm: a task's last samples are its own.
        assert_eq!(owner_at(&log, 29.99), Some(b));
        let short = vec![(10.0, None), (10.001, Some(a)), (10.004, None)];
        assert_eq!(owner_at(&short, 10.002), Some(a));
        let again = vec![(10.0, Some(a)), (10.5, Some(a)), (11.0, Some(a))];
        assert_eq!(owner_at(&again, 10.2), Some(a));
    }

    #[test]
    fn parses_the_samplers_json_root_first() {
        let json = r#"{"interval":0.01,"traces":[{"timestamp":12.5,"frames":[{"sourceID":2,"name":"leaf","flags":0},{"sourceID":0,"name":"forEach","flags":1},{"sourceID":1,"name":"(program)"}]}],"sources":[{"sourceID":1,"url":"https://a.test/p.html"},{"sourceID":2,"url":"https://a.test/s.js"}]}"#;
        let samples = parse(json);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].at, 12.5);
        let frames = &samples[0].frames;
        assert_eq!(frames.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["(program)", "forEach", "leaf"]);
        assert!(frames[1].builtin && !frames[0].builtin);
        assert_eq!(frames[0].url.as_deref(), Some("https://a.test/p.html"));
        assert_eq!(frames[1].url, None);
        assert!(parse("not json").is_empty());
    }
}
