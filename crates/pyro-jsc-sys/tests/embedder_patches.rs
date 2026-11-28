//! Patch 0046 (`Atomics.waitAsync` in a C API VM, and a timeout that fires without the embedder running a
//! WTF RunLoop) and patches 0047 and 0048 (the sampling profiler samples the task that enabled it, and each
//! frame reports where its function starts). Skipped without the patched JavaScriptCore.

use pyro_jsc_sys::*;
use std::ffi::{c_void, CString};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

unsafe extern "C" {
    // JSContextRefPrivate.h; no declaration in pyro-jsc-sys yet.
    fn JSContextGroupEnableSamplingProfiler(group: JSContextGroupRef) -> bool;
    fn JSContextGroupDisableSamplingProfiler(group: JSContextGroupRef);
    fn JSContextGroupTakeSamplesFromSamplingProfiler(group: JSContextGroupRef) -> JSStringRef;
}

unsafe fn eval(ctx: JSGlobalContextRef, src: &str) -> String {
  unsafe {
    let src = CString::new(src).unwrap();
    let script = JSStringCreateWithUTF8CString(src.as_ptr());
    let mut exc: JSValueRef = ptr::null();
    let value = JSEvaluateScript(ctx, script, ptr::null_mut(), ptr::null_mut(), 1, &mut exc);
    JSStringRelease(script);
    let shown = if exc.is_null() { value } else { exc };
    let text = JSValueToStringCopy(ctx, shown, ptr::null_mut());
    let mut buf = vec![0u8; JSStringGetMaximumUTF8CStringSize(text)];
    let n = JSStringGetUTF8CString(text, buf.as_mut_ptr() as *mut _, buf.len());
    JSStringRelease(text);
    String::from_utf8_lossy(&buf[..n.saturating_sub(1)]).into_owned()
  }
}

// JavaScriptCore reads its options once, at the first VM of the process (the tests of this file share it).
fn options() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var("JSC_useSamplingProfiler", "true") });
}

static WORK: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn work_scheduled(_: *mut c_void) {
    WORK.store(true, Ordering::SeqCst);
}

#[test]
fn atomics_wait_async_times_out_in_an_embedder_vm() {
    let (Some(set_callback), Some(run_work)) = (spi::get().set_deferred_work_callback, spi::get().run_deferred_work) else {
        return;
    };
    options();
    unsafe {
        let group = JSContextGroupCreate();
        let ctx = JSGlobalContextCreateInGroup(group, ptr::null());
        set_callback(group, Some(work_scheduled), ptr::null_mut());
        // The buffer of a shared WebAssembly.Memory is a SharedArrayBuffer without the global.
        assert_eq!(eval(ctx, "typeof Atomics.waitAsync"), "function", "patch 0046");
        assert_eq!(
            eval(
                ctx,
                "var ta = new Int32Array(new WebAssembly.Memory({shared: true, initial: 1, maximum: 1}).buffer);\
                 var out = []; var r = Atomics.waitAsync(ta, 0, 0, 30);\
                 r.value.then(v => out.push(v)); Atomics.waitAsync(ta, 0, 1).value + ''"
            ),
            "not-equal"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while eval(ctx, "out.length + ''") != "1" && Instant::now() < deadline {
            if WORK.swap(false, Ordering::SeqCst) {
                run_work(group);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(eval(ctx, "out.join()"), "timed-out", "the 30 ms timeout settled the promise");
        // A notification settles it too (on this thread, before the timeout).
        eval(ctx, "out = []; Atomics.waitAsync(ta, 1, 0).value.then(v => out.push(v)); Atomics.notify(ta, 1)");
        let deadline = Instant::now() + Duration::from_secs(10);
        while eval(ctx, "out.length + ''") != "1" && Instant::now() < deadline {
            if WORK.swap(false, Ordering::SeqCst) {
                run_work(group);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(eval(ctx, "out.join()"), "ok");
        JSGlobalContextRelease(ctx);
        JSContextGroupRelease(group);
    }
}

#[test]
fn sampling_profiler_samples_the_enabling_task_and_reports_function_starts() {
    options();
    unsafe {
        let group = JSContextGroupCreate();
        let ctx = JSGlobalContextCreateInGroup(group, ptr::null());
        if !JSContextGroupEnableSamplingProfiler(group) {
            return;
        }
        // The script runs in the very call that follows the enabling one, on the same thread.
        let json = {
            eval(
                ctx,
                "function busy() {\n    var t = Date.now(); while (Date.now() - t < 150) { Math.sqrt(t); }\n}\nbusy();",
            );
            let text = JSContextGroupTakeSamplesFromSamplingProfiler(group);
            assert!(!text.is_null());
            let mut buf = vec![0u8; JSStringGetMaximumUTF8CStringSize(text)];
            let n = JSStringGetUTF8CString(text, buf.as_mut_ptr() as *mut _, buf.len());
            JSStringRelease(text);
            String::from_utf8_lossy(&buf[..n.saturating_sub(1)]).into_owned()
        };
        JSContextGroupDisableSamplingProfiler(group);
        assert!(json.contains("\"name\":\"busy\""), "the task that enabled the profiler was sampled: {json}");
        // `function busy` starts at line 1, column 1 (1-based) of the script.
        assert!(
            json.contains("\"functionStartLine\":1") && json.contains("\"functionStartColumn\":1"),
            "frames carry the function's start: {json}"
        );
        JSGlobalContextRelease(ctx);
        JSContextGroupRelease(group);
    }
}
