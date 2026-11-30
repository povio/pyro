//! A global proxy retargeted onto a "shield" realm: the realm's global has a host-class object as its prototype (what
//! stands in for a cross-origin window), so what script reaches through the proxy is what that object answers, not the
//! realm that used to be its target. A `Proxy` cannot be that object: JavaScriptCore refuses to run programs in a
//! realm whose global chain holds one.

use pyro_js::*;

struct Shield;
impl JsClass for Shield {
    const NAME: &'static str = "WindowShield";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
    }
}

struct Face;
impl JsClass for Face {
    const NAME: &'static str = "CrossFace";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        def.named(true, |s, _, name| match name {
            "then" => Ok(Some(s.undefined())),
            "length" => Ok(Some(s.number(2.0))),
            _ => Err(JsError::dom("SecurityError", format!("blocked {name}"))),
        });
        def.named_setter(|_, _, name, _| Err(JsError::dom("SecurityError", format!("blocked set {name}"))));
        def.named_deleter(|_, _, name| Err(JsError::dom("SecurityError", format!("blocked delete {name}"))));
    }
}

fn eval_str(realm: &Realm, src: &str) -> String {
    let s = realm.scope().unwrap();
    match s.eval(src, Some("test.js"), 1) {
        Ok(v) => v.to_string().unwrap(),
        Err(e) => format!("THROW {}", e.details(&s).text()),
    }
}

#[test]
fn a_shield_realm_answers_for_a_retargeted_global_proxy() {
    if !Realm::can_adopt_global_proxy() {
        return;
    }
    let engine = Engine::new().expect("engine");
    let shield_class = engine.register::<Shield>();
    engine.register::<Face>();
    let old = engine.create_realm(RealmOptions::default()).unwrap();
    let other = engine.create_realm(RealmOptions::default()).unwrap();
    let proxy = {
        let s = old.scope().unwrap();
        Persistent::new(&s, s.global().value())
    };
    eval_str(&old, "globalThis.secret = 'OLD-SECRET'; function peek() { return globalThis.secret } globalThis.peek = peek;");
    {
        let s = other.scope().unwrap();
        s.global().set("held", proxy.get(&s)).unwrap();
    }
    assert_eq!(eval_str(&other, "held.secret"), "OLD-SECRET", "the proxy reaches its first realm");

    let shield = engine.create_realm(RealmOptions { global_class: Some(shield_class), ..Default::default() }).unwrap();
    shield.set_global_data::<Shield>(()).unwrap();
    // The chain's face has a setter for every name, which the lingering realm's hidden roots could not be set past:
    // the realm lingers first, its roots in a hidden property of the face (not of the global, whose properties a
    // holder of the proxy lists).
    let linked = {
        let s = shield.scope().unwrap();
        let face = s.wrap::<Face>((), None).unwrap();
        assert!(shield.linger_in(face), "a realm of a host global class lingers, holding its roots in the face");
        let object_proto = s.global().get("Object").unwrap().as_object().unwrap().get("prototype").unwrap().as_object().unwrap();
        shield.set_global_chain(face, object_proto).unwrap()
    };
    assert!(linked, "the chain call accepts a host-class object as the interface object");
    assert!(shield.adopt_global_proxy(&proxy).unwrap());

    // Nothing of the realm's roots is a property of the global a holder of the proxy can list.
    assert_eq!(eval_str(&other, "Object.getOwnPropertySymbols(held).map(String).filter(k => k.includes('pyro')).join()"), "");
    let checks = [
        ("(() => { try { return held.secret } catch (e) { return e.name + ':' + e.message } })()", "SecurityError:blocked secret"),
        ("(() => { try { return held.document } catch (e) { return e.message } })()", "blocked document"),
        ("String(held.then)", "undefined"),
        ("String(held.length)", "2"),
        ("(() => { try { held.foo = 1; return 'set ok' } catch (e) { return e.message } })()", "?"),
        ("typeof held", "object"),
        ("String(held === held.globalThis)", "?"),
        ("(() => { try { Object.defineProperty(held, 'z', { value: 1 }); return 'define ok' } catch (e) { return e.message } })()", "?"),
        ("(() => { try { delete held.q; return 'delete ok' } catch (e) { return e.message } })()", "?"),
        ("String(Object.getPrototypeOf(held) === null)", "?"),
        ("String(Object.keys(held))", "?"),
        ("(() => { try { return typeof held.Object } catch (e) { return e.message } })()", "?"),
        ("(() => { try { return String(Reflect.ownKeys(held).length) } catch (e) { return e.message } })()", "?"),
    ];
    for (src, want) in checks {
        let got = eval_str(&other, src);
        eprintln!("{src:<120} -> {got}");
        if want != "?" {
            assert_eq!(got, want, "{src}");
        }
    }
    // What the old realm (the one the proxy used to reach) does now.
    for src in [
        "typeof secret",
        "secret",
        "(0, eval)('typeof secret')",
        "String(this === globalThis)",
        "String(Object.getOwnPropertyDescriptor(globalThis, 'secret'))",
        "peek.name + ':' + (1 + 1)",
        "(() => { try { return peek() } catch (e) { return e.message } })()",
        "var later = 5; later + 1",
        "String(typeof Object + typeof Array)",
        "(function () { return typeof secret })()",
    ] {
        eprintln!("OLD {src:<80} -> {}", eval_str(&old, src));
    }
    // Back: a new realm adopts the proxy again and the old reads work.
    let next = engine.create_realm(RealmOptions::default()).unwrap();
    eval_str(&next, "globalThis.secret = 'NEXT'");
    assert!(next.adopt_global_proxy(&proxy).unwrap());
    assert_eq!(eval_str(&other, "held.secret"), "NEXT");
}


#[test]
fn a_realm_can_refuse_to_compile_strings() {
    if !Realm::can_adopt_global_proxy() {
        return;
    }
    let engine = Engine::new().expect("engine");
    let realm = engine.create_realm(RealmOptions::default()).unwrap();
    assert_eq!(eval_str(&realm, "(0, eval)('1 + 1') + new Function('return 2')()"), "4");
    assert!(realm.deny_string_compilation());
    for src in [
        "(0, eval)('1')",
        "eval('1')",
        "new Function('return 1')",
        "Function('return 1')",
        "(function () {}).constructor('return 1')",
        "(async function () {}).constructor('return 1')",
        "(function* () {}).constructor('return 1')",
        "(async function* () {}).constructor('return 1')",
    ] {
        let got = eval_str(&realm, &format!("(() => {{ try {{ {src}; return 'compiled' }} catch (e) {{ return e.name }} }})()"));
        assert_eq!(got, "EvalError", "{src}");
    }
    // Code the realm already has runs.
    assert_eq!(eval_str(&realm, "(() => 1 + 1)()"), "2");
}
