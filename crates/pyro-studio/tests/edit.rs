//! The edit session against a live local page: apply, undo and redo with coalescing, reload,
//! tokens, forced states and dark mode, each checked on pixels or on the page's own state.
#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::edit::{EditIntent, EditSession, Forced, Scope, Target, View};
use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};

#[derive(Clone, Default)]
struct Seen {
    loaded: Arc<(Mutex<u32>, Condvar)>,
    hashes: Arc<Mutex<HashMap<FrameId, u64>>>,
    kinds: Arc<Mutex<Vec<(FrameId, bool)>>>,
}
impl Sink for Seen {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in rgba.iter().step_by(7) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3);
        }
        self.hashes.lock().unwrap().insert(u.frame, h);
        self.kinds.lock().unwrap().push((u.frame, u.full));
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
    /// Waits until the frame's pixels stop changing.
    fn settle(&self, f: FrameId) -> u64 {
        let mut last = (0, Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(60));
            let h = self.hashes.lock().unwrap().get(&f).copied().unwrap_or(0);
            if h != last.0 {
                last = (h, Instant::now());
            } else if last.1.elapsed() > Duration::from_millis(250) && h != 0 {
                return h;
            }
        }
    }
}

const PAGE: &str = r#"<!doctype html><html><head><title>t</title>
<style data-vite-dev-id="/tmp/edit-fixture/app.css">
:root{--brand:#336699;--radius-md:8px;--space-2:8px;--font-sans:Helvetica;--shadow-lg:0 4px 8px rgba(0,0,0,.3)}
.dark{--brand:#99ccff;color-scheme:dark;background:#111;color:#eee}
body{margin:0;font-family:sans-serif;color-scheme:light dark}
.card{margin:10px 20px;padding:var(--space-2);width:300px;height:80px;background:var(--brand);border-radius:var(--radius-md)}
.card:hover{background:rgb(200,30,30)}
.card:focus-visible{outline:4px solid rgb(0,200,0)}
.card:active{background:rgb(30,30,200)}
@media (prefers-color-scheme: dark){ .note{ color:#fff } }
</style></head>
<body><div class="card" id="c1" tabindex="0"><h1 style="margin:0">Title</h1></div><p class="note">Note</p></body></html>"#;

fn open(seen: &Seen, n: usize) -> (Engine, Vec<FrameId>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("pyro-edit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("page.html");
    std::fs::write(&file, PAGE).unwrap();
    let engine = Engine::start(Box::new(seen.clone())).expect("engine");
    let frames: Vec<FrameId> = (0..n)
        .map(|_| engine.open(FrameSpec { url: format!("file://{}", file.display()), width: 600, height: 400, scale: 1.0, mobile: false }).expect("open"))
        .collect();
    seen.wait_loads(n as u32);
    for &f in &frames {
        seen.settle(f);
    }
    (engine, frames, file)
}

fn target(engine: &Engine, f: FrameId, path: &[u32]) -> Target {
    Target::locate(engine, f, path, None).expect("locate")
}

fn style(engine: &Engine, f: FrameId, js: &str) -> String {
    engine.eval(f, js.into()).unwrap()
}

#[test]
fn applies_undoes_and_coalesces() {
    let seen = Seen::default();
    let (engine, frames, _) = open(&seen, 2);
    let mut s = EditSession::new(frames.clone());
    let t = target(&engine, frames[0], &[1, 0]);
    assert_eq!((t.tag.as_str(), t.id.as_str()), ("div", "c1"));
    let start: Vec<u64> = frames.iter().map(|&f| seen.settle(f)).collect();

    let bg = |v: &str| EditIntent::SetStyle { target: t.clone(), property: "background-color".into(), value: v.into() };
    let r = s.apply(&engine, vec![bg("rgb(255, 0, 0)")], false).unwrap();
    assert_eq!(r.frames.iter().map(|x| x.1).collect::<Vec<_>>(), [1, 1], "applied in both frames: {r:?}");
    for (i, &f) in frames.iter().enumerate() {
        assert_ne!(seen.settle(f), start[i]);
        assert_eq!(style(&engine, f, "document.getElementById('c1').style.backgroundColor"), "\"rgb(255, 0, 0)\"");
    }
    // A scrub: three more values for the same key are one step.
    for v in ["rgb(250, 0, 0)", "rgb(240, 0, 0)", "rgb(0, 0, 255)"] {
        s.apply(&engine, vec![bg(v)], true).unwrap();
    }
    let p = s.pending();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].new, "rgb(0, 0, 255)");
    assert_eq!(p[0].old.as_deref(), Some("rgb(51, 102, 153)"), "old is the computed value before the first edit");
    s.apply(&engine, vec![EditIntent::SetStyle { target: t.clone(), property: "border-radius".into(), value: "20px".into() }], false).unwrap();
    s.apply(&engine, vec![EditIntent::SetClass { target: t.clone(), add: vec!["extra".into()], remove: vec![] }, EditIntent::SetText { target: target(&engine, frames[0], &[1, 0, 0]), text: "Hello".into() }], false).unwrap();
    assert_eq!(s.pending().len(), 4);

    // Undo: text+class (one step), radius, then the whole scrub (one step).
    s.undo(&engine).unwrap();
    assert_eq!(s.pending().len(), 2);
    assert_eq!(style(&engine, frames[1], "document.querySelector('h1').textContent"), "\"Title\"");
    assert_eq!(style(&engine, frames[1], "document.getElementById('c1').className"), "\"card\"");
    s.undo(&engine).unwrap();
    s.undo(&engine).unwrap();
    assert!(s.pending().is_empty(), "three undos undo four edits of the scrub plus two steps");
    assert!(!s.can_undo());
    for (i, &f) in frames.iter().enumerate() {
        assert_eq!(seen.settle(f), start[i], "pixels back to the start");
        assert_eq!(style(&engine, f, "document.getElementById('c1').getAttribute('style')"), "null");
    }
    // Redo brings the scrub back at its last value.
    s.redo(&engine).unwrap();
    assert_eq!(style(&engine, frames[0], "document.getElementById('c1').style.backgroundColor"), "\"rgb(0, 0, 255)\"");
    // Revert one change; clear the rest.
    let id = s.pending()[0].id;
    s.revert(&engine, id).unwrap();
    assert!(s.pending().is_empty());
    s.undo(&engine).unwrap();
    assert_eq!(s.pending().len(), 1);
    s.clear(&engine).unwrap();
    assert!(s.pending().is_empty() && !s.can_undo() && !s.can_redo());
    assert_eq!(style(&engine, frames[0], "document.getElementById('c1').getAttribute('style')"), "null");
}

#[test]
fn survives_a_reload_and_a_replaced_element() {
    let seen = Seen::default();
    let (engine, frames, file) = open(&seen, 1);
    let f = frames[0];
    let mut s = EditSession::new(frames.clone());
    let t = target(&engine, f, &[1, 0]);
    s.apply(&engine, vec![EditIntent::SetStyle { target: t, property: "opacity".into(), value: "0.5".into() }], false).unwrap();
    let _ = s.maintain(&engine);
    assert!(s.maintain(&engine).is_empty(), "nothing lost yet");

    // HMR: the card is replaced by a copy (same locator, new node).
    engine.eval(f, "(function(){const o=document.getElementById('c1');const n=o.cloneNode(true);n.removeAttribute('style');o.replaceWith(n)})()".into()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let lost = s.maintain(&engine);
    assert_eq!(lost, vec![f], "a replaced element is noticed");
    s.reapply(&engine, &lost).unwrap();
    assert_eq!(style(&engine, f, "document.getElementById('c1').style.opacity"), "\"0.5\"");
    assert!(s.maintain(&engine).is_empty());

    // Reload.
    engine.navigate(f, format!("file://{}", file.display()));
    seen.wait_loads(2);
    seen.settle(f);
    assert_eq!(style(&engine, f, "document.getElementById('c1').style.opacity"), "\"\"");
    let lost = s.maintain(&engine);
    assert_eq!(lost, vec![f], "a reloaded page lost its overrides");
    s.reapply(&engine, &lost).unwrap();
    assert_eq!(style(&engine, f, "document.getElementById('c1').style.opacity"), "\"0.5\"");
}

#[test]
fn reads_and_edits_tokens() {
    let seen = Seen::default();
    let (engine, frames, _) = open(&seen, 2);
    let mut s = EditSession::new(frames.clone());
    let tokens = s.tokens(&engine, frames[0]).unwrap();
    let get = |n: &str| tokens.iter().find(|t| t.name == n).unwrap_or_else(|| panic!("no {n}: {tokens:?}")).clone();
    let brand = get("--brand");
    assert_eq!(brand.group, "Colors");
    assert_eq!(brand.value, "#336699");
    assert_eq!(brand.dark.as_deref(), Some("#99ccff"));
    assert_eq!(brand.usage, 1);
    assert_eq!(brand.resolved.as_deref(), Some("rgb(51, 102, 153)"));
    assert_eq!(brand.file.as_deref(), Some("/tmp/edit-fixture/app.css"));
    assert_eq!(get("--radius-md").group, "Radius");
    assert_eq!(get("--space-2").group, "Spacing");
    assert_eq!(get("--font-sans").group, "Typography");
    assert_eq!(get("--shadow-lg").group, "Effects");
    assert_eq!(get("--radius-md").resolved.as_deref(), Some("8px"));

    let before: Vec<u64> = frames.iter().map(|&f| seen.settle(f)).collect();
    s.apply(&engine, vec![EditIntent::SetToken { name: "--brand".into(), value: "#cc3300".into(), scope: Scope::Both }], false).unwrap();
    for (i, &f) in frames.iter().enumerate() {
        assert_ne!(seen.settle(f), before[i], "the card repaints in frame {i}");
    }
    let t = s.tokens(&engine, frames[1]).unwrap();
    let b = t.iter().find(|t| t.name == "--brand").unwrap();
    assert_eq!(b.resolved.as_deref(), Some("rgb(204, 51, 0)"));
    assert_eq!(b.changed, Some(("#336699".to_string(), "#cc3300".to_string())));
    s.undo(&engine).unwrap();
    for (i, &f) in frames.iter().enumerate() {
        assert_eq!(seen.settle(f), before[i]);
    }
    // A dark-only edit changes nothing in a light frame, and shows when the frame goes dark.
    s.dark_strategy(&engine, frames[0]);
    s.apply(&engine, vec![EditIntent::SetToken { name: "--brand".into(), value: "#00ff00".into(), scope: Scope::Dark }], false).unwrap();
    assert_eq!(seen.settle(frames[0]), before[0], "light frame unchanged by a dark token");
    s.set_dark(&engine, frames[0], Some(true));
    let dark_edited = seen.settle(frames[0]);
    s.undo(&engine).unwrap();
    assert_ne!(seen.settle(frames[0]), dark_edited, "the dark token showed in the dark frame");
}

#[test]
fn forces_states_and_dark_per_frame() {
    let seen = Seen::default();
    let (engine, frames, _) = open(&seen, 2);
    let mut s = EditSession::new(frames.clone());
    let base: Vec<u64> = frames.iter().map(|&f| seen.settle(f)).collect();
    let card = vec![1, 0];
    for (state, what) in [(Forced::Hover, ":hover"), (Forced::Active, ":active"), (Forced::FocusVisible, ":focus-visible"), (Forced::Focus, ":focus")] {
        assert!(s.force_state(&engine, frames[0], card.clone(), state), "{state:?}");
        let on = style(&engine, frames[0], &format!("document.getElementById('c1').matches('{what}')"));
        assert_eq!(on, "true", "{what} matches while forced");
        if state != Forced::Focus {
            assert_ne!(seen.settle(frames[0]), base[0], "{what} paints differently");
        }
        assert_eq!(seen.settle(frames[1]), base[1], "the other frame is untouched");
        s.force_state(&engine, frames[0], card.clone(), Forced::None);
        assert_eq!(style(&engine, frames[0], &format!("document.getElementById('c1').matches('{what}')")), "false", "{what} released");
    }
    assert_eq!(seen.settle(frames[0]), base[0]);
    let strategy = s.dark_strategy(&engine, frames[0]);
    assert!(strategy.class && strategy.media, "{strategy:?}");
    s.set_dark(&engine, frames[1], Some(true));
    assert_ne!(seen.settle(frames[1]), base[1]);
    assert_eq!(seen.settle(frames[0]), base[0], "only the forced frame changed");
    assert_eq!(style(&engine, frames[1], "matchMedia('(prefers-color-scheme: dark)').matches"), "true");
    assert_eq!(style(&engine, frames[1], "document.documentElement.classList.contains('dark')"), "true");
    assert_eq!(style(&engine, frames[0], "matchMedia('(prefers-color-scheme: dark)').matches"), "false");
    s.set_dark(&engine, frames[1], None);
    assert_eq!(seen.settle(frames[1]), base[1]);
    // Before and After.
    let t = target(&engine, frames[0], &[1, 0]);
    s.apply(&engine, vec![EditIntent::SetStyle { target: t, property: "background-color".into(), value: "red".into() }], false).unwrap();
    let after = seen.settle(frames[0]);
    s.set_view(&engine, View::Before).unwrap();
    assert_eq!(seen.settle(frames[0]), base[0]);
    s.set_view(&engine, View::After).unwrap();
    assert_eq!(seen.settle(frames[0]), after);
}

#[test]
fn intents_serialize_for_write_back() {
    let t = Target { path: vec![1, 0], tag: "div".into(), id: "c1".into(), classes: vec!["card".into()], data_src: Some("src/a.tsx:3:5".into()), source: None, text: String::new() };
    let i = EditIntent::SetToken { name: "--brand".into(), value: "#fff".into(), scope: Scope::Dark };
    assert_eq!(serde_json::to_string(&i).unwrap(), r##"{"type":"set_token","name":"--brand","value":"#fff","scope":"dark"}"##);
    let j = serde_json::to_string(&EditIntent::SetClass { target: t, add: vec!["a".into()], remove: vec![] }).unwrap();
    assert!(j.starts_with(r#"{"type":"set_class","target":{"path":[1,0],"tag":"div""#));
    let back: EditIntent = serde_json::from_str(&j).unwrap();
    assert!(matches!(back, EditIntent::SetClass { .. }));
}
