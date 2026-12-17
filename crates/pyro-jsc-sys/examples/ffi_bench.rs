use pyro_jsc_sys::*;
use std::hint::black_box;
use std::time::Instant;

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
        let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());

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
