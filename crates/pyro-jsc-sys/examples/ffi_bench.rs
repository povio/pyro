use pyro_jsc_sys::*;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    unsafe {
        let group = JSContextGroupCreate();
        let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());

        // 1. spi::get() + capability check + weak roundtrip
        let obj = JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut());
        let n_spi = 2_000_000usize;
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
        println!(
            "spi::get + weak roundtrip ({n_spi} iters): {:?} ({:.1} ns/iter)",
            d_spi,
            d_spi.as_secs_f64() * 1e9 / n_spi as f64
        );

        // 2. spi::direct_strings() + create_latin1
        let n_str = 2_000_000usize;
        let sample = b"data-test-attribute-name";
        let t1 = Instant::now();
        if let Some(d) = spi::direct_strings() {
            for _ in 0..n_str {
                let d = spi::direct_strings().unwrap();
                let s = (d.create_latin1)(sample.as_ptr(), sample.len());
                black_box(s);
                JSStringRelease(s);
            }
            let _ = d;
        }
        let d_str = t1.elapsed();
        println!(
            "spi::direct_strings + create_latin1 ({n_str} iters): {:?} ({:.1} ns/iter)",
            d_str,
            d_str.as_secs_f64() * 1e9 / n_str as f64
        );

        // 3. pyro_jsc_module_script_create (ASCII URL + ASCII module source)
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

        JSGlobalContextRelease(ctx);
        JSContextGroupRelease(group);
    }
}
