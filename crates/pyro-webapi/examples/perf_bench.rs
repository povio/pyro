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
}
