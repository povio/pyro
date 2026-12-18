//! End to end on a plain HTML + CSS site: a temp site served by a simple static server (no HMR,
//! no reload) on a free port, opened in the in-process engine. Style, text, token and structure
//! edits are previewed live, written back in one Save (the shared `.card` rule is answered with
//! "only this one"), the frames are reloaded by Studio, and the page that comes back must show what
//! the live preview showed. A second test does the same style edit on a Vite vanilla project when
//! `bunx` and a node_modules with vite are around. Skipped, with the reason printed, otherwise.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::edit::{Change, EditIntent, EditSession, NodeSpec, Scope, Target};
use pyro_studio::engine::{Engine, FrameId, FrameSpec, FrameUpdate, Sink};
use pyro_studio::inspect;
use pyro_studio::writeback::{self, roundtrip, Choice, Options, RefusalKind};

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

const INDEX: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Studio site</title>
  <link rel="stylesheet" href="styles.css">
</head>
<body>
  <nav id="nav">
    <a href="/">Home</a>
    <a href="/about">About</a>
  </nav>
  <h1 id="title">Welcome</h1>
  <section class="grid">
    <article class="card" id="c1">
      <h2>One</h2>
    </article>
    <article class="card" id="c2">
      <h2>Two</h2>
    </article>
    <article class="card" id="c3">
      <h2>Three</h2>
    </article>
  </section>
  <form id="f">
    <input id="email" type="email" placeholder="Email">
    <button id="send" class="btn">Send</button>
  </form>
  <div id="made"></div>
  <script>document.getElementById('made').innerHTML = '<span id="js">by script</span>'</script>
</body>
</html>
"#;

const STYLES: &str = r#":root {
  --color-brand: #336699;
  --radius: 8px;
}

body {
  margin: 0;
  font-family: system-ui, sans-serif;
}

.grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 16px;
}

.card {
  padding: 12px;
  background: white;
  border-radius: var(--radius);
}

.btn {
  background: var(--color-brand);
  color: white;
}
"#;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A static file server: no reload, no cache headers, nothing but the files.
fn serve(dir: PathBuf) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let dir = dir.clone();
            std::thread::spawn(move || handle(s, &dir));
        }
    });
    port
}

fn handle(mut s: TcpStream, dir: &Path) {
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]).to_string();
    let path = req.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
    let rel = path.trim_start_matches('/');
    let file = if rel.is_empty() { dir.join("index.html") } else { dir.join(rel) };
    match std::fs::read(&file) {
        Ok(body) if file.is_file() => {
            let ty = match file.extension().and_then(|e| e.to_str()) {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css",
                Some("js") => "text/javascript",
                _ => "application/octet-stream",
            };
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        }
        _ => {
            let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGTERM);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn js(e: &Engine, f: FrameId, s: &str) -> String {
    e.eval(f, s.into()).unwrap()
}

fn wait_for(e: &Engine, f: FrameId, cond: &str, what: &str) {
    let t = Instant::now();
    while js(e, f, cond) != "true" {
        assert!(t.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(150));
    }
    std::thread::sleep(Duration::from_millis(300));
}

fn path_of(e: &Engine, f: FrameId, id: &str) -> Vec<u32> {
    serde_json::from_str(&js(e, f, &format!("(function(){{let n=document.getElementById('{id}'),p=[];while(n&&n!==document.documentElement){{p.unshift([...n.parentNode.children].indexOf(n));n=n.parentNode}}return p}})()"))).unwrap()
}

/// A target the way the canvas makes it: the inspector's source and the live locator.
fn target(e: &Engine, f: FrameId, id: &str) -> Target {
    let path = path_of(e, f, id);
    let src = inspect::inspect(e, f, &path).ok().and_then(|i| i.component.source);
    Target::locate(e, f, &path, src).unwrap()
}

/// What the page shows that this test changes.
fn snapshot(e: &Engine, f: FrameId) -> serde_json::Value {
    let v = js(
        e,
        f,
        r#"(function(){const g=id=>document.getElementById(id);const c=getComputedStyle(g('c2')||document.body);
return {padding:c.paddingTop+' '+c.paddingLeft,background:c.backgroundColor,title:g('title').textContent.trim(),
brand:getComputedStyle(document.documentElement).getPropertyValue('--color-brand').trim(),
send:getComputedStyle(g('send')||document.body).backgroundColor,
cards:[...document.querySelectorAll('article')].map(a=>a.id),
form:[...(g('f')?g('f').children:[])].map(x=>x.tagName.toLowerCase()+(x.textContent.trim()?':'+x.textContent.trim():'')),
c1padding:getComputedStyle(g('c1')||document.body).paddingTop,c3:!!g('c3')}})()"#,
    );
    serde_json::from_str(&v).unwrap()
}

fn open(e: &Engine, url: String, ready: &str) -> FrameId {
    let f = e.open(FrameSpec { url, width: 900, height: 700, scale: 1.0, mobile: false }).expect("open");
    wait_for(e, f, ready, "the page did not render");
    f
}

/// The whole story on one site: returns (diffs printed, plan).
fn run_story(e: &Engine, f: FrameId, root: &Path, style_file: &str) {
    // Inspector: source of an element in the served .html, and of one a script made.
    let c2 = inspect::inspect(e, f, &path_of(e, f, "c2")).unwrap();
    let src = c2.component.source.clone().expect("the inspector maps a plain-HTML element to its file");
    println!("source of #c2: {}:{}:{}", src.file, src.line, src.column);
    let want_line = INDEX.lines().position(|l| l.contains("id=\"c2\"")).unwrap() as u32 + 1;
    assert_eq!((src.line, src.column), (want_line, 5), "{src:?}");
    assert!(src.file.ends_with("index.html"), "{src:?}");
    let by_script = inspect::inspect(e, f, &path_of(e, f, "js")).unwrap();
    assert!(by_script.component.source.is_none(), "a script-made element has no source");
    println!("source of #js: none ({})", by_script.component.source_note.clone().unwrap_or_default());
    assert!(by_script.component.source_note.as_deref().is_some_and(|n| n.contains("script")));
    // Cascade: `.card` wins padding for #c2, nothing is overridden.
    let pad = c2.rules.iter().find(|r| r.selector == ".card").expect(".card matched");
    println!("matched .card: spec {:?} order {} overridden? {:?}", pad.specificity, pad.order, pad.declarations.iter().map(|d| (d.name.clone(), d.overridden)).collect::<Vec<_>>());
    assert_eq!(pad.specificity, (0, 1, 0));
    assert!(pad.declarations.iter().all(|d| !d.overridden));

    let session = Mutex::new(EditSession::new(vec![f]));
    let apply = |i: EditIntent| {
        session.lock().unwrap().apply(e, vec![i], false).unwrap();
    };
    apply(EditIntent::SetStyle { target: target(e, f, "c2"), property: "padding".into(), value: "30px".into() });
    apply(EditIntent::SetStyle { target: target(e, f, "c2"), property: "background-color".into(), value: "#eeeeff".into() });
    apply(EditIntent::SetText { target: target(e, f, "title"), text: "Hello, studio".into() });
    apply(EditIntent::SetToken { name: "--color-brand".into(), value: "#ff0066".into(), scope: Scope::Both });
    apply(EditIntent::Insert { parent: target(e, f, "f"), index: 1, node: NodeSpec::element("button", "", "Cancel"), before: Some(target(e, f, "send")) });
    apply(EditIntent::Reorder { target: target(e, f, "c2"), index: 0, before: Some(target(e, f, "c1")) });
    apply(EditIntent::Delete { target: target(e, f, "c3") });
    let preview = snapshot(e, f);
    println!("live preview: {preview}");
    assert_eq!(preview["cards"], serde_json::json!(["c2", "c1"]));

    // Plan: the shared rule is a choice; answer "only this one" for the two style changes.
    let changes: Vec<Change> = session.lock().unwrap().pending();
    let first = writeback::plan(&changes, root, &Options::default());
    for r in &first.refusals {
        println!("REFUSED {} ({:?}): {}", r.change, r.kind, r.reason);
    }
    assert!(first.refusals.iter().all(|r| r.kind == RefusalKind::Shared) && first.refusals.len() == 2, "{:?}", first.refusals);
    let mut opts = Options::default();
    for r in &first.refusals {
        opts.choices.insert(r.change, Choice::Instance(r.choices[0].clone()));
    }
    let plan = writeback::plan(&changes, root, &opts);
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    for d in plan.preview() {
        println!("{}", d.diff);
    }

    let out = roundtrip::apply(&session, e, root, &opts, Duration::from_secs(40));
    println!("written: {:?}; formatter: {:?}; reloaded: {}; error: {:?}", out.written.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), out.format.tool, out.hmr, out.error);
    for v in &out.verified {
        println!("verified {}: {} (expected {:?}, actual {:?})", v.change, v.ok, v.expected, v.actual);
    }
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(out.hmr, "the page took the files");
    assert!(out.kept.is_empty(), "everything verified: kept {:?}", out.kept);

    wait_for(e, f, "!!document.getElementById('c2')", "the page after the write");
    let after = snapshot(e, f);
    println!("page after the write: {after}");
    assert_eq!(after, preview, "the written page shows what the preview showed");
    // Neighbours are untouched.
    assert_eq!(after["c1padding"], "12px");
    let css = std::fs::read_to_string(root.join(style_file)).unwrap();
    let html = std::fs::read_to_string(root.join("index.html")).unwrap();
    println!("--- {style_file} after ---\n{css}--- index.html after ---\n{html}");
    assert!(css.contains("padding: 30px;"));
    assert!(css.contains("--color-brand: #ff0066;"));
    assert!(html.contains("<h1 id=\"title\">Hello, studio</h1>"));
    assert!(html.contains("<button>Cancel</button>"));
    assert!(!html.contains("id=\"c3\""));
    let (ci1, ci2) = (html.find("id=\"c1\"").unwrap(), html.find("id=\"c2\"").unwrap());
    assert!(ci2 < ci1, "c2 now comes first");
}

#[test]
fn plain_site_on_a_static_server_round_trips_with_a_reload() {
    let root = std::env::temp_dir().join(format!("pyro-htmlcss-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.html"), INDEX).unwrap();
    std::fs::write(root.join("styles.css"), STYLES).unwrap();
    let root = root.canonicalize().unwrap();
    let port = serve(root.clone());
    let st = writeback::detect::detect(&root);
    println!("stack: {}", st.summary());
    assert_eq!(st.summary(), "HTML and CSS, static files");

    let engine = Engine::start(Box::new(Loaded::default())).expect("engine");
    let f = open(&engine, format!("http://127.0.0.1:{port}/"), "!!document.getElementById('js')");
    run_story(&engine, f, &root, "styles.css");
    let _ = std::fs::remove_dir_all(&root);
}

const VITE_INDEX: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Vite vanilla</title>
</head>
<body>
  <nav id="nav">
    <a href="/">Home</a>
  </nav>
  <h1 id="title">Welcome</h1>
  <section class="grid">
    <article class="card" id="c1">
      <h2>One</h2>
    </article>
    <article class="card" id="c2">
      <h2>Two</h2>
    </article>
  </section>
  <script type="module" src="/main.js"></script>
</body>
</html>
"#;

#[test]
fn vite_vanilla_style_edit_reaches_the_page() {
    if !have("bun") || !have("bunx") {
        eprintln!("SKIPPED html_css_e2e (vite): bun/bunx not found on PATH");
        return;
    }
    let ready = Path::new("/tmp/pyro-wt-app/node_modules");
    if !ready.join("vite").exists() {
        eprintln!("SKIPPED html_css_e2e (vite): no node_modules with vite at {}", ready.display());
        return;
    }
    let root = std::env::temp_dir().join(format!("pyro-htmlcss-vite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("package.json"), r#"{"name":"vv","private":true,"type":"module","scripts":{"dev":"vite"},"devDependencies":{"vite":"*"}}"#).unwrap();
    std::fs::write(root.join("index.html"), VITE_INDEX).unwrap();
    std::fs::write(root.join("main.js"), "import './style.css';\n").unwrap();
    std::fs::write(root.join("style.css"), STYLES).unwrap();
    if !Command::new("cp").arg("-cR").arg(ready).arg(root.join("node_modules")).status().is_ok_and(|s| s.success()) {
        eprintln!("SKIPPED html_css_e2e (vite): could not clone node_modules");
        return;
    }
    let root = root.canonicalize().unwrap();
    let st = writeback::detect::detect(&root);
    println!("stack: {}", st.summary());
    assert_eq!(st.summary(), "HTML and CSS, Vite");

    let port = free_port();
    let mut cmd = Command::new("bunx");
    cmd.args(["--bun", "vite", "--port", &port.to_string(), "--strictPort", "--host", "127.0.0.1"]).current_dir(&root).stdout(Stdio::null()).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let _server = Server(cmd.spawn().expect("start vite"));
    let up = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(up.elapsed() < Duration::from_secs(60), "vite did not start");
        std::thread::sleep(Duration::from_millis(200));
    }
    let engine = Engine::start(Box::new(Loaded::default())).expect("engine");
    let f = open(&engine, format!("http://127.0.0.1:{port}/"), "!!document.getElementById('c2')");
    // Vite's served HTML has its client script injected: the inspector must still find the line of the file.
    let c2 = inspect::inspect(&engine, f, &path_of(&engine, f, "c2")).unwrap();
    let src = c2.component.source.clone().expect("source in a Vite page");
    let want = VITE_INDEX.lines().position(|l| l.contains("id=\"c2\"")).unwrap() as u32 + 1;
    println!("vite source of #c2: {}:{}:{}", src.file, src.line, src.column);
    assert_eq!((src.line, src.column), (want, 5));
    let card = c2.rules.iter().find(|r| r.selector == ".card").expect(".card");
    println!("vite rule .card: file {:?} line {:?}", card.file, card.line);

    let session = Mutex::new(EditSession::new(vec![f]));
    session.lock().unwrap().apply(&engine, vec![EditIntent::SetStyle { target: target(&engine, f, "c2"), property: "padding".into(), value: "30px".into() }], false).unwrap();
    session.lock().unwrap().apply(&engine, vec![EditIntent::SetStyle { target: target(&engine, f, "c2"), property: "background-color".into(), value: "#eeeeff".into() }], false).unwrap();
    let before = snapshot(&engine, f);
    let changes = session.lock().unwrap().pending();
    let first = writeback::plan(&changes, &root, &Options::default());
    assert!(first.refusals.iter().all(|r| r.kind == RefusalKind::Shared) && first.refusals.len() == 2, "{:?}", first.refusals);
    let mut opts = Options::default();
    for r in &first.refusals {
        opts.choices.insert(r.change, Choice::Instance(r.choices[0].clone()));
    }
    let plan = writeback::plan(&changes, &root, &opts);
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    for d in plan.preview() {
        println!("{}", d.diff);
    }
    let out = roundtrip::apply(&session, &engine, &root, &opts, Duration::from_secs(40));
    println!("written: {:?}; reached the page: {}; kept: {:?}; error: {:?}", out.written.len(), out.hmr, out.kept, out.error);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(out.kept.is_empty(), "{:?}", out.verified);
    std::thread::sleep(Duration::from_millis(800));
    let after = snapshot(&engine, f);
    println!("vite before {before}\nvite after  {after}");
    assert_eq!(after["padding"], before["padding"]);
    assert_eq!(after["background"], before["background"]);
    assert_eq!(after["c1padding"], "12px");
    let _ = (NodeSpec::element("a", "", ""),);
    let _ = std::fs::remove_dir_all(&root);
}
