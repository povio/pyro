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
            def.method("addNode", 1, |s, d, a| {
                let other = s.unwrap::<BenchNode>(a.get(0)).ok_or_else(|| JsError::Type("not a BenchNode".into()))?;
                Ok(s.number(f64::from(*d + *other)))
            });
            def.named_filter(|_d, name| match name {
                NameUnits::Latin1(b) => b == b"tag",
                NameUnits::Utf16(u) => u == [b't' as u16, b'a' as u16, b'g' as u16],
            });
            def.named(false, |s, d, name| {
                if name == "tag" {
                    Ok(Some(s.number(f64::from(*d))))
                } else {
                    Ok(None)
                }
            });
        }
    }

    struct BenchCollection;
    impl JsClass for BenchCollection {
        const NAME: &'static str = "BenchCollection";
        type Data = u32;
        type Parent = NoParent;
        fn define(def: &mut ClassDef<Self>) {
            def.pure_getter_typed("length", GetterResult::Number, |s, d| Ok(s.number(f64::from(*d))));
            def.pure_method("item", 1, |s, d, a| {
                let i = a.get(0).to_number()? as u32;
                Ok(if i < *d { s.number(f64::from(i)) } else { s.null() })
            });
            def.indexed(|s, d, i| Ok((i < *d).then(|| s.number(f64::from(i)))));
            def.named_properties_are_announced();
            def.named(false, |s, d, name| {
                if name == "namedTarget" {
                    Ok(Some(s.number(f64::from(*d))))
                } else {
                    Ok(None)
                }
            });
            def.legacy_platform_object();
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
        engine.register::<BenchCollection>();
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
        let node2 = s.wrap::<BenchNode>(58, None).unwrap();
        let coll = s.wrap::<BenchCollection>(100, None).unwrap();
        let other = s.wrap::<OtherNode>(7, None).unwrap();
        let obj = s.object();
        s.global().set_atom("node", node.value()).unwrap();
        s.global().set_atom("node2", node2.value()).unwrap();
        s.global().set_atom("coll", coll.value()).unwrap();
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

        let t2b = Instant::now();
        for i in 0..100000u32 {
            obj.set("x", s.number(f64::from(i))).unwrap();
            let _ = obj.get("x").unwrap().to_number().unwrap();
        }
        let prop_str_ms = t2b.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        s.eval(
            "const fn = BenchNode.prototype.add; for (let i = 0; i < 10000; i++) { try { fn.call(other, 1); } catch (_) {} }",
            None,
            1,
        )
        .unwrap();
        let brand_miss_ms = t3.elapsed().as_secs_f64() * 1000.0;

        let t4 = Instant::now();
        s.eval("{ let sum = 0; for (let i = 0; i < 50000; i++) sum += node.tag; sum; }", None, 1).unwrap();
        let named_ms = t4.elapsed().as_secs_f64() * 1000.0;

        let t4b = Instant::now();
        s.eval("{ let sum = 0; for (let i = 0; i < 50000; i++) if (node.nonExistentPropertyNameLong === undefined) sum++; sum; }", None, 1).unwrap();
        let named_miss_ms = t4b.elapsed().as_secs_f64() * 1000.0;

        // #1: collection length + item loop
        let t_coll = Instant::now();
        s.eval("{ let sum = 0; for (let i = 0; i < 500000; i++) { sum += coll.length; } sum; }", None, 1).unwrap();
        let coll_len_ms = t_coll.elapsed().as_secs_f64() * 1000.0;

        // #3: unwrap argument in method
        let t_unwrap = Instant::now();
        s.eval("{ let sum = 0; for (let i = 0; i < 100000; i++) sum += node.addNode(node2); sum; }", None, 1).unwrap();
        let unwrap_ms = t_unwrap.elapsed().as_secs_f64() * 1000.0;

        // #4: Persistent create/drop + GC with 20k Persistents
        let t_pers = Instant::now();
        {
            let v = obj.value();
            for _ in 0..200000 {
                let p = Persistent::new(&s, v);
                std::hint::black_box(&p);
            }
        }
        let pers_churn_ms = t_pers.elapsed().as_secs_f64() * 1000.0;

        let mut kept_pers = Vec::with_capacity(20000);
        for _ in 0..20000 {
            let o = s.object();
            kept_pers.push(Persistent::new(&s, o.value()));
        }
        let t_gc = Instant::now();
        for _ in 0..10 {
            engine.collect_garbage_now();
        }
        let pers_gc_ms = t_gc.elapsed().as_secs_f64() * 1000.0;
        drop(kept_pers);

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

        println!(
            "BENCH realm_50={realm_ms:.2}ms method_100k={method_ms:.2}ms prop_atom_100k={prop_ms:.2}ms \
             prop_str_100k={prop_str_ms:.2}ms brand_miss_10k={brand_miss_ms:.2}ms \
             named_hook_50k={named_ms:.2}ms named_miss_50k={named_miss_ms:.2}ms \
             coll_len_500k={coll_len_ms:.2}ms unwrap_100k={unwrap_ms:.2}ms \
             pers_churn_200k={pers_churn_ms:.2}ms pers_gc_20k_x10={pers_gc_ms:.2}ms \
             call_rooted_50k={call_rooted_ms:.2}ms"
        );
    }

    #[test]
    fn announced_named_properties_work_with_indexed_callbacks() {
        let engine = Engine::new().expect("engine");
        engine.register::<BenchCollection>();
        let realm = engine.create_realm(RealmOptions::default()).unwrap();
        let s = realm.scope().unwrap();
        let coll = s.wrap::<BenchCollection>(5, None).unwrap();
        s.global().set_atom("coll", coll.value()).unwrap();

        // Warm up IC on prototype getter, indexed lookup, and unannounced miss.
        let r = s.eval(
            "(() => { let sum = 0; for (let i = 0; i < 200; i++) sum += coll.length + coll[2]; return sum; })()",
            None,
            1,
        ).unwrap().to_number().unwrap();
        assert_eq!(r, 200.0 * 7.0);

        // Announce the named property and verify it becomes visible even after IC warmup.
        engine.impure_names().announce("namedTarget");
        let v = s.eval("coll.namedTarget", None, 1).unwrap().to_number().unwrap();
        assert_eq!(v, 5.0);
        // Indexed and prototype members still work.
        assert_eq!(s.eval("coll[4]", None, 1).unwrap().to_number().unwrap(), 4.0);
        assert_eq!(s.eval("coll.length", None, 1).unwrap().to_number().unwrap(), 5.0);
        assert_eq!(s.eval("coll.item(3)", None, 1).unwrap().to_number().unwrap(), 3.0);
    }
}
