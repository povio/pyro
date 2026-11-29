//! The entry log JS Self-Profiling attributes the sampler's samples with (`record_entries`, `take_entry_log`), and its
//! clock: the same one JavaScriptCore stamps its samples with.
//!
//! Both clocks are WTF's `MonotonicTime::now()`: the sampler's stamps come from `Stopwatch::elapsedTimeAndTimestamp`
//! (Source/WTF/wtf/Stopwatch.h), which reads `MonotonicTime::now()`, and `SamplingProfiler::stackTracesAsJSON`
//! writes `timestamp.secondsSinceEpoch()` (Source/JavaScriptCore/runtime/SamplingProfiler.cpp); `MonotonicTime::now()`
//! (Source/WTF/wtf/CurrentTime.cpp) is `mach_absolute_time` scaled by the timebase on Darwin and
//! `clock_gettime(CLOCK_MONOTONIC)` on Linux, which is what `pyro_js::monotonic_seconds` reads.
use pyro_js::*;

/// A realm whose script has `native(f)` (calls `f` from Rust) and `nativeOther()` (runs script in `other` from Rust:
/// a nested entry into the other realm).
fn realm_with_natives(engine: &Engine, other: &Realm) -> Realm {
    let realm = engine.create_realm(Default::default()).unwrap();
    let s = realm.scope().unwrap();
    let native = s
        .function("native", |s, _, args| {
            args.get(0).as_object().unwrap().call(None, &[])?;
            Ok(s.undefined())
        })
        .unwrap();
    s.global().set("native", native.value()).unwrap();
    let other = other.downgrade();
    let native_other = s
        .function("nativeOther", move |s, _, _| {
            let other = other.upgrade().unwrap();
            other.scope().unwrap().eval("1", None, 1)?;
            Ok(s.undefined())
        })
        .unwrap();
    s.global().set("nativeOther", native_other.value()).unwrap();
    drop(s);
    realm
}

#[test]
fn nested_entries_are_logged_innermost_and_off_means_no_log() {
    let engine = Engine::new().unwrap();
    let other = engine.create_realm(Default::default()).unwrap();
    let realm = realm_with_natives(&engine, &other);

    // Off: nothing is logged.
    record_entries(false);
    realm.scope().unwrap().eval("1", None, 1).unwrap();
    assert!(take_entry_log().is_empty());

    let before = monotonic_seconds();
    record_entries(true);
    realm.scope().unwrap().eval("nativeOther()", None, 1).unwrap();
    let after = monotonic_seconds();
    let log = take_entry_log();
    record_entries(false);

    // No script, then the realm's entry, the nested one into the other realm, back, and out (no script).
    let owners: Vec<Option<RealmId>> = log.iter().map(|(_, r)| *r).collect();
    assert_eq!(owners, [None, Some(realm.id()), Some(other.id()), Some(realm.id()), None], "{log:?}");
    // On the clock the sampler uses: in order, and between two reads of it around the calls.
    for (at, _) in &log {
        assert!(*at >= before && *at <= after, "{at} not in [{before}, {after}]");
    }
    assert!(log.windows(2).all(|w| w[0].0 <= w[1].0));

    // The same realm entered again while it runs adds nothing.
    record_entries(true);
    realm.scope().unwrap().eval("native(function () {})", None, 1).unwrap();
    let owners: Vec<Option<RealmId>> = take_entry_log().iter().map(|(_, r)| *r).collect();
    record_entries(false);
    assert_eq!(owners, [None, Some(realm.id()), None]);
}

/// JavaScriptCore's own timestamps are on `monotonic_seconds`' clock: a spin between two reads of it is sampled with
/// stamps between them.
#[test]
fn sampler_timestamps_are_on_the_monotonic_clock() {
    let engine = Engine::new().unwrap();
    let realm = engine.create_realm(Default::default()).unwrap();
    // The sampler learns which thread runs script at the next lock acquisition: enable, and run in a new scope.
    let enabled = realm.scope().unwrap().sampling_profiler_enable();
    if !enabled {
        return;
    }
    let before = monotonic_seconds();
    realm
        .scope()
        .unwrap()
        .eval("const end = Date.now() + 200; while (Date.now() < end);", None, 1)
        .unwrap();
    let json = realm.scope().unwrap().sampling_profiler_take().expect("a sampler exists");
    let after = monotonic_seconds();
    realm.scope().unwrap().sampling_profiler_disable();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let traces = v["traces"].as_array().unwrap();
    assert!(!traces.is_empty(), "no samples of a 200 ms spin");
    for trace in traces {
        let at = trace["timestamp"].as_f64().unwrap();
        assert!(at >= before && at <= after, "{at} not in [{before}, {after}]");
    }
}
