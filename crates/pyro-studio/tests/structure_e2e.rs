//! End to end: a temporary Vite + React 19 + Tailwind 4 app (a copy of the write-back fixture),
//! its dev server on a free port, the in-process engine on it. Structure edits are previewed on
//! the live page, written back in one Save, and after HMR the page must show the same structure
//! the preview showed, with no Vite error overlay. Skipped (with the reason printed) when `bun`
//! or `bunx` is missing or the dependencies cannot be installed.
#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::edit::{EditIntent, EditSession, NodeSpec, Target};
use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::inspect;
use pyro_studio::palette::PaletteCache;
use pyro_studio::writeback::{roundtrip, Options};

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

const APP: &str = r#"import { useState } from "react";

export default function App() {
  const title = "Dashboard";
  return (
    <main className="min-h-screen bg-white p-4">
      <h1 id="title" className="text-2xl font-bold">
        {title}
      </h1>
      <div id="row" className="flex gap-2">
        <span id="a" className="rounded bg-blue-200 px-2">
          A
        </span>
        <span id="b" className="rounded bg-blue-200 px-2">
          B
        </span>
      </div>
      <section id="cards" className="mt-4 flex gap-4">
        <div id="card1" className="rounded border p-3">
          One
        </div>
        <div id="card2" className="rounded border p-3">
          Two
        </div>
      </section>
      <div id="paras" className="mt-4">
        <p id="p1">first</p>
        <p id="p2">second</p>
        <p id="p3">third</p>
      </div>
      <div id="tools" className="mt-4">
        <b id="t1">{title}</b>
        <i id="t2"> tools</i>
      </div>
    </main>
  );
}
"#;

const BADGE: &str = r#"export function Badge({ label }: { label: string }) {
  return <span id="badge" className="rounded bg-green-200 px-2">{label}</span>;
}
"#;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        // The whole process group: bunx starts vite as a child.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGTERM);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, name) = (e.path(), e.file_name());
        if name == "node_modules" {
            continue;
        }
        if p.is_dir() {
            copy_dir(&p, &to.join(&name));
        } else {
            std::fs::copy(&p, to.join(&name)).unwrap();
        }
    }
}

fn js(e: &Engine, f: FrameId, s: &str) -> String {
    e.eval(f, s.into()).unwrap()
}

fn path_of(e: &Engine, f: FrameId, id: &str) -> Vec<u32> {
    serde_json::from_str(&js(e, f, &format!("(function(){{let n=document.getElementById('{id}'),p=[];while(n&&n!==document.documentElement){{p.unshift([...n.parentNode.children].indexOf(n));n=n.parentNode}}return p}})()"))).unwrap()
}

/// A target with the inspector's source (exact in a stock Vite app).
fn target(e: &Engine, f: FrameId, id: &str) -> Target {
    let path = path_of(e, f, id);
    let src = inspect::inspect(e, f, &path).ok().and_then(|i| i.component.source);
    Target::locate(e, f, &path, src).unwrap()
}

fn tree(e: &Engine, f: FrameId) -> String {
    e.query(f, roundtrip::TREE_JS.to_string()).unwrap()
}

fn compact(tree_json: &str) -> String {
    fn w(v: &serde_json::Value) -> String {
        let a = v.as_array().unwrap();
        let tag = a[0].as_str().unwrap();
        if tag == "*" {
            return "<*>".into();
        }
        let kids: Vec<String> = a[2].as_array().unwrap().iter().map(w).collect();
        let t = a[1].as_str().unwrap();
        format!("{tag}{}{}", if t.is_empty() { String::new() } else { format!("\"{t}\"") }, if kids.is_empty() { String::new() } else { format!("[{}]", kids.join(" ")) })
    }
    w(&serde_json::from_str(tree_json).unwrap())
}

#[test]
fn structure_edits_round_trip_through_vite_hmr() {
    if !have("bun") || !have("bunx") {
        eprintln!("SKIPPED structure_e2e: bun/bunx not found on PATH");
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/studio-mac/testdata/writeback-app");
    if !fixture.exists() {
        eprintln!("SKIPPED structure_e2e: {} is missing", fixture.display());
        return;
    }
    let root = std::env::temp_dir().join(format!("pyro-structure-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    copy_dir(&fixture, &root);
    std::fs::create_dir_all(root.join("src/components")).unwrap();
    std::fs::write(root.join("src/App.tsx"), APP).unwrap();
    std::fs::write(root.join("src/components/Badge.tsx"), BADGE).unwrap();
    // Dependencies: clone a ready node_modules when one is around (APFS copy-on-write), else install.
    let ready = Path::new("/tmp/pyro-wt-app/node_modules");
    let installed = if ready.exists() {
        Command::new("cp").arg("-cR").arg(ready).arg(root.join("node_modules")).status().is_ok_and(|s| s.success())
    } else {
        false
    } || Command::new("bun").arg("install").current_dir(&root).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !installed || !root.join("node_modules/vite").exists() {
        eprintln!("SKIPPED structure_e2e: could not install the fixture's dependencies");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let root = root.canonicalize().unwrap();

    let port = free_port();
    let mut cmd = Command::new("bunx");
    cmd.args(["--bun", "vite", "--port", &port.to_string(), "--strictPort", "--host", "127.0.0.1"]).current_dir(&root).stdout(Stdio::null()).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let _server = Server(cmd.spawn().expect("start vite"));
    let up = Instant::now();
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(up.elapsed() < Duration::from_secs(60), "the dev server did not start");
        std::thread::sleep(Duration::from_millis(200));
    }

    let loaded = Loaded::default();
    let engine = Engine::start(Box::new(loaded.clone())).expect("engine");
    let f = engine.open(FrameSpec { url: format!("http://127.0.0.1:{port}/"), width: 900, height: 700, scale: 1.0, mobile: false }).expect("open");
    let t = Instant::now();
    while js(&engine, f, "!!document.getElementById('row')") != "true" {
        assert!(t.elapsed() < Duration::from_secs(60), "the app did not render");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(500));
    let before_tree = compact(&tree(&engine, f));
    println!("page before:\n  {before_tree}");

    let session = Mutex::new(EditSession::new(vec![f]));
    let apply = |intents: Vec<EditIntent>| {
        session.lock().unwrap().apply(&engine, intents, false).unwrap();
    };

    // The palette of the project: Badge, with its required prop filled.
    let palette = PaletteCache::new().scan(&root);
    let badge = palette.components.iter().find(|c| c.name == "Badge").expect("Badge in the palette");
    println!("palette: {} component(s); Badge props {:?}", palette.components.len(), badge.props);

    // 1. a <button> into the flex row at index 1.
    apply(vec![EditIntent::Insert { parent: target(&engine, f, "row"), index: 1, node: NodeSpec::element("button", "rounded bg-neutral-900 px-3 text-white", "Click"), before: Some(target(&engine, f, "b")) }]);
    // 2. swap the two cards: card2 to index 0 (before card1).
    apply(vec![EditIntent::Reorder { target: target(&engine, f, "card2"), index: 0, before: Some(target(&engine, f, "card1")) }]);
    // 3. wrap two paragraphs in a div.
    apply(vec![EditIntent::Wrap { targets: vec![target(&engine, f, "p1"), target(&engine, f, "p2")], wrapper: NodeSpec::element("div", "rounded bg-neutral-100 p-2", "") }]);
    // 4. delete the third.
    apply(vec![EditIntent::Delete { target: target(&engine, f, "p3") }]);
    // 5. an existing component from the palette, at the start of #tools.
    apply(vec![EditIntent::Insert { parent: target(&engine, f, "tools"), index: 0, node: badge.spec(), before: Some(target(&engine, f, "t1")) }]);
    // 6. extract the two tools into a component.
    apply(vec![EditIntent::ExtractComponent { targets: vec![target(&engine, f, "t1"), target(&engine, f, "t2")], name: "Tools".into(), file: None }]);

    let preview_tree = tree(&engine, f);
    println!("preview:\n  {}", compact(&preview_tree));
    assert_eq!(session.lock().unwrap().pending().len(), 6);

    // Save: plan, write, wait for HMR, compare.
    let plan = pyro_studio::writeback::plan(&session.lock().unwrap().pending(), &root, &Options::default());
    for r in &plan.refusals {
        println!("REFUSED {}: {}", r.change, r.reason);
    }
    assert!(plan.refusals.is_empty(), "nothing is refused: {:?}", plan.refusals);
    for d in plan.preview() {
        println!("{}", d.diff);
    }
    let out = roundtrip::apply(&session, &engine, &root, &Options::default(), Duration::from_secs(40));
    println!("written: {:?}; formatter: {:?}; hmr: {}; error: {:?}", out.written, out.format.tool, out.hmr, out.error);
    for v in &out.verified {
        println!("verified {}: {}", v.change, v.ok);
    }
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(out.hmr, "HMR reached the page");
    assert!(out.kept.is_empty(), "every change verified: kept {:?}; {:?}", out.kept, out.verified);

    std::thread::sleep(Duration::from_millis(800));
    let after_tree = compact(&tree(&engine, f));
    println!("page after HMR:\n  {after_tree}");
    // Same structure as the preview (the component placeholder stands for the real Badge).
    assert!(roundtrip::tree_matches(&preview_tree, &tree(&engine, f)), "after HMR the DOM matches the preview");
    assert!(after_tree.contains("<span#badge") || after_tree.contains("span\"label\""), "the real Badge rendered: {after_tree}");
    assert_eq!(js(&engine, f, "!!document.querySelector('vite-error-overlay')"), "false", "no Vite error overlay");
    assert_eq!(js(&engine, f, "document.querySelectorAll('[data-pyro-preview],[data-pyro-placeholder]').length"), "0", "no preview left behind");

    // The source after the Save.
    let app = std::fs::read_to_string(root.join("src/App.tsx")).unwrap();
    println!("--- App.tsx after ---\n{app}");
    assert!(app.contains("import { Badge } from \"./components/Badge\";"));
    assert!(app.contains("function Tools("));
    let _ = HashMap::<u8, u8>::new();
    let _ = std::fs::remove_dir_all(&root);
}
