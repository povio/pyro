//! WebIDL binding behaviours of the DOM classes as the ecmascript-binding WPT
//! suite sees them: `[PutForwards]` on `style` and `relList`, the `Image`,
//! `Option` and `Audio` legacy factory functions, the `NodeFilter` callback
//! interface object and DOMExceptions thrown by DOM operations.

use crate::support::network::Env;

fn env() -> Env {
    Env::new("http://webidl.test/")
}

#[test]
fn style_assignment_put_forwards_to_css_text() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"(() => {
              const d = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "style");
              const out = [];
              // Plain assignment goes through cssText.
              let el = document.createElement("div");
              el.style = "color: green";
              out.push(el.style.color + "/" + el.getAttribute("style"));
              // The overridden getter on the instance is read.
              el = document.createElement("div");
              const real = el.style;
              let got = false;
              Object.defineProperty(el, "style", { get() { got = true; return real; }, set: d.set });
              el.style = "color: green";
              out.push(got + "/" + real.color);
              // The overridden cssText setter on the declaration runs.
              el = document.createElement("div");
              const cd = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, "cssText");
              let setCalled = false;
              Object.defineProperty(el.style, "cssText", { get: cd.get, set(v) { setCalled = true; cd.set.call(this, v); } });
              el.style = "color: green";
              out.push(setCalled + "/" + el.style.color);
              // A different getter result is the one updated.
              el = document.createElement("div");
              const original = el.style;
              const fake = { cssText: "original" };
              Object.defineProperty(el, "style", { get() { return fake; }, set: d.set });
              el.style = "color: green";
              out.push(original.cssText + "/" + fake.cssText);
              // A non-writable cssText fails silently.
              el = document.createElement("div");
              const st = el.style;
              Object.defineProperty(st, "cssText", { value: null, writable: false });
              el.style = "color: green";
              out.push((el.style === st) + "/" + st.cssText);
              return out.join("|");
            })()"#
        ),
        "green/color: green;|true/green|true/green|/color: green|true/null"
    );
    let kind = |src: &str| {
        env.eval(&format!(
            r#"(() => {{ const el = document.createElement("div"); const d = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "style");
                try {{ {src}; return "no"; }} catch (e) {{ return e.constructor.name; }} }})()"#
        ))
    };
    assert_eq!(
        kind(
            r#"Object.defineProperty(el, "style", { get() { throw new SyntaxError(); }, set: d.set }); el.style = "x""#
        ),
        "SyntaxError"
    );
    assert_eq!(
        kind(r#"Object.defineProperty(el.style, "cssText", { set() { throw new SyntaxError(); } }); el.style = "x""#),
        "SyntaxError"
    );
    assert_eq!(
        kind(r#"Object.defineProperty(el, "style", { get() { return null; }, set: d.set }); el.style = "x""#),
        "TypeError"
    );
    for this in ["undefined", "null", "1", "{}", "document"] {
        assert_eq!(kind(&format!("d.set.call({this}, 'x')")), "TypeError", "{this}");
        assert_eq!(kind(&format!("d.set.call({this})")), "TypeError", "{this}");
    }
    // SVG elements forward the same way.
    assert_eq!(
        env.eval(r#"(() => { const el = document.createElementNS("http://www.w3.org/2000/svg", "svg"); el.style = "fill: red"; return el.getAttribute("style"); })()"#),
        "fill: red;"
    );
}

#[test]
fn rel_list_assignment_put_forwards_to_value() {
    let env = env();
    for (tag, value) in [("a", "noreferrer"), ("area", "noreferrer"), ("form", "noreferrer"), ("link", "stylesheet")] {
        assert_eq!(
            env.eval(&format!(
                r#"(() => {{ const el = document.createElement("{tag}");
                     const list = el.relList instanceof DOMTokenList;
                     el.relList = "{value}"; const set = el.getAttribute("rel");
                     el.relList = ""; const cleared = el.getAttribute("rel");
                     return [list, set, cleared, el.rel].join("|"); }})()"#
            )),
            format!("true|{value}||"),
            "{tag}"
        );
    }
    // The setter with no argument stringifies undefined, through the list's own setter.
    assert_eq!(
        env.eval(
            r#"(() => { const a = document.createElement("a");
                 const setter = Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, "relList").set;
                 const before = a.relList.length;
                 setter.call(a);
                 let overridden = null;
                 const vd = Object.getOwnPropertyDescriptor(DOMTokenList.prototype, "value");
                 Object.defineProperty(a.relList, "value", { get: vd.get, set(v) { overridden = v; } });
                 a.relList = "x y";
                 return [before, a.relList.length, a.relList[0], overridden, a.getAttribute("rel")].join("|"); })()"#
        ),
        "0|1|undefined|x y|undefined"
    );
}

#[test]
fn legacy_factory_functions_image_option_audio() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"(() => {
              const i = new Image(), j = new Image(10, 20);
              const o = new Option(), p = new Option("text", "val", true, true);
              const a = new Audio(), b = new Audio("song.mp3");
              return [
                Reflect.ownKeys(Image).slice(0, 3).join(), Reflect.ownKeys(Option).slice(0, 3).join(),
                Image.length, Option.length, Audio.length, Image.name, Audio.name,
                Image.prototype === HTMLImageElement.prototype, Option.prototype === HTMLOptionElement.prototype,
                Audio.prototype === HTMLAudioElement.prototype,
                i.localName, i.ownerDocument === document, i.hasAttribute("width"), i instanceof HTMLImageElement,
                j.getAttribute("width") + "x" + j.getAttribute("height"), j.width,
                o.localName, o.text, o.hasAttribute("value"), o.selected,
                p.text, p.value, p.defaultSelected, p.selected, p.hasAttribute("selected"),
                a.localName, a.getAttribute("preload"), a.hasAttribute("src"), b.getAttribute("src"), b instanceof HTMLAudioElement,
                i.constructor === HTMLImageElement, Object.getPrototypeOf(Image) === Function.prototype,
                (() => { try { Image(); return "no"; } catch (e) { return e.constructor.name; } })(),
              ].join("|");
            })()"#
        ),
        "length,name,prototype|length,name,prototype|0|0|0|Image|Audio|true|true|true|img|true|false|true|10x20|10|option||false|false|text|val|true|true|true|audio|auto|false|song.mp3|true|true|true|TypeError"
    );
    // Subclassing honours NewTarget.
    assert_eq!(
        env.eval(
            r#"(() => { class CustomImage extends Image {} const x = new CustomImage();
                 return [Object.getPrototypeOf(x) === CustomImage.prototype, x instanceof CustomImage, x instanceof HTMLImageElement, x.localName].join(); })()"#
        ),
        "true,true,true,img"
    );
}

#[test]
fn legacy_factory_arguments_are_converted_before_the_dom_is_borrowed() {
    let env = env();
    // `toString`/`valueOf` of an argument is page script and may touch the DOM.
    assert_eq!(
        env.eval(
            r#"(() => {
              const touch = (v) => ({ toString() { document.documentElement.setAttribute("touched", v); return v; },
                                      valueOf() { document.documentElement.setAttribute("touched", "n"); return 7; } });
              const a = new Audio(touch("song.mp3"));
              const o = new Option(touch("text"), touch("val"));
              const i = new Image(touch("w"), touch("h"));
              return [a.getAttribute("src"), o.text, o.value, i.width, i.height, document.documentElement.getAttribute("touched")].join("|");
            })()"#
        ),
        "song.mp3|text|val|7|7|n"
    );
}

#[test]
fn option_factory_sets_selectedness_without_dirtiness() {
    let env = env();
    // HTML's Option constructor sets the selectedness only: an option whose
    // selectedness matches its `selected` attribute keeps following it.
    assert_eq!(
        env.eval(
            r#"(() => {
              const clean = new Option("a", "b"); clean.defaultSelected = true;
              const both = new Option("a", "b", true, true); both.defaultSelected = false;
              const unselected = new Option("a", "b", true, false);
              const selected = new Option("a", "b", false, true);
              const select = document.createElement("select");
              select.add(new Option("x", "1")); select.add(new Option("y", "2", true, true)); select.add(new Option("z", "3"));
              return [clean.selected, both.selected, unselected.selected, unselected.defaultSelected,
                      selected.selected, selected.defaultSelected, select.value, select.selectedIndex].join("|");
            })()"#
        ),
        "true|false|false|true|true|false|2|1"
    );
}

#[test]
fn node_filter_is_a_legacy_callback_interface_object() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"[
              typeof NodeFilter, Object.getPrototypeOf(NodeFilter) === Function.prototype,
              NodeFilter.hasOwnProperty("prototype"), NodeFilter.FILTER_ACCEPT, NodeFilter.SHOW_ELEMENT, NodeFilter.name, NodeFilter.length,
              (() => { try { NodeFilter(); return "no"; } catch (e) { return e.constructor.name; } })(),
              (() => { try { new NodeFilter(); return "no"; } catch (e) { return e.constructor.name; } })(),
              5 instanceof NodeFilter,
              (() => { try { ({}) instanceof NodeFilter; return "no"; } catch (e) { return e.constructor.name; } })(),
              // Walkers still use the constants.
              document.createTreeWalker(document, NodeFilter.SHOW_ELEMENT, { acceptNode: () => NodeFilter.FILTER_ACCEPT }).nextNode().localName,
            ].join("|")"#
        ),
        "function|true|false|1|1|NodeFilter|0|TypeError|TypeError|false|TypeError|html"
    );
}

#[test]
fn dom_exceptions_from_dom_operations() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"(() => { let e = null; try { document.documentElement.appendChild(document); } catch (x) { e = x; }
                 return [Object.getPrototypeOf(e) === DOMException.prototype, e.hasOwnProperty("name"), e.hasOwnProperty("message"),
                         e.name, e.code === DOMException.HIERARCHY_REQUEST_ERR, Object.prototype.toString.call(e), typeof e.stack].join("|"); })()"#
        ),
        "true|false|false|HierarchyRequestError|true|[object DOMException]|string"
    );
}

#[test]
fn window_prototype_chains_through_the_named_properties_object() {
    let env = env();
    // Only a global created with JSC's named-properties support has the
    // WindowProperties object; the chain is Window.prototype -> it -> EventTarget.prototype.
    let result = env.eval(
        r#"(() => {
              const real = Object.getPrototypeOf(globalThis);
              const tag = real && Object.getOwnPropertyDescriptor(real, Symbol.toStringTag);
              if (!tag || tag.value !== "WindowProperties") return "n/a";
              const wp = Object.getPrototypeOf(Window.prototype);
              return [
                Object.prototype.toString.call(wp), Object.getPrototypeOf(wp) === EventTarget.prototype,
                Reflect.ownKeys(wp).length === 1 && Reflect.ownKeys(wp)[0] === Symbol.toStringTag,
                Reflect.preventExtensions(wp), Object.isExtensible(wp), Reflect.defineProperty(wp, "x", {}),
                Reflect.set(wp, "x", 1), Reflect.deleteProperty(wp, Symbol.toStringTag),
                (() => { try { wp.__proto__ = null; return "no"; } catch (e) { return e.constructor.name; } })(),
                Reflect.setPrototypeOf(wp, EventTarget.prototype), Reflect.setPrototypeOf(wp, {}),
              ].join("|");
            })()"#,
    );
    assert!(
        result == "n/a"
            || result == "[object WindowProperties]|true|true|false|true|false|false|false|TypeError|true|false",
        "{result}"
    );
}


#[test]
fn document_location_is_an_own_unforgeable_accessor_shared_by_every_document() {
    let env = env();
    // [LegacyUnforgeable]: an own, enumerable, non-configurable accessor of each document whose getter and setter
    // are one pair of functions per realm, and no member of Document.prototype.
    assert_eq!(
        env.eval(
            r#"(() => {
              // The embedder (pyro-browser) owns window.location; a stand-in is enough for the forwarding.
              globalThis.location = { href: "start" };
              const a = Object.getOwnPropertyDescriptor(new Document(), "location");
              const b = Object.getOwnPropertyDescriptor(document, "location");
              const c = Object.getOwnPropertyDescriptor(document.implementation.createHTMLDocument(""), "location");
              return [
                typeof a.get, typeof a.set, a.get === b.get && b.get === c.get, a.set === b.set && b.set === c.set,
                a.enumerable, a.configurable, "location" in Document.prototype && Object.hasOwn(Document.prototype, "location"),
                document.location === location, (document.location = "next", location.href), new Document().location, document.implementation.createHTMLDocument("").location,
                (() => { try { a.get.call({}); return "no"; } catch (e) { return e.constructor.name; } })(),
                (() => { try { a.get.call(document.createElement("div")); return "no"; } catch (e) { return e.constructor.name; } })(),
                (() => { try { a.set.call(new Document(), "x"); return "no"; } catch (e) { return e.constructor.name; } })(),
              ].join("|");
            })()"#,
        ),
        "function|function|true|true|true|false|false|true|next|||TypeError|TypeError|TypeError"
    );
}

#[test]
fn document_location_survives_a_patched_object_prototype() {
    let env = env();
    // The descriptor is defined natively with the Object.defineProperty captured before page script ran: a page
    // that makes Object.prototype look like a data descriptor cannot break the definition of a later document.
    assert_eq!(
        env.eval(
            r#"(() => {
              Object.defineProperty(Object.prototype, "value", { value: 1, configurable: true });
              Object.defineProperty(Object, "defineProperty", { value() { throw new Error("patched"); } });
              try {
                const d = new Document();
                return [typeof Object.getOwnPropertyDescriptor(d, "location").get, d.location].join("|");
              } finally { delete Object.prototype.value; }
            })()"#,
        ),
        "function|" // (join writes null as nothing)
    );
}

#[test]
fn a_named_element_does_not_hide_document_location() {
    let env = env();
    // The own [LegacyUnforgeable] `location` hides the named property of a form called "location"
    // (WPT named-access-on-the-window-object/strict-mode-redefine-readonly-property.html).
    assert_eq!(
        env.eval(
            r#"(() => {
              globalThis.location = { pathname: "/p" };
              const form = document.createElement("form");
              form.name = "location";
              document.body.append(form);
              const same = document.location === location;
              form.remove();
              return same;
            })()"#,
        ),
        "true"
    );
}

#[test]
fn structured_clone_called_on_another_realms_window_deserializes_in_that_realm() {
    // `otherWindow.structuredClone.call(window, v)`: HTML "structured clone" deserializes into the receiver's
    // relevant realm, so the copy's constructors are the receiver's, not those of the function's realm.
    let first = env();
    let second = Env::with_engine("http://webidl.test/", first.engine.clone());
    {
        let (a, b) = (first.realm.scope().unwrap(), second.realm.scope().unwrap());
        a.global().set("theirs", a.rehome(b.global().value())).unwrap();
        b.global().set("theirs", b.rehome(a.global().value())).unwrap();
    }
    // In the first realm: its own window as receiver of the second realm's function.
    assert_eq!(
        first.eval(
            r#"(() => {
              const out = [];
              for (const key of ["Object", "Array", "Date", "RegExp"]) {
                const copy = theirs.structuredClone.call(window, new theirs[key]);
                out.push(copy instanceof window[key], copy instanceof theirs[key]);
              }
              // The receiver's own function with the other realm as receiver clones there.
              out.push(window.structuredClone.call(theirs, { a: [1] }) instanceof theirs.Object);
              // Ordinary receivers keep cloning in the function's realm.
              out.push(structuredClone({}) instanceof Object, structuredClone.call(undefined, 1), structuredClone.call(5, 2));
              out.push(structuredClone(undefined));
              try { theirs.structuredClone.call(window); out.push("no"); } catch (e) { out.push(e.constructor.name); }
              try { theirs.structuredClone.call(window, () => {}); out.push("no"); } catch (e) { out.push(e.name); }
              return out.join();
            })()"#,
        ),
        "true,false,true,false,true,false,true,false,true,true,1,2,,TypeError,DataCloneError"
    );
}

#[test]
fn navigator_constants_follow_the_navigator_compatibility_mode_of_the_user_agent() {
    let env = env();
    let read = "[navigator.productSub, JSON.stringify(navigator.vendor), navigator.taintEnabled(), typeof navigator.oscpu].join()";
    // Neither "Chrome" nor "WebKit" in the user agent: Gecko mode.
    assert_eq!(env.eval(read), "20100101,\"\",false,string");
    let set = |ua: &str| {
        env.page
            .set_user_agent_override(Some(pyro_webapi::UserAgentOverride {
                user_agent: ua.into(),
                accept_language: None,
                platform: None,
                metadata: None,
            }))
            .unwrap()
    };
    let chrome_read = "[navigator.productSub, navigator.vendor].join()";
    set("Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36");
    assert_eq!(env.eval(chrome_read), "20030107,Google Inc.");
    set("Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15");
    assert_eq!(env.eval(chrome_read), "20030107,Apple Computer, Inc.");
    set("Mozilla/5.0 (X11; Linux) Gecko/20100101 Firefox/120.0");
    assert_eq!(env.eval(chrome_read), "20100101,");
}
