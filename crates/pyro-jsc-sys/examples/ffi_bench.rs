use pyro_jsc_sys::*;
use std::ffi::CString;
use std::hint::black_box;
use std::os::raw::c_void;
use std::ptr;
use std::time::Instant;

unsafe extern "C" fn bench_callback(
    ctx: JSContextRef,
    _func: JSObjectRef,
    _this: JSObjectRef,
    argc: usize,
    argv: *const JSValueRef,
    _exc: *mut JSValueRef,
) -> JSValueRef {
    unsafe {
        if argc < 3 {
            return JSValueMakeUndefined(ctx);
        }
        let arr = *argv as JSObjectRef;
        let num_val = *argv.add(1);
        let obj = *argv.add(2) as JSObjectRef;
        let n = 1_000_000usize;

        // Inside callback (lock already held by patch 0009):
        let t = Instant::now();
        for _ in 0..n {
            let mut exc = ptr::null();
            black_box(JSValueToNumber(ctx, num_val, &mut exc));
        }
        let d = t.elapsed();
        println!("cb.JSValueToNumber ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let t = Instant::now();
        for _ in 0..n {
            black_box(JSValueToBoolean(ctx, num_val));
        }
        let d = t.elapsed();
        println!("cb.JSValueToBoolean ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let t = Instant::now();
        for _ in 0..n {
            black_box(JSValueGetType(ctx, num_val));
        }
        let d = t.elapsed();
        println!("cb.JSValueGetType ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let t = Instant::now();
        for _ in 0..n {
            black_box(JSValueIsStrictEqual(ctx, num_val, num_val));
        }
        let d = t.elapsed();
        println!("cb.JSValueIsStrictEqual ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let t = Instant::now();
        for _ in 0..n {
            JSValueProtect(ctx, obj);
            JSValueUnprotect(ctx, obj);
        }
        let d = t.elapsed();
        println!("cb.JSValueProtect+Unprotect ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let t = Instant::now();
        for _ in 0..n {
            black_box(JSObjectIsFunction(ctx, obj));
        }
        let d = t.elapsed();
        println!("cb.JSObjectIsFunction ({n}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n as f64);

        let n_idx = 200_000usize;
        let t = Instant::now();
        for i in 0..n_idx {
            let mut exc = ptr::null();
            black_box(JSObjectGetPropertyAtIndex(ctx, arr, (i & 127) as u32, &mut exc));
        }
        let d = t.elapsed();
        println!("cb.JSObjectGetPropertyAtIndex ({n_idx}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_idx as f64);

        JSValueMakeUndefined(ctx)
    }
}

fn eval_str(ctx: JSContextRef, code: &str) -> JSValueRef {
    unsafe {
        let c = CString::new(code).unwrap();
        let s = JSStringCreateWithUTF8CString(c.as_ptr());
        let mut exc = ptr::null();
        let v = JSEvaluateScript(ctx, s, ptr::null_mut(), ptr::null(), 1, &mut exc);
        JSStringRelease(s);
        assert!(exc.is_null(), "eval failed for {code}");
        v
    }
}

fn main() {
    unsafe {
        // 0. Cold first-call spi::get() (startup symbol resolution)
        let t_init = Instant::now();
        let spi_init = black_box(spi::get());
        let d_init = t_init.elapsed();
        println!(
            "spi::get() cold init: {:?} ({:.1} us) [weak={}]",
            d_init,
            d_init.as_secs_f64() * 1e6,
            spi_init.weak().is_some(),
        );

        let group = JSContextGroupCreate();
        let ctx = JSGlobalContextCreateInGroup(group, ptr::null());

        // 0b. pyro_jsc_modules_available() probe
        let n_avail = 2_000_000usize;
        let t_avail = Instant::now();
        for _ in 0..n_avail {
            black_box(modules::pyro_jsc_modules_available());
        }
        let d_avail = t_avail.elapsed();
        println!(
            "pyro_jsc_modules_available ({n_avail} iters): {:?} ({:.2} ns/iter)",
            d_avail,
            d_avail.as_secs_f64() * 1e9 / n_avail as f64
        );

        // 0c. spi::direct_strings() lookup loop (hot string check)
        let n_ds = 20_000_000usize;
        let t_ds = Instant::now();
        for _ in 0..n_ds {
            black_box(spi::direct_strings().is_some());
        }
        let d_ds = t_ds.elapsed();
        println!(
            "spi::direct_strings().is_some() ({n_ds} iters): {:?} ({:.2} ns/iter)",
            d_ds,
            d_ds.as_secs_f64() * 1e9 / n_ds as f64
        );

        // 0d. modules::pyro_jsc_*_available() probes
        let n_cap = 20_000_000usize;
        let t_cap = Instant::now();
        for _ in 0..n_cap {
            black_box(
                modules::pyro_jsc_import_maps_available()
                    + modules::pyro_jsc_typed_modules_available()
                    + modules::pyro_jsc_module_precompile_available()
                    + modules::pyro_jsc_module_phases_available(),
            );
        }
        let d_cap = t_cap.elapsed();
        println!(
            "pyro_jsc_*_available x4 ({n_cap} iters): {:?} ({:.2} ns/iter)",
            d_cap,
            d_cap.as_secs_f64() * 1e9 / n_cap as f64
        );

        let arr = eval_str(ctx, "Array.from({length: 1000}, (_, i) => i * 1.5)") as JSObjectRef;
        let wide_obj = eval_str(
            ctx,
            "(() => { const o = {}; for (let i = 0; i < 100; i++) o['k_' + i] = i; return o; })()",
        ) as JSObjectRef;
        let num_val = JSValueMakeNumber(ctx, 42.5);
        let obj = JSObjectMake(ctx, ptr::null(), ptr::null_mut());
        JSValueProtect(ctx, arr);
        JSValueProtect(ctx, wide_obj);
        JSValueProtect(ctx, obj);

        // 1. Top-level (no lock held) per-call FFI costs
        let n_top = 500_000usize;
        let t = Instant::now();
        for _ in 0..n_top {
            let mut exc = ptr::null();
            black_box(JSValueToNumber(ctx, num_val, &mut exc));
        }
        let d = t.elapsed();
        println!("top.JSValueToNumber ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let t = Instant::now();
        for _ in 0..n_top {
            black_box(JSValueToBoolean(ctx, num_val));
        }
        let d = t.elapsed();
        println!("top.JSValueToBoolean ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let t = Instant::now();
        for _ in 0..n_top {
            black_box(JSValueGetType(ctx, num_val));
        }
        let d = t.elapsed();
        println!("top.JSValueGetType ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let t = Instant::now();
        for _ in 0..n_top {
            black_box(JSValueIsStrictEqual(ctx, num_val, num_val));
        }
        let d = t.elapsed();
        println!("top.JSValueIsStrictEqual ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let t = Instant::now();
        for _ in 0..n_top {
            JSValueProtect(ctx, obj);
            JSValueUnprotect(ctx, obj);
        }
        let d = t.elapsed();
        println!("top.JSValueProtect+Unprotect ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let t = Instant::now();
        for _ in 0..n_top {
            black_box(JSObjectIsFunction(ctx, obj));
        }
        let d = t.elapsed();
        println!("top.JSObjectIsFunction ({n_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_top as f64);

        let n_idx_top = 200_000usize;
        let t = Instant::now();
        for i in 0..n_idx_top {
            let mut exc = ptr::null();
            black_box(JSObjectGetPropertyAtIndex(ctx, arr, (i & 127) as u32, &mut exc));
        }
        let d = t.elapsed();
        println!("top.JSObjectGetPropertyAtIndex ({n_idx_top}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_idx_top as f64);

        // 1b. Inside LockSession (patch 0059 + 0060)
        {
            let session = LockSession::enter(ctx);
            if session.is_active() {
                let n_s = 1_000_000usize;
                let t = Instant::now();
                for _ in 0..n_s {
                    let mut exc = ptr::null();
                    black_box(JSValueToNumber(ctx, num_val, &mut exc));
                }
                let d = t.elapsed();
                println!("session.JSValueToNumber ({n_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_s as f64);

                let t = Instant::now();
                for _ in 0..n_s {
                    black_box(JSValueToBoolean(ctx, num_val));
                }
                let d = t.elapsed();
                println!("session.JSValueToBoolean ({n_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_s as f64);

                let t = Instant::now();
                for _ in 0..n_s {
                    black_box(JSValueIsStrictEqual(ctx, num_val, num_val));
                }
                let d = t.elapsed();
                println!("session.JSValueIsStrictEqual ({n_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_s as f64);

                let t = Instant::now();
                for _ in 0..n_s {
                    JSValueProtect(ctx, obj);
                    JSValueUnprotect(ctx, obj);
                }
                let d = t.elapsed();
                println!("session.JSValueProtect+Unprotect ({n_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_s as f64);

                let t = Instant::now();
                for _ in 0..n_s {
                    black_box(JSObjectIsFunction(ctx, obj));
                }
                let d = t.elapsed();
                println!("session.JSObjectIsFunction ({n_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_s as f64);

                let n_idx_s = 200_000usize;
                let t = Instant::now();
                for i in 0..n_idx_s {
                    let mut exc = ptr::null();
                    black_box(JSObjectGetPropertyAtIndex(ctx, arr, (i & 127) as u32, &mut exc));
                }
                let d = t.elapsed();
                println!("session.JSObjectGetPropertyAtIndex ({n_idx_s}): {:.1} ns/op", d.as_secs_f64() * 1e9 / n_idx_s as f64);
            }
        }

        // 1c. Inline JSValue ABI fast paths (pyro_jsc_sys::value)
        if value::init(ctx) {
            let n_inl = 5_000_000usize;
            let t = Instant::now();
            for _ in 0..n_inl {
                let mut exc = ptr::null();
                black_box(value::to_number(ctx, black_box(num_val), &mut exc));
            }
            let d = t.elapsed();
            println!("inline.to_number ({n_inl}): {:.2} ns/op", d.as_secs_f64() * 1e9 / n_inl as f64);

            let t = Instant::now();
            for _ in 0..n_inl {
                black_box(value::to_boolean(ctx, black_box(num_val)));
            }
            let d = t.elapsed();
            println!("inline.to_boolean ({n_inl}): {:.2} ns/op", d.as_secs_f64() * 1e9 / n_inl as f64);

            let t = Instant::now();
            for _ in 0..n_inl {
                black_box(value::get_type(ctx, black_box(obj as JSValueRef)));
            }
            let d = t.elapsed();
            println!("inline.get_type_cell ({n_inl}): {:.2} ns/op", d.as_secs_f64() * 1e9 / n_inl as f64);

            let t = Instant::now();
            for _ in 0..n_inl {
                black_box(value::is_strict_equal(ctx, black_box(num_val), black_box(num_val)));
            }
            let d = t.elapsed();
            println!("inline.is_strict_equal ({n_inl}): {:.2} ns/op", d.as_secs_f64() * 1e9 / n_inl as f64);

            let t = Instant::now();
            for _ in 0..n_inl {
                black_box(value::make_number(ctx, black_box(42.5)));
            }
            let d = t.elapsed();
            println!("inline.make_number_f64 ({n_inl}): {:.2} ns/op", d.as_secs_f64() * 1e9 / n_inl as f64);
        }

        // 2. Inside JS callback (lock already held by patch 0009)
        let cb = JSObjectMakeFunctionWithCallback(ctx, ptr::null(), Some(bench_callback));
        let args = [arr as JSValueRef, num_val, obj as JSValueRef];
        let mut exc = ptr::null();
        JSObjectCallAsFunction(ctx, cb, ptr::null_mut(), args.len(), args.as_ptr(), &mut exc);
        assert!(exc.is_null());

        // 3. Bulk indexed copy baseline: N x JSObjectGetPropertyAtIndex (N=1000, 1000 iters)
        let n_bulk = 1_000usize;
        let mut out_vals = vec![ptr::null() as JSValueRef; 1000];
        let t = Instant::now();
        for _ in 0..n_bulk {
            for i in 0..1000u32 {
                let mut exc = ptr::null();
                out_vals[i as usize] = JSObjectGetPropertyAtIndex(ctx, arr, i, &mut exc);
            }
            black_box(&out_vals);
        }
        let d = t.elapsed();
        println!(
            "bulk.indexed_1000_loop ({n_bulk}): {:.1} us/call ({:.1} ns/elem)",
            d.as_secs_f64() * 1e6 / n_bulk as f64,
            d.as_secs_f64() * 1e9 / (n_bulk * 1000) as f64
        );

        if let Some(copy_idx) = spi::get().copy_indexed_values {
            let t = Instant::now();
            for _ in 0..n_bulk {
                let mut exc = ptr::null();
                black_box(copy_idx(ctx, arr, 0, 1000, out_vals.as_mut_ptr(), &mut exc));
                black_box(&out_vals);
            }
            let d = t.elapsed();
            println!(
                "bulk.indexed_1000_spi ({n_bulk}): {:.1} us/call ({:.1} ns/elem)",
                d.as_secs_f64() * 1e6 / n_bulk as f64,
                d.as_secs_f64() * 1e9 / (n_bulk * 1000) as f64
            );
        }

        // 4. Bulk own-entries baseline: CopyPropertyNames + N x GetProperty (100 props, 2000 iters)
        let n_ent = 2_000usize;
        let t = Instant::now();
        for _ in 0..n_ent {
            let names = JSObjectCopyPropertyNames(ctx, wide_obj);
            let cnt = JSPropertyNameArrayGetCount(names);
            for i in 0..cnt {
                let k = JSPropertyNameArrayGetNameAtIndex(names, i);
                let mut exc = ptr::null();
                black_box(JSObjectGetProperty(ctx, wide_obj, k, &mut exc));
            }
            JSPropertyNameArrayRelease(names);
        }
        let d = t.elapsed();
        println!(
            "bulk.own_entries_100_loop ({n_ent}): {:.1} us/call ({:.1} ns/prop)",
            d.as_secs_f64() * 1e6 / n_ent as f64,
            d.as_secs_f64() * 1e9 / (n_ent * 100) as f64
        );

        if let Some(copy_ent) = spi::get().copy_own_enumerable_entries {
            let mut keys = vec![ptr::null() as JSStringRef; 128];
            let mut vals = vec![ptr::null() as JSValueRef; 128];
            let t = Instant::now();
            for _ in 0..n_ent {
                let mut exc = ptr::null();
                let n = copy_ent(ctx, wide_obj, keys.as_mut_ptr(), vals.as_mut_ptr(), 128, &mut exc);
                black_box(&vals[..n]);
                for &k in &keys[..n] {
                    JSStringRelease(k);
                }
            }
            let d = t.elapsed();
            println!(
                "bulk.own_entries_100_spi ({n_ent}): {:.1} us/call ({:.1} ns/prop)",
                d.as_secs_f64() * 1e6 / n_ent as f64,
                d.as_secs_f64() * 1e9 / (n_ent * 100) as f64
            );
        }

        // 5. Bulk Protect+Unprotect 100 values baseline (5000 iters)
        let objs: Vec<JSValueRef> = (0..100)
            .map(|_| JSObjectMake(ctx, ptr::null(), ptr::null_mut()) as JSValueRef)
            .collect();
        let n_prot = 5_000usize;
        let t = Instant::now();
        for _ in 0..n_prot {
            for &v in &objs {
                JSValueProtect(ctx, v);
            }
            for &v in &objs {
                JSValueUnprotect(ctx, v);
            }
        }
        let d = t.elapsed();
        println!(
            "bulk.protect_unprotect_100_loop ({n_prot}): {:.1} us/call ({:.1} ns/val)",
            d.as_secs_f64() * 1e6 / n_prot as f64,
            d.as_secs_f64() * 1e9 / (n_prot * 100) as f64
        );

        if let Some((prot, unprot)) = spi::get().protect_many() {
            let t = Instant::now();
            for _ in 0..n_prot {
                prot(ctx, objs.as_ptr(), objs.len());
                unprot(ctx, objs.as_ptr(), objs.len());
            }
            let d = t.elapsed();
            println!(
                "bulk.protect_unprotect_100_spi ({n_prot}): {:.1} us/call ({:.1} ns/val)",
                d.as_secs_f64() * 1e6 / n_prot as f64,
                d.as_secs_f64() * 1e9 / (n_prot * 100) as f64
            );
        }

        // 6. Existing benchmarks (spi::weak, direct_strings, module_script_create)
        let n_spi = 1_000_000usize;
        let t0 = Instant::now();
        for _ in 0..n_spi {
            let spi = spi::get();
            if let Some((create, release, get)) = spi.weak() {
                let w = create(group, obj);
                black_box(get(w));
                release(group, w);
            }
        }
        let d_spi = t0.elapsed();
        println!("spi.weak_roundtrip ({n_spi}): {:.1} ns/iter", d_spi.as_secs_f64() * 1e9 / n_spi as f64);

        let n_str = 1_000_000usize;
        let sample = b"data-test-attribute-name";
        let t1 = Instant::now();
        if let Some(d) = spi::direct_strings() {
            for _ in 0..n_str {
                let s = (d.create_latin1)(sample.as_ptr(), sample.len());
                black_box(s);
                JSStringRelease(s);
            }
        }
        let d_str = t1.elapsed();
        println!("spi.direct_strings_create_latin1 ({n_str}): {:.1} ns/iter", d_str.as_secs_f64() * 1e9 / n_str as f64);

        // 7. pyro_jsc_module_script_create (ASCII URL + ASCII module source)
        let n_mod = 20_000usize;
        let mod_src = b"export const x = 42;\nexport function f(a) { return a + x; }\n";
        let mod_url = b"https://example.com/assets/app/module.js";
        let t2 = Instant::now();
        for _ in 0..n_mod {
            let mut err: JSStringRef = core::ptr::null();
            let v = modules::pyro_jsc_module_script_create(
                ctx,
                mod_src.as_ptr().cast(),
                mod_src.len(),
                mod_url.as_ptr().cast(),
                mod_url.len(),
                modules::MODULE_TYPE_JAVASCRIPT,
                &mut err,
            );
            black_box(v);
            if !err.is_null() {
                JSStringRelease(err);
            }
        }
        let d_mod = t2.elapsed();
        println!(
            "pyro_jsc_module_script_create ({n_mod} iters): {:?} ({:.1} ns/iter)",
            d_mod,
            d_mod.as_secs_f64() * 1e9 / n_mod as f64
        );

        let _ = c_void::from;
        JSValueUnprotect(ctx, obj);
        JSValueUnprotect(ctx, wide_obj);
        JSValueUnprotect(ctx, arr);
        JSGlobalContextRelease(ctx);
        JSContextGroupRelease(group);
    }
}
