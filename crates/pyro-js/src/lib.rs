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
            def.constructor(2, |s, nt, a| {
                let x = a.get(0).to_number()? as u32 + a.get(1).to_number()? as u32;
                s.wrap_new::<Self>(x, nt, None)
            });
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
    fn round2_fast_paths_preserve_js_semantics() {
        struct VarArgCtor;
        impl JsClass for VarArgCtor {
            const NAME: &'static str = "VarArgCtor";
            type Data = Vec<i32>;
            type Parent = NoParent;
            fn define(def: &mut ClassDef<Self>) {
                def.constructor(2, |s, nt, a| {
                    let mut vals = Vec::with_capacity(a.len());
                    for i in 0..a.len() {
                        vals.push(a.get(i).to_number()? as i32);
                    }
                    s.wrap_new::<Self>(vals, nt, None)
                });
                def.getter("sum", |s, d| Ok(s.number(f64::from(d.iter().sum::<i32>()))));
                def.getter("count", |s, d| Ok(s.number(d.len() as f64)));
            }
        }
        struct SubNode;
        impl JsClass for SubNode {
            const NAME: &'static str = "SubNode";
            type Data = u32;
            type Parent = BenchNode;
            fn define(def: &mut ClassDef<Self>) {
                def.getter("subVal", |s, d| Ok(s.number(f64::from(*d) * 2.0)));
            }
        }

        let engine = Engine::new().expect("engine");
        engine.register::<BenchNode>();
        engine.register::<SubNode>();
        engine.register::<VarArgCtor>();
        let realm = engine.create_realm(Default::default()).unwrap();
        let s = realm.scope().unwrap();

        // Constructor 0..5 args, subclassing, Function.prototype.toString, and Array.prototype pollution.
        let r = s
            .eval(
                r#"
                Object.defineProperty(Array.prototype, '0', {
                    set() { throw new Error('polluted Array.prototype'); },
                    configurable: true,
                });
                const a0 = new VarArgCtor();
                const a1 = new VarArgCtor(10);
                const a2 = new VarArgCtor(10, 20);
                const a3 = new VarArgCtor(10, 20, 30);
                const a4 = new VarArgCtor(10, 20, 30, 40);
                const a5 = new VarArgCtor(1, 2, 3, 4, 5);
                class MySub extends VarArgCtor {}
                const sub = new MySub(7, 8, 9, 10);
                const ok =
                    a0.count === 0 && a0.sum === 0 &&
                    a1.count === 1 && a1.sum === 10 &&
                    a2.count === 2 && a2.sum === 30 &&
                    a3.count === 3 && a3.sum === 60 &&
                    a4.count === 4 && a4.sum === 100 &&
                    a5.count === 5 && a5.sum === 15 &&
                    (a2 instanceof VarArgCtor) &&
                    (sub instanceof MySub) && (sub instanceof VarArgCtor) && sub.sum === 34 &&
                    VarArgCtor.length === 2 &&
                    VarArgCtor.toString() === 'function VarArgCtor() { [native code] }' &&
                    typeof console[Symbol.toStringTag] === 'string' &&
                    console[Symbol.toStringTag] === 'console';
                delete Array.prototype['0'];
                ok;
                "#,
                None,
                1,
            )
            .unwrap();
        assert!(r.to_bool());

        // Scope::function name, prototype, and call.
        let f = s.function("myFunc", |s, _this, a| Ok(s.number(a.get(0).to_number()? + 5.0))).unwrap();
        assert_eq!(f.get_atom("name").unwrap().to_string().unwrap(), "myFunc");
        s.global().set_atom("myFunc", f.value()).unwrap();
        assert_eq!(s.eval("myFunc instanceof Function && myFunc(7) === 12", None, 1).unwrap().to_bool(), true);

        // Inherited + exact brand checks (`data_of_header`).
        let sn = s.wrap::<SubNode>(21, None).unwrap();
        s.global().set_atom("sn", sn.value()).unwrap();
        assert_eq!(s.eval("sn.subVal === 42 && sn.add(9) === 30", None, 1).unwrap().to_bool(), true);

        // Empty string fast paths.
        assert_eq!(s.string("").to_string().unwrap(), "");
        assert_eq!(s.string_utf16(&[]).to_string().unwrap(), "");
        assert_eq!(s.text_string("").to_string().unwrap(), "");
        assert!(s.string("").strict_equals(s.eval("''", None, 1).unwrap()));

        // Persistent & HeldValue for immediates (clone, get, drop).
        for v in [s.undefined(), s.null(), s.boolean(true), s.number(42.0), s.number(3.5)] {
            let p = Persistent::new(&s, v);
            let p2 = p.clone();
            assert!(p.get(&s).strict_equals(v));
            assert!(p2.get(&s).strict_equals(v));
            let h = HeldValue::new(&s, v);
            assert!(h.get(&s).strict_equals(v));
        }

        // Round 3: Scope::then (microtask & rejected promise), is_plain_object (including reparented),
        // and intrinsic JsError::to_value even if globalThis.TypeError is overwritten.
        let ran = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let ran_ok = ran.clone();
        let ran_err = ran.clone();
        s.then(s.undefined(), move |_, _| ran_ok.set(ran_ok.get() + 1), move |_, _| ran_err.set(ran_err.get() + 100)).unwrap();
        let rej = s.eval("Promise.reject('boom')", None, 1).unwrap();
        let rej_seen = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let rej_seen2 = rej_seen.clone();
        s.then(rej, |_, _| {}, move |_, v| *rej_seen2.borrow_mut() = v.to_string().unwrap()).unwrap();
        // Trigger microtask checkpoint via eval.
        s.eval("0", None, 1).unwrap();
        assert_eq!(ran.get(), 1);
        assert_eq!(*rej_seen.borrow(), "boom");

        assert!(s.is_plain_object(s.eval("({ a: 1 })", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("[1, 2]", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("() => {}", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("new Date()", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("Object.setPrototypeOf([], Object.prototype)", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("Object.setPrototypeOf(function(){}, Object.prototype)", None, 1).unwrap()));
        assert!(!s.is_plain_object(s.eval("Object.setPrototypeOf(new Date(), Object.prototype)", None, 1).unwrap()));
        assert!(!s.is_plain_object(sn.value()));
        assert!(!s.is_plain_object(s.number(1.0)));

        // Overwriting globalThis.TypeError does not break native TypeError throws.
        let err_ok = s
            .eval(
                r#"
                const OrigTypeError = TypeError;
                globalThis.TypeError = function Fake() {};
                let caught;
                try { BenchNode.prototype.add.call({}, 1); } catch (e) { caught = e; }
                globalThis.TypeError = OrigTypeError;
                caught instanceof OrigTypeError && caught.message === 'Illegal invocation';
                "#,
                None,
                1,
            )
            .unwrap();
        assert!(err_ok.to_bool());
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

        let t9 = Instant::now();
        s.eval("{ let last; for (let i = 0; i < 20000; i++) last = new BenchNode(i, 1); last; }", None, 1).unwrap();
        let ctor_ms = t9.elapsed().as_secs_f64() * 1000.0;

        let t10 = Instant::now();
        for _ in 0..10000u32 {
            let f = s.function("cb", |_s, _this, a| Ok(a.get(0))).unwrap();
            std::hint::black_box(f.as_raw());
        }
        let fn_create_ms = t10.elapsed().as_secs_f64() * 1000.0;

        let cb = s.function("cb", |s, _this, a| Ok(s.number(a.get(0).to_number()? + 1.0))).unwrap();
        s.global().set_atom("cb", cb.value()).unwrap();
        let t11 = Instant::now();
        s.eval("{ let csum = 0; for (let i = 0; i < 50000; i++) csum += cb(i); csum; }", None, 1).unwrap();
        let closure_call_ms = t11.elapsed().as_secs_f64() * 1000.0;

        let t12 = Instant::now();
        for _ in 0..200000u32 {
            std::hint::black_box(s.string("").as_raw());
        }
        let empty_str_ms = t12.elapsed().as_secs_f64() * 1000.0;

        let t13 = Instant::now();
        for i in 0..100000u32 {
            let p = Persistent::new(&s, s.number(f64::from(i)));
            std::hint::black_box(p.as_raw());
        }
        let prim_persist_ms = t13.elapsed().as_secs_f64() * 1000.0;

        let t14 = Instant::now();
        for _ in 0..10000u32 {
            s.then(s.undefined(), |_, _| {}, |_, _| {}).unwrap();
        }
        let then_micro_ms = t14.elapsed().as_secs_f64() * 1000.0;

        let arr = s.array(&[]).unwrap();
        let vals = [obj.value(), node.value(), arr.value(), cb.value(), s.number(1.0)];
        let t15 = Instant::now();
        let mut plain_hits = 0u32;
        for _ in 0..20000u32 {
            for &v in &vals {
                if s.is_plain_object(v) {
                    plain_hits += 1;
                }
            }
        }
        std::hint::black_box(plain_hits);
        let plain_obj_ms = t15.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH realm_50={realm_ms:.2}ms method_100k={method_ms:.2}ms prop_get_set_100k={prop_ms:.2}ms \
             brand_miss_10k={brand_miss_ms:.2}ms named_hook_50k={named_ms:.2}ms call_rooted_50k={call_rooted_ms:.2}ms \
             lenient_50k={lenient_ms:.2}ms float_num_200k={float_num_ms:.2}ms alt_wrap_100k={alt_wrap_ms:.2}ms \
             ctor_20k={ctor_ms:.2}ms fn_create_10k={fn_create_ms:.2}ms closure_call_50k={closure_call_ms:.2}ms \
             empty_str_200k={empty_str_ms:.2}ms prim_persist_100k={prim_persist_ms:.2}ms \
             then_micro_10k={then_micro_ms:.2}ms plain_obj_100k={plain_obj_ms:.2}ms"
        );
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

    #[test]
    fn announced_named_properties_work_with_indexed_callbacks() {
        let engine = Engine::new().expect("engine");
        engine.register::<BenchCollection>();
        let realm = engine.create_realm(RealmOptions::default()).unwrap();
        let s = realm.scope().unwrap();
        let coll = s.wrap::<BenchCollection>(5, None).unwrap();
        s.global().set_atom("coll", coll.value()).unwrap();

        // Warm up IC on prototype getter, indexed lookup, and unannounced miss.
        let r = s
            .eval(
                "(() => { let sum = 0; for (let i = 0; i < 200; i++) sum += coll.length + coll[2]; return sum; })()",
                None,
                1,
            )
            .unwrap()
            .to_number()
            .unwrap();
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

    #[test]
    fn named_filter_skips_miss_and_allows_hit() {
        struct FilteredObj;
        impl JsClass for FilteredObj {
            const NAME: &'static str = "FilteredObj";
            type Data = u32;
            type Parent = NoParent;
            fn define(def: &mut ClassDef<Self>) {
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

        let engine = Engine::new().expect("engine");
        engine.register::<FilteredObj>();
        let realm = engine.create_realm(RealmOptions::default()).unwrap();
        let s = realm.scope().unwrap();
        let o = s.wrap::<FilteredObj>(42, None).unwrap();
        s.global().set_atom("o", o.value()).unwrap();

        assert_eq!(s.eval("o.tag", None, 1).unwrap().to_number().unwrap(), 42.0);
        assert!(s.eval("o.missing", None, 1).unwrap().is_undefined());
    }
}
