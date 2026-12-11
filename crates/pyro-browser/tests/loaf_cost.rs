//! What Long Animation Frames' script bookkeeping costs per callback (round 9 rule: a per-task
//! observer needs an idle check and a counter test, never a wall-clock one).
//!
//! Every native-to-JavaScript entry point (a timer, a listener, an animation frame callback) is
//! timed with two clock reads. A callback shorter than 5 ms makes no record: no invoker string, no
//! function name lookup (a JavaScript helper call), no allocation. Only a script of 5 ms or more is
//! kept, for the frame that closes (and only up to 128 per frame).
use pyro_browser::BrowserThread;
use pyro_js::Realm;
use std::time::{Duration, Instant};

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope
        .eval(source, Some("loaf-cost-test.js"), 1)
        .unwrap_or_else(|e| panic!("{source}: {}", e.details(&scope).text()))
        .to_string()
        .unwrap()
}

fn page(t: &mut BrowserThread) -> Realm {
    let page = t.browser.create_page().unwrap();
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(3)));
    t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone()
}

#[test]
fn short_callbacks_are_timed_but_never_recorded() {
    let mut t = crate::browser_thread().unwrap();
    let realm = page(&mut t);
    let before = pyro_webapi::perf::script::counters();
    // No observer of long-animation-frame: 500 timers and 50 animation frame callbacks, all short.
    eval(
        &realm,
        "globalThis.ran = 0; for (let i = 0; i < 500; i++) setTimeout(() => { ran++; }, 0); \
         for (let i = 0; i < 50; i++) requestAnimationFrame(() => { ran++; });",
    );
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(5)));
    assert_eq!(eval(&realm, "String(ran)"), "550");
    let after = pyro_webapi::perf::script::counters();
    // Each entry point is counted once (the work per callback is those counters' constant), and
    // none was long enough to be recorded.
    assert!(after.0 - before.0 >= 550, "entry points timed: {before:?} -> {after:?}");
    assert_eq!(after.1, before.1, "a short callback must not be recorded: {before:?} -> {after:?}");
}

#[test]
fn a_long_callback_is_recorded_for_its_observer() {
    let mut t = crate::browser_thread().unwrap();
    let realm = page(&mut t);
    let before = pyro_webapi::perf::script::counters();
    eval(
        &realm,
        "globalThis.seen = ''; \
         new PerformanceObserver(list => { for (const e of list.getEntries()) \
           seen += e.scripts.map(s => s.invokerType + ':' + s.invoker).join() + ';'; }) \
           .observe({ type: 'long-animation-frame' }); \
         setTimeout(function busy() { const end = performance.now() + 80; while (performance.now() < end) {} }, 0);",
    );
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(5)));
    let after = pyro_webapi::perf::script::counters();
    assert!(after.1 > before.1, "the long callback must be recorded: {before:?} -> {after:?}");
    assert!(eval(&realm, "seen").contains("user-callback:TimerHandler:setTimeout"), "seen: {}", eval(&realm, "seen"));
}

#[test]
fn subframe_raf_promise_attribution() {
    let mut t = crate::browser_thread().unwrap();
    let realm = page(&mut t);
    eval(
        &realm,
        "globalThis.seen = []; \
         new PerformanceObserver(list => { \
           for (const e of list.getEntries()) { \
             seen.push({ dur: e.duration, scripts: e.scripts.map(s => ({ t: s.invokerType, i: s.invoker, attr: s.windowAttribution, same: s.window === f.contentWindow, winNull: s.window === null })) }); \
           } \
         }).observe({ type: 'long-animation-frame' }); \
         globalThis.f = document.createElement('iframe'); \
         document.body.appendChild(f); \
         (async () => { \
           await new f.contentWindow.Promise(resolve => f.contentWindow.requestAnimationFrame(resolve)); \
           const end = performance.now() + 80; while (performance.now() < end) {} \
         })();",
    );
    t.run_until_idle(Some(Instant::now() + Duration::from_secs(2)));
    let res = eval(&realm, "JSON.stringify(seen)");
    assert!(
        res.contains("\"attr\":\"descendant\"") && res.contains("\"same\":true"),
        "expected descendant-attributed script on parent LoAF: {res}"
    );
}
