//! Integration tests against the real system JavaScriptCore.

use pyro_js::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn engine() -> Engine {
    Engine::new().expect("engine")
}

fn eval_str(realm: &Realm, src: &str) -> String {
    let s = realm.scope().unwrap();
    match s.eval(src, Some("test.js"), 1) {
        Ok(v) => v.to_string().unwrap(),
        Err(e) => format!("THROW {}", e.details(&s).text()),
    }
}

// -- a small class hierarchy resembling DOM bindings -------------------------

struct NodeData {
    id: u64,
    name: RefCell<String>,
    children: RefCell<Vec<u64>>,
    drops: Rc<Cell<u32>>,
}

impl Drop for NodeData {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

type NodeRef = Rc<NodeData>;

struct EventTarget;
impl JsClass for EventTarget {
    const NAME: &'static str = "EventTarget";
    type Data = NodeRef;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.method("ping", 0, |s, _this, _args| Ok(s.string("pong")));
    }
}

struct Node;
impl JsClass for Node {
    const NAME: &'static str = "Node";
    type Data = NodeRef;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.constant("ELEMENT_NODE", 1.0);
        def.getter("nodeId", |s, this| Ok(s.number(this.id as f64)));
        def.accessor(
            "nodeName",
            |s, this| Ok(s.string(&this.name.borrow())),
            |_s, this, v| {
                *this.name.borrow_mut() = v.to_string()?;
                Ok(())
            },
        );
        def.method("fail", 0, |_s, _this, _args| Err(JsError::dom("NotFoundError", "no such node")));
        def.method("panics", 0, |_s, _this, _args| panic!("boom"));
        def.method("childAt", 1, |s, this, args| {
            args.require(1, "childAt")?;
            let i = args.get(0).to_number()? as usize;
            match this.children.borrow().get(i) {
                Some(id) => Ok(s.number(*id as f64)),
                None => Err(JsError::Range("out of range".into())),
            }
        });
    }
}

struct Element;
impl JsClass for Element {
    const NAME: &'static str = "Element";
    type Data = NodeRef;
    type Parent = Node;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, new_target, args| {
            let name = args.get(0).to_string()?;
            let data = Rc::new(NodeData {
                id: 1000,
                name: RefCell::new(name),
                children: RefCell::new(vec![]),
                drops: Rc::new(Cell::new(0)),
            });
            s.wrap_new::<Element>(data, new_target, None)
        });
    }
}

struct List;
impl JsClass for List {
    const NAME: &'static str = "List";
    type Data = NodeRef;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, this| Ok(s.number(this.children.borrow().len() as f64)));
        def.method("item", 1, |s, this, args| {
            let i = args.get(0).to_number()? as usize;
            Ok(this.children.borrow().get(i).map(|v| s.number(*v as f64)).unwrap_or_else(|| s.null()))
        });
        def.indexed(|s, this, i| Ok(this.children.borrow().get(i as usize).map(|v| s.number(*v as f64))));
        def.named(false, |s, this, name| Ok(if name == "special" { Some(s.number(this.id as f64)) } else { None }));
        def.indexed_iterable();
    }
}

fn node(id: u64, drops: &Rc<Cell<u32>>) -> NodeRef {
    Rc::new(NodeData {
        id,
        name: RefCell::new(format!("n{id}")),
        children: RefCell::new(vec![10, 20, 30]),
        drops: drops.clone(),
    })
}

fn setup() -> (Engine, Realm) {
    let e = engine();
    e.register::<Element>();
    e.register::<List>();
    let realm = e.create_realm(RealmOptions::default()).unwrap();
    (e, realm)
}

fn expose<C: JsClass>(realm: &Realm, name: &str, data: C::Data, key: Option<IdentityKey>) {
    let s = realm.scope().unwrap();
    let o = s.wrap::<C>(data, key).unwrap();
    s.global().set(name, o.value()).unwrap();
}

#[test]
fn evaluates_and_reports_syntax_errors() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    assert_eq!(eval_str(&r, "1 + 2"), "3");
    assert_eq!(eval_str(&r, "throw new TypeError('x')"), "THROW TypeError: x");
    let s = r.scope().unwrap();
    let err = s.eval("let = ;", Some("bad.js"), 1).unwrap_err();
    let d = err.details(&s);
    assert_eq!(d.name.as_deref(), Some("SyntaxError"));
    assert_eq!(d.line, Some(1));
}

/// `Number.prototype.toLocaleString(locales, options)` formats like a fresh
/// `Intl.NumberFormat` while it shares the ICU formatter of an earlier call
/// with the same resolved options (JSC patch 0022): the options are still read
/// on every call, and other options or locales do not share.
#[test]
fn to_locale_string_with_options_reads_options_each_call_and_formats_like_number_format() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let out = eval_str(
        &r,
        "const o = { minimumFractionDigits: 2, maximumFractionDigits: 2 };
         const cases = [
           [1234.5, 'de-DE', o], [1234.5, 'en-US', o], [0.125, 'de-DE', o],
           [1234.5, 'en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2, useGrouping: false }],
           [1234.5, 'en-US', { style: 'currency', currency: 'EUR' }],
           [1234.5, 'de-DE', o], [1234.5, 'fr-FR', o], [1234.5, 'ja-JP', o], [1234.5, 'en-US', o],
           [-7, 'en-US', { signDisplay: 'always' }], [1234.5, 'de-DE', o],
         ];
         const mismatched = cases.filter(([n, l, opts]) => n.toLocaleString(l, opts) !== new Intl.NumberFormat(l, opts).format(n));
         let reads = 0;
         const counted = { get minimumFractionDigits() { reads++; return 3; } };
         const a = (1.5).toLocaleString('en-US', counted), b = (1.5).toLocaleString('en-US', counted);
         [mismatched.length, a, b, reads > 0 && reads % 2 === 0].join('|')",
    );
    assert_eq!(out, "0|1.500|1.500|true", "mismatches, two calls, and the getter read on both");
    assert_eq!(eval_str(&r, "(1).toLocaleString('en-US', { minimumFractionDigits: 101 })").split(':').next(), Some("THROW RangeError"));
    assert_eq!(eval_str(&r, "(1234.5).toLocaleString('de-DE', { minimumFractionDigits: 2 })"), "1.234,50");
}

/// A medium or short date and a time are joined as ICU 77 (and so Chromium) joins them, also
/// with ICU 78, whose CLDR 48 joins them with an "atTime" pattern that carries a word in some
/// locales (JSC patch 0032): "Oct 1, 13:05", not "Oct 1 at 13:05". Long dates keep "at", and
/// Finnish keeps "klo", as in Chromium; Portuguese keeps its comma.
#[test]
fn a_medium_date_and_a_time_join_as_in_chromium() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let out = eval_str(
        &r,
        "const d = new Date(Date.UTC(2026, 9, 1, 13, 5));
         const f = (l, o) => new Intl.DateTimeFormat(l, { ...o, timeZone: 'UTC' }).format(d);
         const md = { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
         [f('en-US', md), f('en-US', { dateStyle: 'medium', timeStyle: 'short' }), f('en-GB', md),
          f('fr-FR', { dateStyle: 'medium', timeStyle: 'short' }), f('pl-PL', md),
          f('en-US', { dateStyle: 'long', timeStyle: 'short' }), f('fi-FI', { dateStyle: 'medium', timeStyle: 'short' }),
          f('pt-BR', { dateStyle: 'medium', timeStyle: 'short' }), f('en-US', { year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric' })].join('|')",
    );
    assert_eq!(
        out,
        "Oct 1, 13:05|Oct 1, 2026, 1:05 PM|1 Oct, 13:05|1 oct. 2026, 13:05|1 paź, 13:05|\
         October 1, 2026 at 1:05 PM|1.10.2026 klo 13.05|1 de out. de 2026, 13:05|10/1/2026, 1:05 PM"
    );
}

#[test]
fn only_one_engine_per_thread() {
    let _e = engine();
    assert!(Engine::new().is_err());
}

#[test]
fn class_shape_matches_webidl_expectations() {
    let (_e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    expose::<Node>(&r, "n", node(7, &drops), Some(IdentityKey(1, 7)));
    let checks = [
        ("n.nodeId", "7"),
        ("n.nodeName", "n7"),
        ("n.nodeName = 'x'; n.nodeName", "x"),
        ("n.ping()", "pong"),
        ("n instanceof Node && n instanceof EventTarget", "true"),
        ("Object.getPrototypeOf(Node.prototype) === EventTarget.prototype", "true"),
        ("Object.getPrototypeOf(Node) === EventTarget", "true"),
        ("typeof Object.getOwnPropertyDescriptor(Node.prototype, 'nodeName').set", "function"),
        ("Object.getOwnPropertyDescriptor(Node.prototype, 'nodeName').get.name", "get nodeName"),
        ("n.hasOwnProperty('nodeName')", "false"),
        ("Object.prototype.toString.call(n)", "[object Node]"),
        ("Node.ELEMENT_NODE + n.ELEMENT_NODE", "2"),
        ("typeof Node.prototype.ping", "function"),
        ("Node.prototype.ping.call(n)", "pong"),
        ("'nodeId' in n", "true"),
        ("Object.keys(Node.prototype).includes('nodeName')", "true"),
        ("Node.prototype.childAt.length", "1"),
    ];
    for (src, want) in checks {
        assert_eq!(eval_str(&r, src), want, "{src}");
    }
}

#[test]
fn brand_checks_and_errors() {
    let (_e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    expose::<Node>(&r, "n", node(1, &drops), None);
    expose::<List>(&r, "l", node(2, &drops), None);
    let checks = [
        ("try { Node.prototype.ping.call({}) } catch (e) { e.constructor.name + ': ' + e.message }", "TypeError: Illegal invocation"),
        // Member functions are native objects too, but not wrappers.
        ("try { Node.prototype.ping.call(Node.prototype.ping) } catch (e) { e.message }", "Illegal invocation"),
        ("try { Node.prototype.ping.call(Object.getOwnPropertyDescriptor(Node.prototype, 'nodeId').get) } catch (e) { e.message }", "Illegal invocation"),
        ("try { Object.getOwnPropertyDescriptor(Node.prototype, 'nodeId').get.call(l) } catch (e) { e.message }", "Illegal invocation"),
        ("try { n.fail() } catch (e) { [e instanceof DOMException, e instanceof Error, e.name, e.code, e.message].join() }", "true,true,NotFoundError,8,no such node"),
        ("try { n.childAt() } catch (e) { e.constructor.name }", "TypeError"),
        ("try { n.childAt(9) } catch (e) { e.constructor.name }", "RangeError"),
        ("try { n.panics() } catch (e) { e.message }", "Internal error: boom"),
        ("n.childAt(1)", "20"),
        ("try { new Node() } catch (e) { e.message }", "Illegal constructor"),
        ("try { Element('x') } catch (e) { e.constructor.name }", "TypeError"),
    ];
    for (src, want) in checks {
        assert_eq!(eval_str(&r, src), want, "{src}");
    }
}

#[test]
fn constructors_support_subclassing() {
    let (_e, r) = setup();
    let checks = [
        ("new Element('div').nodeName", "div"),
        ("new Element('a') instanceof Node", "true"),
        ("class Fancy extends Element { constructor() { super('fancy'); this.extra = 1 } hi() { return this.nodeName + this.extra } }; new Fancy().hi()", "fancy1"),
        ("new Fancy() instanceof Element && Object.getPrototypeOf(new Fancy()) === Fancy.prototype", "true"),
        ("Element.length", "1"),
    ];
    for (src, want) in checks {
        assert_eq!(eval_str(&r, src), want, "{src}");
    }
}

#[test]
fn indexed_and_named_properties() {
    let (_e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    expose::<List>(&r, "l", node(5, &drops), None);
    let checks = [
        ("l[0] + l[2]", "40"),
        ("l[3]", "undefined"),
        ("l.length", "3"),
        ("l.item(1)", "20"),
        ("l.special", "5"),
        ("l.item === List.prototype.item", "true"),
        ("[...l].join()", "10,20,30"),
        ("Array.from(l.entries()).length", "3"),
        ("Object.keys(l).join()", "0,1,2"),
        ("l.expando = 4; l.expando", "4"),
        ("l[0] = 99; l[0]", "10"),
    ];
    for (src, want) in checks {
        assert_eq!(eval_str(&r, src), want, "{src}");
    }
}

#[test]
fn identity_is_stable_and_payloads_are_released_after_gc() {
    let (e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    {
        let s = r.scope().unwrap();
        let a = s.wrap::<Node>(node(1, &drops), Some(IdentityKey(9, 1))).unwrap();
        let b = s.wrap::<Node>(node(1, &drops), Some(IdentityKey(9, 1))).unwrap();
        assert!(a.value().strict_equals(b.value()));
        // The second payload was dropped immediately since the wrapper existed.
        assert_eq!(drops.get(), 1);
    }
    // Create unreachable wrappers inside a helper so no stack slot keeps them.
    #[inline(never)]
    fn make_garbage(r: &Realm, drops: &Rc<Cell<u32>>) {
        let s = r.scope().unwrap();
        for i in 0..200 {
            s.wrap::<Node>(node(100 + i, drops), Some(IdentityKey(7, i))).unwrap();
        }
    }
    make_garbage(&r, &drops);
    for _ in 0..5 {
        e.collect_garbage_now();
        e.drain_finalized();
    }
    assert!(drops.get() > 150, "expected most of 200 payloads released, got {}", drops.get());
}

#[test]
fn disposed_realm_throws_context_destroyed() {
    let (e, r) = setup();
    let other = e.create_realm(RealmOptions { name: "other".into(), ..Default::default() }).unwrap();
    let drops = Rc::new(Cell::new(0));
    expose::<Node>(&r, "n", node(3, &drops), None);
    // Leak a function from the first realm into the second.
    {
        let s = r.scope().unwrap();
        let f = s.eval("(() => n.ping())", None, 1).unwrap();
        let direct = s.eval("Node.prototype.ping.bind(n)", None, 1).unwrap();
        let so = other.scope().unwrap();
        so.global().set("leaked", f).unwrap();
        so.global().set("leakedNative", direct).unwrap();
    }
    assert_eq!(eval_str(&other, "leakedNative()"), "pong");
    r.dispose();
    assert!(r.scope().is_err());
    assert_eq!(eval_str(&other, "try { leakedNative() } catch (e) { e.message }"), "Execution context was destroyed.");
}

/// `Realm::linger`: a realm whose objects another realm holds stays usable
/// (a navigated-away document), then goes once nothing reaches it.
#[test]
fn a_lingering_realm_works_while_reached_and_goes_when_not() {
    let (e, r) = setup();
    let other = e.create_realm(RealmOptions { name: "other".into(), ..Default::default() }).unwrap();
    let drops = Rc::new(Cell::new(0));
    expose::<Element>(&r, "n", node(3, &drops), None);
    eval_str(&r, "globalThis.made = () => new Array(3).fill(n.nodeName).join()");
    // In a frame of its own: the collector scans the live stack conservatively.
    #[inline(never)]
    fn hand_over(from: &Realm, to: &Realm) {
        let s = from.scope().unwrap();
        let so = to.scope().unwrap();
        so.global().set("held", s.global().get("n").unwrap()).unwrap();
        so.global().set("made", s.global().get("made").unwrap()).unwrap();
    }
    hand_over(&r, &other);
    assert!(r.linger(), "this JavaScriptCore can linger");
    assert!(r.is_lingering());
    assert_eq!(e.lingering_realms(), 1);
    for _ in 0..3 {
        e.collect_garbage_now();
        e.drain_finalized();
    }
    // Still reached: its methods, getters and functions work.
    assert_eq!(eval_str(&other, "[held.ping(), held.nodeName, held.childAt(1), made()].join('|')"), "pong|n3|20|n3,n3,n3");
    assert_eq!(eval_str(&other, "held instanceof Object"), "false", "the object keeps its own realm's prototypes");
    assert_eq!(e.lingering_realms(), 1);
    assert_eq!(drops.get(), 0);
    eval_str(&other, "held = null; made = null");
    for _ in 0..5 {
        e.collect_garbage_now();
        e.drain_finalized();
    }
    assert_eq!(e.lingering_realms(), 0, "nothing reaches the realm: disposed");
    assert!(r.scope().is_err());
    assert_eq!(drops.get(), 1, "its wrapper's payload went with it");
}

#[test]
fn many_lingering_realms_are_released() {
    let e = engine();
    e.register::<Element>();
    let drops = Rc::new(Cell::new(0));
    for i in 0..50 {
        let r = e.create_realm(RealmOptions::default()).unwrap();
        expose::<Element>(&r, "n", node(i, &drops), None);
        eval_str(&r, "globalThis.big = new Array(10000).fill(n); n.nodeName");
        assert!(r.linger());
    }
    for _ in 0..5 {
        e.collect_garbage_now();
        e.drain_finalized();
    }
    assert_eq!(e.lingering_realms(), 0);
    assert_eq!(drops.get(), 50);
}

#[test]
fn console_and_exception_hooks() {
    #[derive(Default)]
    struct Hooks {
        log: RefCell<Vec<String>>,
        rejections: RefCell<Vec<String>>,
    }
    impl EngineHooks for Hooks {
        fn console_api(&self, _realm: &Realm, level: ConsoleLevel, args: &[Value<'_>]) {
            let parts: Vec<String> = args.iter().map(|a| a.to_string().unwrap_or_default()).collect();
            self.log.borrow_mut().push(format!("{}:{}", level.cdp_type(), parts.join(" ")));
        }
        fn unhandled_rejection(&self, _realm: &Realm, exception: &JsException) {
            self.rejections.borrow_mut().push(exception.text());
        }
    }
    let e = engine();
    let hooks = Rc::new(Hooks::default());
    e.set_hooks(Some(hooks.clone()));
    let r = e.create_realm(RealmOptions::default()).unwrap();
    eval_str(
        &r,
        "console.log('a', 1, {}); console.warn('w'); console.assert(false, 'bad'); console.assert(true, 'ok')",
    );
    assert_eq!(*hooks.log.borrow(), vec!["log:a 1 [object Object]", "warning:w", "assert:bad"]);
    if e.capabilities().unhandled_rejections {
        eval_str(&r, "Promise.reject(new Error('nope')); Promise.reject(1).catch(() => {});");
        assert_eq!(*hooks.rejections.borrow(), vec!["Error: nope"]);
    }
}

#[test]
fn console_counting_and_timing() {
    #[derive(Default)]
    struct Hooks {
        log: RefCell<Vec<String>>,
    }
    impl EngineHooks for Hooks {
        fn console_api(&self, _realm: &Realm, level: ConsoleLevel, args: &[Value<'_>]) {
            let parts: Vec<String> = args.iter().map(|a| a.to_string().unwrap_or_default()).collect();
            self.log.borrow_mut().push(format!("{}:{}", level.cdp_type(), parts.join(" ")));
        }
    }
    let e = engine();
    let hooks = Rc::new(Hooks::default());
    e.set_hooks(Some(hooks.clone()));
    let r = e.create_realm(RealmOptions::default()).unwrap();
    eval_str(
        &r,
        "console.count(); console.count(); console.count('x'); console.countReset(); console.count(); \
         console.countReset('nope'); console.dirxml('d'); console.timeStamp('t'); console.profile('p'); \
         console.profileEnd('p'); console.time(); console.time();",
    );
    assert_eq!(
        *hooks.log.borrow(),
        vec![
            "count:default: 1",
            "count:default: 2",
            "count:x: 1",
            "count:default: 1",
            "warning:Count for 'nope' does not exist",
            "dirxml:d",
            "warning:Timer 'default' already exists",
        ]
    );
    hooks.log.borrow_mut().clear();
    eval_str(&r, "console.timeLog(undefined, 'extra', 2); console.timeEnd(); console.timeEnd(); console.timeLog('t')");
    let log = hooks.log.borrow();
    assert_eq!(log.len(), 4, "{log:?}");
    let ms = |s: &str, prefix: &str| -> f64 {
        let rest = s.strip_prefix(prefix).unwrap_or_else(|| panic!("{s}"));
        let (n, tail) = rest.split_once(" ms").unwrap();
        assert!(n.parse::<f64>().unwrap() >= 0.0);
        assert!(!n.contains('e'), "{n}");
        tail.parse::<f64>().unwrap_or(0.0)
    };
    ms(&log[0], "log:default: ");
    assert!(log[0].ends_with(" ms extra 2"), "{}", log[0]);
    ms(&log[1], "timeEnd:default: ");
    assert_eq!(log[2], "warning:Timer 'default' does not exist");
    assert_eq!(log[3], "warning:Timer 't' does not exist");
    drop(log);
    // Labels go through ToString, whose errors are thrown.
    assert_eq!(
        eval_str(
            &r,
            "['count','countReset','time','timeLog','timeEnd'].map(m => { let called = false; \
             console[m]({ toString() { called = true; return 'o' } }); \
             try { console[m]({ toString() { throw new Error('conv') } }); return 'no throw' } \
             catch (e) { return called + e.message } }).join()"
        ),
        "trueconv,trueconv,trueconv,trueconv,trueconv"
    );
}

#[test]
fn native_closures_promises_and_microtasks() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let s = r.scope().unwrap();
        let seen2 = seen.clone();
        let f = s
            .function("record", move |s, _this, args| {
                seen2.borrow_mut().push(args.get(0).to_string()?);
                Ok(s.undefined())
            })
            .unwrap();
        s.global().set("record", f.value()).unwrap();
        // Microtasks run when the outermost API call returns.
        s.eval("record('sync'); Promise.resolve().then(() => record('micro')); record('sync2')", None, 1).unwrap();
        assert_eq!(*seen.borrow(), vec!["sync", "sync2", "micro"]);
        assert_eq!(s.eval("typeof record + record.name", None, 1).unwrap().to_string().unwrap(), "functionrecord");

        let d = s.deferred().unwrap();
        let seen3 = seen.clone();
        let seen4 = seen.clone();
        s.then(
            d.promise.get(&s),
            move |_s, v| seen3.borrow_mut().push(format!("ok:{}", v.to_string().unwrap())),
            move |_s, v| seen4.borrow_mut().push(format!("err:{}", v.to_string().unwrap())),
        )
        .unwrap();
        d.resolve(&s, s.number(42.0)).unwrap();
    }
    assert_eq!(seen.borrow().last().unwrap(), "ok:42");
}

#[test]
fn call_function_and_describe() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let s = r.scope().unwrap();
    let v = s
        .call_function(
            "function (a, b) { return this.x + a + b }",
            Some(s.eval("({x: 1})", None, 1).unwrap()),
            &[s.number(2.0), s.number(3.0)],
        )
        .unwrap();
    assert_eq!(v.to_number().unwrap(), 6.0);
    let v = s.call_function("function () { return typeof this }", Some(s.number(1.0)), &[]).unwrap();
    assert_eq!(v.to_string().unwrap(), "object");
    let d = s.describe(s.eval("new Map()", None, 1).unwrap()).unwrap();
    assert_eq!((d.ty.as_str(), d.subtype.as_deref(), d.class_name.as_deref()), ("object", Some("map"), Some("Map")));
    let d = s.describe(s.eval("[1,2]", None, 1).unwrap()).unwrap();
    assert_eq!(d.description.as_deref(), Some("Array(2)"));
    let props = s
        .own_properties(s.eval("({a: 1, get b() { return 2 }})", None, 1).unwrap().as_object().unwrap(), true)
        .unwrap();
    assert_eq!(props.get("length").unwrap().to_number().unwrap(), 2.0);
}

#[test]
fn hidden_properties_on_wrappers() {
    let (_e, r) = setup();
    let s = r.scope().unwrap();
    let drops = Rc::new(Cell::new(0));
    let o = s.wrap::<Node>(node(1, &drops), None).unwrap();
    s.set_hidden(o, "listeners", s.string("L")).unwrap();
    assert_eq!(s.get_hidden(o, "listeners").unwrap().unwrap().to_string().unwrap(), "L");
    assert!(s.get_hidden(o, "other").unwrap().is_none());
    s.global().set("o", o.value()).unwrap();
    assert_eq!(s.eval("Object.getOwnPropertyNames(o).length", None, 1).unwrap().to_number().unwrap(), 0.0);
}

#[test]
fn global_object_backed_by_host_class() {
    // Window's Data differs from EventTarget's: inherited members borrow the
    // projected parent data through the declared upcast.
    struct WinData {
        title: String,
        target: NodeRef,
    }
    struct Window;
    impl JsClass for Window {
        const NAME: &'static str = "Window";
        type Data = WinData;
        type Parent = EventTarget;
        fn define(def: &mut ClassDef<Self>) {
            def.upcast(|w: &WinData| &w.target);
            def.getter("winId", |s, this| Ok(s.number(this.target.id as f64)));
            def.method("alert2", 0, |s, this, _a| Ok(s.string(&format!("alert {}", this.title))));
        }
    }
    let e = engine();
    e.register::<Element>();
    let id = e.register::<Window>();
    let r = e.create_realm(RealmOptions { global_class: Some(id), ..Default::default() }).unwrap();
    let drops = Rc::new(Cell::new(0));
    r.set_global_data::<Window>(WinData { title: "t".into(), target: node(77, &drops) }).unwrap();
    let checks = [
        ("winId", "77"),
        ("alert2()", "alert t"),
        ("ping()", "pong"),
        ("globalThis instanceof Window && globalThis instanceof EventTarget", "true"),
        // The default JSC global (required for modules) has an immutable
        // [[Prototype]]: members are own properties of the global instead.
        ("alert2 === Window.prototype.alert2 && ping === EventTarget.prototype.ping", "true"),
        ("Object.prototype.toString.call(globalThis)", "[object Window]"),
        ("({}) instanceof Window", "false"),
        // The global is an instance of its own interfaces only. Node and Element inherit
        // EventTarget's `Symbol.hasInstance` (their interface objects' prototype chain), and
        // must not accept the global through it.
        ("Object.getPrototypeOf(Element) === Node && Object.getPrototypeOf(Node) === EventTarget", "true"),
        ("globalThis instanceof Node", "false"),
        ("globalThis instanceof Element", "false"),
        ("(function () { 'use strict'; return EventTarget.prototype.ping.call(undefined) })()", "pong"),
    ];
    for (src, want) in checks {
        assert_eq!(eval_str(&r, src), want, "{src}");
    }
    let s = r.scope().unwrap();
    let g = s.global().value();
    assert_eq!(s.unwrap::<EventTarget>(g).map(|d| d.id), Some(77));
    assert_eq!(s.unwrap::<Window>(g).map(|d| d.title.clone()), Some("t".to_string()));
    assert!(s.unwrap::<Node>(g).is_none());
    assert_eq!(s.global_data::<EventTarget>().map(|d| d.id), Some(77));
    assert!(r.set_global_data::<Window>(WinData { title: "again".into(), target: node(78, &drops) }).is_err());
    // Modules work in host-global realms.
    if e.capabilities().modules {
        let p = s.eval_module("globalThis.fromModule = winId + 1", "http://site.test/m.js").unwrap();
        assert!(p.is_object());
        assert_eq!(s.eval("fromModule", None, 1).unwrap().to_number().unwrap(), 78.0);
    }
}

#[test]
fn es_modules_through_fetcher() {
    let e = engine();
    if !e.capabilities().modules {
        eprintln!("module SPI unavailable; skipping");
        return;
    }
    struct Fetcher {
        requested: RefCell<Vec<String>>,
    }
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
            self.requested.borrow_mut().push(url.clone());
            let s = realm.scope().unwrap();
            let src = match url.as_str() {
                "http://site.test/lib/b.js" => "export let b = 1; export function inc() { b++ }",
                "http://site.test/c.js" => "export const c = 42; export const meta = import.meta.url;",
                _ => {
                    request.reject(&s, &JsError::Type(format!("404 {url}").into())).unwrap();
                    return;
                }
            };
            request.resolve(&s, src).unwrap();
        }
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    let fetcher = Rc::new(Fetcher { requested: RefCell::new(vec![]) });
    r.set_module_fetcher(Some(fetcher.clone()));
    let s = r.scope().unwrap();
    let p = s
        .eval_module(
            "import { b, inc } from './lib/b.js'; inc(); globalThis.out = b + ':' + import.meta.url; \
             const m = await import('/c.js'); globalThis.dyn = m.c; globalThis.dynMeta = m.meta; \
             try { await import('./missing.js') } catch (e) { globalThis.missing = e.message }",
            "http://site.test/main.js",
        )
        .unwrap();
    assert!(p.is_object());
    assert_eq!(eval_str(&r, "out"), "2:http://site.test/main.js");
    assert_eq!(eval_str(&r, "dyn"), "42");
    // Known limit of the system framework (docs/COMPATIBILITY.md #3): root-relative
    // modules keep its file:/// key.
    let root_relative = if e.capabilities().import_maps { "http://site.test/c.js" } else { "file:///c.js" };
    assert_eq!(eval_str(&r, "dynMeta"), root_relative);
    assert!(eval_str(&r, "missing").contains("404 http://site.test/missing.js"), "{}", eval_str(&r, "missing"));
    assert_eq!(
        *fetcher.requested.borrow(),
        vec!["http://site.test/lib/b.js", "http://site.test/c.js", "http://site.test/missing.js"]
    );
}

/// Import attributes reach the fetcher (patched JavaScriptCore): JSON and CSS
/// module scripts, the (URL, type) module map, and the TypeErrors for types
/// and attributes HTML does not allow.
#[test]
fn typed_module_requests_reach_the_fetcher() {
    let e = engine();
    if !e.capabilities().typed_modules {
        eprintln!("import attributes need the patched JavaScriptCore; skipping");
        return;
    }
    struct Fetcher {
        requested: RefCell<Vec<(String, ModuleType)>>,
    }
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
            let ty = request.module_type();
            self.requested.borrow_mut().push((url.clone(), ty));
            let s = realm.scope().unwrap();
            match (url.as_str(), ty) {
                ("http://site.test/d.json", ModuleType::Json) => request.resolve_json(&s, r#"{"a": 1, "b": [2]}"#),
                ("http://site.test/bad.json", ModuleType::Json) => request.resolve_json(&s, "{oops"),
                ("http://site.test/t.txt", ModuleType::Text) => request.resolve_text(&s, "line 1\r\n\"line 2\" \0\u{2028}"),
                ("http://site.test/s.css", ModuleType::Css) => {
                    let sheet = s.eval("({ sheet: 'css' })", None, 1).unwrap().as_object().unwrap();
                    request.resolve_object(&s, sheet)
                }
                // A CSS request resolved with source text is refused.
                ("http://site.test/wrong.css", ModuleType::Css) => request.resolve(&s, "export default 1"),
                _ => request.reject(&s, &JsError::Type(format!("not a {ty:?} module: {url}").into())),
            }
            .unwrap();
        }
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    let fetcher = Rc::new(Fetcher { requested: RefCell::new(vec![]) });
    r.set_module_fetcher(Some(fetcher.clone()));
    let s = r.scope().unwrap();
    let outcome = |src: &str| format!("import({src}).then(m => m.default, e => e.constructor.name + ': ' + e.message)");
    s.eval_module(
        &format!(
            "import data from './d.json' with {{ type: 'json' }}; \
             globalThis.out = [JSON.stringify(data)]; \
             const again = await import('./d.json', {{ with: {{ type: 'json' }} }}); \
             out.push(again.default === data); \
             out.push((await import('./s.css', {{ with: {{ type: 'css' }} }})).default.sheet); \
             for (const r of [{}, {}, {}, {}, {}, {}, {}]) out.push(await r);",
            outcome("'./d.json'"),
            outcome("'./bad.json', { with: { type: 'json' } }"),
            outcome("'./wrong.css', { with: { type: 'css' } }"),
            outcome("'./t.txt', { with: { type: 'text' } }"),
            outcome("'./x.js', { with: { type: 'javascript' } }"),
            outcome("'./x.js', { with: { unknown: 'x' } }"),
            outcome("'./w.wasm', { with: { type: 'webassembly' } }"),
        ),
        "http://site.test/main.js",
    )
    .unwrap();
    let out = eval_str(&r, "JSON.stringify(out)");
    let out: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
    assert_eq!(out[0], r#"{"a":1,"b":[2]}"#);
    assert_eq!(out[1], true, "one module per (URL, type)");
    assert_eq!(out[2], "css");
    // The same URL without a type is a separate JavaScript request.
    assert_eq!(out[3], "TypeError: not a JavaScript module: http://site.test/d.json");
    assert!(out[4].as_str().unwrap().starts_with("SyntaxError"), "{}", out[4]);
    assert!(out[5].as_str().unwrap().starts_with("TypeError"), "{}", out[5]);
    assert_eq!(out[6], "line 1\r\n\"line 2\" \0\u{2028}");
    for (i, what) in [(7, "javascript"), (8, "unknown attribute")] {
        assert!(out[i].as_str().unwrap().starts_with("TypeError"), "{what}: {}", out[i]);
    }
    // "webassembly" parses in JavaScriptCore; the fetcher sees it unsupported.
    assert_eq!(out[9], "TypeError: not a Unsupported module: http://site.test/w.wasm");
    assert_eq!(
        *fetcher.requested.borrow(),
        vec![
            ("http://site.test/d.json".to_string(), ModuleType::Json),
            ("http://site.test/s.css".to_string(), ModuleType::Css),
            ("http://site.test/d.json".to_string(), ModuleType::JavaScript),
            ("http://site.test/bad.json".to_string(), ModuleType::Json),
            ("http://site.test/wrong.css".to_string(), ModuleType::Css),
            ("http://site.test/t.txt".to_string(), ModuleType::Text),
            ("http://site.test/w.wasm".to_string(), ModuleType::Unsupported),
        ]
    );
}

#[test]
fn import_meta_url_is_set_for_entry_and_fetched_modules() {
    let e = engine();
    if !e.capabilities().modules {
        eprintln!("module SPI unavailable; skipping");
        return;
    }
    struct Fetcher;
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
            let s = realm.scope().unwrap();
            if url == "http://site.test/dep.js" {
                request.resolve(&s, "export const url = import.meta.url;").unwrap();
            } else {
                request.reject(&s, &JsError::Type(format!("unexpected module {url}").into())).unwrap();
            }
        }
    }

    let r = e.create_realm(RealmOptions::default()).unwrap();
    r.set_module_fetcher(Some(Rc::new(Fetcher)));
    let s = r.scope().unwrap();
    s.eval_module(
        "import { url as depUrl } from './dep.js'; \
         globalThis.metaUrls = [import.meta.url, depUrl];",
        "http://site.test/main.js",
    )
    .unwrap();

    assert_eq!(eval_str(&r, "metaUrls[0]"), "http://site.test/main.js");
    assert_eq!(eval_str(&r, "metaUrls[1]"), "http://site.test/dep.js");
}

/// A script without a URL to resolve against (CDP evaluate, an init script)
/// uses the document base URL, so it reaches the document's module instance.
#[test]
fn imports_without_a_script_url_resolve_against_the_document_base() {
    let e = engine();
    if !e.capabilities().import_maps {
        eprintln!("needs the resolve hook of the patched JavaScriptCore; skipping");
        return;
    }
    struct Fetcher;
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
            let s = realm.scope().unwrap();
            match url.as_str() {
                "http://site.test/app/c.js" | "http://site.test/c.js" => request
                    .resolve(&s, "globalThis.evals = (globalThis.evals || 0) + 1; export const url = import.meta.url;")
                    .unwrap(),
                _ => request.reject(&s, &JsError::Type(format!("unexpected module {url}").into())).unwrap(),
            }
        }
        fn document_base_url(&self, _realm: &Realm) -> Option<String> {
            Some("http://site.test/app/page.html".into())
        }
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    r.set_module_fetcher(Some(Rc::new(Fetcher)));
    let s = r.scope().unwrap();
    s.eval(
        "globalThis.urls = []; const add = m => urls.push(m.url); \
         import('/c.js').then(add); import('./c.js').then(add);",
        Some("http://site.test/app/page.html"),
        1,
    )
    .unwrap();
    s.eval("import('/c.js').then(add); import('./c.js').then(add);", None, 1).unwrap();
    s.eval("import('./c.js').then(add);", Some("init-script:1"), 1).unwrap();
    assert_eq!(
        eval_str(&r, "urls.sort().join()"),
        [
            "http://site.test/app/c.js",
            "http://site.test/app/c.js",
            "http://site.test/app/c.js",
            "http://site.test/c.js",
            "http://site.test/c.js",
        ]
        .join(",")
    );
    assert_eq!(eval_str(&r, "evals"), "2");
}

#[test]
fn import_map_resolved_set_and_scope_order() {
    let e = engine();
    if !e.capabilities().import_maps {
        eprintln!("import maps need the patched JavaScriptCore; skipping");
        return;
    }
    struct Fetcher;
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, _url: String, request: ModuleRequest) {
            request.resolve(&realm.scope().unwrap(), "export const url = import.meta.url;").unwrap();
        }
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    r.set_module_fetcher(Some(Rc::new(Fetcher)));
    let s = r.scope().unwrap();
    // A specifier resolved before any map is in the resolved module set (patch 0051): a map added later
    // cannot give it another meaning, while a specifier not resolved yet takes the map's rule.
    s.eval_module(
        "globalThis.early = import.meta.resolve('http://site.test/early.js');",
        "http://site.test/dir/first.js",
    )
    .unwrap();
    s.add_import_map(
        r#"{"imports": {"http://site.test/early.js": "http://cdn.test/other-early.js",
                        "http://site.test/late.js": "http://cdn.test/mapped-late.js"},
            "scopes": {"http://site.test/a/": {"p": "http://cdn.test/general.js"}}}"#,
        "http://site.test/dir/page.html",
    )
    .unwrap();
    // A second map: a more specific scope that sorts before the one the first map added.
    s.add_import_map(
        r#"{"scopes": {"http://site.test/a/b/": {"p": "http://cdn.test/specific.js"}}}"#,
        "http://site.test/dir/page.html",
    )
    .unwrap();
    s.eval_module(
        "const r = (x) => { try { return import.meta.resolve(x) } catch (e) { return e.name } }; \
         globalThis.after = [r('http://site.test/early.js'), r('http://site.test/late.js'), r('p')].join(' ');",
        "http://site.test/a/b/m.js",
    )
    .unwrap();
    assert_eq!(eval_str(&r, "early"), "http://site.test/early.js");
    assert_eq!(
        eval_str(&r, "after"),
        "http://site.test/early.js http://cdn.test/mapped-late.js http://cdn.test/specific.js"
    );
}

#[test]
fn import_map_integrity_is_readable_and_the_first_rule_stands() {
    let e = engine();
    if !e.capabilities().import_maps {
        eprintln!("import maps need the patched JavaScriptCore; skipping");
        return;
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    let s = r.scope().unwrap();
    // No map yet, so no integrity.
    assert_eq!(s.import_map_integrity("http://cdn.test/i.js"), None);
    s.add_import_map(
        r#"{"integrity": {"http://cdn.test/i.js": "sha384-abc", "/rel.js": "sha256-rel"}}"#,
        "http://site.test/dir/page.html",
    )
    .unwrap();
    s.add_import_map(
        r#"{"integrity": {"http://cdn.test/j.js": "sha256-xyz", "http://cdn.test/i.js": "sha384-ignored"}}"#,
        "http://site.test/dir/page.html",
    )
    .unwrap();
    // The metadata of the first rule for a URL stands (merge existing and new import maps, step 4); another URL
    // has its own, a relative key is resolved against the map's base URL, an unlisted URL has none.
    assert_eq!(s.import_map_integrity("http://cdn.test/i.js").as_deref(), Some("sha384-abc"));
    assert_eq!(s.import_map_integrity("http://cdn.test/j.js").as_deref(), Some("sha256-xyz"));
    assert_eq!(s.import_map_integrity("http://site.test/rel.js").as_deref(), Some("sha256-rel"));
    assert_eq!(s.import_map_integrity("http://cdn.test/k.js"), None);
    assert_eq!(s.import_map_integrity("not a url"), None);
}

#[test]
fn import_maps_resolve_specifiers_like_the_html_spec() {
    let e = engine();
    if !e.capabilities().import_maps {
        eprintln!("import maps need the patched JavaScriptCore; skipping");
        return;
    }
    struct Fetcher;
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest) {
            let s = realm.scope().unwrap();
            // Every module exports its URL; those under /scoped/ also what `dep` means there.
            let source = if url.starts_with("http://cdn.test/scoped/") {
                "import { url as dep } from 'dep'; export const url = import.meta.url; export { dep };"
            } else {
                "export const url = import.meta.url;"
            };
            request.resolve(&s, source).unwrap();
        }
    }
    let r = e.create_realm(RealmOptions { origin: Some("http://site.test".into()), ..Default::default() }).unwrap();
    r.set_module_fetcher(Some(Rc::new(Fetcher)));
    let s = r.scope().unwrap();

    // Without a map a bare specifier is an error and a URL resolves as usual.
    s.eval_module(
        "globalThis.noMap = import.meta.resolve('./x.js'); \
         try { import.meta.resolve('react') } catch (e) { globalThis.noMapError = e.name }",
        "http://site.test/nomap.js",
    )
    .unwrap();
    assert_eq!(eval_str(&r, "noMap"), "http://site.test/x.js");
    assert_eq!(eval_str(&r, "noMapError"), "TypeError");

    let warnings = s
        .add_import_map(
            r#"{
              "imports": {
                "react": "http://cdn.test/react.js",
                "lib/": "http://cdn.test/lib/",
                "lib/deep/": "http://cdn.test/deep/",
                "./local.js": "http://cdn.test/local.js",
                "blocked": null,
                "not-a-url": "bare-address",
                "pkg/": "http://cdn.test/no-trailing-slash",
                "": "http://cdn.test/empty.js",
                "dep": "http://cdn.test/dep-top.js",
                "scoped": "http://cdn.test/scoped/entry.js",
                "escape/": "http://cdn.test/escape/"
              },
              "scopes": {
                "http://cdn.test/scoped/": { "dep": "http://cdn.test/dep-scoped.js" }
              }
            }"#,
            "http://site.test/dir/page.html",
        )
        .unwrap();
    assert!(warnings.len() >= 3, "invalid entries warn: {warnings:?}");

    // A later map merges; a rule for an existing specifier loses.
    s.add_import_map(
        r#"{"imports": {"react": "http://cdn.test/other.js", "late": "http://cdn.test/late.js"}}"#,
        "http://site.test/dir/page.html",
    )
    .unwrap();
    // Maps invalid as a whole are rejected and change nothing.
    for bad in ["{", "[]", r#"{"imports": []}"#, r#"{"scopes": {"x": 1}}"#] {
        assert!(s.add_import_map(bad, "http://site.test/").is_err(), "{bad}");
    }

    s.eval_module(
        "import { url as react } from 'react'; \
         import { url as lib } from 'lib/a.js'; \
         import { url as deep } from 'lib/deep/b.js'; \
         import { url as late } from 'late'; \
         import { dep as scoped } from 'scoped'; \
         import { url as top } from 'dep'; \
         const r = (x) => { try { return import.meta.resolve(x) } catch (e) { return e.name } }; \
         globalThis.resolved = [react, lib, deep, late, scoped, top, r('./local.js'), \
           r('blocked'), r('not-a-url'), r('pkg/x'), r('escape/../../up.js'), r('unmapped'), r('/root.js'), \
           r('http://site.test/other.js')].join(' '); \
         globalThis.dynamic = (await import('react')).url; \
         globalThis.dynamicBlocked = await import('blocked').then(() => 'loaded', (e) => e.name);",
        "http://site.test/main.js",
    )
    .unwrap();
    assert_eq!(
        eval_str(&r, "resolved").split(' ').collect::<Vec<_>>(),
        [
            "http://cdn.test/react.js",
            "http://cdn.test/lib/a.js",
            "http://cdn.test/deep/b.js",
            "http://cdn.test/late.js",
            "http://cdn.test/dep-scoped.js",
            "http://cdn.test/dep-top.js",
            // The key "./local.js" normalized against the map's base, not this module's.
            "http://site.test/local.js",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "TypeError",
            "http://site.test/root.js",
            "http://site.test/other.js",
        ]
    );
    assert_eq!(eval_str(&r, "dynamic"), "http://cdn.test/react.js");
    assert_eq!(eval_str(&r, "dynamicBlocked"), "TypeError");
}

#[test]
fn terminate_handle_stops_infinite_loop() {
    let e = engine();
    let Ok(handle) = e.terminate_handle() else {
        eprintln!("termination SPI unavailable; skipping");
        return;
    };
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle.terminate();
    });
    let start = std::time::Instant::now();
    let s = r.scope().unwrap();
    let res = s.eval("for (;;) {}", None, 1);
    t.join().unwrap();
    assert!(res.is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    // The engine keeps working afterwards.
    assert_eq!(s.eval("1 + 1", None, 1).unwrap().to_number().unwrap(), 2.0);
}

#[test]
fn interrupt_check_stops_running_javascript_from_the_same_thread() {
    let e = engine();
    if e.terminate_handle().is_err() {
        eprintln!("termination SPI unavailable; skipping");
        return;
    }
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let start = std::time::Instant::now();
    let polls = Rc::new(Cell::new(0u32));
    let seen = polls.clone();
    // Terminates on the second check: the first returned false and the script
    // went on. Not a wall-clock deadline: JSC's watchdog budget is the thread's
    // CPU time, so on a loaded machine its first check can come after any
    // fixed number of milliseconds.
    e.set_interrupt_check(Some(Rc::new(move || {
        seen.set(seen.get() + 1);
        seen.get() >= 2
    })));
    let s = r.scope().unwrap();
    let res = s.eval("for (;;) {}", None, 1);
    assert!(matches!(res, Err(JsError::Terminated)), "{res:?}");
    assert!(start.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(polls.get(), 2, "checked while the script ran, and stopped at the check that asked");
    // Without the check the engine runs normally again.
    e.set_interrupt_check(None);
    assert_eq!(s.eval("1 + 1", None, 1).unwrap().to_number().unwrap(), 2.0);
}

#[test]
fn isolated_worlds_have_distinct_wrappers() {
    let (e, main) = setup();
    let world =
        e.create_realm(RealmOptions { name: "__playwright_utility_world__".into(), ..Default::default() }).unwrap();
    let drops = Rc::new(Cell::new(0));
    let shared = node(5, &drops);
    expose::<Node>(&main, "n", shared.clone(), Some(IdentityKey(1, 5)));
    expose::<Node>(&world, "n", shared.clone(), Some(IdentityKey(1, 5)));
    eval_str(&main, "n.expando = 'main'");
    assert_eq!(eval_str(&world, "n.expando"), "undefined");
    eval_str(&world, "n.nodeName = 'shared-state'");
    assert_eq!(eval_str(&main, "n.nodeName"), "shared-state");
    assert_ne!(main.id(), world.id());
}

#[test]
fn unwrap_guard_keeps_payload_alive_across_gc() {
    let (e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    let s = r.scope().unwrap();
    #[inline(never)]
    fn temp<'s>(s: &Scope<'s>, drops: &Rc<Cell<u32>>) -> Value<'s> {
        s.wrap::<Node>(node(42, drops), None).unwrap().value()
    }
    let guard = s.unwrap::<Node>(temp(&s, &drops)).unwrap();
    for _ in 0..3 {
        e.collect_garbage_now();
        e.drain_finalized();
    }
    assert_eq!(drops.get(), 0, "payload freed while borrowed");
    assert_eq!(guard.id, 42);
    drop(guard);
}

#[test]
fn nested_termination_cannot_be_swallowed() {
    let e = engine();
    let Ok(handle) = e.terminate_handle() else { return };
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let s = r.scope().unwrap();
    let f = s
        .function("nativeLoop", |s, _this, _args| {
            // Native code re-entering JS that gets terminated.
            s.eval("for (;;) {}", None, 1)?;
            Ok(s.undefined())
        })
        .unwrap();
    s.global().set("nativeLoop", f.value()).unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle.terminate();
    });
    let start = std::time::Instant::now();
    // Page code catches the termination and spins again: it must still end.
    let res = s.eval("try { nativeLoop() } catch (e) { for (;;) {} }", None, 1);
    t.join().unwrap();
    assert!(matches!(res, Err(JsError::Terminated)), "{res:?}");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    // The VM is usable again afterwards.
    assert_eq!(s.eval("40 + 2", None, 1).unwrap().to_number().unwrap(), 42.0);
}

#[test]
fn engine_teardown_with_persistent_in_closure_allows_new_engine() {
    {
        let e = engine();
        let r = e.create_realm(RealmOptions::default()).unwrap();
        let s = r.scope().unwrap();
        let keep = Persistent::new(&s, s.object().value());
        let f = s
            .function("holder", move |s, _t, _a| {
                let _ = &keep;
                Ok(s.undefined())
            })
            .unwrap();
        s.global().set("holder", f.value()).unwrap();
        drop(r);
        drop(e);
    }
    let e2 = Engine::new().expect("engine slot freed after teardown");
    let r = e2.create_realm(RealmOptions::default()).unwrap();
    assert_eq!(eval_str(&r, "1"), "1");
}

#[test]
fn property_hooks_inherit_per_kind() {
    struct Child;
    impl JsClass for Child {
        const NAME: &'static str = "Child";
        type Data = NodeRef;
        type Parent = List;
        fn define(def: &mut ClassDef<Self>) {
            def.named(false, |s, _this, name| Ok((name == "childNamed").then(|| s.number(1.0))));
        }
    }
    let e = engine();
    e.register::<Child>();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let drops = Rc::new(Cell::new(0));
    expose::<Child>(&r, "c", node(3, &drops), None);
    assert_eq!(eval_str(&r, "[c[0], c.childNamed, c.special].join()"), "10,1,");
}

#[test]
fn internal_helpers_resist_page_monkey_patching() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    eval_str(
        &r,
        "globalThis.stolen = []; const oc = Function.prototype.call, oa = Function.prototype.apply;
         Function.prototype.call = function (...a) { stolen.push(this); return oc.apply(this, a) };
         Function.prototype.apply = function (t, a) { stolen.push(this); return Reflect.apply(this, t, a) };
         globalThis.Map = function FakeMap() {};",
    );
    let s = r.scope().unwrap();
    let seen = Rc::new(Cell::new(0));
    let seen2 = seen.clone();
    s.then(s.number(1.0), move |_s, _v| seen2.set(seen2.get() + 1), |_s, _v| {}).unwrap();
    assert_eq!(seen.get(), 1);
    assert_eq!(eval_str(&r, "stolen.length"), "0");
    let s = r.scope().unwrap();
    let d = s
        .describe(
            s.eval("new (Object.getPrototypeOf(new WeakMap()).constructor === WeakMap ? WeakMap : Object)()", None, 1)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(d.subtype.as_deref(), Some("weakmap"));
    let v = s.call_function("function () { return this.x }", Some(s.eval("({x: 5})", None, 1).unwrap()), &[]).unwrap();
    assert_eq!(v.to_number().unwrap(), 5.0);
    assert_eq!(eval_str(&r, "stolen.length"), "0");
    assert_eq!(eval_str(&r, "new DOMException('m', 'toString').code"), "0");
    assert_eq!(eval_str(&r, "new DOMException('m', 'NotFoundError').code"), "8");
    assert_eq!(
        eval_str(&r, "try { Object.getOwnPropertyDescriptor(DOMException.prototype, 'code').get.call({}) } catch (e) { e.constructor.name }"),
        "TypeError"
    );
}

#[test]
fn panicking_hook_does_not_abort() {
    struct Panicky;
    impl EngineHooks for Panicky {
        fn console_api(&self, _realm: &Realm, _level: ConsoleLevel, _args: &[Value<'_>]) {
            panic!("hook panic");
        }
    }
    let e = engine();
    e.set_hooks(Some(Rc::new(Panicky)));
    let r = e.create_realm(RealmOptions::default()).unwrap();
    assert_eq!(eval_str(&r, "console.log('x'); 'survived'"), "survived");
}

#[test]
fn values_outliving_engine_owner_stay_valid() {
    let (e, r) = setup();
    let drops = Rc::new(Cell::new(0));
    let s = r.scope().unwrap();
    let o = s.wrap::<Node>(node(9, &drops), None).unwrap();
    let guard = s.unwrap::<Node>(o.value()).unwrap();
    drop(e); // the realm handle is still borrowed: VM teardown is deferred
    e2e_after_owner_drop(&s, o, &guard);
    drop(guard);
    drop(r); // last realm handle: now the VM is destroyed
    let _again = Engine::new().expect("thread slot free");
}

fn e2e_after_owner_drop(s: &Scope<'_>, o: Object<'_>, guard: &NodeData) {
    // Memory stays valid; native callbacks report the engine as gone.
    assert_eq!(guard.id, 9);
    let err = o.get("nodeId").unwrap_err();
    assert!(err.details(s).text().contains("Execution context was destroyed"), "{err:?}");
    assert_eq!(s.eval("40 + 2", None, 1).unwrap().to_number().unwrap(), 42.0);
}

#[test]
fn termination_ignored_by_native_code_still_terminates() {
    let e = engine();
    let Ok(handle) = e.terminate_handle() else { return };
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let s = r.scope().unwrap();
    let f = s
        .function("swallow", |s, _this, _args| {
            let _ = s.eval("for (;;) {}", None, 1); // error ignored on purpose
            Ok(s.undefined())
        })
        .unwrap();
    s.global().set("swallow", f.value()).unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle.terminate();
    });
    let start = std::time::Instant::now();
    let res = s.eval("swallow(); for (;;) {}", None, 1);
    t.join().unwrap();
    assert!(matches!(res, Err(JsError::Terminated)), "{res:?}");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(s.eval("2", None, 1).unwrap().to_number().unwrap(), 2.0);
}

#[test]
fn engine_created_during_teardown_keeps_its_thread_slot() {
    struct Spawner;
    impl JsClass for Spawner {
        const NAME: &'static str = "Spawner";
        type Data = SpawnOnDrop;
        type Parent = NoParent;
        fn define(_def: &mut ClassDef<Self>) {}
    }
    struct SpawnOnDrop;
    impl Drop for SpawnOnDrop {
        fn drop(&mut self) {
            if let Ok(e) = Engine::new() {
                std::mem::forget(e); // keep the new engine registered
            }
        }
    }
    {
        let e = engine();
        e.register::<Spawner>();
        let r = e.create_realm(RealmOptions::default()).unwrap();
        let s = r.scope().unwrap();
        let o = s.wrap::<Spawner>(SpawnOnDrop, None).unwrap();
        s.global().set("keep", o.value()).unwrap();
        drop(r);
        drop(e); // VM teardown finalizes `keep`, whose payload spawns an engine
    }
    assert!(Engine::new().is_err(), "the engine created during teardown must stay registered");
}

#[test]
fn rooted_arguments_survive_gc_during_conversion() {
    let e = engine();
    let r = e.create_realm(RealmOptions::default()).unwrap();
    let s = r.scope().unwrap();
    let gc = s
        .function("gc", |s, _t, _a| {
            // Force a synchronous collection from inside the call.
            let src = "0";
            let _ = s.eval(src, None, 1);
            Ok(s.undefined())
        })
        .unwrap();
    s.global().set("forceGc", gc.value()).unwrap();
    let mut args = RootedVec::new();
    for i in 0..64 {
        args.push(&s, s.parse_json(&format!("{{\"token\": {i}}}")).unwrap());
        e.collect_garbage_now();
    }
    let this = Persistent::new(&s, s.parse_json("{\"base\": 1000}").unwrap());
    let v = s
        .call_function_rooted(
            "function (...xs) { forceGc(); return this.base + xs.reduce((a, x) => a + x.token, 0) }",
            Some(&this),
            &args,
        )
        .unwrap();
    assert_eq!(v.to_number().unwrap(), 1000.0 + (0..64).sum::<i32>() as f64);
}

#[test]
fn deferred_modules_release_native_payloads_before_engine_drop_returns() {
    #[derive(Default)]
    struct Fetcher(RefCell<Vec<ModuleRequest>>);
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, _realm: &Realm, _url: String, request: ModuleRequest) {
            self.0.borrow_mut().push(request);
        }
    }
    let drops = Rc::new(Cell::new(0));
    for cycle in 1..=32 {
        let e = engine();
        assert!(e.capabilities().modules);
        e.register::<Node>();
        let r = e.create_realm(RealmOptions::default()).unwrap();
        expose::<Node>(&r, "keep", node(cycle, &drops), None);
        let fetcher = Rc::new(Fetcher::default());
        r.set_module_fetcher(Some(fetcher.clone()));
        {
            let s = r.scope().unwrap();
            s.eval_module("import './dependency.js'; globalThis.loaded = true", "http://site.test/main.js").unwrap();
            // Resolve outside the Objective-C shim's evaluate autorelease pool,
            // just as a network task does after fetching a dependency. The
            // dependency starts another fetch while C-API microtasks drain.
            let request = fetcher.0.borrow_mut().pop().expect("pending dependency");
            request.resolve(&s, "import './nested.js'; export const answer = 42").unwrap();
            let request = fetcher.0.borrow_mut().pop().expect("pending nested dependency");
            request.resolve(&s, "export const nested = true").unwrap();
            assert!(s.eval("loaded", None, 1).unwrap().to_bool());
        }
        drop(r);
        drop(e);
        // An autoreleased JSContext/JSVirtualMachine must not keep the VM alive
        // past its Rust finalizer queue and defer native payloads to thread exit.
        assert_eq!(drops.get(), cycle as u32, "native payload remained alive after engine teardown");
    }
}

#[test]
fn dynamic_import_from_c_api_releases_native_payloads() {
    struct Fetcher;
    impl ModuleFetcher for Fetcher {
        fn fetch(&self, realm: &Realm, _url: String, request: ModuleRequest) {
            request.resolve(&realm.scope().unwrap(), "export const answer = 42").unwrap();
        }
    }
    // Import can start outside eval_module: getters, coercions and proxy traps
    // also re-enter JS through the C API and drain module work before returning.
    for entry in ["eval", "getter", "coercion", "call", "rooted_call", "construct", "proxy"] {
        let drops = Rc::new(Cell::new(0));
        let e = engine();
        e.register::<Node>();
        let r = e.create_realm(RealmOptions::default()).unwrap();
        expose::<Node>(&r, "keep", node(1, &drops), None);
        r.set_module_fetcher(Some(Rc::new(Fetcher)));
        {
            let s = r.scope().unwrap();
            s.eval(
                "globalThis.start = function() { import('http://site.test/dep.js').then(m => globalThis.answer = m.answer); }; \
                 globalThis.obj = { get value() { start(); return 1; }, valueOf() { start(); return 1; } }; \
                 globalThis.proxy = new Proxy({}, { has() { start(); return true; } });",
                None,
                1,
            ).unwrap();
            let global = s.global();
            match entry {
                "eval" => {
                    s.eval("start()", None, 1).unwrap();
                }
                "getter" => {
                    global.get("obj").unwrap().as_object().unwrap().get("value").unwrap();
                }
                "coercion" => {
                    global.get("obj").unwrap().to_number().unwrap();
                }
                "call" => {
                    global.get("start").unwrap().as_object().unwrap().call(None, &[]).unwrap();
                }
                "rooted_call" => {
                    global.get("start").unwrap().as_object().unwrap().call_rooted(None, &RootedVec::new()).unwrap();
                }
                "construct" => {
                    global.get("start").unwrap().as_object().unwrap().construct(&[]).unwrap();
                }
                "proxy" => {
                    assert!(global.get("proxy").unwrap().as_object().unwrap().has("x"));
                }
                _ => unreachable!(),
            }
            assert_eq!(s.eval("answer", None, 1).unwrap().to_number().unwrap(), 42.0, "{entry}");
        }
        drop(r);
        drop(e);
        assert_eq!(drops.get(), 1, "native payload retained by {entry}");
    }
}

#[test]
fn global_receiver_fallback_only_for_unbound_receivers() {
    struct Single;
    impl JsClass for Single {
        const NAME: &'static str = "Single";
        type Data = NodeRef;
        type Parent = NoParent;
        fn define(def: &mut ClassDef<Self>) {
            def.global_receiver(|s| s.global_data::<Holder>().map(|h| &h.0));
            def.method("who", 0, |s, d, _a| Ok(s.number(d.id as f64)));
            def.getter("idAttr", |s, d| Ok(s.number(d.id as f64)));
        }
    }
    struct HolderData(NodeRef);
    struct Holder;
    impl JsClass for Holder {
        const NAME: &'static str = "Holder";
        type Data = HolderData;
        type Parent = NoParent;
        fn define(_def: &mut ClassDef<Self>) {}
    }
    let e = engine();
    e.register::<Element>();
    e.register::<Single>();
    let gid = e.register::<Holder>();
    let r = e.create_realm(RealmOptions { global_class: Some(gid), ..Default::default() }).unwrap();
    let drops = Rc::new(Cell::new(0));
    r.set_global_data::<Holder>(HolderData(node(41, &drops))).unwrap();
    expose::<Single>(&r, "single", node(41, &drops), None);
    expose::<Node>(&r, "other", node(7, &drops), None);
    assert_eq!(
        eval_str(&r, "const w = single.who; [w(), single.who.call(undefined), single.who.call(null), single.who.call(globalThis), Object.getOwnPropertyDescriptor(Single.prototype, 'idAttr').get.call(undefined)].join()"),
        "41,41,41,41,41"
    );
    assert_eq!(eval_str(&r, "try { single.who.call(other) } catch (e) { e.message }"), "Illegal invocation");
    assert_eq!(eval_str(&r, "try { single.who.call({}) } catch (e) { e.message }"), "Illegal invocation");
    // Without a fallback, unbound receivers still throw.
    assert_eq!(eval_str(&r, "try { const p = other.ping; p() } catch (e) { e.message }"), "Illegal invocation");
}

/// A global class's members run on another live realm's global object as the receiver (a same-origin
/// frame's `contentWindow`), but not on the former global of a realm that is gone (a frame that
/// navigated), and never on an ordinary object.
#[test]
fn members_run_on_another_live_realms_global_only() {
    struct GlobalData(u64);
    struct Holder2;
    impl JsClass for Holder2 {
        const NAME: &'static str = "Holder2";
        type Data = GlobalData;
        type Parent = NoParent;
        fn define(def: &mut ClassDef<Self>) {
            def.method("who", 0, |s, d, _a| Ok(s.number(d.0 as f64)));
        }
    }
    let e = engine();
    let gid = e.register::<Holder2>();
    let make = |id: u64| {
        let r = e.create_realm(RealmOptions { global_class: Some(gid), ..Default::default() }).unwrap();
        r.set_global_data::<Holder2>(GlobalData(id)).unwrap();
        r
    };
    let a = make(1);
    let b = make(2);
    {
        let sb = b.scope().unwrap();
        let g = sb.global().value();
        let sa = a.scope().unwrap();
        let g = sa.rehome(g);
        sa.global().set("other", g).unwrap();
    }
    assert_eq!(eval_str(&a, "globalThis.who.call(other)"), "2");
    assert_eq!(eval_str(&a, "globalThis.who.call(globalThis)"), "1");
    assert_eq!(eval_str(&a, "try { globalThis.who.call({}) } catch (e) { e.message }"), "Illegal invocation");
    b.dispose();
    assert_eq!(eval_str(&a, "try { globalThis.who.call(other) } catch (e) { e.message }"), "Illegal invocation");
}

/// A global's value (a data property, or a constant attribute) as the only
/// reference to a wrapper; with `holder`, that realm keeps the global itself
/// (a stale `contentWindow`). Returns whether the constant was installed.
#[inline(never)]
fn global_holding_a_wrapper(e: &Engine, drops: &Rc<Cell<u32>>, constant: bool, holder: Option<&Realm>) -> bool {
    let realm = e.create_realm(RealmOptions::default()).unwrap();
    let installed = {
        let s = realm.scope().unwrap();
        let o = s.wrap::<Node>(node(1, drops), None).unwrap();
        let installed = constant && s.define_global_constant("held", o.value());
        if !installed {
            s.global().set("held", o.value()).unwrap();
        }
        installed
    };
    assert_eq!(eval_str(&realm, "held.nodeId"), "1");
    if installed {
        // A non-configurable accessor that only its realm's global answers.
        assert_eq!(
            eval_str(&realm, "const d = Object.getOwnPropertyDescriptor(globalThis, 'held'); [typeof d.get, d.set, d.configurable, d.get.call(globalThis) === held, delete globalThis.held].join()"),
            "function,,false,true,false"
        );
        assert_eq!(eval_str(&realm, "try { d.get.call({}) } catch (e) { e.constructor.name }"), "TypeError");
        // Compiled code folds it (holding it weakly).
        assert_eq!(eval_str(&realm, "let n = 0; for (let i = 0; i < 200000; i++) n += held.nodeId; n"), "200000");
        let s = realm.scope().unwrap();
        let other = s.object();
        assert!(!s.define_global_constant("held", other.value()), "set once");
    }
    if let Some(holder) = holder {
        let global = {
            let s = realm.scope().unwrap();
            Persistent::new(&s, s.global().value())
        };
        let hs = holder.scope().unwrap();
        hs.global().set("stale", global.get(&hs)).unwrap();
    }
    realm.dispose();
    installed
}

#[inline(never)]
fn overwrite_dead_stack() -> u64 {
    let mut junk = [0u64; 16 * 1024];
    for (i, slot) in junk.iter_mut().enumerate() {
        *slot = std::hint::black_box(i as u64);
    }
    std::hint::black_box(junk.iter().sum())
}

#[test]
fn a_disposed_realms_global_constants_die_with_it() {
    let e = engine();
    e.register::<Element>();
    for (constant, held) in [(false, false), (true, false), (true, true)] {
        let drops = Rc::new(Cell::new(0));
        let holder = held.then(|| e.create_realm(RealmOptions::default()).unwrap());
        let installed = global_holding_a_wrapper(&e, &drops, constant, holder.as_ref());
        if constant && !installed {
            // The system framework has no constant accessors: nothing new to check.
            continue;
        }
        overwrite_dead_stack();
        for _ in 0..6 {
            e.collect_garbage_now();
            e.drain_finalized();
        }
        assert_eq!(drops.get(), 1, "constant {constant}, global held {held}: the wrapper outlived its realm");
        if let Some(holder) = &holder {
            // The global outlives its realm, its constant does not: reads
            // throw, as the callbacks of a disposed realm do.
            assert_eq!(
                eval_str(holder, "try { stale.held; 'read' } catch (e) { e.message }"),
                "Execution context was destroyed."
            );
            assert_eq!(eval_str(holder, "Object.getOwnPropertyDescriptor(stale, 'held').configurable"), "false");
        }
    }
}

/// A lazy constant's maker for the tests below: wraps a node (id 1), counts
/// its calls in `made`, and fails while `fail` is set.
fn lazy_wrapper_maker(made: &Rc<Cell<u32>>, fail: &Rc<Cell<bool>>, drops: &Rc<Cell<u32>>) -> LazyGlobalConstant {
    let (made, fail, drops) = (made.clone(), fail.clone(), drops.clone());
    Rc::new(move |s| {
        made.set(made.get() + 1);
        if fail.get() {
            return Err(JsError::Type("not yet".into()));
        }
        Ok(s.wrap::<Node>(node(1, &drops), None)?.value())
    })
}

#[test]
fn a_lazy_global_constant_is_made_on_its_first_read_only() {
    let e = engine();
    e.register::<Element>();
    let realm = e.create_realm(RealmOptions::default()).unwrap();
    let (made, fail, drops) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
    let installed =
        realm.scope().unwrap().define_lazy_global_constant("held", lazy_wrapper_maker(&made, &fail, &drops));
    if !installed {
        // The system framework has no constant accessors.
        assert!(!e.capabilities().global_constants);
        return;
    }
    // The property is the constant's from the start; looking at it makes nothing.
    assert_eq!(
        eval_str(
            &realm,
            "const d = Object.getOwnPropertyDescriptor(globalThis, 'held'); \
             [typeof d.get, d.set, d.enumerable, d.configurable, 'held' in globalThis, delete globalThis.held, \
              Object.keys(globalThis).includes('held')].join()"
        ),
        "function,,true,false,true,false,true"
    );
    assert_eq!(eval_str(&realm, "try { d.get.call({}) } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(made.get(), 0, "nothing read the constant yet");
    assert_eq!(
        eval_str(&realm, "try { Object.defineProperty(globalThis, 'held', { value: 1 }); 'redefined' } catch (e) { e.constructor.name }"),
        "TypeError"
    );
    assert_eq!(made.get(), 0);
    // An error is the read's; the next read tries again.
    fail.set(true);
    assert_eq!(eval_str(&realm, "try { held; 'read' } catch (e) { e.message }"), "not yet");
    assert_eq!(made.get(), 1);
    fail.set(false);
    assert_eq!(
        eval_str(&realm, "[held.nodeId, globalThis.held === held, d.get.call(undefined) === held].join()"),
        "1,true,true"
    );
    assert_eq!(made.get(), 2);
    // Its getter is the one reified before the first read (a failed one
    // included), so the descriptor taken then applies again as it is: the
    // snapshot and restore of a global's properties that sandboxes do.
    assert_eq!(
        eval_str(
            &realm,
            "const after = Object.getOwnPropertyDescriptor(globalThis, 'held'); \
             [after.get === d.get, globalThis.__lookupGetter__('held') === d.get, \
              (() => { try { Object.defineProperty(globalThis, 'held', d); return 'applied'; } catch (e) { return e.message; } })(), \
              (() => { try { Object.defineProperty(globalThis, 'held', { get: d.get }); return 'applied'; } catch (e) { return e.message; } })(), \
              held.nodeId].join()"
        ),
        "true,true,applied,applied,1"
    );
    // Made once: later reads, compiled code folding it, the getter reified
    // before it was made.
    assert_eq!(eval_str(&realm, "let n = 0; for (let i = 0; i < 200000; i++) n += held.nodeId; n"), "200000");
    assert_eq!(eval_str(&realm, "d.get.call(globalThis) === held"), "true");
    assert_eq!(made.get(), 2);
    let s = realm.scope().unwrap();
    assert!(!s.define_lazy_global_constant("held", lazy_wrapper_maker(&made, &fail, &drops)), "set once");
    assert!(!s.define_global_constant("held", s.object().value()), "set once");
}

#[inline(never)]
fn lazy_constant_of_a_disposed_realm(
    e: &Engine,
    holder: &Realm,
    made: &Rc<Cell<u32>>,
    drops: &Rc<Cell<u32>>,
    read_first: bool,
) -> bool {
    let realm = e.create_realm(RealmOptions::default()).unwrap();
    let installed = realm
        .scope()
        .unwrap()
        .define_lazy_global_constant("held", lazy_wrapper_maker(made, &Rc::new(Cell::new(false)), drops));
    if !installed {
        return false;
    }
    if read_first {
        assert_eq!(eval_str(&realm, "let n = 0; for (let i = 0; i < 200000; i++) n += held.nodeId; n"), "200000");
    }
    {
        let s = realm.scope().unwrap();
        let global = Persistent::new(&s, s.global().value());
        let hs = holder.scope().unwrap();
        hs.global().set("stale", global.get(&hs)).unwrap();
    }
    eval_str(holder, "globalThis.staleGet = Object.getOwnPropertyDescriptor(stale, 'held').get");
    realm.dispose();
    true
}

#[test]
fn a_disposed_realms_lazy_constant_throws_and_releases_its_value() {
    let e = engine();
    e.register::<Element>();
    for read_first in [false, true] {
        let holder = e.create_realm(RealmOptions::default()).unwrap();
        let (made, drops) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        if !lazy_constant_of_a_disposed_realm(&e, &holder, &made, &drops, read_first) {
            return;
        }
        // Reads after the realm is gone throw, as for a constant that was
        // made, and one that was not never is.
        assert_eq!(
            eval_str(&holder, "try { stale.held; 'read' } catch (e) { e.message }"),
            "Execution context was destroyed."
        );
        assert_eq!(
            eval_str(&holder, "try { Object.getOwnPropertyDescriptor(stale, 'held').get.call(stale); 'read' } catch (e) { e.message }"),
            "Execution context was destroyed."
        );
        assert_eq!(eval_str(&holder, "Object.getOwnPropertyDescriptor(stale, 'held').configurable"), "false");
        // The getter stays the function it was while the realm lived.
        assert_eq!(
            eval_str(&holder, "Object.getOwnPropertyDescriptor(stale, 'held').get === staleGet"),
            "true",
            "read first: {read_first}"
        );
        assert_eq!(made.get(), u32::from(read_first), "read first: {read_first}");
        overwrite_dead_stack();
        for _ in 0..6 {
            e.collect_garbage_now();
            e.drain_finalized();
        }
        assert_eq!(drops.get(), u32::from(read_first), "read first {read_first}: the value outlived its realm");
    }
}
