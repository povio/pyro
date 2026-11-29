//! `Engine::recycle`: an engine goes to an unrelated owner only when it is
//! proven to hold nothing of the last one.
use pyro_js::*;

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope.eval(source, None, 1).unwrap_or_else(|e| panic!("{}", e.details(&scope).text())).to_string().unwrap()
}

/// An engine and what its heap holds before anything used it; `None`
/// without the statistics SPI (the system framework), where a used engine
/// is never accepted.
fn engine() -> (Engine, Option<HeapCounts>) {
    let engine = Engine::new().unwrap();
    let clean = engine.heap_counts();
    (engine, clean)
}

/// Overwrites the part of the stack the calls before used: the collector
/// scans the stack conservatively, and a pointer a returned call left in a
/// slot nothing has written since keeps its object, and that object's
/// realm, alive. (Such a leftover makes `recycle` refuse, never accept.)
#[inline(never)]
fn clear_stack() {
    let zeroes = [0u8; 256 * 1024];
    std::hint::black_box(&zeroes);
}

#[inline(never)]
fn use_and_leave(engine: &Engine) {
    let realm = engine.create_realm(Default::default()).unwrap();
    eval(
        &realm,
        "globalThis.leaked = { big: Array.from({ length: 5000 }, (_, i) => ({ i })) };
         Object.prototype.leakedProto = 1;
         globalThis.pending = new Promise(() => {}).then(() => leaked);
         Promise.resolve().then(() => { globalThis.ran = 1 });
         function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s }
         for (let i = 0; i < 200; i++) hot(1000);
         'done'",
    );
    realm.dispose();
}

#[inline(never)]
fn use_agent_value_and_leave(engine: &Engine) {
    let realm = engine.create_realm(Default::default()).unwrap();
    {
        let scope = realm.scope().unwrap();
        let map = scope.agent_value("recycle.map", "new WeakMap()").unwrap();
        scope.global().set("shared", map).unwrap();
    }
    eval(&realm, "WeakMap.prototype.set.call(shared, globalThis, 1); 'done'");
    realm.dispose();
}

/// A value the agent's realms shared (`Scope::agent_value`) is the last
/// owner's: it does not keep the engine from being recycled, and the next
/// owner gets a new one.
#[test]
fn agent_values_do_not_keep_an_engine_from_being_recycled() {
    let (engine, Some(clean)) = engine() else { return };
    use_agent_value_and_leave(&engine);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
    let realm = engine.create_realm(Default::default()).unwrap();
    {
        let scope = realm.scope().unwrap();
        let map = scope.agent_value("recycle.map", "new WeakMap()").unwrap();
        scope.global().set("shared", map).unwrap();
    }
    assert_eq!(eval(&realm, "String(WeakMap.prototype.has.call(shared, globalThis))"), "false");
}

#[test]
fn an_engine_nothing_used_is_accepted_without_a_baseline() {
    let (engine, _) = engine();
    assert!(engine.untouched());
    assert_eq!(engine.recycle(None), Ok(()));
    assert!(engine.untouched());
}

#[test]
fn a_used_engine_is_accepted_once_its_realms_are_gone_and_starts_over() {
    let (engine, Some(clean)) = engine() else { return };
    assert_eq!(clean.globals, 1, "the root context only: {clean:?}");
    for round in 0..3 {
        use_and_leave(&engine);
        assert!(!engine.untouched());
        clear_stack();
        assert_eq!(engine.recycle(Some(clean)), Ok(()), "round {round}");
        assert!(engine.untouched());
        let after = engine.heap_counts().unwrap();
        // The script's code stays, without a realm, in the VM's code cache:
        // its handles are all the engine protects beyond a clean one.
        let kept = after.cached_code - clean.cached_code;
        assert!(kept > 0, "{after:?} vs {clean:?}");
        assert_eq!(
            (after.globals, after.protected, after.protected_globals),
            (clean.globals, clean.protected + kept, clean.protected_globals),
            "{after:?} vs {clean:?}"
        );
        assert!(after.heap_size <= clean.heap_size + RECYCLE_HEAP_SLACK, "{after:?} vs {clean:?}");
    }
    // The next owner's first realm is a first realm.
    let realm = engine.create_realm(Default::default()).unwrap();
    assert_eq!(
        eval(&realm, "typeof leaked + ' ' + typeof ran + ' ' + ({}).leakedProto"),
        "undefined undefined undefined"
    );
    let first = std::thread::spawn(|| Engine::new().unwrap().create_realm(Default::default()).unwrap().id());
    assert_eq!(realm.id(), first.join().unwrap());
}

/// Nothing the closed page's calls left in the stack below the caller may keep its realm: the
/// collector scans this thread's stack conservatively, and the frames of the proof are made over
/// what the page's frames left (here no `clear_stack()` runs between them, as none does between a
/// connection's end and the proof in `pyro-cdp`'s `scrub`). Measured before `Engine::recycle`
/// cleared the dead stack itself: "a global object survived" in every round, with any number of
/// registered classes (0 to 1,100 were tried): what decides is the stack, not the registry.
#[test]
fn recycle_does_not_depend_on_what_the_last_page_left_on_the_stack() {
    let (engine, Some(clean)) = engine() else { return };
    for round in 0..4 {
        use_and_leave(&engine);
        assert_eq!(engine.recycle(Some(clean)), Ok(()), "round {round}");
    }
}

const PROBE_NAMES: [&str; 32] = ["RecycleProbe0", "RecycleProbe1", "RecycleProbe2", "RecycleProbe3", "RecycleProbe4", "RecycleProbe5", "RecycleProbe6", "RecycleProbe7", "RecycleProbe8", "RecycleProbe9", "RecycleProbe10", "RecycleProbe11", "RecycleProbe12", "RecycleProbe13", "RecycleProbe14", "RecycleProbe15", "RecycleProbe16", "RecycleProbe17", "RecycleProbe18", "RecycleProbe19", "RecycleProbe20", "RecycleProbe21", "RecycleProbe22", "RecycleProbe23", "RecycleProbe24", "RecycleProbe25", "RecycleProbe26", "RecycleProbe27", "RecycleProbe28", "RecycleProbe29", "RecycleProbe30", "RecycleProbe31"];

struct Registered<const N: usize>;

impl<const N: usize> JsClass for Registered<N> {
    // Round 9 bisected two "global survived" failures of pyro-cdp's engine_reuse tests to the
    // registration of a host class (a getter on PerformanceEntry, IdleDeadline) and worked
    // around both. The registry holds nothing of a realm: a class registered in any number
    // (never made, exposed or not, with attributes and a lazily made interface object) leaves
    // the proof as it was.
    const NAME: &'static str = PROBE_NAMES[N];
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("probe", |s, _| Ok(s.number(N as f64)));
                def.method("m", 0, |s, _, _| Ok(s.undefined()));
        if N % 2 == 1 {
            def.not_exposed();
        }
    }
}

#[test]
fn registered_host_classes_do_not_keep_an_engine_from_being_recycled() {
    let (engine, Some(clean)) = engine() else { return };
    macro_rules! register {
        ($($n:literal)*) => { $( engine.register::<Registered<$n>>(); )* };
    }
    register!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);
    for round in 0..3 {
        use_and_leave(&engine);
        clear_stack();
        assert_eq!(engine.recycle(Some(clean)), Ok(()), "round {round}");
    }
}

#[test]
fn a_used_engine_is_refused_without_a_baseline() {
    let (engine, _) = engine();
    use_and_leave(&engine);
    assert_eq!(engine.recycle(None), Err("no clean heap to compare with"));
}

#[test]
fn a_realm_still_alive_refuses_the_engine() {
    let (engine, Some(clean)) = engine() else { return };
    #[inline(never)]
    fn realm_in(engine: &Engine) -> Realm {
        let realm = engine.create_realm(Default::default()).unwrap();
        eval(&realm, "globalThis.leaked = 1");
        realm
    }
    let realm = realm_in(&engine);
    assert!(engine.recycle(Some(clean)).is_err(), "a live realm");
    realm.dispose();
    assert!(engine.recycle(Some(clean)).is_err(), "a disposed realm something still holds");
    drop(realm);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
}

#[test]
fn a_handle_that_outlives_its_realm_refuses_the_engine() {
    let (engine, Some(clean)) = engine() else { return };
    // Boxed: the handle's pointer to its object is then not on the stack.
    #[inline(never)]
    fn handle_in(engine: &Engine) -> Box<Persistent> {
        let realm = engine.create_realm(Default::default()).unwrap();
        let kept = {
            let scope = realm.scope().unwrap();
            let value = scope.eval("({ secret: 'of the first owner' })", None, 1).unwrap();
            Box::new(Persistent::new(&scope, value))
        };
        realm.dispose();
        kept
    }
    let kept = handle_in(&engine);
    assert!(engine.recycle(Some(clean)).is_err());
    drop(kept);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
}

#[test]
fn an_engine_a_script_was_terminated_in_is_refused_for_good() {
    let (engine, clean) = engine();
    let Ok(handle) = engine.terminate_handle() else { return };
    let realm = engine.create_realm(Default::default()).unwrap();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        handle.terminate();
    });
    {
        let scope = realm.scope().unwrap();
        assert!(scope.eval("for (;;) {}", None, 1).is_err());
        assert_eq!(scope.eval("1 + 1", None, 1).unwrap().to_number().unwrap(), 2.0);
    }
    stopper.join().unwrap();
    realm.dispose();
    drop(realm);
    assert_eq!(engine.recycle(clean), Err("a script was terminated"));
    assert_eq!(engine.recycle(clean), Err("a script was terminated"));
}

#[test]
fn a_termination_requested_while_nothing_ran_refuses_the_engine_too() {
    let (engine, clean) = engine();
    let Ok(handle) = engine.terminate_handle() else { return };
    handle.terminate();
    assert_eq!(engine.recycle(clean), Err("a script was terminated"));
}

#[test]
fn a_time_zone_override_goes_back_to_the_hosts() {
    let (engine, Some(clean)) = engine() else { return };
    let zone = |engine: &Engine| {
        let realm = engine.create_realm(Default::default()).unwrap();
        let zone = eval(&realm, "Intl.DateTimeFormat().resolvedOptions().timeZone");
        realm.dispose();
        zone
    };
    let host = zone(&engine);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
    let other = if host == "Asia/Tokyo" { "America/Lima" } else { "Asia/Tokyo" };
    if !engine.set_time_zone(Some(other)).unwrap_or(false) {
        return;
    }
    assert!(!engine.untouched());
    assert_eq!(zone(&engine), other);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
    assert_eq!(zone(&engine), host);
}

#[test]
fn code_the_counts_cannot_account_for_is_deleted() {
    let (engine, Some(clean)) = engine() else { return };
    // What a `Function` constructor compiles is in the code cache under a
    // handle that no count of code blocks shows: such an engine is proven
    // clean the other way, with every code deleted.
    #[inline(never)]
    fn construct(engine: &Engine) {
        let realm = engine.create_realm(Default::default()).unwrap();
        assert_eq!(eval(&realm, "new Function('a', 'return a + 1')(1)"), "2");
        realm.dispose();
    }
    construct(&engine);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
    let after = engine.heap_counts().unwrap();
    assert_eq!((after.cached_code, after.protected), (clean.cached_code, clean.protected), "{after:?} vs {clean:?}");
    // And when nothing comes for long, the kept code goes too.
    use_and_leave(&engine);
    clear_stack();
    assert_eq!(engine.recycle(Some(clean)), Ok(()));
    assert!(engine.heap_counts().unwrap().cached_code > clean.cached_code);
    engine.settle_idle();
    let idle = engine.heap_counts().unwrap();
    assert_eq!((idle.cached_code, idle.protected), (clean.cached_code, clean.protected), "{idle:?} vs {clean:?}");
}

/// A realm made and disposed; the address of its global context, which is what a stale copy of
/// a page's values in some frame holds.
#[inline(never)]
fn make_and_close(engine: &Engine) -> usize {
    let realm = engine.create_realm(Default::default()).unwrap();
    eval(&realm, "globalThis.leaked = { big: Array.from({ length: 100 }, (_, i) => ({ i })) }; 'done'");
    let address = realm.scope().unwrap().ctx() as usize;
    realm.dispose();
    address
}

/// The proof must still refuse a REAL survivor, and say where it is. A word that names a closed
/// realm in a frame that is still live (here this test's own) is what a stale copy of a page's values
/// in `browser_thread`'s frame was: the collector reads it as a reference, so the global object
/// survives and the engine is refused; the refusal names the word.
#[test]
fn a_stale_word_naming_a_closed_realm_in_a_live_frame_refuses_the_engine_and_is_named() {
    let (engine, Some(clean)) = engine() else { return };
    clear_stack();
    let word = std::hint::black_box(make_and_close(&engine));
    let verdict = engine.recycle(Some(clean));
    std::hint::black_box(&word);
    assert_eq!(verdict, Err("a global object survived"));
    assert!(engine.last_proof_stack_words() >= 1, "the word is on the stack and the scan found none");
    let detail = engine.take_refusal_detail().expect("a refusal for a global names where it is held");
    assert!(detail.contains("stack word(s) name a realm of this engine"), "{detail}");
    assert!(engine.take_refusal_detail().is_none(), "taken once");
}

/// The other half: a survivor that no stack word explains is reported as such, and a clean proof
/// meets no word at all.
#[test]
fn a_clean_proof_meets_no_stack_word_naming_a_closed_realm() {
    let (engine, Some(clean)) = engine() else { return };
    for round in 0..3 {
        use_and_leave(&engine);
        assert_eq!(engine.recycle(Some(clean)), Ok(()), "round {round}");
        assert_eq!(engine.last_proof_stack_words(), 0, "round {round}");
        assert!(engine.take_refusal_detail().is_none());
    }
}

/// A real survivor that is not on the stack (a protected value of the closed realm) is refused, with
/// a detail: the stale-word diagnostic never turns a refusal into an acceptance.
#[test]
fn a_real_survivor_is_refused_with_a_detail() {
    let (engine, Some(clean)) = engine() else { return };
    #[inline(never)]
    fn keep(engine: &Engine) -> Persistent {
        let realm = engine.create_realm(Default::default()).unwrap();
        let scope = realm.scope().unwrap();
        let object = scope.eval("({ kept: true })", None, 1).unwrap();
        let held = Persistent::new(&scope, object);
        drop(scope);
        realm.dispose();
        held
    }
    let held = keep(&engine);
    clear_stack();
    let verdict = engine.recycle(Some(clean));
    assert_eq!(verdict, Err("a global object survived"), "a protected value of a closed realm is a real survivor");
    let detail = engine.take_refusal_detail().expect("a detail");
    // A real reference, not a stale stack word: the detail must say so (both messages contain "stack word").
    assert_eq!(engine.last_proof_stack_words(), 0, "{detail}");
    assert!(detail.contains("no stack word names a realm"), "{detail}");
    drop(held);
}
