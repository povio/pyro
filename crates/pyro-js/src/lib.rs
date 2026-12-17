//! Safe JavaScriptCore runtime layer for pyro.
//!
//! * [`Engine`]: one per thread (a JSC context group / VM / heap).
//! * [`Realm`]: a global environment (page main world, isolated world).
//! * [`Scope`], [`Value`], [`Object`]: stack-scoped access (see `value` docs
//!   for the GC rooting rule); [`Persistent`] for heap-stored references.
//! * [`JsClass`]/[`ClassDef`]: WebIDL-shaped host classes backed by Rust data.
//!
//! Thread affinity: every type except [`TerminateHandle`] is `!Send`/`!Sync`.

mod accessors;
mod autorelease;
pub mod bytecode_cache;
mod class;
mod engine;
mod error;
mod interned;
mod persistent;
mod realm;
mod rejections;
mod sampling;
mod string;
mod value;

pub use accessors::slot_usage as accessor_slot_usage;
pub use bytecode_cache::BytecodeCache;
pub use class::{ClassDef, ClassId, GetterResult, GetterThisFn, JsClass, MethodThisFn, NoParent, OwnGetter, OwnName};
pub use engine::{
    configure_process, entry_realm, is_process_default, prepare_process_for_fork, prepare_time_zones, Capabilities,
    BytecodeCacheStats, ConsoleLevel, Engine, EngineHooks, FunctionCoverage, HeapCounts, ImpureNames, ModulePrecompileStats,
    ScriptCoverage, TerminateHandle, WrapperPropertyHook, RECYCLE_HEAP_SLACK,
};
pub use engine::{record_entries, recording_entries, take_entry_log};
pub use engine::{entered_any, in_script, process_footprint, release_thread_memory, reset_entered, script_entry_turn, set_allocator_release, set_allocator_trim, set_coop_reporting, terminations, SettleSpan};
pub use error::{DomError, JsError, JsException, JsResult, Message};
pub use interned::InternedId;
pub use persistent::{HeldValue, Persistent, RootedVec};
pub use realm::{
    inline_module_padding, pad_inline_module,
    Deferred, DeferredSetup, IdentityKey, LazyGlobalConstant, LazyGlobalInterface, ModuleFetcher, ModuleRequest, ModuleType, WorkletModule, WorkletModuleMap, NameUnits, NamedProperties,
    NativeCallbackHook, Realm, RealmId, RealmOptions, Scope, UnhandledRejectionHandler, ValueDescription, WeakRealm,
    WrapperRef,
};
pub use sampling::{
    monotonic_seconds, sampling_profiler_disable_on_thread, sampling_profiler_enabled,
    sampling_profiler_prepare_on_thread,
};
pub use string::{atom, JsString};
pub use value::{Args, JsType, Object, SharedSabContents, StringUnits, Value};

/// Raw FFI, for code that needs an entry point not wrapped here.
pub use pyro_jsc_sys as sys;

pub use rejections::{available as rejection_tracking_available, RejectionHooks};

/// Whether this JavaScriptCore has the Trusted Types hooks for eval and Function
/// (patch 0035, [`Scope::set_compile_strings_hooks`]).
pub fn compile_strings_hooks_available() -> bool {
    pyro_jsc_sys::spi::get().set_compile_strings_callbacks.is_some()
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::time::Instant;

    struct GlobalHost;
    impl JsClass for GlobalHost {
        const NAME: &'static str = "Window";
        type Data = u32;
        type Parent = NoParent;
        fn define(def: &mut ClassDef<Self>) {
            for name in [
                "onclick", "onload", "onerror", "onresize", "onscroll", "onfocus", "onblur", "onchange",
                "oninput", "onsubmit", "onkeydown", "onkeyup", "onkeypress", "onmousedown", "onmouseup",
                "onmousemove", "onmouseover", "onmouseout", "ontouchstart", "ontouchend",
            ] {
                def.global_accessor(name, |s, d| Ok(s.number(f64::from(*d))), |_s, _d, _v| Ok(()));
            }
        }
    }

    struct BenchNode;
    impl JsClass for BenchNode {
        const NAME: &'static str = "BenchNode";
        type Data = u32;
        type Parent = NoParent;
        fn define(def: &mut ClassDef<Self>) {
            def.method("add", 1, |s, d, a| {
                let n = a.get(0).to_number()?;
                Ok(s.number(f64::from(*d) + n))
            });
            def.lenient_accessor(
                "onclick",
                |s, d| Ok(s.number(f64::from(*d))),
                |_s, _d, _v| Ok(()),
            );
            def.named(false, |s, d, name| {
                if name == "tag" {
                    Ok(Some(s.number(f64::from(*d))))
                } else {
                    Ok(None)
                }
            });
        }
    }

    struct OtherNode;
    impl JsClass for OtherNode {
        const NAME: &'static str = "OtherNode";
        type Data = u32;
        type Parent = NoParent;
        fn define(_def: &mut ClassDef<Self>) {}
    }

    #[test]
    #[ignore]
    fn bench_hot_paths() {
        let engine = Engine::new().expect("engine");
        let gid = engine.register::<GlobalHost>();
        engine.register::<BenchNode>();
        engine.register::<OtherNode>();

        let t0 = Instant::now();
        for _ in 0..50 {
            let r = engine.create_realm(RealmOptions { global_class: Some(gid), ..Default::default() }).unwrap();
            {
                let s = r.scope().unwrap();
                let _ = s.eval("BenchNode", None, 1).unwrap();
            }
            r.dispose();
        }
        let realm_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let realm = engine.create_realm(RealmOptions { global_class: Some(gid), ..Default::default() }).unwrap();
        let s = realm.scope().unwrap();
        let node = s.wrap::<BenchNode>(42, None).unwrap();
        let other = s.wrap::<OtherNode>(7, None).unwrap();
        let obj = s.object();
        s.global().set_atom("node", node.value()).unwrap();
        s.global().set_atom("other", other.value()).unwrap();
        s.global().set_atom("obj", obj.value()).unwrap();

        let t1 = Instant::now();
        s.eval("for (let i = 0; i < 100000; i++) node.add(1);", None, 1).unwrap();
        let method_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        for i in 0..100000u32 {
            obj.set_atom("x", s.number(f64::from(i))).unwrap();
            let _ = obj.get_atom("x").unwrap().to_number().unwrap();
        }
        let prop_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        s.eval(
            "const fn = BenchNode.prototype.add; for (let i = 0; i < 10000; i++) { try { fn.call(other, 1); } catch (_) {} }",
            None,
            1,
        )
        .unwrap();
        let brand_miss_ms = t3.elapsed().as_secs_f64() * 1000.0;

        let t4 = Instant::now();
        s.eval("let sum = 0; for (let i = 0; i < 50000; i++) sum += node.tag; sum;", None, 1).unwrap();
        let named_ms = t4.elapsed().as_secs_f64() * 1000.0;

        let js_fn = s.eval("(function(a, b, c) { return a + b + c; })", None, 1).unwrap().as_object().unwrap();
        let mut rargs = RootedVec::new();
        rargs.push(&s, s.number(1.0));
        rargs.push(&s, s.number(2.0));
        rargs.push(&s, s.number(3.0));
        let t5 = Instant::now();
        for _ in 0..50000 {
            let _ = js_fn.call_rooted(None, &rargs).unwrap();
        }
        let call_rooted_ms = t5.elapsed().as_secs_f64() * 1000.0;

        let t6 = Instant::now();
        s.eval("let s = 0; for (let i = 0; i < 50000; i++) { s += node.onclick; node.onclick = i; } s;", None, 1)
            .unwrap();
        let lenient_ms = t6.elapsed().as_secs_f64() * 1000.0;

        let t7 = Instant::now();
        let mut acc = 0.0f64;
        for i in 0..200000u32 {
            let v = s.number(f64::from(i) + 0.5);
            if v.is_number() {
                acc += v.to_number().unwrap();
            }
        }
        std::hint::black_box(acc);
        let float_num_ms = t7.elapsed().as_secs_f64() * 1000.0;

        let t8 = Instant::now();
        for i in 0..50000u32 {
            let _ = s.wrap::<BenchNode>(i, None).unwrap();
            let _ = s.wrap::<OtherNode>(i, None).unwrap();
        }
        let alt_wrap_ms = t8.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH realm_50={realm_ms:.2}ms method_100k={method_ms:.2}ms prop_get_set_100k={prop_ms:.2}ms \
             brand_miss_10k={brand_miss_ms:.2}ms named_hook_50k={named_ms:.2}ms call_rooted_50k={call_rooted_ms:.2}ms \
             lenient_50k={lenient_ms:.2}ms float_num_200k={float_num_ms:.2}ms alt_wrap_100k={alt_wrap_ms:.2}ms"
        );
    }
}
