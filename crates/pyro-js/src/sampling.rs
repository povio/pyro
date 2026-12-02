//! JavaScriptCore's sampling profiler (JSContextRefPrivate.h), the engine of the JS Self-Profiling API
//! (`pyro-webapi`'s `profiler`). One sampler belongs to a context group; it samples the thread that runs the
//! group's JavaScript, and only while it is enabled.

use pyro_jsc_sys as sys;

use std::cell::Cell;

use crate::realm::Scope;
use crate::string::JsString;

thread_local! {
    /// Whether this thread's sampler was started and not paused since: what [`sampling_profiler_enabled`] says.
    static ENABLED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the sampling profiler of this thread is running (started by [`Scope::sampling_profiler_enable`], not
/// paused since).
pub fn sampling_profiler_enabled() -> bool {
    ENABLED.with(Cell::get)
}

impl Scope<'_> {
    /// Starts (or resumes) the sampling profiler of this scope's context group. False when this JavaScriptCore has
    /// none. The sampler thread learns which thread runs the script at the next lock acquisition or VM entry, so
    /// samples start with the next task unless the sampler was enabled (and paused) earlier.
    pub fn sampling_profiler_enable(&self) -> bool {
        // SAFETY: `ctx` is a live context, so its group is.
        let started = unsafe { sys::JSContextGroupEnableSamplingProfiler(sys::JSContextGetGroup(self.ctx)) };
        ENABLED.with(|e| e.set(started));
        started
    }

    /// Pauses the sampling profiler (its thread stays; the samples already taken stay until taken).
    pub fn sampling_profiler_disable(&self) {
        // SAFETY: as above.
        unsafe { sys::JSContextGroupDisableSamplingProfiler(sys::JSContextGetGroup(self.ctx)) }
        ENABLED.with(|e| e.set(false));
    }

    /// The samples taken since the previous call, as JavaScriptCore's JSON (`{"interval":s,"traces":[{"timestamp":
    /// monotonic seconds,"frames":[leaf first: {"sourceID","name","line","column","flags",..}]}],"sources":[{
    /// "sourceID","url"?,..}]}`); `None` when the group has no sampler.
    pub fn sampling_profiler_take(&self) -> Option<String> {
        // SAFETY: as above; a non-null result is a +1 retained string.
        let raw = unsafe { sys::JSContextGroupTakeSamplesFromSamplingProfiler(sys::JSContextGetGroup(self.ctx)) };
        if raw.is_null() {
            return None;
        }
        Some(unsafe { JsString::from_raw_owned(raw) }.to_string())
    }
}

/// Pauses the sampling profiler of this thread's engine, without a realm to ask through (the last realm that used it is
/// gone). Nothing when the thread has no live engine.
pub fn sampling_profiler_disable_on_thread() {
    if let Some(engine) = crate::engine::current_inner() {
        // SAFETY: the engine's group is live while the engine is.
        unsafe { sys::JSContextGroupDisableSamplingProfiler(engine.group()) }
    }
    ENABLED.with(|e| e.set(false));
}

/// Ensures the sampling profiler exists on this thread's engine (without leaving it running) so that JavaScriptCore's
/// next `JSLock` acquisition registers this thread as the execution thread. Called when a document commits with
/// `Document-Policy: js-profiling` so the very first `new Profiler()` on the thread captures samples in its own task.
pub fn sampling_profiler_prepare_on_thread() {
    if ENABLED.with(Cell::get) {
        return;
    }
    if let Some(engine) = crate::engine::current_inner() {
        // SAFETY: the engine's group is live while the engine is.
        unsafe {
            if sys::JSContextGroupEnableSamplingProfiler(engine.group()) {
                sys::JSContextGroupDisableSamplingProfiler(engine.group());
            }
        }
    }
}

/// The clock of the sampler's timestamps (WTF `MonotonicTime::now()`: `mach_absolute_time` in seconds on macOS,
/// `CLOCK_MONOTONIC` elsewhere), in seconds.
// libc points at the `mach2` crate for these two calls; two calls are not worth a dependency.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
pub fn monotonic_seconds() -> f64 {
    static TIMEBASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info_data_t { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid out-parameter.
        unsafe { libc::mach_timebase_info(&mut info) };
        (info.numer, info.denom)
    });
    // SAFETY: no arguments, no preconditions.
    let ticks = unsafe { libc::mach_absolute_time() };
    ticks as f64 * f64::from(numer) / (1.0e9 * f64::from(denom.max(1)))
}

/// The clock of the sampler's timestamps (`CLOCK_MONOTONIC`), in seconds.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn monotonic_seconds() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid out-parameter.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1.0e9
}

/// The clock of the sampler's timestamps (`QueryPerformanceCounter`, matching WTF `MonotonicTime::now()`), in seconds.
#[cfg(windows)]
pub fn monotonic_seconds() -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
        fn QueryPerformanceCounter(counter: *mut i64) -> i32;
    }
    static FREQ: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: `f` is a valid out-parameter.
        unsafe { QueryPerformanceFrequency(&mut f) };
        (f.max(1)) as f64
    });
    let mut counter = 0i64;
    // SAFETY: `counter` is a valid out-parameter.
    unsafe { QueryPerformanceCounter(&mut counter) };
    counter as f64 / freq
}
