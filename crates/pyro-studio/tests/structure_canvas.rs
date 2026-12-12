//! Structure edits on a live page: preview apply/undo/redo/reapply, clobber detection, and drop
//! targets over flex row/column/wrap/reverse, grid, block and inline layouts (with timings).
#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::edit::{EditIntent, EditSession, NodeSpec, Target};
use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::structure::{DragSession, IndicatorKind};

#[derive(Clone, Default)]
struct Seen {
    loaded: Arc<(Mutex<u32>, Condvar)>,
    hashes: Arc<Mutex<HashMap<FrameId, u64>>>,
}
impl Sink for Seen {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in rgba.iter().step_by(7) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3);
        }
        self.hashes.lock().unwrap().insert(u.frame, h);
    }
    fn loaded(&self, _: FrameId, ok: bool) {
        if ok {
            *self.loaded.0.lock().unwrap() += 1;
            self.loaded.1.notify_all();
        }
    }
}
impl Seen {
    fn wait_loads(&self, n: u32) {
        let g = self.loaded.0.lock().unwrap();
        let (g, _) = self.loaded.1.wait_timeout_while(g, Duration::from_secs(20), |c| *c < n).unwrap();
        assert!(*g >= n, "page did not load");
    }
}

const PAGE: &str = r#"<!doctype html><html><head><title>t</title><style>
body{margin:0;font:14px sans-serif}
.b{width:100px;height:40px;background:#9cf;box-sizing:border-box;border:1px solid #369}
#fr{display:flex;gap:10px;width:600px;margin:0;padding:10px}
#fc{display:flex;flex-direction:column;gap:6px;width:300px;padding:10px}
#fw{display:flex;flex-wrap:wrap;gap:8px;width:260px;padding:8px}
#frr{display:flex;flex-direction:row-reverse;gap:10px;width:600px;padding:10px}
#grid{display:grid;grid-template-columns:100px 100px 100px;grid-template-rows:40px 40px;gap:10px;width:340px;padding:10px}
#blk{width:300px;padding:10px}
#blk .b{width:auto;margin-bottom:6px}
#inl{width:400px;padding:10px}
#inl span{display:inline-block;width:60px;height:24px;background:#fc9;margin-right:6px}
#em{display:flex;width:200px;height:50px;border:1px dashed #999}
</style></head><body>
<div id="fr"><div class="b" id="fr0">0</div><div class="b" id="fr1">1</div><div class="b" id="fr2">2</div></div>
<div id="fc"><div class="b" id="fc0">0</div><div class="b" id="fc1">1</div><div class="b" id="fc2">2</div></div>
<div id="fw"><div class="b" id="fw0">0</div><div class="b" id="fw1">1</div><div class="b" id="fw2">2</div><div class="b" id="fw3">3</div></div>
<div id="frr"><div class="b" id="frr0">0</div><div class="b" id="frr1">1</div><div class="b" id="frr2">2</div></div>
<div id="grid"><div class="b" id="g0">0</div><div class="b" id="g1">1</div><div class="b" id="g2">2</div><div class="b" id="g3">3</div></div>
<div id="blk"><div class="b" id="bk0">0</div><div class="b" id="bk1">1</div><div class="b" id="bk2">2</div></div>
<div id="inl"><span id="in0">x</span><span id="in1">x</span><span id="in2">x</span></div>
<div id="em"></div>
</body></html>"#;

fn open(seen: &Seen) -> (Engine, FrameId) {
    let dir = std::env::temp_dir().join(format!("pyro-structure-canvas-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("page.html");
    std::fs::write(&file, PAGE).unwrap();
    let engine = Engine::start(Box::new(seen.clone())).expect("engine");
    let f = engine.open(FrameSpec { url: format!("file://{}", file.display()), width: 800, height: 900, scale: 1.0, mobile: false }).expect("open");
    seen.wait_loads(1);
    std::thread::sleep(Duration::from_millis(300));
    (engine, f)
}

fn js(e: &Engine, f: FrameId, s: &str) -> String {
    e.eval(f, s.into()).unwrap()
}

fn path_of(e: &Engine, f: FrameId, id: &str) -> Vec<u32> {
    serde_json::from_str(&js(e, f, &format!("(function(){{let n=document.getElementById('{id}'),p=[];while(n&&n!==document.documentElement){{p.unshift([...n.parentNode.children].indexOf(n));n=n.parentNode}}return p}})()"))).unwrap()
}

fn target(e: &Engine, f: FrameId, id: &str) -> Target {
    Target::locate(e, f, &path_of(e, f, id), None).unwrap()
}

fn ids(e: &Engine, f: FrameId, parent: &str) -> String {
    serde_json::from_str::<String>(&js(e, f, &format!("[...document.getElementById('{parent}').children].map(c=>c.id||c.tagName.toLowerCase()+(c.dataset.pyroPlaceholder?':'+c.dataset.pyroPlaceholder:'')).join(',')"))).unwrap()
}

fn rect(e: &Engine, f: FrameId, id: &str) -> (f64, f64, f64, f64) {
    e.rect(f, path_of(e, f, id)).unwrap_or_else(|| panic!("no rect for {id}"))
}

#[test]
fn preview_applies_undoes_redoes_and_survives_clobbering_and_reload() {
    let seen = Seen::default();
    let (engine, f) = open(&seen);
    let mut s = EditSession::new(vec![f]);
    let none = |_: &str| -> Option<Target> { None };
    let _ = none;
    // Insert a button into the row at index 1, and a component placeholder at the end.
    let btn = NodeSpec::element("button", "px-3", "Click");
    let comp = NodeSpec::Component { name: "Badge".into(), file: "src/Badge.tsx".into(), default_export: true, props: vec![], text: String::new(), children: vec![] };
    s.apply(&engine, vec![EditIntent::Insert { parent: target(&engine, f, "fr"), index: 1, node: btn, before: None }], false).unwrap();
    assert_eq!(ids(&engine, f, "fr"), "fr0,button,fr1,fr2");
    s.apply(&engine, vec![EditIntent::Insert { parent: target(&engine, f, "fr"), index: 4, node: comp, before: None }], false).unwrap();
    assert_eq!(ids(&engine, f, "fr"), "fr0,button,fr1,fr2,div:Badge", "a component renders as a placeholder carrying its name");
    // Reorder, wrap, delete, duplicate.
    s.apply(&engine, vec![EditIntent::Reorder { target: target(&engine, f, "fr2"), index: 0, before: None }], false).unwrap();
    assert_eq!(ids(&engine, f, "fr"), "fr2,fr0,button,fr1,div:Badge");
    s.apply(&engine, vec![EditIntent::Wrap { targets: vec![target(&engine, f, "fc0"), target(&engine, f, "fc1")], wrapper: NodeSpec::element("div", "w", "") }], false).unwrap();
    assert_eq!(ids(&engine, f, "fc"), "div,fc2");
    assert_eq!(serde_json::from_str::<String>(&js(&engine, f, "[...document.getElementById('fc').children[0].children].map(c=>c.id).join(',')")).unwrap(), "fc0,fc1");
    s.apply(&engine, vec![EditIntent::Delete { target: target(&engine, f, "fc2") }, EditIntent::Duplicate { target: target(&engine, f, "bk0") }], false).unwrap();
    assert_eq!(ids(&engine, f, "fc"), "div");
    assert_eq!(ids(&engine, f, "blk"), "bk0,bk0,bk1,bk2");
    assert_eq!(s.pending().len(), 6);
    // Unwrap the wrapper again.
    let wrapper = Target::locate(&engine, f, &{ let mut p = path_of(&engine, f, "fc"); p.push(0); p }, None).unwrap();
    s.apply(&engine, vec![EditIntent::Unwrap { target: wrapper }], false).unwrap();
    assert_eq!(ids(&engine, f, "fc"), "fc0,fc1");

    // Undo everything, then redo everything.
    let all = ["fr0,fr1,fr2", "fc0,fc1,fc2", "bk0,bk1,bk2"];
    while s.can_undo() {
        s.undo(&engine).unwrap();
    }
    assert_eq!((ids(&engine, f, "fr"), ids(&engine, f, "fc"), ids(&engine, f, "blk")), (all[0].into(), all[1].into(), all[2].into()), "undo restores the page exactly");
    while s.can_redo() {
        s.redo(&engine).unwrap();
    }
    assert_eq!(ids(&engine, f, "fr"), "fr2,fr0,button,fr1,div:Badge");
    assert_eq!(ids(&engine, f, "fc"), "fc0,fc1");

    // A re-render that removes a preview node is noticed, and reapply puts the preview back.
    js(&engine, f, "document.querySelector('#fr button').remove(); 1");
    let lost = s.maintain(&engine);
    assert_eq!(lost, vec![f], "clobbered preview is detected");
    assert_eq!(s.structure_intact(&engine, f), Some(false));
    s.reapply(&engine, &lost).unwrap();
    assert_eq!(ids(&engine, f, "fr"), "fr2,fr0,button,fr1,div:Badge", "reapply restores it, without doubling what is intact");
    assert_eq!(ids(&engine, f, "blk"), "bk0,bk0,bk1,bk2");
    assert_eq!(s.structure_intact(&engine, f), Some(true));

    // Suspend (what write-back does before writing) and resume.
    s.suspend_structure(&engine).unwrap();
    assert_eq!((ids(&engine, f, "fr"), ids(&engine, f, "blk")), (all[0].into(), all[2].into()));
    s.resume_structure(&engine).unwrap();
    assert_eq!(ids(&engine, f, "blk"), "bk0,bk0,bk1,bk2");

    // Reload: the page loses everything, `maintain` says so, `reapply` replays in order.
    let url = js(&engine, f, "location.href");
    engine.navigate(f, serde_json::from_str::<String>(&url).unwrap());
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(ids(&engine, f, "fr"), all[0]);
    let lost = s.maintain(&engine);
    assert_eq!(lost, vec![f]);
    s.reapply(&engine, &lost).unwrap();
    assert_eq!(ids(&engine, f, "fr"), "fr2,fr0,button,fr1,div:Badge");
    assert_eq!(ids(&engine, f, "fc"), "fc0,fc1");
    assert_eq!(ids(&engine, f, "blk"), "bk0,bk0,bk1,bk2");
}

fn drop_at(sess: &mut DragSession, x: f64, y: f64) -> pyro_studio::structure::DropTarget {
    sess.at(x, y, &mut |_| None).unwrap_or_else(|| panic!("no target at {x},{y}"))
}

#[test]
fn drop_targets_follow_the_layout() {
    let seen = Seen::default();
    let (engine, f) = open(&seen);
    let t0 = Instant::now();
    let mut sess = DragSession::begin(&engine, f, None).unwrap();
    println!("drag start (one geometry read, {} containers): {:?}", sess.containers(), t0.elapsed());
    let p = |id: &str| path_of(&engine, f, id);

    // Flex row: left half of child 1 -> index 1, right half -> index 2, past the end -> 3.
    let r1 = rect(&engine, f, "fr1");
    let t = drop_at(&mut sess, r1.0 + 10.0, r1.1 + 20.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("fr"), 1, "flex-row"), "{t:?}");
    assert_eq!(t.indicator.kind, IndicatorKind::Line);
    assert!(t.indicator.w <= 2.5 && t.indicator.h >= 40.0 && (t.indicator.x - (r1.0 - 5.0)).abs() < 3.0, "a vertical line in the gap before child 1: {t:?}");
    assert_eq!(t.before, Some(p("fr1")));
    let t = drop_at(&mut sess, r1.0 + 90.0, r1.1 + 20.0);
    assert_eq!((t.index, t.before), (2, Some(p("fr2"))));
    let r2 = rect(&engine, f, "fr2");
    let t = drop_at(&mut sess, r2.0 + 95.0, r2.1 + 20.0);
    assert_eq!((t.index, t.before), (3, None));

    // Flex column: horizontal lines, by y.
    let c1 = rect(&engine, f, "fc1");
    let t = drop_at(&mut sess, c1.0 + 50.0, c1.1 + 35.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("fc"), 2, "flex-column"), "{t:?}");
    assert!(t.indicator.h <= 2.5 && t.indicator.w >= 100.0, "horizontal line: {t:?}");

    // Wrap: 4 boxes of 100 in 260 -> 2 per line. A pointer in the second line picks that line.
    let w2 = rect(&engine, f, "fw2");
    let t = drop_at(&mut sess, w2.0 + 5.0, w2.1 + 20.0);
    assert_eq!((t.parent.clone(), t.index), (p("fw"), 2), "{t:?}");
    let w3 = rect(&engine, f, "fw3");
    let t = drop_at(&mut sess, w3.0 + 95.0, w3.1 + 20.0);
    assert_eq!(t.index, 4, "after the last of the second line: {t:?}");
    // Between the first line's end and the second line's start the same DOM index, by line.
    let w1 = rect(&engine, f, "fw1");
    let t = drop_at(&mut sess, w1.0 + 95.0, w1.1 + 20.0);
    assert_eq!(t.index, 2, "end of the first line: {t:?}");
    assert!(t.indicator.y < w2.1 - 1.0, "the line is drawn in the first row");

    // Row reverse: DOM child 0 is on the right. The left half of the leftmost box (DOM 2) is the end of the list.
    let rr2 = rect(&engine, f, "frr2");
    let t = drop_at(&mut sess, rr2.0 + 5.0, rr2.1 + 20.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("frr"), 3, "flex-row-reverse"), "{t:?}");
    let rr0 = rect(&engine, f, "frr0");
    let t = drop_at(&mut sess, rr0.0 + 5.0, rr0.1 + 20.0);
    assert_eq!(t.index, 1, "left half of DOM 0 (which is on the right) = after it in the DOM: {t:?}");
    let t = drop_at(&mut sess, rr0.0 + 95.0, rr0.1 + 20.0);
    assert_eq!(t.index, 0, "right edge of the rightmost box = before DOM 0: {t:?}");

    // Grid 3x2: child 3 is in row 1, column 0. Cells (1,1) and (1,2) are empty.
    let g3 = rect(&engine, f, "g3");
    let t = drop_at(&mut sess, g3.0 + 10.0, g3.1 + 20.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("grid"), 3, "grid"), "left half of an occupied cell: before its child: {t:?}");
    let t = drop_at(&mut sess, g3.0 + 90.0, g3.1 + 20.0);
    assert_eq!(t.index, 4, "right half: after it: {t:?}");
    let t = drop_at(&mut sess, g3.0 + 110.0 + 50.0, g3.1 + 20.0);
    assert_eq!((t.index, t.indicator.kind), (4, IndicatorKind::Highlight), "an empty cell is highlighted: {t:?}");
    assert!((t.indicator.w - 100.0).abs() < 2.0 && (t.indicator.h - 40.0).abs() < 2.0 && (t.indicator.x - (g3.0 + 110.0)).abs() < 2.0, "{t:?}");
    let g1 = rect(&engine, f, "g1");
    let t = drop_at(&mut sess, g1.0 + 10.0, g1.1 + 20.0);
    assert_eq!(t.index, 1);

    // Block flow.
    let b1 = rect(&engine, f, "bk1");
    let t = drop_at(&mut sess, b1.0 + 50.0, b1.1 + 5.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("blk"), 1, "block"), "{t:?}");
    let t = drop_at(&mut sess, b1.0 + 50.0, b1.1 + 38.0);
    assert_eq!(t.index, 2);

    // Inline flow.
    let i1 = rect(&engine, f, "in1");
    let t = drop_at(&mut sess, i1.0 + 50.0, i1.1 + 12.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str()), (p("inl"), 2, "inline"), "{t:?}");
    let t = drop_at(&mut sess, i1.0 + 2.0, i1.1 + 12.0);
    assert_eq!(t.index, 1);

    // An empty container is highlighted whole.
    let em = rect(&engine, f, "em");
    let t = drop_at(&mut sess, em.0 + 50.0, em.1 + 25.0);
    assert_eq!((t.parent.clone(), t.index, t.layout.as_str(), t.indicator.kind), (p("em"), 0, "empty", IndicatorKind::Highlight), "{t:?}");

    // Moving an element within its own parent: the index is after it left.
    let mut mv = DragSession::begin(&engine, f, Some(p("fr0"))).unwrap();
    let t = drop_at(&mut mv, rect(&engine, f, "fr2").0 + 95.0, rect(&engine, f, "fr2").1 + 20.0);
    assert_eq!((t.parent.clone(), t.index), (p("fr"), 2), "dragging child 0 to the end of three: index 2 once it left; {t:?}");
    // The dragged element is not a target itself.
    let t = drop_at(&mut mv, rect(&engine, f, "fr0").0 + 50.0, rect(&engine, f, "fr0").1 + 20.0);
    assert_eq!(t.parent, p("fr"));

    // A refused container is marked, or skipped when asked.
    let refused = p("fr");
    let mut fresh = DragSession::begin(&engine, f, None).unwrap();
    let t = fresh.at(r1.0 + 10.0, r1.1 + 20.0, &mut |q| (q == refused.as_slice()).then(|| "children come from props".to_string())).unwrap();
    assert_eq!(t.preview_only.as_deref(), Some("children come from props"));

    // Timing: every move is answered from the snapshot.
    let n = 2000;
    let t0 = Instant::now();
    let mut worst = Duration::ZERO;
    for k in 0..n {
        let s = Instant::now();
        let _ = sess.at(5.0 + (k % 600) as f64, 5.0 + ((k * 7) % 880) as f64, &mut |_| None);
        worst = worst.max(s.elapsed());
    }
    let mean = t0.elapsed() / n;
    println!("drop target per pointer move: mean {mean:?}, worst {worst:?} over {n} moves, {} containers", sess.containers());
    assert!(worst < Duration::from_millis(4), "worst {worst:?}");
}
