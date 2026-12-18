//! The inspector against a live page, headless: a small local page for the assertions, and (when
//! `PYRO_INSPECT_URL` is set, `--ignored`) a probe of any dev server.
#![cfg(target_os = "macos")]

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::inspect::{self, Rect};

#[derive(Clone, Default)]
struct Loaded(Arc<(Mutex<bool>, Condvar)>);
impl Sink for Loaded {
    fn frame(&self, _: &FrameUpdate, _: &[u8]) {}
    fn loaded(&self, _: FrameId, ok: bool) {
        *self.0 .0.lock().unwrap() = ok;
        self.0 .1.notify_all();
    }
}

fn open(url: &str) -> (Engine, FrameId) {
    let l = Loaded::default();
    let engine = Engine::start(Box::new(l.clone())).expect("engine");
    let frame = engine.open(FrameSpec { url: url.into(), width: 800, height: 600, scale: 1.0, mobile: false }).expect("open");
    let g = l.0 .0.lock().unwrap();
    let (g, _) = l.0 .1.wait_timeout_while(g, Duration::from_secs(20), |ok| !*ok).unwrap();
    assert!(*g, "page did not load");
    drop(g);
    std::thread::sleep(Duration::from_millis(500));
    (engine, frame)
}

const PAGE: &str = r#"<!doctype html><html><head><title>t</title>
<style data-vite-dev-id="/nonexistent/app.css">
body{margin:0;font-family:sans-serif}
.card{margin:10px 20px;padding:8px 12px;border:2px solid #333;width:300px;background:#eee}
.card h1{font-size:20px;margin:0}
p.note{color:rgb(10,20,30)}
@media (min-width: 100px){ .card{ color:red } }
</style><script>window.x=1</script></head>
<body><div class="card" id="c1"><h1>Title text</h1><p class="note" style="margin-top:5px">Note</p></div>
<div class="card" id="c2"><span>b</span></div></body></html>"#;

#[test]
fn inspects_a_local_page() {
    let dir = std::env::temp_dir().join(format!("pyro-inspect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("page.html");
    std::fs::write(&file, PAGE).unwrap();
    let (engine, frame) = open(&format!("file://{}", file.display()));

    let layers = inspect::layers(&engine, frame).unwrap();
    assert_eq!(layers.iter().map(|l| l.tag.as_str()).collect::<Vec<_>>(), ["body", "div", "h1", "p", "div", "span"]);
    assert_eq!(layers[1].id, "c1");
    assert_eq!(layers[1].children, 2);
    assert_eq!(layers[2].text, "Title text");
    assert_eq!(layers[2].depth, 2);

    let g0 = inspect::generation(&engine, frame).unwrap();
    engine.eval(frame, "document.getElementById('c2').appendChild(document.createElement('i'))".into()).unwrap();
    let g1 = inspect::generation(&engine, frame).unwrap();
    assert_ne!(g0, g1, "a DOM change moves the generation");

    // c1 = body > div[0]; its path is [1, 0] (body is html's second child).
    let c1 = layers[1].path.clone();
    let i = inspect::inspect(&engine, frame, &c1).unwrap();
    assert_eq!(i.tag, "div");
    assert_eq!(i.boxes.margin.left, 20.0);
    assert_eq!(i.boxes.border.top, 2.0);
    assert_eq!(i.boxes.padding.left, 12.0);
    assert_eq!(i.boxes.content_box.w, 300.0);
    assert_eq!(i.boxes.border_box.w, 300.0 + 24.0 + 4.0);
    assert!(i.computed.iter().any(|c| c.name == "display" && c.value == "block"));
    assert!(i.computed.iter().any(|c| c.name == "padding-left" && c.value == "12px"));
    // .card twice (plain and in @media), no `.card h1`, no `p.note`.
    let sels: Vec<_> = i.rules.iter().map(|r| (r.selector.as_str(), r.at.join(" "))).collect();
    println!("{sels:?}");
    assert_eq!(sels.len(), 2, "{sels:?}");
    assert!(i.rules.iter().all(|r| r.sheet == "/nonexistent/app.css" && r.line.is_none()));
    assert!(i.rules.iter().any(|r| r.at.iter().any(|a| a.starts_with("@media"))));

    // The paragraph: its own rule and its inline style.
    let p = layers[3].path.clone();
    let ip = inspect::inspect(&engine, frame, &p).unwrap();
    assert_eq!(ip.rules[0].origin, "inline");
    assert!(ip.rules.iter().any(|r| r.selector == "p.note"));

    // Rectangles in one call; a path that names nothing is None.
    let rs = inspect::rects(&engine, frame, &[c1.clone(), vec![9, 9, 9]]).unwrap();
    let r = rs[0].unwrap();
    assert_eq!((r.x, r.w), (20.0, 328.0));
    assert!(rs[1].is_none());

    // Rubber band: around the first card's heading and paragraph only.
    let h1 = inspect::rects(&engine, frame, &[layers[2].path.clone()]).unwrap()[0].unwrap();
    let band = Rect { x: h1.x - 2.0, y: h1.y - 2.0, w: 330.0, h: 80.0 };
    let inside = inspect::nodes_in_rect(&engine, frame, band).unwrap();
    assert_eq!(inside, vec![layers[2].path.clone(), layers[3].path.clone()], "deepest elements wholly inside");
    let everything = inspect::nodes_in_rect(&engine, frame, Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 }).unwrap();
    assert!(everything.contains(&layers[2].path) && !everything.contains(&c1), "a container with selected descendants is not selected itself");

    // Timing of a full inspect and of the cheap queries.
    let t = Instant::now();
    for _ in 0..20 {
        inspect::inspect(&engine, frame, &c1).unwrap();
    }
    println!("inspect: {:.2} ms each", t.elapsed().as_secs_f64() * 1000.0 / 20.0);
    let t = Instant::now();
    for _ in 0..20 {
        inspect::layers(&engine, frame).unwrap();
    }
    println!("layers: {:.2} ms each", t.elapsed().as_secs_f64() * 1000.0 / 20.0);
}

/// `PYRO_INSPECT_URL=http://127.0.0.1:5301/ cargo test ... probe -- --ignored --nocapture`
#[test]
#[ignore]
fn probe_dev_server() {
    let url = std::env::var("PYRO_INSPECT_URL").expect("PYRO_INSPECT_URL");
    let (engine, frame) = open(&url);
    std::thread::sleep(Duration::from_secs(2));
    let layers = inspect::layers(&engine, frame).unwrap();
    println!("layers: {}", layers.len());
    for l in layers.iter().take(12) {
        println!("{}{} #{} .{} {:?} ({})", "  ".repeat(l.depth as usize), l.tag, l.id, l.classes, l.text, l.children);
    }
    if let Ok(js) = std::env::var("PYRO_INSPECT_EVAL") {
        println!("eval: {:?}", engine.query(frame, js));
    }
    let pick = layers.iter().find(|l| l.depth >= 3 && l.tag == "button").or(layers.get(5)).unwrap();
    let t = Instant::now();
    let i = inspect::inspect(&engine, frame, &pick.path).unwrap();
    println!("inspect {:?} took {:.1} ms", pick.path, t.elapsed().as_secs_f64() * 1000.0);
    println!("{} .{} box {:?}", i.tag, i.classes, i.boxes.border_box);
    println!("rules: {}", i.rules.len());
    for r in i.rules.iter().take(6) {
        println!("  {} [{}] {:?} {:?} {:?}", r.selector, r.sheet, r.file, r.line, r.at);
    }
    println!("component: {:?}", i.component);
}
