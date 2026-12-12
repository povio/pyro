//! States end to end: a small app served from a temporary folder, States stored in a
//! worktree, built as fork profiles of a real `pyro serve --fork`, opened in frames.
//! Needs a built `pyro` binary (`cargo build --profile test-fast -p pyro`, or `PYRO_BIN`);
//! without one the test says so and passes.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::engine::{FrameId, FrameSpec, FrameUpdate, Mouse, Sink};
use pyro_studio::states::model::*;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states::{LiveFrame, Phase, StatesCore};

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Test app</title>
<style>
body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
@media (prefers-color-scheme: dark){body{background:#101820;color:#eee}}
#st{padding:8px;background:#def;margin:8px 0;color:#111}
#list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}
#b{padding:8px 16px;background:#ddd;border:0;color:#111}
#b:hover{background:rgb(255,0,0)}
dialog{padding:24px;background:#ffe;color:#111}
</style>
<h1>Pandas</h1>
<div id=st>loading</div>
<ul id=list></ul>
<form id=f onsubmit="return false"><input id=q placeholder="Search"> <label><input type=checkbox id=agree> Agree</label></form>
<button id=b>Hover me</button>
<dialog id=dlg><p>Hello dialog</p><button onclick="document.getElementById('dlg').close()">Close</button></dialog>
<div id=when></div>
<script>
fetch('/api/items').then(r=>{ if(!r.ok) throw new Error('error '+r.status); return r.json() }).then(items=>{
  document.getElementById('st').textContent = items.length+' items';
  document.getElementById('list').innerHTML = items.map(i=>'<li>'+i.name+'</li>').join('');
}).catch(e=>{ document.getElementById('st').textContent = String(e.message) });
document.getElementById('when').textContent = navigator.language + ' ' + new Date().getFullYear() + ' ls=' + (localStorage.getItem('theme')||'-') + ' ck=' + document.cookie;
</script>"#;

/// Serves `PAGE` at `/` and three items at `/api/items`; returns the origin.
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

#[derive(Default)]
struct Seen {
    frames: Vec<(Instant, FrameId, u64)>,
}

#[derive(Clone, Default)]
struct Collect(Arc<(Mutex<Seen>, Condvar)>);

fn hash(rgba: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for c in rgba.chunks_exact(8) {
        h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

impl Sink for Collect {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let mut s = self.0 .0.lock().unwrap();
        s.frames.push((Instant::now(), u.frame, hash(rgba)));
        self.0 .1.notify_all();
    }
    fn loaded(&self, _: FrameId, _: bool) {}
}

impl Collect {
    fn count(&self) -> usize {
        self.0 .0.lock().unwrap().frames.len()
    }
    fn wait_first(&self, from: usize, frame: FrameId) -> Instant {
        let end = Instant::now() + Duration::from_secs(20);
        let mut s = self.0 .0.lock().unwrap();
        loop {
            if let Some((t, _, _)) = s.frames[from..].iter().find(|(_, f, _)| *f == frame) {
                return *t;
            }
            let now = Instant::now();
            assert!(now < end, "no pixels for frame {frame}");
            s = self.0 .1.wait_timeout(s, end - now).unwrap().0;
        }
    }
    /// Waits until `frame` is quiet for 200 ms; the hash of its latest pixels.
    fn settled(&self, frame: FrameId) -> u64 {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let n = self.count();
            std::thread::sleep(Duration::from_millis(200));
            if self.count() == n || Instant::now() > end {
                break;
            }
        }
        let s = self.0 .0.lock().unwrap();
        s.frames.iter().rev().find(|(_, f, _)| *f == frame).map(|(_, _, h)| *h).expect("a frame")
    }
}

fn spec(w: u32, h: u32) -> FrameSpec {
    FrameSpec { url: String::new(), width: w, height: h, scale: 1.0, mobile: false }
}

fn mock(url: &str, respond: Respond) -> Mock {
    Mock { matcher: MockMatch { method: Some("GET".into()), url: url.into(), regex: false }, respond: Some(respond), ..Mock::default() }
}

fn text_of(f: &LiveFrame, id: &str) -> String {
    f.eval(&format!("document.getElementById('{id}').textContent")).unwrap().as_str().unwrap().to_owned()
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pyro-states-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn states_build_open_edit_and_reset() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary (cargo build --profile test-fast -p pyro, or set PYRO_BIN)");
        return;
    };
    eprintln!("using {}", bin.display());
    let origin = serve_app();
    let worktree = tmp("wt");
    let core = StatesCore::new(&worktree, Some(bin));
    core.set_app_url(Some(&format!("{origin}/")));

    // ── the States ──
    let mut home = core.create("Home", None).unwrap();
    home.route = Some("/".into());
    core.update(home).unwrap();
    let mut empty = core.create("Home, empty", Some("home")).unwrap();
    empty.network = vec![mock("/api/items", Respond { status: Some(200), json: Some(serde_json::json!([])), ..Respond::default() })];
    core.update(empty).unwrap();
    let mut error = core.create("Home, error", Some("home")).unwrap();
    error.network = vec![mock("/api/items", Respond { status: Some(500), body: Some("boom".into()), ..Respond::default() })];
    core.update(error).unwrap();
    let mut dark = core.create("Home, dark, form filled", Some("home")).unwrap();
    dark.environment.color_scheme = Some("dark".into());
    dark.environment.locale = Some("de-DE".into());
    dark.environment.frozen_clock = Some("2031-05-06T07:08:09Z".into());
    dark.storage.local_storage.insert("theme".into(), Some("dark".into()));
    dark.storage.cookies = vec![Cookie { name: "sid".into(), value: "abc".into(), ..Cookie::default() }];
    dark.ui.forms.insert("#q".into(), FormValue::Text("pandas".into()));
    dark.ui.forms.insert("#agree".into(), FormValue::Checked(true));
    dark.ui.dialogs = vec![DialogOpen { selector: "#dlg".into(), modal: true, open: true }];
    dark.ui.pseudo.insert("#b".into(), vec!["hover".into()]);
    core.update(dark).unwrap();
    let other = core.create("Standalone", None).unwrap();
    assert_eq!(other.base, None);

    // ── materialize ──
    let t = Instant::now();
    let statuses = core.materialize(None);
    eprintln!("materialize (cold, with the server): {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    for s in &statuses {
        eprintln!("  {:<28} {:?} {:>7.1} ms {}", s.id, s.phase, s.build_ms, s.message);
    }
    assert!(statuses.iter().all(|s| s.phase == Phase::Ready), "{statuses:?}");
    assert_eq!(statuses.len(), 5);

    // Nothing changed: nothing is built again.
    let again = core.materialize(None);
    assert!(again.iter().all(|s| s.cached && s.phase == Phase::Ready), "{again:?}");

    // ── open each State and read the page ──
    let sink = Collect::default();
    let mut pixels = Vec::new();
    for (i, id) in ["home", "home-empty", "home-error", "home-dark-form-filled"].iter().enumerate() {
        let frame = i as FrameId + 1;
        let before = sink.count();
        let f = core.open(id, spec(480, 360), frame, 0.0, Box::new(sink.clone())).unwrap();
        sink.wait_first(before, frame);
        let st = text_of(&f, "st");
        let h = sink.settled(frame);
        eprintln!("  {id:<26} #st = {st:?} pixels {h:016x}");
        match *id {
            "home" => assert_eq!(st, "2 items"),
            "home-empty" => assert_eq!(st, "0 items"),
            "home-error" => assert_eq!(st, "error 500"),
            _ => {
                assert_eq!(st, "2 items", "inherits the base's data");
                let q = |js: &str| f.eval(js).unwrap();
                assert_eq!(q("matchMedia('(prefers-color-scheme: dark)').matches"), true);
                assert_eq!(q("document.getElementById('q').value"), "pandas");
                assert_eq!(q("document.getElementById('agree').checked"), true);
                assert_eq!(q("document.getElementById('dlg').open"), true);
                let when = text_of(&f, "when");
                eprintln!("  environment, storage: {when:?}");
                assert!(when.starts_with("de-DE 2031"), "locale and clock: {when}");
                assert!(when.contains("ls=dark") && when.contains("sid=abc"), "storage: {when}");
                let bg = q("getComputedStyle(document.getElementById('b')).backgroundColor");
                assert_eq!(bg, "rgb(255, 0, 0)", "forced :hover");
            }
        }
        pixels.push(h);
        drop(f);
    }
    for i in 0..pixels.len() {
        for j in i + 1..pixels.len() {
            assert_ne!(pixels[i], pixels[j], "States {i} and {j} look the same");
        }
    }

    // ── edit the base: every State derived from it rebuilds, the standalone one does not ──
    let mut home = core.get("home").unwrap();
    home.network = vec![mock("/api/items", Respond { status: Some(200), json: Some(serde_json::json!([{"name":"a"},{"name":"b"},{"name":"c"}])), ..Respond::default() })];
    core.update(home).unwrap();
    let rebuilt = core.materialize(None);
    for s in &rebuilt {
        eprintln!("  after editing home: {:<26} cached={} {:?}", s.id, s.cached, s.phase);
        assert_eq!(s.phase, Phase::Ready);
        assert_eq!(s.cached, s.id == "standalone", "{}", s.id);
    }
    let sink2 = Collect::default();
    let f = core.open("home-dark-form-filled", spec(480, 360), 10, 0.0, Box::new(sink2.clone())).unwrap();
    sink2.wait_first(0, 10);
    assert_eq!(text_of(&f, "st"), "3 items", "a derived State follows its base");
    drop(f);
    let f = core.open("home-error", spec(480, 360), 11, 0.0, Box::new(sink2.clone())).unwrap();
    sink2.wait_first(0, 11);
    assert_eq!(text_of(&f, "st"), "error 500", "its own mock still wins");
    drop(f);

    // ── a failing step names itself ──
    let mut bad = core.create("Bad", Some("home")).unwrap();
    bad.steps = vec![Step::Click { target: Target { css: Some("#nope".into()), ..Target::default() } }];
    core.update(bad).unwrap();
    let s = core.materialize(Some(&["bad".to_string()])).into_iter().find(|s| s.id == "bad").unwrap();
    eprintln!("  failing State: {:?} part={} message={}", s.phase, s.part, s.message);
    assert_eq!(s.phase, Phase::Failed);
    assert_eq!(s.part, "steps");
    assert!(s.message.contains("click"), "{}", s.message);
    assert!(core.open("bad", spec(300, 300), 12, 0.0, Box::new(sink2.clone())).is_err());

    // ── Reset to state ──
    let sink3 = Collect::default();
    let before = sink3.count();
    let f = core.open("home", spec(480, 360), 20, 0.0, Box::new(sink3.clone())).unwrap();
    sink3.wait_first(before, 20);
    let at_open = sink3.settled(20);
    let center = f.eval("(() => { const r = document.getElementById('q').getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()").unwrap();
    let (x, y) = (center[0].as_f64().unwrap(), center[1].as_f64().unwrap());
    f.mouse(Mouse::Down, x, y, 0.0, 0.0).unwrap();
    f.mouse(Mouse::Up, x, y, 0.0, 0.0).unwrap();
    f.text("typed after open").unwrap();
    assert_eq!(f.eval("document.getElementById('q').value").unwrap(), "typed after open");
    let typed = sink3.settled(20);
    assert_ne!(typed, at_open, "typing changes the pixels");
    assert_eq!(f.interactions(), 3);
    let (before, t) = (sink3.count(), Instant::now());
    f.reset().unwrap();
    let first = sink3.wait_first(before, 20);
    eprintln!("  reset -> pixels: {:.1} ms", first.duration_since(t).as_secs_f64() * 1000.0);
    let after_reset = sink3.settled(20);
    assert_eq!(after_reset, at_open, "Reset to state gives the pixels of the open back");
    assert_eq!(f.interactions(), 0);
    assert_eq!(f.eval("document.getElementById('q').value").unwrap(), "");
    drop(f);

    // ── the server's lifecycle ──
    let st = core.server_status();
    assert_eq!(st.phase, pyro_studio::states::ServerPhase::Running);
    let pid = st.pid.unwrap() as libc::pid_t;
    core.set_app_url(Some(&format!("{origin}/?other")));
    assert_eq!(core.server_status().phase, pyro_studio::states::ServerPhase::Stopped, "another URL stops the server");
    // The old server and its whole group are gone.
    let end = Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 probes a process group.
    while unsafe { libc::killpg(pid, 0) } == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_ne!(unsafe { libc::killpg(pid, 0) }, 0, "no process of the old server's group is left");
    // The States are built again for the new URL.
    let rebuilt = core.materialize(Some(&["home".to_string()]));
    assert_eq!(rebuilt[0].phase, Phase::Ready);
    assert!(!rebuilt[0].cached);
    assert!(core.server_status().starts >= 2);
    let pid2 = core.server_status().pid.unwrap() as libc::pid_t;
    core.shutdown();
    let end = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::killpg(pid2, 0) } == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_ne!(unsafe { libc::killpg(pid2, 0) }, 0, "shutdown leaves no process");
    let _ = std::fs::remove_dir_all(&worktree);
}

/// A page that lays out larger than the frame's shared file: the file grows and the pixels
/// still arrive (they used to never come).
#[test]
fn frame_file_grows_when_the_page_is_larger() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary");
        return;
    };
    let origin = serve_app();
    let worktree = tmp("grow");
    let core = StatesCore::new(&worktree, Some(bin));
    core.set_app_url(Some(&format!("{origin}/")));
    let mut home = core.create("Home", None).unwrap();
    home.route = Some("/".into());
    core.update(home).unwrap();
    let statuses = core.materialize(None);
    assert!(statuses.iter().all(|s| s.phase == Phase::Ready), "{statuses:?}");
    let sink = Collect::default();
    // 100 x 100 px of file for a 480 x 360 frame.
    let f = core.open_with_capacity("home", spec(480, 360), 1, 0.0, Box::new(sink.clone()), Some(100 * 100)).unwrap();
    sink.wait_first(0, 1);
    assert_eq!(text_of(&f, "st"), "2 items");
    core.shutdown();
}

// ───────────────────────────── the app changes under the States ─────────────────────────────

/// An app whose page can be swapped while it runs (`page` holds the HTML).
fn serve_swappable(page: Arc<Mutex<String>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let page = page.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let (ctype, body) = if path.starts_with("/api/items") {
                    ("application/json", r#"[{"name":"Panda"}]"#.to_owned())
                } else {
                    ("text/html; charset=utf-8", page.lock().unwrap().clone())
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn version_page(v: &str) -> String {
    format!("<!doctype html><meta charset=utf-8><title>App</title><h1 id=v>{v}</h1><button id=b>Go</button>")
}

fn open_text(core: &Arc<StatesCore>, id: &str, frame: FrameId) -> Result<String, String> {
    let f = core.open(id, spec(320, 240), frame, 0.0, Box::new(Collect::default()))?;
    Ok(text_of(&f, "v"))
}

/// An app change (a generation bump) rebuilds the root and every State without a `shutdown`,
/// and a frame opened afterwards shows the new app. A killed server is started again by the next call.
#[test]
fn an_app_change_rebuilds_without_a_shutdown_and_a_killed_server_recovers() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary");
        return;
    };
    let page = Arc::new(Mutex::new(version_page("one")));
    let origin = serve_swappable(page.clone());
    let worktree = tmp("change");
    let core = StatesCore::new(&worktree, Some(bin));
    core.set_app_url(Some(&format!("{origin}/")));
    let mut home = core.create("Home", None).unwrap();
    home.route = Some("/".into());
    core.update(home).unwrap();
    let mut dlg = core.create("Home dark", Some("home")).unwrap();
    dlg.environment.color_scheme = Some("dark".into());
    core.update(dlg).unwrap();
    assert!(core.materialize(None).iter().all(|s| s.phase == Phase::Ready));
    assert_eq!(open_text(&core, "home", 1).unwrap(), "one");
    let hashes_before: Vec<String> = core.materialize(None).iter().map(|s| s.hash.clone()).collect();

    for (n, version) in ["two", "three"].iter().enumerate() {
        *page.lock().unwrap() = version_page(version);
        core.bump_generation();
        let t = Instant::now();
        let built = core.materialize(None);
        eprintln!("rebuild after the app changed ({version}): {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        assert!(built.iter().all(|s| s.phase == Phase::Ready && !s.cached), "{built:?}");
        let hashes: Vec<String> = built.iter().map(|s| s.hash.clone()).collect();
        assert_eq!(hashes, hashes_before, "a State's hash is its content: the app changing does not change it");
        assert_eq!(open_text(&core, "home", 10 + n as FrameId).unwrap(), *version);
        assert_eq!(open_text(&core, "home-dark", 20 + n as FrameId).unwrap(), *version);
    }
    assert_eq!(core.server_status().starts, 1, "the server did not need a restart");

    // The server is killed: the next open starts it again, builds the States and shows the app.
    let pid = core.server_status().pid.unwrap() as libc::pid_t;
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(300));
    *page.lock().unwrap() = version_page("four");
    assert_eq!(open_text(&core, "home", 30).unwrap(), "four");
    assert_eq!(open_text(&core, "home-dark", 31).unwrap(), "four");
    assert!(core.server_status().starts >= 2);
    core.shutdown();
    let _ = std::fs::remove_dir_all(&worktree);
}
