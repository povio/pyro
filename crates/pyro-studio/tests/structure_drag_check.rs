//! The refusal reason shown during a drag: `StructureEditor.drag_target` runs the write-back
//! adapter's cheap check on the container under the pointer (named by the locator in the geometry
//! snapshot), once per container for the whole drag, so moves stay cheap.
#![cfg(target_os = "macos")]

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::structure_ffi::StructureEditor;

#[derive(Clone, Default)]
struct Loaded(Arc<(Mutex<u32>, Condvar)>);
impl Sink for Loaded {
    fn frame(&self, _: &FrameUpdate, _: &[u8]) {}
    fn loaded(&self, _: FrameId, ok: bool) {
        if ok {
            *self.0 .0.lock().unwrap() += 1;
            self.0 .1.notify_all();
        }
    }
}

const PAGE: &str = r#"<!doctype html><html><head><title>t</title><style>
body{margin:0;font:14px sans-serif}
.card-shell{width:300px;height:120px;padding:10px;border:1px solid #369;margin:10px}
.list{width:300px;padding:10px;margin:10px}
.list p{margin:4px 0;height:20px;background:#cde}
</style></head><body>
<main><div class="card-shell"><span>x</span></div>
<section class="list"><p>a</p><p>b</p></section>
<div id="loose" class="other-thing" style="height:60px;margin:10px"><b>q</b></div></main>
</body></html>"#;

const APP: &str = r#"export function Card({ children }) {
  return <div className="card-shell">{children}</div>;
}

export default function App() {
  return (
    <main>
      <Card>
        <span>x</span>
      </Card>
      <section className="list">
        <p>a</p>
        <p>b</p>
      </section>
    </main>
  );
}
"#;

#[test]
fn the_drop_container_is_checked_during_the_drag_and_the_reason_is_cached() {
    let root = std::env::temp_dir().join(format!("pyro-drag-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/App.tsx"), APP).unwrap();
    std::fs::write(root.join("package.json"), r#"{"name":"t","dependencies":{"react":"19.0.0"}}"#).unwrap();
    std::fs::write(root.join("page.html"), PAGE).unwrap();

    let seen = Loaded::default();
    let engine = Engine::start(Box::new(seen.clone())).expect("engine");
    let f = engine.open(FrameSpec { url: format!("file://{}", root.join("page.html").display()), width: 800, height: 600, scale: 1.0, mobile: false }).expect("open");
    {
        let g = seen.0 .0.lock().unwrap();
        let (g, _) = seen.0 .1.wait_timeout_while(g, Duration::from_secs(20), |c| *c < 1).unwrap();
        assert!(*g >= 1, "page did not load");
    }
    std::thread::sleep(Duration::from_millis(300));

    let editor = StructureEditor::new();
    let geometry = engine.eval(f, editor.drag_geometry_script()).unwrap();
    editor.drag_begin(geometry.clone(), vec![], Some(root.to_string_lossy().into_owned())).unwrap();

    // The container whose children come from props: refused, with the reason.
    let t = editor.drag_target(150.0, 80.0).expect("a target over the card shell");
    assert_eq!(t.parent.last(), Some(&0), "{t:?}");
    let reason = t.preview_only.clone().expect("a refusal reason for {children}");
    assert!(reason.contains("children"), "{reason}");
    // A plain container: fine.
    let t = editor.drag_target(150.0, 190.0).expect("a target over the list");
    assert_eq!(t.preview_only, None, "{t:?}");
    // A container the source does not tell (no unique place): no verdict, not a false refusal.
    let t = editor.drag_target(250.0, 285.0).expect("a target over the loose div");
    assert_eq!(t.preview_only, None, "{t:?}");

    // Every later move over a checked container is a lookup: well under 4 ms, worst case included.
    let mut worst = Duration::ZERO;
    for k in 0..2000u32 {
        let s = Instant::now();
        let _ = editor.drag_target(20.0 + f64::from(k % 280), 30.0 + f64::from((k * 7) % 270));
        worst = worst.max(s.elapsed());
    }
    println!("drag_target with the drop check: worst {worst:?}");
    assert!(worst < Duration::from_millis(4), "worst {worst:?}");

    // Without a project root nothing is checked.
    editor.drag_begin(geometry, vec![], None).unwrap();
    assert_eq!(editor.drag_target(150.0, 80.0).unwrap().preview_only, None);
    let _ = std::fs::remove_dir_all(&root);
}
