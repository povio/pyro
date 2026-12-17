use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::Dom;
use pyro_js::{ClassDef, Engine, JsClass, Realm, RealmOptions};
use pyro_webapi::*;

struct BenchWindowData {
    page: Rc<PageDom>,
    target: EventTargetData,
}

impl WindowHost for BenchWindowData {
    fn page(&self) -> &Rc<PageDom> {
        &self.page
    }
    fn event_target(&self) -> &EventTargetData {
        &self.target
    }
}

struct BenchWindow;
impl JsClass for BenchWindow {
    const NAME: &'static str = "Window";
    type Data = BenchWindowData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|w: &BenchWindowData| &w.target);
        define_members::<BenchWindow>(def);
        def.getter("window", |s, _w| Ok(s.global().value()));
    }
}

struct NoFetch;
impl pyro_render::Fetcher for NoFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err(format!("{url}: offline")));
    }
}

fn setup(html: &str) -> (Engine, pyro_js::ClassId, Rc<PageDom>, Realm) {
    let engine = Engine::new().expect("engine");
    register(&engine);
    let window_class = engine.register::<BenchWindow>();
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    dom.borrow_mut().set_resource_tracking(true);
    let doc = parse_document(&dom, "http://localhost:5173/app", html);
    dom.borrow_mut().set_document_active(doc, true).unwrap();
    let page = PageDom::new(dom, doc);
    let realm = engine
        .create_realm(RealmOptions { name: String::new(), global_class: Some(window_class), origin: None })
        .expect("realm");
    let key = page.window_target().unwrap_or_else(|| page.create_window_target(page.document()));
    realm
        .set_global_data::<BenchWindow>(BenchWindowData {
            page: page.clone(),
            target: EventTargetData::window(&page, key),
        })
        .unwrap();
    install(&realm.scope().unwrap(), page.clone()).unwrap();
    (engine, window_class, page, realm)
}

fn run_js(realm: &Realm, src: &str) {
    let s = realm.scope().unwrap();
    let wrapped = format!("(() => {{\n{src}\n}})()");
    if let Err(e) = s.eval(&wrapped, Some("bench.js"), 1) {
        panic!("JS error: {}", e.details(&s).text());
    }
}

fn main() {
    pyro_layout::install(std::sync::Arc::new(NoFetch));

    let html = r#"<!doctype html>
    <style>#box { --v0:1; --v1:2; --v2:3; --v3:4; --v4:5; --v5:6; --v6:7; --v7:8; --v8:9; --v9:10; }</style>
    <div id="box" style="left:1px;top:2px;width:10px;height:10px;opacity:1;color:red;margin-top:1px;padding-left:1px"></div>
    <canvas id="c" width="100" height="50"></canvas>"#;

    let (engine, window_class, page, realm) = setup(html);

    // 1. CSSOM inline style read/write loop (8 properties, 5000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const el = document.getElementById('box');
        let acc = 0;
        for (let i = 0; i < 5000; i++) {
            el.style.left = (i % 100) + 'px';
            el.style.top = ((i + 1) % 100) + 'px';
            el.style.width = ((i + 2) % 100) + 'px';
            el.style.height = ((i + 3) % 100) + 'px';
            el.style.opacity = '0.5';
            el.style.color = 'blue';
            el.style.marginTop = '2px';
            el.style.paddingLeft = '3px';
            acc += el.style.left.length + el.style.top.length + el.style.width.length + el.style.height.length;
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("css_inline_style_rw_5k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 2. getComputedStyle iteration (200 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const el = document.getElementById('box');
        const cs = getComputedStyle(el);
        let acc = 0;
        for (let k = 0; k < 200; k++) {
            const len = cs.length;
            for (let i = 0; i < len; i++) {
                acc += cs[i].length;
            }
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("get_computed_style_iter_200: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 3. Canvas 2D draw loop + getImageData (5000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const ctx = document.getElementById('c').getContext('2d');
        for (let i = 0; i < 5000; i++) {
            ctx.beginPath();
            ctx.moveTo(0, 0);
            ctx.lineTo(10, 10);
            ctx.fillRect(1, 2, 10, 10);
            ctx.translate(0.1, 0.1);
            ctx.scale(1.0, 1.0);
        }
        for (let i = 0; i < 500; i++) {
            ctx.getImageData(0, 0, 4, 4);
        }
    "#);
    println!("canvas_2d_draw_5k_getimage_500: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 4. encoding btoa/atob (50000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const s = 'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_-'.repeat(2);
        let acc = 0;
        for (let i = 0; i < 50000; i++) {
            acc += atob(btoa(s)).length;
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("encoding_btoa_atob_50k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 5. Realm install (20 realms)
    let t0 = Instant::now();
    for _ in 0..20 {
        let r = engine
            .create_realm(RealmOptions { name: String::new(), global_class: Some(window_class), origin: None })
            .expect("realm");
        let key = page.window_target().unwrap_or_else(|| page.create_window_target(page.document()));
        r.set_global_data::<BenchWindow>(BenchWindowData {
            page: page.clone(),
            target: EventTargetData::window(&page, key),
        }).unwrap();
        install(&r.scope().unwrap(), page.clone()).unwrap();
    }
    println!("realm_install_20: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 6. CSSRuleList insertRule + iteration (2000 rules)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const styleEl = document.createElement('style');
        document.head.appendChild(styleEl);
        const sheet = styleEl.sheet;
        for (let i = 0; i < 2000; i++) {
            sheet.insertRule(`.c${i} { color: red; width: ${i}px; }`, sheet.cssRules.length);
        }
        let acc = 0;
        const rules = sheet.cssRules;
        for (let i = 0; i < rules.length; i++) {
            acc += rules[i].selectorText.length;
        }
        for (let i = 0; i < 500; i++) {
            sheet.deleteRule(rules.length - 1);
        }
        if (acc === 0 || rules.length !== 1500) throw new Error('bad');
    "#);
    println!("css_rule_list_insert_iter_2k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 7. structuredClone over nested plain object/array graph (5000 objects, 20 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const root = { items: [] };
        for (let i = 0; i < 1000; i++) {
            root.items.push({
                id: i,
                name: 'item-' + i,
                active: (i & 1) === 0,
                meta: { a: i * 2, b: 'v' + i, tags: ['x', 'y', 'z'] },
                nested: { x: 1, y: 2, z: 3 }
            });
        }
        let acc = 0;
        for (let k = 0; k < 20; k++) {
            const c = structuredClone(root);
            acc += c.items.length + c.items[0].meta.tags.length;
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("structured_clone_graph_20x: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 8. Inline style shorthand + cssStyleDeclaration iteration (2000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const el = document.getElementById('box');
        let acc = 0;
        for (let i = 0; i < 2000; i++) {
            el.style.margin = `${i % 10}px ${(i + 1) % 10}px`;
            el.style.padding = `${(i + 2) % 10}px`;
            const len = el.style.length;
            for (let j = 0; j < len; j++) {
                acc += el.style[j].length;
            }
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("css_inline_style_shorthand_iter_2k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 9. Realm install on https:// (secure context, 20 realms)
    let https_dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    https_dom.borrow_mut().set_resource_tracking(true);
    let https_doc = parse_document(&https_dom, "https://example.com/app", html);
    https_dom.borrow_mut().set_document_active(https_doc, true).unwrap();
    let https_page = PageDom::new(https_dom, https_doc);
    let t0 = Instant::now();
    for _ in 0..20 {
        let r = engine
            .create_realm(RealmOptions { name: String::new(), global_class: Some(window_class), origin: None })
            .expect("realm");
        let key = https_page.window_target().unwrap_or_else(|| https_page.create_window_target(https_page.document()));
        r.set_global_data::<BenchWindow>(BenchWindowData {
            page: https_page.clone(),
            target: EventTargetData::window(&https_page, key),
        }).unwrap();
        install(&r.scope().unwrap(), https_page.clone()).unwrap();
    }
    println!("realm_install_https_20: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 10. Canvas 2D putImageData (500x) + Path2D fill/stroke (2000x)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const ctx = document.getElementById('c').getContext('2d');
        const img = ctx.createImageData(16, 16);
        for (let i = 0; i < 500; i++) {
            ctx.putImageData(img, 0, 0);
        }
        const p = new Path2D();
        p.moveTo(0, 0);
        p.lineTo(20, 0);
        p.lineTo(20, 20);
        p.closePath();
        for (let i = 0; i < 2000; i++) {
            ctx.fill(p);
            ctx.stroke(p);
        }
    "#);
    println!("canvas_2d_putimage_path2d_2k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 11. TextDecoder.decode + TextEncoder.encodeInto (50000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const dec = new TextDecoder();
        const enc = new TextEncoder();
        const bytes = new Uint8Array(64);
        for (let i = 0; i < 64; i++) bytes[i] = 65 + (i % 26);
        const text = 'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_-';
        const dst = new Uint8Array(128);
        let acc = 0;
        for (let i = 0; i < 50000; i++) {
            acc += dec.decode(bytes).length;
            acc += enc.encodeInto(text, dst).written;
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("encoding_text_decoder_encoder_50k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 12. getComputedStyle property reads (8 props x 5000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const el = document.getElementById('box');
        const cs = getComputedStyle(el);
        let acc = 0;
        for (let i = 0; i < 5000; i++) {
            acc += cs.color.length + cs.left.length + cs.top.length + cs.width.length
                 + cs.height.length + cs.display.length + cs.opacity.length + cs.marginTop.length;
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("get_computed_style_props_5k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);

    // 13. DOM hot paths: setAttribute, createTextNode, classList.toggle (20000 iters)
    let t0 = Instant::now();
    run_js(&realm, r#"
        const el = document.getElementById('box');
        let acc = 0;
        for (let i = 0; i < 20000; i++) {
            el.setAttribute('data-k', 'value-123');
            const t = document.createTextNode('hello world');
            acc += t.nodeType;
            el.classList.toggle('active');
        }
        if (acc === 0) throw new Error('bad');
    "#);
    println!("dom_hot_set_attr_text_classlist_20k: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
}
