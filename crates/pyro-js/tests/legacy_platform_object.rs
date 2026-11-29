//! `ClassDef::legacy_platform_object` and `ClassDef::indexed_iterator`: the
//! WebIDL legacy platform object rules of a class with an indexed getter and
//! a named getter but no setters (`HTMLCollection`).

use pyro_js::*;
use std::cell::RefCell;

#[derive(Default)]
struct Items {
    values: RefCell<Vec<f64>>,
    names: RefCell<Vec<(String, f64)>>,
}

/// An `HTMLCollection`-like class.
struct Coll;
impl JsClass for Coll {
    const NAME: &'static str = "Coll";
    type Data = Items;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, d| Ok(s.number(d.values.borrow().len() as f64)));
        def.method("item", 1, |s, d, a| {
            let i = a.get(0).to_number()? as usize;
            Ok(d.values.borrow().get(i).map_or(s.null(), |v| s.number(*v)))
        });
        def.method("push", 1, |s, d, a| {
            d.values.borrow_mut().push(a.get(0).to_number()?);
            Ok(s.undefined())
        });
        def.method("name", 2, |s, d, a| {
            d.names.borrow_mut().push((a.get(0).to_string()?, a.get(1).to_number()?));
            Ok(s.undefined())
        });
        def.indexed(|s, d, i| Ok(d.values.borrow().get(i as usize).map(|v| s.number(*v))));
        def.named(false, |s, d, name| Ok(d.names.borrow().iter().find(|(n, _)| n == name).map(|(_, v)| s.number(*v))));
        def.unenumerable_property_names(|_s, d| Ok(d.names.borrow().iter().map(|(n, _)| n.clone()).collect()));
        def.indexed_iterator();
        def.legacy_platform_object();
    }
}

/// A `DOMStringMap`-like class: named getter and setter, no indexed properties.
struct Dict;
impl JsClass for Dict {
    const NAME: &'static str = "Dict";
    type Data = Items;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.named(false, |s, d, name| Ok(d.names.borrow().iter().find(|(n, _)| n == name).map(|(_, v)| s.number(*v))));
        def.named_setter(|_s, d, name, v| {
            let v = v.to_number()?;
            let mut names = d.names.borrow_mut();
            match names.iter_mut().find(|(n, _)| n == name) {
                Some(entry) => entry.1 = v,
                None => names.push((name.to_owned(), v)),
            }
            Ok(true)
        });
        def.property_names(|_s, d| Ok(d.names.borrow().iter().map(|(n, _)| n.clone()).collect()));
        def.legacy_platform_object();
    }
}

/// The same getters without the opt-in.
struct Plain;
impl JsClass for Plain {
    const NAME: &'static str = "Plain";
    type Data = Items;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, d| Ok(s.number(d.values.borrow().len() as f64)));
        def.method("name", 2, |s, d, a| {
            d.names.borrow_mut().push((a.get(0).to_string()?, a.get(1).to_number()?));
            Ok(s.undefined())
        });
        def.indexed(|s, d, i| Ok(d.values.borrow().get(i as usize).map(|v| s.number(*v))));
        def.named(false, |s, d, name| Ok(d.names.borrow().iter().find(|(n, _)| n == name).map(|(_, v)| s.number(*v))));
        def.indexed_iterable();
    }
}

fn setup() -> (Engine, Realm) {
    let e = Engine::new().expect("engine");
    e.register::<Coll>();
    e.register::<Plain>();
    e.register::<Dict>();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    {
        let s = r.scope().unwrap();
        let items = || Items { values: RefCell::new(vec![10.0, 20.0]), names: RefCell::new(vec![("id".into(), 7.0)]) };
        let o = s.wrap::<Coll>(items(), None).unwrap();
        s.global().set("coll", o.value()).unwrap();
        let o = s.wrap::<Plain>(items(), None).unwrap();
        s.global().set("plain", o.value()).unwrap();
        let o = s.wrap::<Dict>(Items::default(), None).unwrap();
        s.global().set("dict", o.value()).unwrap();
        s.eval(
            "function kind(f) { try { f(); return 'no throw'; } catch (e) { return e.constructor.name; } }
             function own(o) { return Object.getOwnPropertyNames(o).join(','); }",
            Some("setup.js"),
            1,
        )
        .unwrap();
    }
    (e, r)
}

fn check(realm: &Realm, checks: &[(&str, &str)]) {
    let s = realm.scope().unwrap();
    for (src, expected) in checks {
        let got = match s.eval(src, Some("test.js"), 1) {
            Ok(v) => v.to_string().unwrap(),
            Err(e) => format!("THROW {}", e.details(&s).text()),
        };
        assert_eq!(got, *expected, "{src}");
    }
}

#[test]
fn an_expando_shadows_a_named_property_that_appears_later() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            ("coll.later = 'expando'; coll.name('later', 1); coll.later", "expando"),
            ("coll.hasOwnProperty('later') + '|' + Object.getOwnPropertyDescriptor(coll, 'later').writable", "true|true"),
            ("coll.later = 'again'; coll.later", "again"),
            // Deleting the expando uncovers the named property.
            ("delete coll.later; coll.later", "1"),
            // A non-configurable expando stays for good.
            (
                "Object.defineProperty(coll, 'fixed', { value: 5 }); coll.name('fixed', 2);
                 [coll.fixed, delete coll.fixed, coll.fixed, kind(() => { 'use strict'; delete coll.fixed; })].join('|')",
                "5|false|5|TypeError",
            ),
            // A prototype member is shadowed by an expando as on any object.
            ("coll.item = 'mine'; coll.item + '|' + typeof Object.getPrototypeOf(coll).item", "mine|function"),
        ],
    );
}

#[test]
fn a_write_to_a_supported_property_fails_like_a_read_only_one() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            // Sloppy mode code: ignored.
            ("coll[0] = 'x'; coll[5] = 'y'; coll.id = 'z'; [coll[0], coll[5], coll.id, own(coll)].join('|')", "10||7|0,1,id"),
            // Strict mode code: a TypeError, for a present index, one past the end and a visible name.
            ("kind(() => { 'use strict'; coll[0] = 'x'; })", "TypeError"),
            ("kind(() => { 'use strict'; coll[5] = 'x'; })", "TypeError"),
            ("kind(() => { 'use strict'; coll['1'] = 'x'; })", "TypeError"),
            ("kind(() => { 'use strict'; coll.id = 'x'; })", "TypeError"),
            ("[Reflect.set(coll, 0, 'x'), Reflect.set(coll, 'id', 'x'), Reflect.set(coll, 'free', 'x')].join('|')", "false|false|true"),
            // Nothing is left on the wrapper, whatever is asked first.
            ("kind(() => { 'use strict'; coll[1] = 'x'; }) + '|' + coll[1] + '|' + own(coll)", "TypeError|20|0,1,free,id"),
            ("kind(() => { 'use strict'; coll.id = 'x'; }) + '|' + own(coll)", "TypeError|0,1,free,id"),
            ("kind(() => { 'use strict'; coll[1] = 'x'; }) + '|' + Object.keys(coll)", "TypeError|0,1,free"),
            ("kind(() => { 'use strict'; coll[5] = 'x'; }) + '|' + (5 in coll) + '|' + own(coll)", "TypeError|false|0,1,free,id"),
            ("kind(() => { 'use strict'; coll[5] = 'x'; }) + '|' + Object.getOwnPropertyDescriptor(coll, 5)", "TypeError|undefined"),
            ("kind(() => { 'use strict'; coll.id = 'x'; }) + '|' + JSON.stringify(Object.getOwnPropertyDescriptor(coll, 'id'))",
             r#"TypeError|{"value":7,"writable":false,"enumerable":false,"configurable":true}"#),
            ("kind(() => { 'use strict'; coll[5] = 'x'; }); coll.push(1); coll.push(2); coll.push(3); coll.push(4); coll[5]", "4"),
            ("coll[0] + '|' + coll.id + '|' + coll.length", "10|7|6"),
            // A name that is not supported becomes an expando in either mode.
            ("kind(() => { 'use strict'; coll.other = 'o'; }) + '|' + coll.other", "no throw|o"),
        ],
    );
}

#[test]
fn deleting_a_supported_property_fails_like_a_non_configurable_one() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            // Sloppy mode code: false, and the members stay.
            (
                "[delete coll[0], delete coll['1'], delete coll.id, coll[0], coll[1], coll.id].join('|')",
                "false|false|false|10|20|7",
            ),
            // Strict mode code: a TypeError, for a present index and a visible name.
            ("kind(() => { 'use strict'; delete coll[0]; })", "TypeError"),
            ("kind(() => { 'use strict'; delete coll.id; })", "TypeError"),
            ("[Reflect.deleteProperty(coll, 0), Reflect.deleteProperty(coll, 'id')].join('|')", "false|false"),
            ("[coll[0], coll.id, own(coll)].join('|')", "10|7|0,1,id"),
            // An index past the end, an unsupported name and a prototype member: the ordinary [[Delete]].
            ("[delete coll[5], kind(() => { 'use strict'; delete coll[5]; })].join('|')", "true|no throw"),
            ("kind(() => { 'use strict'; delete coll.nope; })", "no throw"),
            ("kind(() => { 'use strict'; delete coll.item; }) + '|' + typeof coll.item", "no throw|function"),
            // Expandos stay ordinary: deletable, and one over a later named property uncovers it.
            ("coll.free = 1; [delete coll.free, 'free' in coll].join('|')", "true|false"),
            (
                "coll.later = 'x'; coll.name('later', 3); [kind(() => { 'use strict'; delete coll.later; }), coll.later].join('|')",
                "no throw|3",
            ),
            ("kind(() => { 'use strict'; delete coll.later; })", "TypeError"),
            // An index that became unsupported deletes again.
            (
                "[kind(() => { 'use strict'; delete coll[2]; }), (coll.push(30), kind(() => { 'use strict'; delete coll[2]; }))].join('|')",
                "no throw|TypeError",
            ),
            // Without the opt-in, deletes keep the ordinary result.
            (
                "[delete plain[0], delete plain.id, kind(() => { 'use strict'; delete plain[0]; })].join('|')",
                "true|true|no throw",
            ),
        ],
    );
}

#[test]
fn unenumerable_names_are_own_keys_that_enumeration_skips() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            ("own(coll)", "0,1,id"),
            ("Reflect.ownKeys(coll).join(',')", "0,1,id"),
            ("Object.keys(coll).join(',')", "0,1"),
            ("(() => { const seen = []; for (const k in coll) if (coll.hasOwnProperty(k)) seen.push(k); return seen.join(','); })()", "0,1"),

            // Listing twice, and after the names changed, is consistent.
            ("coll.name('second', 2); coll.name('id', 9); own(coll) + '|' + own(coll)", "0,1,id,second|0,1,id,second"),
            ("JSON.stringify(Object.getOwnPropertyDescriptor(coll, 'second'))",
             r#"{"value":2,"writable":false,"enumerable":false,"configurable":true}"#),
            // Not visible: a name the prototype chain has, an array index, an expando's name.
            ("coll.name('item', 1); coll.name('7', 1); coll.expando = 1; coll.name('expando', 2); own(coll)", "0,1,expando,id,second"),
            ("coll.expando + '|' + typeof coll.item + '|' + coll[7]", "1|function|undefined"),
            // The class without the hook lists indices only.
            ("own(plain)", "0,1"),
        ],
    );
}

#[test]
fn refused_writes_survive_collection_of_the_wrapper() {

    let (e, r) = setup();
    check(&r, &[("kind(() => { 'use strict'; coll[9] = 'x'; }); coll = null; 'dropped'", "dropped")]);
    e.collect_garbage_now();
    check(&r, &[("kind(() => { 'use strict'; plain.length; }) + '|' + own(plain)", "no throw|0,1")]);
    e.collect_garbage_now();
}

#[test]
fn without_the_opt_in_writes_are_ignored_and_names_win() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            ("kind(() => { 'use strict'; plain[0] = 'x'; }) + '|' + plain[0]", "no throw|10"),
            ("plain.later = 'expando'; plain.name('later', 1); plain.later", "1"),
        ],
    );
}

#[test]
fn indexed_iterator_installs_only_symbol_iterator() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            ("[...coll].join(',')", "10,20"),
            ("Object.getPrototypeOf(coll)[Symbol.iterator] === Array.prototype.values", "true"),
            ("['entries', 'keys', 'values', 'forEach'].filter(k => k in coll).join(',')", ""),
            ("['entries', 'keys', 'values', 'forEach'].filter(k => k in plain).join(',')", "entries,keys,values,forEach"),
        ],
    );
}

#[test]
fn define_own_property_follows_webidl() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            // No indexed setter: an index is never defined, supported or not, and neither is an accessor.
            ("kind(() => Object.defineProperty(coll, '0', { value: 1, writable: true }))", "TypeError"),
            ("kind(() => Object.defineProperty(coll, '7', { value: 1 }))", "TypeError"),
            ("kind(() => Object.defineProperty(coll, 0, { get() {} }))", "TypeError"),
            ("Reflect.defineProperty(coll, 1, { value: 1 }) + '|' + coll[1] + '|' + own(coll)", "false|20|0,1,id"),
            // A visible name without a named setter: refused. An unsupported name, or a prototype member's: ordinary.
            ("kind(() => Object.defineProperty(coll, 'id', { value: 1 }))", "TypeError"),
            ("kind(() => Object.defineProperty(coll, 'id', { set() {} }))", "TypeError"),
            ("Object.defineProperty(coll, 'free', { value: 3, writable: true }); coll.free", "3"),
            ("Object.defineProperty(coll, 'item', { value: 4 }); coll.item", "4"),
            // Nothing changed for the supported properties.
            ("[coll[0], coll.id, coll.length].join('|')", "10|7|2"),
            // [[GetOwnProperty]]: an index is enumerable and read-only, a name of this interface is neither enumerable nor writable.
            ("JSON.stringify(Object.getOwnPropertyDescriptor(coll, 0))", r#"{"value":10,"writable":false,"enumerable":true,"configurable":true}"#),
            ("JSON.stringify(Object.getOwnPropertyDescriptor(coll, 'id'))", r#"{"value":7,"writable":false,"enumerable":false,"configurable":true}"#),
            // A generic descriptor (no value, no accessor) is not an accessor: on an index without a setter it is refused like any
            // definition there (Chrome: classList).
            ("kind(() => Object.defineProperty(coll, 0, { enumerable: true }))", "TypeError"),
            // Without the opt-in the definition is ordinary.
            ("Object.defineProperty(plain, 'later', { value: 1 }); plain.later", "1"),
        ],
    );
}

#[test]
fn define_own_property_runs_the_named_setter() {
    let (_e, r) = setup();
    check(
        &r,
        &[
            // A generic descriptor runs the setter with undefined, as Chrome does (dataset.foo = undefined).
            ("Object.defineProperty(dict, 'g', { enumerable: true }); String(dict.g)", "NaN"),
            // An accessor descriptor is refused, whether or not the name is supported.
            ("kind(() => Object.defineProperty(dict, 'a', { get() {} }))", "TypeError"),
            // A data descriptor runs the setter with its value, ignoring writable, enumerable and configurable.
            ("Object.defineProperty(dict, 'a', { value: 5, writable: false, enumerable: false, configurable: false }); dict.a", "5"),
            ("Object.defineProperty(dict, 'a', { value: 6 }); dict.a", "6"),
            ("kind(() => Object.defineProperty(dict, 'a', { set() {} }))", "TypeError"),
            // The property is writable and enumerable now, and no own property was made.
            ("JSON.stringify(Object.getOwnPropertyDescriptor(dict, 'a'))", r#"{"value":6,"writable":true,"enumerable":true,"configurable":true}"#),
            ("Object.keys(dict).join(',') + '|' + Object.assign({}, dict).a", "g,a|6"),
        ],
    );
}
