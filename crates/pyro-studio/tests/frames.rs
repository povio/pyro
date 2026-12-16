//! The same assertions against a Live frame (a page in this process) and a State frame (a fork
//! of a `pyro serve --fork` process, driven over CDP) of the same page: the inspector, the edit
//! session, forced states, dark, Before/After, structure edits, and one session across frames of
//! both kinds. Needs a built `pyro` binary for the State frames (`cargo build --profile test-fast
//! -p pyro`, or `PYRO_BIN`); without one the test says so and passes.
#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::edit::{EditIntent, EditSession, Forced, NodeSpec, Scope, Target, View};
use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::frames::{Host, Remotes};
use pyro_studio::host::FrameHost;
use pyro_studio::inspect::{self, Rect};
use pyro_studio::states::model::*;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states::{LiveFrame, Phase, StatesCore};

const PAGE: &str = r#"<!doctype html><html><head><meta charset=utf-8><title>t</title>
<style data-vite-dev-id="/tmp/frames-fixture/app.css">
:root{--brand:#336699;--radius-md:8px}
.dark{--brand:#99ccff;color-scheme:dark;background:#111;color:#eee}
body{margin:0;font-family:sans-serif;color-scheme:light dark}
.card{margin:10px 20px;padding:8px;width:300px;height:80px;background:var(--brand);border-radius:var(--radius-md)}
.card:hover{background:rgb(200,30,30)}
.card:focus-visible{outline:4px solid rgb(0,200,0)}
.card:active{background:rgb(30,30,200)}
@media (min-width: 100px){ .card{ opacity:1 } }
#list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}
@media (prefers-color-scheme: dark){ .note{ color:#fff } body{background:#101820} }
</style></head>
<body><div class="card" id="c1" tabindex="0" data-pyro-src="src/Card.tsx:3:5"><h1 style="margin:0">Title</h1></div><p class="note">Note</p><ul id="list"></ul>
<script>
fetch('/api/items').then(r=>r.json()).then(items=>{
  document.getElementById('list').innerHTML = items.map(i=>'<li class="item">'+i.name+'</li>').join('');
});
</script></body></html>"#;

fn serve_app() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || handle(stream));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn handle(mut s: TcpStream) {
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req.split_whitespace().nth(1).unwrap_or("/");
    let (ctype, body) = if path.starts_with("/api/items") {
        ("application/json", r#"[{"name":"Panda"},{"name":"Red panda"}]"#.to_owned())
    } else {
        ("text/html; charset=utf-8", PAGE.to_owned())
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

#[derive(Clone, Default)]
struct Collect(Arc<(Mutex<Pixels>, Condvar)>);

#[derive(Default)]
struct Pixels {
    last: HashMap<FrameId, (u64, Instant)>,
    count: HashMap<FrameId, u64>,
    loaded: u32,
}

impl Sink for Collect {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let mut h: u64 = 0xcbf29ce484222325;
        for c in rgba.chunks_exact(8) {
            h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x100000001b3);
        }
        let mut p = self.0 .0.lock().unwrap();
        p.last.insert(u.frame, (h, Instant::now()));
        *p.count.entry(u.frame).or_default() += 1;
        self.0 .1.notify_all();
    }
    fn loaded(&self, _: FrameId, ok: bool) {
        if ok {
            self.0 .0.lock().unwrap().loaded += 1;
            self.0 .1.notify_all();
        }
    }
}

impl Collect {
    fn wait_loads(&self, n: u32) {
        let g = self.0 .0.lock().unwrap();
        let (g, _) = self.0 .1.wait_timeout_while(g, Duration::from_secs(20), |p| p.loaded < n).unwrap();
        assert!(g.loaded >= n, "page did not load");
    }
    /// Waits until the frame shows `want` and has stopped changing (the repaint after a change may come late when the
    /// machine is busy: reading the last pixels too early would see the ones before it). Returns the hash it ended on.
    fn settle_eq(&self, f: FrameId, want: u64) -> u64 {
        self.settle_until(f, |h| h == want)
    }

    /// Waits until the frame shows something other than `not`, and has stopped changing.
    fn settle_ne(&self, f: FrameId, not: u64) -> u64 {
        self.settle_until(f, |h| h != not)
    }

    fn settle_until(&self, f: FrameId, ok: impl Fn(u64) -> bool) -> u64 {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let h = self.settle(f);
            if ok(h) || Instant::now() >= end {
                return h;
            }
        }
    }

    /// Waits until the frame's pixels stop changing; their hash.
    fn settle(&self, f: FrameId) -> u64 {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            std::thread::sleep(Duration::from_millis(60));
            let p = self.0 .0.lock().unwrap();
            if let Some((h, at)) = p.last.get(&f) {
                if at.elapsed() > Duration::from_millis(300) {
                    return *h;
                }
            }
            assert!(Instant::now() < end, "frame {f} never settled");
        }
    }
}

/// A fresh folder per call: tests run in parallel in one process, so the pid alone collides.
fn tmp(tag: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("pyro-frames-it-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const W: u32 = 600;
const H: u32 = 400;

fn spec(url: String) -> FrameSpec {
    FrameSpec { url, width: W, height: H, scale: 1.0, mobile: false }
}

struct Fixture {
    host: Host,
    sink: Collect,
    core: Arc<StatesCore>,
    origin: String,
    next_state_frame: FrameId,
    states: HashMap<FrameId, Arc<LiveFrame>>,
    worktree: PathBuf,
}

impl Fixture {
    /// `None`: no `pyro` binary, nothing to compare against.
    fn new() -> Option<Fixture> {
        let bin = find_pyro().ok().or_else(|| {
            eprintln!("SKIPPED: no pyro binary (cargo build --profile test-fast -p pyro, or set PYRO_BIN)");
            None
        })?;
        let origin = serve_app();
        let worktree = tmp("wt");
        let core = StatesCore::new(&worktree, Some(bin));
        core.set_app_url(Some(&format!("{origin}/")));
        let mut home = core.create("Home", None).unwrap();
        home.route = Some("/".into());
        core.update(home).unwrap();
        let mut empty = core.create("Empty", Some("home")).unwrap();
        empty.network = vec![Mock {
            matcher: MockMatch { method: Some("GET".into()), url: "/api/items".into(), regex: false },
            respond: Some(Respond { status: Some(200), json: Some(serde_json::json!([])), ..Respond::default() }),
            ..Mock::default()
        }];
        core.update(empty).unwrap();
        let mut other = core.create("Other", Some("home")).unwrap();
        other.notes = "a second State with the items".into();
        core.update(other).unwrap();
        let statuses = core.materialize(None);
        assert!(statuses.iter().all(|s| s.phase == Phase::Ready), "{statuses:?}");
        let sink = Collect::default();
        let engine = Engine::start(Box::new(sink.clone())).expect("engine");
        Some(Fixture { host: Host::new(engine, Remotes::new()), sink, core, origin, next_state_frame: 100, states: HashMap::new(), worktree })
    }

    fn live(&self) -> FrameId {
        let before = self.sink.0 .0.lock().unwrap().loaded;
        let f = self.host.engine.open(spec(format!("{}/", self.origin))).expect("open");
        self.sink.wait_loads(before + 1);
        self.sink.settle(f);
        f
    }

    fn state(&mut self, id: &str) -> FrameId {
        let f = self.next_state_frame;
        self.next_state_frame += 1;
        let live = Arc::new(self.core.open(id, spec(String::new()), f, 0.0, Box::new(self.sink.clone())).expect("open State frame"));
        self.host.remotes.register(f, live.clone(), None);
        self.states.insert(f, live);
        // The page's script fills the list after the first pixels.
        let end = Instant::now() + Duration::from_secs(10);
        while self.host.query(f, "document.querySelectorAll('#list li').length".into()).unwrap() == "0" && id != "empty" && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(30));
        }
        self.sink.settle(f);
        f
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.states.clear();
        self.host.remotes.clear();
        self.core.shutdown();
        let _ = std::fs::remove_dir_all(&self.worktree);
    }
}

fn q(host: &dyn FrameHost, f: FrameId, js: &str) -> String {
    host.query(f, js.into()).unwrap()
}

fn locate(host: &dyn FrameHost, f: FrameId, path: &[u32]) -> Target {
    Target::locate(host, f, path, None).expect("locate")
}

/// What the inspector reports of a frame: the same for both kinds of frame.
#[derive(Debug, PartialEq)]
struct Observed {
    layers: Vec<(Vec<u32>, u32, String, String, String, u32)>,
    rects: Vec<Option<(i64, i64, i64, i64)>>,
    nodes: Vec<Vec<u32>>,
    hit: Option<(String, String, String, Vec<u32>, Option<String>)>,
    boxes: (Vec<i64>, Vec<i64>, Vec<i64>),
    computed: Vec<(String, String)>,
    rules: Vec<(String, String, String)>,
    host_rect: Option<(i64, i64, i64, i64)>,
}

fn round(r: (f64, f64, f64, f64)) -> (i64, i64, i64, i64) {
    (r.0.round() as i64, r.1.round() as i64, r.2.round() as i64, r.3.round() as i64)
}

fn observe(host: &dyn FrameHost, f: FrameId) -> Observed {
    let layers = inspect::layers(host, f).unwrap();
    let c1 = vec![1, 0];
    let rs = inspect::rects(host, f, &[c1.clone(), vec![1, 1], vec![9, 9, 9]]).unwrap();
    let nodes = inspect::nodes_in_rect(host, f, Rect { x: 0.0, y: 0.0, w: 500.0, h: 120.0 }).unwrap();
    let hit = host.hit_test(f, 100.0, 90.0);
    let i = inspect::inspect(host, f, &c1).unwrap();
    let sides = |s: &inspect::Sides| vec![s.top as i64, s.right as i64, s.bottom as i64, s.left as i64];
    Observed {
        layers: layers.into_iter().map(|l| (l.path, l.depth, l.tag, l.id, l.classes, l.children)).collect(),
        rects: rs.into_iter().map(|r| r.map(|r| round((r.x, r.y, r.w, r.h)))).collect(),
        nodes,
        hit: hit.map(|h| (h.tag, h.id, h.classes, h.path, h.source)),
        boxes: (sides(&i.boxes.margin), sides(&i.boxes.border), sides(&i.boxes.padding)),
        computed: i.computed.iter().filter(|c| ["display", "padding-left", "width", "background-color", "border-top-left-radius"].contains(&c.name.as_str())).map(|c| (c.name.clone(), c.value.clone())).collect(),
        rules: i.rules.iter().map(|r| (r.selector.clone(), r.origin.clone(), r.at.join(" "))).collect(),
        host_rect: host.rect(f, c1).map(round),
    }
}

#[test]
fn inspection_agrees_between_live_and_state_frames() {
    let Some(mut fx) = Fixture::new() else { return };
    let live = fx.live();
    let state = fx.state("home");
    let (a, b) = (observe(&fx.host, live), observe(&fx.host, state));
    // Sanity of what was observed (so equal does not mean equally empty).
    assert!(a.layers.iter().any(|l| l.3 == "c1" && l.2 == "div"), "{:?}", a.layers);
    assert_eq!(a.hit.as_ref().map(|h| (h.0.as_str(), h.1.as_str())), Some(("div", "c1")));
    assert_eq!(a.hit.as_ref().and_then(|h| h.4.as_deref()), Some("src/Card.tsx:3:5"));
    assert_eq!(a.boxes.2, vec![8, 8, 8, 8]);
    assert!(a.computed.iter().any(|c| c.0 == "background-color" && c.1 == "rgb(51, 102, 153)"));
    assert!(a.rules.iter().any(|r| r.0 == ".card"), "{:?}", a.rules);
    assert!(a.rules.iter().any(|r| r.2.starts_with("@media")), "{:?}", a.rules);
    assert_eq!(a.rects[2], None);
    assert!(a.nodes.contains(&vec![1, 0, 0]), "{:?}", a.nodes);
    assert_eq!(a, b, "a State frame answers the inspector as a Live frame does");
    // Frames of both kinds have generations that move when the page does.
    for f in [live, state] {
        let g0 = fx.host.generation(f).unwrap();
        assert_eq!(fx.host.generation(f), Some(g0), "a quiet page keeps its generation");
        fx.host.eval(f, "document.getElementById('c1').setAttribute('data-x','1')".into()).unwrap();
        assert_ne!(fx.host.generation(f), Some(g0), "an edit moves it");
    }
}

/// One edit session over `f`: every kind of intent, undo and redo to pixel-equal start, revert,
/// clear, forced states, dark, Before/After, a structural insert and its undo.
fn edit_scenario(fx: &Fixture, f: FrameId, kind: &str) {
    let host: &dyn FrameHost = &fx.host;
    let mut s = EditSession::new(vec![f]);
    let start = fx.sink.settle(f);
    let t = locate(host, f, &[1, 0]);
    assert_eq!((t.tag.as_str(), t.id.as_str()), ("div", "c1"), "{kind}");
    let style = |js: &str| q(host, f, js);

    // A text colour change is a dirty tile in both kinds of frame (the session reads the old value
    // first, with a layout query, and nothing asks between the edit and the paint).
    let note = locate(host, f, &[1, 1]);
    let b = host.render_stats(f).unwrap_or_default();
    s.apply(host, vec![EditIntent::SetStyle { target: note, property: "color".into(), value: "rgb(0, 128, 0)".into() }], false).unwrap();
    let green = fx.sink.settle_ne(f, start);
    let a = host.render_stats(f).unwrap_or_default();
    eprintln!("[{kind}] text colour edit: tiles +{}, fulls +{}", a.tiles - b.tiles, a.fulls - b.fulls);
    assert_ne!(green, start);
    assert!(a.tiles > b.tiles && a.fulls == b.fulls, "{kind}: a text colour edit is a dirty tile: {b:?} -> {a:?}");
    s.undo(host).unwrap();
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: undo gives the start back");

    let before_stats = host.render_stats(f).unwrap_or_default();
    s.apply(host, vec![EditIntent::SetStyle { target: t.clone(), property: "background-color".into(), value: "rgb(255, 0, 0)".into() }], false).unwrap();
    let red = fx.sink.settle_ne(f, start);
    assert_ne!(red, start, "{kind}: the edit paints");
    assert_eq!(style("document.getElementById('c1').style.backgroundColor"), "\"rgb(255, 0, 0)\"");
    let stats = host.render_stats(f).unwrap_or_default();
    eprintln!("[{kind}] style edit: frames {} -> {}, tiles {} -> {}, fulls {} -> {}", before_stats.frames, stats.frames, before_stats.tiles, stats.tiles, before_stats.fulls, stats.fulls);
    assert!(stats.frames > before_stats.frames, "{kind}: stats count the frames");

    // A scrub is one step.
    for v in ["rgb(250, 0, 0)", "rgb(0, 0, 255)"] {
        s.apply(host, vec![EditIntent::SetStyle { target: t.clone(), property: "background-color".into(), value: v.into() }], true).unwrap();
        fx.sink.settle(f);
        let st = host.render_stats(f).unwrap_or_default();
        eprintln!("[{kind}] scrub edit: frames {}, tiles {}, fulls {}, last_full {}", st.frames, st.tiles, st.fulls, st.last_full);
    }
    assert_eq!(s.pending().len(), 1);
    assert_eq!(s.pending()[0].old.as_deref(), Some("rgb(51, 102, 153)"), "{kind}: old is the computed value before the first edit");
    s.apply(host, vec![EditIntent::SetClass { target: t.clone(), add: vec!["extra".into()], remove: vec![] }], false).unwrap();
    s.apply(host, vec![EditIntent::SetText { target: locate(host, f, &[1, 0, 0]), text: "Hello".into() }], false).unwrap();
    s.apply(host, vec![EditIntent::SetAttribute { target: t.clone(), name: "data-note".into(), value: Some("x".into()) }], false).unwrap();
    s.apply(host, vec![EditIntent::SetToken { name: "--radius-md".into(), value: "30px".into(), scope: Scope::Both }], false).unwrap();
    assert_eq!(s.pending().len(), 5);
    assert_eq!(style("document.getElementById('c1').className"), "\"card extra\"");
    assert_eq!(style("document.querySelector('h1').textContent"), "\"Hello\"");
    assert_eq!(style("document.getElementById('c1').getAttribute('data-note')"), "\"x\"");
    assert_eq!(style("getComputedStyle(document.getElementById('c1')).borderTopLeftRadius"), "\"30px\"");
    let edited = fx.sink.settle_ne(f, red);
    assert_ne!(edited, red);

    // Undo each step: back to the start, pixel for pixel.
    for _ in 0..5 {
        s.undo(host).unwrap();
    }
    assert!(s.pending().is_empty() && !s.can_undo());
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: pixels back to the start after undo");
    assert_eq!(style("document.getElementById('c1').getAttribute('style')"), "null");
    assert_eq!(style("document.getElementById('c1').className"), "\"card\"");
    assert_eq!(style("document.querySelector('h1').textContent"), "\"Title\"");
    assert_eq!(style("document.getElementById('c1').getAttribute('data-note')"), "null");
    for _ in 0..5 {
        s.redo(host).unwrap();
    }
    assert_eq!(s.pending().len(), 5);
    assert_eq!(fx.sink.settle_eq(f, edited), edited, "{kind}: redo gives the edited pixels back");
    // Revert one change, clear the rest.
    let id = s.pending()[0].id;
    s.revert(host, id).unwrap();
    assert_eq!(s.pending().len(), 4);
    assert_eq!(style("document.getElementById('c1').style.backgroundColor"), "\"\"");
    s.clear(host).unwrap();
    assert!(s.pending().is_empty() && !s.can_undo() && !s.can_redo());
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: clear gives the start back");

    // Forced hover, active, focus-visible and focus.
    for (state, what) in [(Forced::Hover, ":hover"), (Forced::Active, ":active"), (Forced::FocusVisible, ":focus-visible"), (Forced::Focus, ":focus")] {
        assert!(s.force_state(host, f, vec![1, 0], state), "{kind}: {state:?}");
        assert_eq!(style(&format!("document.getElementById('c1').matches('{what}')")), "true", "{kind}: {what} matches while forced");
        if state != Forced::Focus {
            assert_ne!(fx.sink.settle_ne(f, start), start, "{kind}: {what} paints differently");
        }
        s.force_state(host, f, vec![1, 0], Forced::None);
        assert_eq!(style(&format!("document.getElementById('c1').matches('{what}')")), "false", "{kind}: {what} released");
    }
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: released states give the start back");
    // Dark: the scheme and the page's own `.dark` class.
    s.set_dark(host, f, Some(true));
    assert_eq!(style("matchMedia('(prefers-color-scheme: dark)').matches"), "true");
    assert_eq!(style("document.documentElement.classList.contains('dark')"), "true");
    assert_ne!(fx.sink.settle_ne(f, start), start);
    s.set_dark(host, f, None);
    assert_eq!(style("matchMedia('(prefers-color-scheme: dark)').matches"), "false");
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: light again");

    // Before and After.
    s.apply(host, vec![EditIntent::SetStyle { target: t.clone(), property: "background-color".into(), value: "red".into() }], false).unwrap();
    let after = fx.sink.settle_ne(f, start);
    s.set_view(host, View::Before).unwrap();
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: Before shows the originals");
    s.set_view(host, View::After).unwrap();
    assert_eq!(fx.sink.settle_eq(f, after), after, "{kind}: After shows the edit");
    s.set_view(host, View::Split).unwrap();
    assert_eq!(fx.sink.settle_eq(f, after), after, "{kind}: Split keeps the edit in the frame");
    s.clear(host).unwrap();
    fx.sink.settle(f);

    // A structural insert and its undo.
    let body = locate(host, f, &[1]);
    let n = style("document.body.children.length");
    s.apply(host, vec![EditIntent::Insert { parent: body, index: 1, node: NodeSpec::element("section", "added", "Inserted"), before: None }], false).unwrap();
    assert_eq!(style("document.body.children[1].className"), "\"added\"", "{kind}");
    assert_ne!(style("document.body.children.length"), n);
    fx.sink.settle(f);
    s.undo(host).unwrap();
    assert_eq!(style("document.body.children.length"), n, "{kind}: undo removes the node");
    assert_eq!(fx.sink.settle_eq(f, start), start, "{kind}: and its pixels");
}

#[test]
fn edit_session_on_a_live_frame() {
    let Some(fx) = Fixture::new() else { return };
    let f = fx.live();
    edit_scenario(&fx, f, "live");
}

#[test]
fn edit_session_on_a_state_frame() {
    let Some(mut fx) = Fixture::new() else { return };
    let f = fx.state("home");
    edit_scenario(&fx, f, "state");
}

#[test]
fn one_session_across_live_and_state_frames_and_reapply_after_reset() {
    let Some(mut fx) = Fixture::new() else { return };
    let live = fx.live();
    let with = fx.state("home");
    let also = fx.state("other");
    let without = fx.state("empty");
    assert_eq!(q(&fx.host, without, "document.querySelectorAll('#list li').length"), "0");
    let host: &dyn FrameHost = &fx.host;
    let frames = vec![live, with, also, without];
    let mut s = EditSession::new(frames.clone());
    let start: Vec<u64> = frames.iter().map(|&f| fx.sink.settle(f)).collect();

    // Selected in the State frame `with`; the locator finds the element in the others.
    let li = locate(host, with, &[1, 2, 0]);
    assert_eq!((li.tag.as_str(), li.classes.clone()), ("li", vec!["item".to_string()]));
    let r = s.apply(host, vec![EditIntent::SetStyle { target: li.clone(), property: "background-color".into(), value: "rgb(255, 0, 0)".into() }], false).unwrap();
    let by: HashMap<FrameId, (u32, u32)> = r.frames.iter().map(|x| (x.0, (x.1, x.2))).collect();
    assert_eq!(by[&live], (1, 0), "{r:?}");
    assert_eq!(by[&with], (1, 0));
    assert_eq!(by[&also], (1, 0));
    assert_eq!(by[&without], (0, 1), "the frame without the element is skipped and reported: {r:?}");
    assert!(r.skipped.is_empty());
    for &f in &[live, with, also] {
        assert_eq!(q(host, f, "document.querySelector('#list li').style.backgroundColor"), "\"rgb(255, 0, 0)\"", "frame {f}");
        assert_ne!(fx.sink.settle(f), start[frames.iter().position(|x| *x == f).unwrap()], "frame {f} repaints");
    }
    assert_eq!(fx.sink.settle(without), start[3], "the frame without the element did not change");
    // Edits located from the Live frame reach the State frames too.
    let h1 = locate(host, live, &[1, 0, 0]);
    s.apply(host, vec![EditIntent::SetText { target: h1, text: "Everywhere".into() }], false).unwrap();
    for &f in &frames {
        assert_eq!(q(host, f, "document.querySelector('h1').textContent"), "\"Everywhere\"", "frame {f}");
    }
    let edited = fx.sink.settle(with);
    assert!(s.maintain(host).is_empty(), "nothing lost yet");

    // Reset to state: the fork is fresh, the overrides are gone; `reapply` puts them back.
    fx.states[&with].reset().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while q(host, with, "document.querySelectorAll('#list li').length") == "0" && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(30));
    }
    fx.sink.settle(with);
    assert_eq!(q(host, with, "document.querySelector('h1').textContent"), "\"Title\"", "the reset page has none of the edits");
    // `maintain` notices which frames lost their overrides (the ones that have not changed are left alone).
    let lost = s.maintain(host);
    assert_eq!(lost, vec![with], "only the reset frame lost its overrides: {lost:?}");
    s.reapply(host, &lost).unwrap();
    assert_eq!(q(host, with, "document.querySelector('h1').textContent"), "\"Everywhere\"");
    assert_eq!(q(host, with, "document.querySelector('#list li').style.backgroundColor"), "\"rgb(255, 0, 0)\"");
    assert_eq!(fx.sink.settle(with), edited, "reapplied: the edited pixels are back");
    assert!(s.maintain(host).is_empty());

    // A frame that goes away is skipped and reported; the session goes on.
    fx.host.remotes.unregister(also);
    fx.states.remove(&also);
    s.set_frames(vec![live, with, also]);
    let r = s.apply(host, vec![EditIntent::SetStyle { target: locate(host, live, &[1, 0]), property: "opacity".into(), value: "0.5".into() }], false).unwrap();
    assert_eq!(r.skipped.len(), 1, "{r:?}");
    s.undo(host).unwrap();
    s.clear(host).unwrap();
    for &f in &[live, with] {
        assert_eq!(q(host, f, "document.querySelector('h1').textContent"), "\"Title\"");
    }
}

#[test]
fn structure_drag_geometry_and_gestures_agree_between_live_and_state_frames() {
    use pyro_studio::structure::{intent_from_op, DragSession, PathOp};
    let Some(mut fx) = Fixture::new() else { return };
    let live = fx.live();
    let state = fx.state("home");
    let host: &dyn FrameHost = &fx.host;
    let mut drops = Vec::new();
    for f in [live, state] {
        let mut d = DragSession::begin(host, f, Some(vec![1, 0])).unwrap();
        assert!(d.containers() > 1);
        let mut ok = |_: &[u32]| None;
        // Below the card, in the body: a drop between its children.
        drops.push((d.containers(), format!("{:?}", d.at(300.0, 200.0, &mut ok))));
        let op = PathOp::Insert { parent: vec![1], index: 1, node: NodeSpec::element("section", "new", "Hi") };
        let intent = intent_from_op(host, f, &op, &HashMap::new()).unwrap();
        assert!(matches!(&intent, EditIntent::Insert { parent, index: 1, .. } if parent.tag == "body"), "{intent:?}");
    }
    assert!(drops[0].1.contains("Some"), "{drops:?}");
    assert_eq!(drops[0], drops[1], "drop targets agree between the kinds");
}
